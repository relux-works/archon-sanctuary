package sessionhost

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/localipc"
)

const (
	MaxWaitSubscribers = 16
	maxWaitTimeout     = 24 * time.Hour
)

// WaitDelivery carries an atomically snapshotted batch of interactive items
// delivered out-of-band over host.sock to a live `haligward-sanctuary wait` subscriber.
type WaitDelivery struct {
	DeliveryID string                 `json:"delivery_id"`
	Items      []InteractiveQueueItem `json:"items"`
	Combined   string                 `json:"combined"`
}

// WaitAck is sent by a `wait` client on the same Unix socket connection after
// receiving WaitDelivery so the host can atomically dequeue only ACKed items.
type WaitAck struct {
	DeliveryID string `json:"delivery_id"`
}

func (h *Host) registerWaitSubscriber() (uint64, chan struct{}, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return 0, nil, errors.New("host_unavailable")
	}
	h.waitMu.Lock()
	if h.waitSubs == nil {
		h.waitSubs = make(map[uint64]chan struct{})
	}
	if len(h.waitSubs) >= MaxWaitSubscribers {
		h.waitMu.Unlock()
		h.mu.Unlock()
		return 0, nil, errors.New("wait_capacity_exceeded")
	}
	h.waitNextID++
	id := h.waitNextID
	ch := make(chan struct{}, 1)
	h.waitSubs[id] = ch
	h.waitMu.Unlock()
	h.mu.Unlock()
	return id, ch, nil
}

func (h *Host) unregisterWaitSubscriber(id uint64) {
	h.waitMu.Lock()
	delete(h.waitSubs, id)
	h.waitMu.Unlock()
}

func (h *Host) WaitSubscriberCount() int {
	h.waitMu.Lock()
	defer h.waitMu.Unlock()
	return len(h.waitSubs)
}

func (h *Host) HasWaitSubscribers() bool {
	return h.WaitSubscriberCount() > 0
}

func (h *Host) notifyWaitersLocked() {
	for _, ch := range h.waitSubs {
		select {
		case ch <- struct{}{}:
		default:
		}
	}
}

func (h *Host) notifyWaiters() {
	h.waitMu.Lock()
	h.notifyWaitersLocked()
	h.waitMu.Unlock()
}

func coalesceInteractiveItems(items []InteractiveQueueItem) string {
	var parts []string
	seen := make(map[string]struct{}, len(items))
	for _, it := range items {
		flat := strings.Join(strings.Fields(it.Prompt), " ")
		if flat == "" {
			continue
		}
		if _, dup := seen[flat]; dup {
			continue
		}
		seen[flat] = struct{}{}
		parts = append(parts, flat)
	}
	return strings.Join(parts, " | ")
}

func (h *Host) claimPendingForWait() (WaitDelivery, bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.waitMu.Lock()
	defer h.waitMu.Unlock()
	if h.ctx.Err() != nil || h.err != nil || h.state.Frozen || len(h.state.PendingInteractive) == 0 || h.waitDelivering {
		return WaitDelivery{}, false
	}
	items := slices.Clone(h.state.PendingInteractive)
	h.waitDelivering = true
	h.waitDeliverySeq++
	deliveryID := fmt.Sprintf("wd-%d-%d", time.Now().UnixNano(), h.waitDeliverySeq)
	return WaitDelivery{
		DeliveryID: deliveryID,
		Items:      items,
		Combined:   coalesceInteractiveItems(items),
	}, true
}

func (h *Host) ackWaitDelivery(items []InteractiveQueueItem) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.waitMu.Lock()
	h.waitDelivering = false
	h.waitMu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return errors.New("host_unavailable")
	}
	acked := make(map[string]struct{}, len(items))
	for _, it := range items {
		acked[it.ID] = struct{}{}
	}
	next := cloneState(h.state)
	remaining := make([]InteractiveQueueItem, 0, len(next.PendingInteractive))
	for _, it := range next.PendingInteractive {
		if _, ok := acked[it.ID]; !ok {
			remaining = append(remaining, it)
		}
	}
	next.PendingInteractive = remaining
	if err := h.persistLocked(next); err != nil {
		return err
	}
	if len(remaining) > 0 {
		h.notifyWaiters()
	}
	return nil
}

func (h *Host) releaseWaitDelivery() {
	h.waitMu.Lock()
	h.waitDelivering = false
	h.notifyWaitersLocked()
	h.waitMu.Unlock()
}

func serveWaitConn(ctx context.Context, conn *net.UnixConn, reader *bufio.Reader, ioTimeout time.Duration, host *Host, request Request) {
	st := host.Snapshot()
	if request.Execution != "" && request.Execution != st.Execution {
		_ = localipc.Write(conn, Response{Code: "stale_session", State: st})
		return
	}
	subID, sigCh, err := host.registerWaitSubscriber()
	if err != nil {
		_ = localipc.Write(conn, Response{Code: err.Error(), State: host.Snapshot()})
		return
	}
	defer host.unregisterWaitSubscriber(subID)

	_ = conn.SetDeadline(time.Time{})

	ackCh := make(chan WaitAck, 1)
	peerClosed := make(chan struct{})
	go func() {
		defer close(peerClosed)
		for {
			var ack WaitAck
			if rerr := localipc.Read(reader, &ack); rerr != nil {
				return
			}
			select {
			case ackCh <- ack:
			default:
			}
		}
	}()
	defer func() {
		_ = conn.Close()
		<-peerClosed
	}()

	var timeoutCh <-chan time.Time
	if request.WaitTimeoutMs > 0 {
		dur := time.Duration(request.WaitTimeoutMs) * time.Millisecond
		if dur > maxWaitTimeout {
			dur = maxWaitTimeout
		}
		timer := time.NewTimer(dur)
		defer timer.Stop()
		timeoutCh = timer.C
	}

	for {
		if delivery, ok := host.claimPendingForWait(); ok {
			select {
			case <-peerClosed:
				host.releaseWaitDelivery()
				return
			default:
			}
			_ = conn.SetWriteDeadline(time.Now().Add(ioTimeout))
			if werr := localipc.Write(conn, Response{Code: "ok", State: host.Snapshot(), WaitDelivery: &delivery}); werr != nil {
				host.releaseWaitDelivery()
				return
			}
			ackTimer := time.NewTimer(ioTimeout)
			select {
			case ack := <-ackCh:
				ackTimer.Stop()
				if ack.DeliveryID != delivery.DeliveryID {
					host.releaseWaitDelivery()
					return
				}
				if aerr := host.ackWaitDelivery(delivery.Items); aerr != nil {
					_ = conn.SetWriteDeadline(time.Now().Add(ioTimeout))
					_ = localipc.Write(conn, Response{Code: aerr.Error(), State: host.Snapshot()})
					return
				}
				_ = conn.SetWriteDeadline(time.Now().Add(ioTimeout))
				_ = localipc.Write(conn, Response{Code: "acked", State: host.Snapshot()})
				return
			case <-peerClosed:
				ackTimer.Stop()
				host.releaseWaitDelivery()
				return
			case <-ackTimer.C:
				host.releaseWaitDelivery()
				return
			case <-ctx.Done():
				ackTimer.Stop()
				host.releaseWaitDelivery()
				return
			case <-host.ctx.Done():
				ackTimer.Stop()
				host.releaseWaitDelivery()
				return
			}
		}

		select {
		case <-sigCh:
		case <-peerClosed:
			return
		case <-timeoutCh:
			_ = conn.SetWriteDeadline(time.Now().Add(ioTimeout))
			_ = localipc.Write(conn, Response{Code: "timeout", State: host.Snapshot()})
			return
		case <-ctx.Done():
			return
		case <-host.ctx.Done():
			return
		}
	}
}

// Wait blocks on host.sock until interactive notices/WakeHooks arrive, sends an
// explicit WaitAck to atomically dequeue them, and returns the delivered batch.
func Wait(ctx context.Context, socket, execution string, waitTimeout time.Duration) (Response, error) {
	dialCtx, dialCancel := context.WithTimeout(ctx, 5*time.Second)
	defer dialCancel()
	conn, err := (&net.Dialer{}).DialContext(dialCtx, "unix", socket)
	if err != nil {
		return Response{}, errors.New("host_unavailable")
	}
	unixConn := conn.(*net.UnixConn)
	defer unixConn.Close()
	uid, err := localipc.PeerUID(unixConn)
	if err != nil || uid != uint32(os.Getuid()) {
		return Response{}, errors.New("host_peer_refused")
	}
	stop := context.AfterFunc(ctx, func() { _ = unixConn.Close() })
	defer stop()

	_ = unixConn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	req := Request{
		Op:            WaitOp,
		Execution:     execution,
		WaitTimeoutMs: waitTimeout.Milliseconds(),
	}
	if err := localipc.Write(unixConn, req); err != nil {
		return Response{}, errors.New("host_request_unknown")
	}
	_ = unixConn.SetDeadline(time.Time{})

	reader := bufio.NewReaderSize(unixConn, localipc.MaxFrame)
	var resp Response
	if err := localipc.ReadCompat(reader, &resp); err != nil {
		if ctx.Err() != nil {
			return Response{}, ctx.Err()
		}
		return Response{}, errors.New("host_response_unknown")
	}
	if resp.Code == "ok" && resp.WaitDelivery != nil {
		_ = unixConn.SetDeadline(time.Now().Add(5 * time.Second))
		if err := localipc.Write(unixConn, WaitAck{DeliveryID: resp.WaitDelivery.DeliveryID}); err != nil {
			return Response{}, errors.New("wait_ack_failed")
		}
		var ackResp Response
		if err := localipc.ReadCompat(reader, &ackResp); err != nil || ackResp.Code != "acked" {
			return Response{}, errors.New("wait_ack_unconfirmed")
		}
		resp.State = ackResp.State
	}
	return resp, nil
}
