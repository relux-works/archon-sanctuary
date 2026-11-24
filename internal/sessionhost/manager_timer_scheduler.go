package sessionhost

import (
	"context"
	"sync"
	"time"
)

type managerTimerTicker interface {
	C() <-chan time.Time
	Stop()
}

type managerTimerTickerFactory func(time.Duration) managerTimerTicker

type managerTimerWallTicker struct{ ticker *time.Ticker }

func (t managerTimerWallTicker) C() <-chan time.Time { return t.ticker.C }
func (t managerTimerWallTicker) Stop()               { t.ticker.Stop() }

const (
	managerTimerSchedulerNew uint8 = iota
	managerTimerSchedulerRunning
	managerTimerSchedulerStopping
	managerTimerSchedulerStopped
)

// managerTimerScheduler owns one fixed monotonic ticker for an engine/store.
// It is deliberately private and has no Host or native-registration call site;
// composition must supply admitted manager authority before it can be started.
type managerTimerScheduler struct {
	engine  *managerTimerEngine
	factory managerTimerTickerFactory
	poll    func(context.Context) error

	mu     sync.Mutex
	state  uint8
	stopCh chan struct{}
	done   chan struct{}
}

func newManagerTimerScheduler(engine *managerTimerEngine, factory managerTimerTickerFactory) (*managerTimerScheduler, error) {
	if engine == nil || engine.store == nil || engine.mu == nil {
		return nil, managerTimerCapabilityMissing
	}
	if factory == nil {
		factory = func(d time.Duration) managerTimerTicker {
			return managerTimerWallTicker{ticker: time.NewTicker(d)}
		}
	}
	return &managerTimerScheduler{engine: engine, factory: factory, poll: engine.poll}, nil
}

// start creates the ticker only after the frozen private registration and
// manager role pass. time.Ticker's first event is one full interval after this
// call; no goal source is read while the scheduler starts.
func (s *managerTimerScheduler) start(ctx context.Context) error {
	if s == nil || ctx == nil || ctx.Err() != nil {
		return managerTimerInvalid
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.state != managerTimerSchedulerNew {
		return managerTimerInvalid
	}
	interval, err := s.engine.claimScheduler()
	if err != nil {
		return err
	}
	ticker := s.factory(interval)
	if ticker == nil || ticker.C() == nil {
		if ticker != nil {
			ticker.Stop()
		}
		s.engine.releaseScheduler()
		return managerTimerCapabilityMissing
	}
	s.stopCh = make(chan struct{})
	s.done = make(chan struct{})
	s.state = managerTimerSchedulerRunning
	go s.run(ctx, ticker, s.stopCh, s.done)
	return nil
}

func (s *managerTimerScheduler) run(ctx context.Context, ticker managerTimerTicker, stop <-chan struct{}, done chan<- struct{}) {
	defer close(done)
	defer s.engine.releaseScheduler()
	defer ticker.Stop()
	ticks := ticker.C()
	for {
		select {
		case <-ctx.Done():
			return
		case <-stop:
			return
		case _, ok := <-ticks:
			if !ok || ctx.Err() != nil || managerTimerSchedulerStoppedNow(stop) {
				return
			}
			if s.poll != nil {
				// Cancellation stops only this scheduler. An in-flight durable
				// attempt gets its own bounded engine context and is joined here.
				_ = s.poll(context.Background())
			}
			if !drainManagerTimerTicks(ticks) {
				return
			}
		}
	}
}

func managerTimerSchedulerStoppedNow(stop <-chan struct{}) bool {
	select {
	case <-stop:
		return true
	default:
		return false
	}
}

// Drop any tick that elapsed while Poll was in flight. Processing it would
// create a catch-up read/effect immediately after the previous interval.
func drainManagerTimerTicks(ticks <-chan time.Time) bool {
	for {
		select {
		case _, ok := <-ticks:
			if !ok {
				return false
			}
		default:
			return true
		}
	}
}

// stop waits for the owned scheduler goroutine. It does not cancel or close the
// engine, store, native execution, goal source, or any in-flight provider work.
func (s *managerTimerScheduler) stop() {
	if s == nil {
		return
	}
	s.mu.Lock()
	if s.state == managerTimerSchedulerNew {
		s.state = managerTimerSchedulerStopped
		s.mu.Unlock()
		return
	}
	if s.state == managerTimerSchedulerRunning {
		s.state = managerTimerSchedulerStopping
		close(s.stopCh)
	}
	done := s.done
	s.mu.Unlock()
	if done != nil {
		<-done
	}
	s.mu.Lock()
	s.state = managerTimerSchedulerStopped
	s.mu.Unlock()
}

func (e *managerTimerEngine) claimScheduler() (time.Duration, error) {
	if e == nil || e.store == nil || e.mu == nil {
		return 0, managerTimerCapabilityMissing
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	if err := e.refresh(); err != nil {
		return 0, err
	}
	if e.gate.binding == nil || e.gate.binding["role"] != "manager" {
		return 0, managerTimerRoleRefused
	}
	reg := timerObject(e.ledger, "registration")
	if reg == nil || !managerTimerMember(e.ledger["registration_state"], "active_unqualified|armed") {
		return 0, managerTimerRegistrationStale
	}
	cadence := timerNumber(reg, "cadence_seconds")
	if cadence < 900 || cadence > 1800 {
		return 0, managerTimerInvalid
	}
	if e.store.schedulerActive {
		return 0, managerTimerInvalid
	}
	e.store.schedulerActive = true
	return time.Duration(cadence) * time.Second, nil
}

func (e *managerTimerEngine) releaseScheduler() {
	if e == nil || e.store == nil || e.mu == nil {
		return
	}
	e.mu.Lock()
	e.store.schedulerActive = false
	e.mu.Unlock()
}
