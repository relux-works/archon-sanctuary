package sessionhost

import (
	"bufio"
	"context"
	"errors"
	"net"
	"os"
	"sync"
	"time"

	"github.com/relux-works/archon-sanctuary/internal/goal"
	"github.com/relux-works/archon-sanctuary/internal/localipc"
	"github.com/relux-works/archon-sanctuary/internal/runner"
)

type Request struct {
	Op        ControlOperation `json:"op"`
	Execution string           `json:"execution"`
	Epoch     uint64           `json:"epoch"`
	Notice    Notice           `json:"notice,omitempty"`
	Offset    int              `json:"offset,omitempty"`
	Goal      *GoalControl     `json:"goal,omitempty"`
	Hook      *WakeHook        `json:"hook,omitempty"`
	HookID    string           `json:"hook_id,omitempty"`
	Reminder  *Reminder        `json:"reminder,omitempty"`
	RemID     string           `json:"reminder_id,omitempty"`
	ModelCtrl *ModelSwitchControl `json:"model_ctrl,omitempty"`
	Mode      string              `json:"mode,omitempty"`
	SelfToken string              `json:"self_token,omitempty"`
	Reason    string              `json:"reason,omitempty"`
}

type Response struct {
	Code   string           `json:"code"`
	State  State            `json:"state"`
	Runner *runner.Response `json:"runner,omitempty"`
}

// Serve is a fixture control endpoint. Kernel UID checks do not isolate agents
// sharing a UID; production caller-scoped launch admission is not implemented.
func Serve(ctx context.Context, socket string, host *Host, timeout time.Duration) error {
	if timeout <= 0 || timeout > time.Minute {
		return errors.New("invalid_server_timeout")
	}
	listener, err := localipc.Listen(socket)
	if err != nil {
		return err
	}
	defer listener.Close()
	return ServeListener(ctx, listener, host, timeout)
}

// ServeListener lets the CLI reserve its endpoint before host admission, so an
// occupied control path cannot trigger queued delivery as a startup side effect.
func ServeListener(ctx context.Context, listener *net.UnixListener, host *Host, timeout time.Duration) error {
	if timeout <= 0 || timeout > time.Minute {
		return errors.New("invalid_server_timeout")
	}
	stop := context.AfterFunc(ctx, func() { listener.Close() })
	defer stop()
	var wg sync.WaitGroup
	done := make(chan struct{})
	defer func() {
		close(done)
		wg.Wait()
	}()
	wg.Add(1)
	go func() {
		defer wg.Done()
		ticker := time.NewTicker(time.Second)
		defer ticker.Stop()
		lastUnstuckWindow := ""
		for {
			select {
			case <-ctx.Done():
				return
			case <-done:
				return
			case <-ticker.C:
				st := host.Snapshot()
				if st.Frozen {
					continue
				}
				if (st.Goal != nil && st.Goal.State == goal.StatusActive) || len(st.WakeHooks) > 0 || st.RevertOnEvent != "" {
					_, _, _ = host.StepGoal(ctx)
				}
				if len(st.Reminders) > 0 {
					host.StepReminders(ctx, time.Now(), "")
				}
				if st.Mode == ModeInteractive && st.TmuxSession != "" && !st.StopRequested && !st.SecurityStopped {
					_, _ = host.FlushInteractiveQueue(ctx)
					cctx, cancel := context.WithTimeout(ctx, 1500*time.Millisecond)
					if pane, err := host.tmuxDriver().CapturePane(cctx, st.TmuxSession); err == nil && pane != "" {
						if ready, reason := IsTmuxInputReady(pane); ready {
							win := ExtractActiveStatusWindow(pane)
							if win != "" && win != lastUnstuckWindow {
								lastUnstuckWindow = win
								host.EvaluateUnstuck(win)
							}
						} else if reason == "no_prompt_found" || reason == "modal_menu" {
							modalWin := ExtractModalTailWindow(pane)
							if modalWin != "" && modalWin != lastUnstuckWindow {
								lastUnstuckWindow = modalWin
								host.EvaluateUnstuckWithMode(modalWin, true)
							}
						}
					}
					cancel()
				} else if !st.StopRequested && !st.SecurityStopped {
					if win := host.ReadHeadlessOutputWindow(ctx); win != "" && win != lastUnstuckWindow {
						lastUnstuckWindow = win
						host.EvaluateUnstuck(win)
					}
				}
			}
		}
	}()
	slots := make(chan struct{}, 8)
	for {
		conn, err := listener.AcceptUnix()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		select {
		case slots <- struct{}{}:
		default:
			conn.Close()
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-slots }()
			defer conn.Close()
			conn.SetDeadline(time.Now().Add(timeout))
			uid, err := localipc.PeerUID(conn)
			if err != nil || uid != uint32(os.Getuid()) {
				return
			}
			var request Request
			if err := localipc.Read(bufio.NewReaderSize(conn, localipc.MaxFrame), &request); err != nil {
				localipc.Write(conn, Response{Code: "invalid_frame"})
				return
			}
			localipc.Write(conn, execute(ctx, timeout, host, request))
		}()
	}
}

func execute(ctx context.Context, timeout time.Duration, host *Host, request Request) Response {
	state := host.Snapshot()
	if request.Op != "status" && request.Op != "observe" && request.Op != GoalStatusOp && request.Op != HookListOp && request.Op != ReminderListOp && (request.Execution != state.Execution || request.Epoch != state.Epoch) {
		return Response{Code: "stale_session", State: state}
	}
	var err error
	var child *runner.Response
	switch request.Op {
	case "status", GoalStatusOp:
		_, _, _ = host.StepGoal(ctx)
		host.StepReminders(ctx, time.Now(), "")
		_, _ = host.FlushInteractiveQueue(ctx)
	case "observe":
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		result, callErr := host.Observe(callCtx, request.Offset)
		if callErr != nil {
			err = callErr
		} else {
			child = &result
		}
	case "enqueue":
		if state.Mode == ModeInteractive && state.TmuxSession != "" {
			_, err = host.EnqueueInteractive(ctx, "enqueue:"+request.Notice.ID, request.Notice.Prompt)
		} else {
			_, err = host.Enqueue(request.Notice)
		}
	case "hold":
		err = host.Fence(false)
	case "release":
		err = host.Fence(true)
	case "stop":
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		result, callErr := host.Stop(callCtx)
		err, child = callErr, &result
		if err == nil && result.Code != "stopped" {
			err = errors.New("stop_unknown")
		}
	case GoalSet:
		isSelf := host.VerifySelfToken(request.SelfToken)
		if request.Goal == nil {
			err = errors.New("invalid_goal_objective")
		} else {
			obj := request.Goal.Objective
			if obj == "" {
				obj = request.Goal.Reference
			}
			_, err = host.SetGoalWithAuth(goal.Spec{
				Objective:    obj,
				CheckCmd:     request.Goal.CheckCmd,
				AxiloomStory: request.Goal.AxiloomStory,
				Steps:        request.Goal.Steps,
				GraceMs:      request.Goal.GraceMs,
				MaxNudges:    request.Goal.MaxNudges,
				SelfGoal:     isSelf || request.Goal.SelfGoal,
			}, isSelf)
		}
	case GoalClear:
		isSelf := host.VerifySelfToken(request.SelfToken)
		_, err = host.ClearGoalWithAuth(isSelf)
	case GoalAdvance:
		isSelf := host.VerifySelfToken(request.SelfToken)
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		_, err = host.AdvanceGoalWithAuth(callCtx, isSelf)
	case SwitchModeOp:
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		_, err = host.SwitchMode(callCtx, request.Mode)
	case HookAddOp:
		if request.Hook == nil {
			err = errors.New("invalid_wake_hook")
		} else {
			_, err = host.AddWakeHook(*request.Hook)
		}
	case HookListOp:
		// state snapshot already includes WakeHooks
	case HookRemoveOp:
		err = host.RemoveWakeHook(request.HookID)
	case HookClearOp:
		err = host.ClearWakeHooks()
	case ReminderAddOp:
		if request.Reminder == nil {
			err = errors.New("invalid_reminder")
		} else {
			_, err = host.AddReminder(*request.Reminder, time.Now())
		}
	case ReminderListOp:
		// state snapshot already includes Reminders and PendingInteractive
	case ReminderRemoveOp:
		_, err = host.RemoveReminder(request.RemID)
	case ReminderClearOp:
		err = host.ClearReminders()
	case ModelSetOp:
		if request.ModelCtrl == nil {
			err = errors.New("invalid_model_selection")
		} else {
			_, err = host.SwitchModel(*request.ModelCtrl)
		}
	case ModelRevertOp:
		_, _, err = host.RevertModel()
	case ModelStatusOp:
		// state snapshot already includes Selection, SavedSelection, RevertOnEvent
	case FreezeOp:
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		_, err = host.Freeze(callCtx, request.Reason)
	case UnfreezeOp:
		callCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		_, err = host.Unfreeze(callCtx)
	default:
		err = errors.New("unsupported_operation")
	}
	code := "ok"
	if err != nil {
		// Errors here are closed host codes, never terminal output or input.
		code = err.Error()
		if child != nil {
			code = "stop_unknown"
		}
	}
	return Response{Code: code, State: host.Snapshot(), Runner: child}
}

func Call(ctx context.Context, socket string, request Request) (Response, error) {
	deadline, ok := ctx.Deadline()
	if !ok {
		return Response{}, errors.New("deadline_required")
	}
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", socket)
	if err != nil {
		return Response{}, errors.New("host_unavailable")
	}
	defer conn.Close()
	uid, err := localipc.PeerUID(conn.(*net.UnixConn))
	if err != nil || uid != uint32(os.Getuid()) {
		return Response{}, errors.New("host_peer_refused")
	}
	conn.SetDeadline(deadline)
	if err := localipc.Write(conn, request); err != nil {
		return Response{}, errors.New("host_request_unknown")
	}
	var response Response
	if err := localipc.Read(bufio.NewReaderSize(conn, localipc.MaxFrame), &response); err != nil {
		return Response{}, errors.New("host_response_unknown")
	}
	return response, nil
}
