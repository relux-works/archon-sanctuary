//go:build darwin || linux

package sessionhost

import (
	"bufio"
	"context"
	"crypto/ed25519"
	"crypto/tls"
	"errors"
	"io"
	"net"
	"os"
	"sync"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/localipc"
)

const maxAttachChunk = 32 << 10

// ErrAttachDetached signals a clean user-initiated detach (session keeps running).
var ErrAttachDetached = errors.New("attach_detached")

// AttachFrame carries bidirectional streaming PTY traffic over host.sock or TLS 1.3.
type AttachFrame struct {
	Kind string `json:"kind"`
	Data []byte `json:"data,omitempty"`
	Rows uint16 `json:"rows,omitempty"`
	Cols uint16 `json:"cols,omitempty"`
}

func writeAttachFrame(conn net.Conn, mu *sync.Mutex, timeout time.Duration, frame AttachFrame) error {
	mu.Lock()
	defer mu.Unlock()
	if timeout > 0 {
		_ = conn.SetWriteDeadline(time.Now().Add(timeout))
	}
	return localipc.Write(conn, frame)
}

func writeAttachDataChunks(conn net.Conn, mu *sync.Mutex, timeout time.Duration, kind string, data []byte) error {
	for len(data) > 0 {
		n := min(len(data), maxAttachChunk)
		if err := writeAttachFrame(conn, mu, timeout, AttachFrame{Kind: kind, Data: data[:n]}); err != nil {
			return err
		}
		data = data[n:]
	}
	return nil
}

// serveAttachConn streams bidirectional PTY bytes and resize events over an
// authenticated host.sock (PeerUID) or TLS 1.3 (Ed25519) connection.
// It NEVER injects alternate-screen (\x1b[?1049h) or mouse-hijack sequences,
// preserving the outer terminal's native primary scrollback and trackpad scroll.
func serveAttachConn(ctx context.Context, conn net.Conn, reader *bufio.Reader, ioTimeout time.Duration, host *Host, request Request) {
	st := host.Snapshot()
	if request.Execution != "" && request.Execution != st.Execution {
		_ = localipc.Write(conn, Response{Code: "stale_session", State: st})
		return
	}
	if st.AccessMode == AccessLocked || (st.Features != nil && !st.Features.ExternalAttach) {
		_ = localipc.Write(conn, Response{Code: ErrAccessLocked.Error(), State: st})
		return
	}
	backend := host.InteractiveBackend()
	streamable, ok := backend.(StreamAttachableBackend)
	if !ok {
		_ = localipc.Write(conn, Response{Code: "attach_use_tmux", State: st})
		return
	}
	handle, err := streamable.AttachStream(host.InteractiveSessionID(), request.AttachRows, request.AttachCols)
	if err != nil {
		_ = localipc.Write(conn, Response{Code: err.Error(), State: st})
		return
	}
	defer handle.Close()

	var writeMu sync.Mutex
	_ = conn.SetWriteDeadline(time.Now().Add(ioTimeout))
	if err := localipc.Write(conn, Response{Code: "ok", State: host.Snapshot()}); err != nil {
		return
	}
	_ = conn.SetDeadline(time.Time{})

	// Replay bounded scrollback directly into the outer terminal primary buffer.
	if replay := handle.ReplaySnapshot(); len(replay) > 0 {
		if err := writeAttachDataChunks(conn, &writeMu, ioTimeout, "output", replay); err != nil {
			return
		}
	}

	readDone := make(chan struct{})
	detachedCh := make(chan struct{})
	go func() {
		defer close(readDone)
		for {
			var frame AttachFrame
			if rerr := localipc.Read(reader, &frame); rerr != nil {
				return
			}
			switch frame.Kind {
			case "input":
				if len(frame.Data) > 0 {
					_ = handle.WriteInput(frame.Data)
				}
			case "resize":
				if frame.Rows > 0 && frame.Cols > 0 {
					_ = handle.Resize(frame.Rows, frame.Cols)
				}
			case "detach":
				close(detachedCh)
				return
			}
		}
	}()
	defer func() {
		_ = conn.Close()
		<-readDone
	}()

	for {
		select {
		case chunk, ok := <-handle.Output():
			if !ok {
				_ = writeAttachFrame(conn, &writeMu, ioTimeout, AttachFrame{Kind: "exit"})
				return
			}
			// Drain any immediately queued micro-chunks up to maxAttachChunk
			// so bursty spinner writes coalesce into fewer IPC frames.
			if len(chunk) < maxAttachChunk {
				merged := make([]byte, 0, min(maxAttachChunk, len(chunk)*2))
				merged = append(merged, chunk...)
				drainDone := false
				exited := false
				for !drainDone && len(merged) < maxAttachChunk {
					select {
					case next, more := <-handle.Output():
						if !more {
							exited = true
							drainDone = true
						} else {
							merged = append(merged, next...)
						}
					default:
						drainDone = true
					}
				}
				if err := writeAttachDataChunks(conn, &writeMu, ioTimeout, "output", merged); err != nil {
					return
				}
				if exited {
					_ = writeAttachFrame(conn, &writeMu, ioTimeout, AttachFrame{Kind: "exit"})
					return
				}
				continue
			}
			if err := writeAttachDataChunks(conn, &writeMu, ioTimeout, "output", chunk); err != nil {
				return
			}
		case <-detachedCh:
			return
		case <-readDone:
			return
		case <-ctx.Done():
			return
		case <-host.ctx.Done():
			_ = writeAttachFrame(conn, &writeMu, ioTimeout, AttachFrame{Kind: "exit"})
			return
		}
	}
}

// DialAttachUnix dials a local host.sock for streaming native PTY attach after
// verifying kernel peer credentials (same-UID, or shared 0660 IPC group socket).
func DialAttachUnix(ctx context.Context, socket string) (net.Conn, error) {
	dialCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	conn, err := (&net.Dialer{}).DialContext(dialCtx, "unix", socket)
	if err != nil {
		return nil, errors.New("host_unavailable")
	}
	unixConn := conn.(*net.UnixConn)
	if err := localipc.VerifyClientPeer(socket, unixConn); err != nil {
		_ = unixConn.Close()
		return nil, errors.New("host_peer_refused")
	}
	return unixConn, nil
}

// DialAttachTLS dials a remote TLS 1.3 host authenticated with an Ed25519 key.
func DialAttachTLS(ctx context.Context, addr string, clientPriv ed25519.PrivateKey) (net.Conn, error) {
	clientCert, err := ephemeralEd25519TLSCert(clientPriv)
	if err != nil {
		return nil, err
	}
	dialCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	dialer := &tls.Dialer{
		NetDialer: &net.Dialer{},
		Config: &tls.Config{
			MinVersion:         tls.VersionTLS13,
			MaxVersion:         tls.VersionTLS13,
			Certificates:       []tls.Certificate{clientCert},
			InsecureSkipVerify: true,
		},
	}
	conn, err := dialer.DialContext(dialCtx, "tcp", addr)
	if err != nil {
		return nil, errors.New("remote_host_unavailable")
	}
	return conn, nil
}

// AttachNativeStream runs the client side of the bidirectional native PTY attach
// stream over conn (Unix or TLS 1.3) using the default "native" scroll mode
// (preserving outer terminal primary scrollback and trackpad scroll while keeping
// Up/Down arrows for prompt history).
func AttachNativeStream(ctx context.Context, conn net.Conn, execution string, initSize WinSize, stdin io.Reader, stdout io.Writer, resizeCh <-chan WinSize, detachFilter *DetachFilter) error {
	return AttachNativeStreamWithOptions(ctx, conn, execution, initSize, stdin, stdout, resizeCh, detachFilter, ScrollModeNative)
}

// AttachNativeStreamWithOptions runs the bidirectional native PTY attach stream
// with an explicit scrollMode ("native" or "passthrough").
func AttachNativeStreamWithOptions(ctx context.Context, conn net.Conn, execution string, initSize WinSize, stdin io.Reader, stdout io.Writer, resizeCh <-chan WinSize, detachFilter *DetachFilter, scrollMode string) error {
	defer conn.Close()
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	defer stop()

	normScrollMode, err := ValidInteractiveScrollMode(scrollMode)
	if err != nil {
		return err
	}
	outFilter := NewScrollModeFilter(normScrollMode)

	var writeMu sync.Mutex
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	req := Request{
		Op:         AttachOp,
		Execution:  execution,
		AttachRows: initSize.Rows,
		AttachCols: initSize.Cols,
	}
	if err := localipc.Write(conn, req); err != nil {
		return errors.New("host_request_unknown")
	}
	reader := bufio.NewReaderSize(conn, localipc.MaxFrame)
	var resp Response
	if err := localipc.ReadCompat(reader, &resp); err != nil {
		return errors.New("host_response_unknown")
	}
	if resp.Code != "ok" {
		return errors.New(resp.Code)
	}
	_ = conn.SetDeadline(time.Time{})

	streamCtx, streamCancel := context.WithCancel(ctx)
	defer streamCancel()

	errCh := make(chan error, 2)

	// Pump remote PTY output -> ScrollModeFilter -> DEC-2026-aware OutputCoalescer -> local stdout.
	go func() {
		var coalescer *OutputCoalescer
		if stdout != nil {
			wrapSync := false
			if f, ok := stdout.(*os.File); ok && IsTerminal(f.Fd()) {
				wrapSync = true
			}
			coalescer = NewOutputCoalescer(stdout, OutputCoalescerConfig{
				WrapSyncBurst: wrapSync,
			})
		}
		flushOut := func() {
			if rem := outFilter.Flush(); len(rem) > 0 && coalescer != nil {
				_ = coalescer.Write(rem)
			}
			if coalescer != nil {
				_ = coalescer.Close()
			}
		}
		for {
			var frame AttachFrame
			if rerr := localipc.ReadCompat(reader, &frame); rerr != nil {
				flushOut()
				if streamCtx.Err() != nil {
					errCh <- nil
					return
				}
				if errors.Is(rerr, io.EOF) {
					errCh <- nil
					return
				}
				errCh <- rerr
				return
			}
			switch frame.Kind {
			case "output":
				if len(frame.Data) > 0 && coalescer != nil {
					filtered := outFilter.Filter(frame.Data)
					if len(filtered) > 0 {
						if werr := coalescer.Write(filtered); werr != nil {
							_ = coalescer.Close()
							errCh <- werr
							return
						}
					}
				}
			case "exit":
				flushOut()
				errCh <- nil
				return
			}
		}
	}()

	// Pump SIGWINCH window resizes -> remote PTY.
	if resizeCh != nil {
		go func() {
			for {
				select {
				case <-streamCtx.Done():
					return
				case ws, ok := <-resizeCh:
					if !ok {
						return
					}
					if ws.Rows > 0 && ws.Cols > 0 {
						_ = writeAttachFrame(conn, &writeMu, 2*time.Second, AttachFrame{Kind: "resize", Rows: ws.Rows, Cols: ws.Cols})
					}
				}
			}
		}()
	}

	// Pump local stdin -> detachFilter -> remote PTY.
	if stdin != nil {
		go func() {
			buf := make([]byte, 4096)
			for {
				n, rerr := stdin.Read(buf)
				if n > 0 {
					data := buf[:n]
					detached := false
					if detachFilter != nil {
						data, detached = detachFilter.Feed(data)
					}
					if len(data) > 0 {
						if werr := writeAttachDataChunks(conn, &writeMu, 2*time.Second, "input", data); werr != nil {
							errCh <- werr
							return
						}
					}
					if detached {
						_ = writeAttachFrame(conn, &writeMu, 2*time.Second, AttachFrame{Kind: "detach"})
						errCh <- ErrAttachDetached
						return
					}
				}
				if rerr != nil {
					if errors.Is(rerr, io.EOF) {
						// Local stdin EOF does not kill the remote session; detach cleanly.
						_ = writeAttachFrame(conn, &writeMu, 2*time.Second, AttachFrame{Kind: "detach"})
						errCh <- ErrAttachDetached
						return
					}
					if streamCtx.Err() != nil {
						errCh <- nil
						return
					}
					errCh <- rerr
					return
				}
			}
		}()
	}

	err = <-errCh
	streamCancel()
	_ = conn.Close()
	return err
}
