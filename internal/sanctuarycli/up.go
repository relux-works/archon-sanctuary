package sanctuarycli

import (
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func upCmd(args []string) {
	flags := flag.NewFlagSet("up", flag.ExitOnError)
	var homeDir, seat, tag, backend, haligwardBin string
	var all, restart, dryRun, jsonOut bool
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory")
	flags.StringVar(&seat, "seat", "", "single seat name to launch (may also be passed positionally)")
	flags.BoolVar(&all, "all", false, "launch all declarative seats found under <home>/sessions/*/launch.json")
	flags.StringVar(&tag, "tag", "", "launch only seats carrying this tag in launch.json")
	flags.StringVar(&backend, "backend", "", "override interactive backend: native or tmux")
	flags.StringVar(&haligwardBin, "haligward-bin", "", "explicit path to the haligward executable")
	flags.BoolVar(&restart, "restart", false, "stop and relaunch seats that are already running")
	flags.BoolVar(&dryRun, "dry-run", false, "print planned seat banners and launch commands without starting")
	flags.BoolVar(&jsonOut, "json", false, "emit structured JSON report")
	flags.DurationVar(&timeout, "timeout", 500*time.Millisecond, "per-socket liveness probe timeout")
	flags.Parse(args)

	if flags.NArg() > 1 {
		fail("invalid_request: expected at most one positional seat name", 2)
	}
	if flags.NArg() == 1 {
		if seat != "" {
			fail("invalid_request: cannot specify both --seat and a positional seat name", 2)
		}
		seat = strings.TrimSpace(flags.Arg(0))
	}

	ctx := context.Background()
	report, err := sessionhost.PlanUp(ctx, sessionhost.UpOptions{
		HomeDir:         homeDir,
		Seat:            seat,
		All:             all,
		Tag:             tag,
		BackendOverride: backend,
		HaligwardBin:    haligwardBin,
		Restart:         restart,
		DryRun:          dryRun,
		ProbeTimeout:    timeout,
	})
	if err != nil {
		fail(err.Error(), 2)
	}

	selfExe, exeErr := os.Executable()
	if exeErr != nil && !dryRun {
		fail("executable_lookup_failed", 1)
	}

	hasErrors := false
	for i := range report.Seats {
		s := &report.Seats[i]
		if s.Status == sessionhost.UpStatusError {
			hasErrors = true
			continue
		}
		if s.Status == sessionhost.UpStatusAlreadyRunning || dryRun {
			continue
		}
		if s.HostAlive && restart {
			if err := stopSeatForRestart(ctx, report.HomeDir, s.Seat); err != nil {
				s.Status = sessionhost.UpStatusError
				s.Error = "restart_stop_failed: " + err.Error()
				hasErrors = true
				continue
			}
		}
		if s.Backend == sessionhost.BackendTmux && len(s.TmuxCommand) > 0 {
			if err := ensureTmuxSession(ctx, report.HomeDir, s.Seat, s.TmuxCommand); err != nil {
				s.Status = sessionhost.UpStatusError
				s.Error = "tmux_start_failed: " + err.Error()
				hasErrors = true
				continue
			}
		}
		cmd := exec.CommandContext(ctx, selfExe, s.SanctuaryArg...)
		cmd.Env = withEnvOverride(os.Environ(), "HALIGWARD_SANCTUARY_HOME", report.HomeDir)
		var stderr bytes.Buffer
		cmd.Stderr = &stderr
		if err := cmd.Run(); err != nil {
			detail := strings.TrimSpace(stderr.String())
			if detail == "" {
				detail = err.Error()
			}
			s.Status = sessionhost.UpStatusError
			s.Error = detail
			hasErrors = true
			continue
		}
		s.Status = sessionhost.UpStatusStarted
	}

	if jsonOut {
		enc := json.NewEncoder(os.Stdout)
		enc.SetIndent("", "  ")
		_ = enc.Encode(report)
	} else {
		if len(report.Seats) == 0 {
			fmt.Fprintf(os.Stdout, "haligward-sanctuary up: no declarative seats found under %s/sessions/*/launch.json\n", report.HomeDir)
		}
		for _, s := range report.Seats {
			switch s.Status {
			case sessionhost.UpStatusError:
				fmt.Fprintf(os.Stderr, "[ERROR] %s: %s\n", s.Seat, s.Error)
			case sessionhost.UpStatusAlreadyRunning:
				fmt.Fprintf(os.Stdout, "[RUNNING] %s\n", s.Banner)
			case sessionhost.UpStatusDryRun:
				fmt.Fprintf(os.Stdout, "[DRY-RUN] %s\n", s.Banner)
			case sessionhost.UpStatusStarted:
				fmt.Fprintf(os.Stdout, "[STARTED] %s\n", s.Banner)
			}
		}
	}
	if hasErrors {
		os.Exit(1)
	}
}

func stopSeatForRestart(ctx context.Context, homeDir, seat string) error {
	paths := sessionhost.ResolveSessionPaths(homeDir, seat, "", "", "")
	cctx, cancel := context.WithTimeout(ctx, 2*time.Second)
	_, err := sessionhost.Call(cctx, paths.HostSocket, sessionhost.Request{Op: "stop"})
	cancel()
	if err != nil {
		return err
	}
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		pctx, pcancel := context.WithTimeout(ctx, 200*time.Millisecond)
		_, serr := sessionhost.Call(pctx, paths.HostSocket, sessionhost.Request{Op: "status"})
		pcancel()
		if serr != nil {
			return nil
		}
		time.Sleep(50 * time.Millisecond)
	}
	return fmt.Errorf("timed out waiting for %s to stop", seat)
}

func ensureTmuxSession(ctx context.Context, homeDir, seat string, tmuxCmd []string) error {
	check := exec.CommandContext(ctx, "tmux", "has-session", "-t", seat)
	if check.Run() == nil {
		return nil
	}
	if len(tmuxCmd) < 2 {
		return fmt.Errorf("empty tmux command")
	}
	cmd := exec.CommandContext(ctx, tmuxCmd[0], tmuxCmd[1:]...)
	cmd.Env = withEnvOverride(os.Environ(), "HALIGWARD_SANCTUARY_HOME", homeDir)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		detail := strings.TrimSpace(stderr.String())
		if detail != "" {
			return fmt.Errorf("%s", detail)
		}
		return err
	}
	return nil
}

func withEnvOverride(env []string, key, val string) []string {
	prefix := key + "="
	out := make([]string, 0, len(env)+1)
	for _, kv := range env {
		if !strings.HasPrefix(kv, prefix) {
			out = append(out, kv)
		}
	}
	return append(out, prefix+val)
}
