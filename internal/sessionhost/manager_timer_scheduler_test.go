package sessionhost

import (
	"context"
	"sync/atomic"
	"testing"
	"time"
)

type managerTimerFixtureTicker struct {
	ticks   chan time.Time
	stopped atomic.Int32
}

func newManagerTimerFixtureTicker(buffer int) *managerTimerFixtureTicker {
	return &managerTimerFixtureTicker{ticks: make(chan time.Time, buffer)}
}

func setManagerTimerFixtureCadence(t *testing.T, e *managerTimerEngine, cadence int64) {
	t.Helper()
	e.mu.Lock()
	defer e.mu.Unlock()
	next, err := cloneManagerTimerObject(e.ledger)
	if err != nil {
		t.Fatal(err)
	}
	timerObject(next, "registration")["cadence_seconds"] = managerTimerNumber(cadence)
	if err := e.persist(next); err != nil {
		t.Fatal(err)
	}
}

func (t *managerTimerFixtureTicker) C() <-chan time.Time { return t.ticks }
func (t *managerTimerFixtureTicker) Stop()               { t.stopped.Add(1) }
func (t *managerTimerFixtureTicker) fire()               { t.ticks <- time.Now() }

// Construction and start allocate one owned full-interval timer without
// reading a goal. Only a timer event can reach Poll; ordinary callback events
// leave the goal source untouched. The fake timer proves the adapter contract,
// not real runtime scheduling or manager admission.
func TestManagerTimerSchedulerFullIntervalAndTimerOnly(t *testing.T) {
	e, f := managerTimerEngineFixture(t)
	ticker := newManagerTimerFixtureTicker(1)
	factoryCalls := 0
	var interval time.Duration
	s, err := newManagerTimerScheduler(e, func(d time.Duration) managerTimerTicker {
		factoryCalls++
		interval = d
		return ticker
	})
	if err != nil {
		t.Fatal(err)
	}
	results := make(chan error, 2)
	s.poll = func(ctx context.Context) error {
		err := e.poll(ctx)
		results <- err
		return err
	}
	if factoryCalls != 0 || f.snapshots != 0 {
		t.Fatal("constructing the scheduler must not create a timer or read the goal")
	}
	if err := s.start(context.Background()); err != nil {
		t.Fatal(err)
	}
	defer s.stop()
	if factoryCalls != 1 || interval != 900*time.Second {
		t.Fatalf("timer allocation=%d interval=%s", factoryCalls, interval)
	}
	callbacks := make(chan struct{}, 100)
	for range 100 {
		callbacks <- struct{}{}
	}
	for range 100 {
		<-callbacks // Turn/worker notifications have no scheduler input.
	}
	if f.snapshots != 0 || f.turns != 0 {
		t.Fatal("ordinary callbacks caused a goal read or delivery")
	}
	ticker.fire()
	select {
	case err := <-results:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("owned timer event did not run the bounded poll")
	}
	if f.snapshots != 1 || f.turns != 1 {
		t.Fatalf("timer event snapshots=%d turns=%d", f.snapshots, f.turns)
	}
}

// The scheduler accepts both inclusive cadence boundaries from the frozen
// registration and allocates exactly that first full interval without reading
// the goal source. This proves the local timer adapter range, not host wiring.
func TestManagerTimerSchedulerAcceptsThirtyMinuteCadence(t *testing.T) {
	e, f := managerTimerEngineFixture(t)
	setManagerTimerFixtureCadence(t, e, 1800)
	ticker := newManagerTimerFixtureTicker(1)
	var interval time.Duration
	s, err := newManagerTimerScheduler(e, func(d time.Duration) managerTimerTicker {
		interval = d
		return ticker
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := s.start(context.Background()); err != nil {
		t.Fatal(err)
	}
	if interval != 1800*time.Second || f.snapshots != 0 {
		t.Fatalf("interval=%s snapshots=%d", interval, f.snapshots)
	}
	s.stop()
}

// One stale timer slot is drained while Poll is delayed. A later timer event
// reaches Poll but the durable in-flight attempt prevents another snapshot.
func TestManagerTimerSchedulerCoalescesDelayedTicks(t *testing.T) {
	e, f := managerTimerEngineFixture(t)
	ticker := newManagerTimerFixtureTicker(1)
	s, err := newManagerTimerScheduler(e, func(time.Duration) managerTimerTicker { return ticker })
	if err != nil {
		t.Fatal(err)
	}
	entered, release := make(chan struct{}), make(chan struct{})
	results := make(chan error, 3)
	var calls atomic.Int32
	s.poll = func(ctx context.Context) error {
		if calls.Add(1) == 1 {
			close(entered)
			<-release
		}
		err := e.poll(ctx)
		results <- err
		return err
	}
	if err := s.start(context.Background()); err != nil {
		t.Fatal(err)
	}
	defer s.stop()
	go ticker.fire()
	select {
	case <-entered:
	case <-time.After(time.Second):
		t.Fatal("first timer poll did not start")
	}
	ticker.fire() // Buffer the stale slot while the first poll is blocked.
	close(release)
	select {
	case err := <-results:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("first timer poll did not finish")
	}
	select {
	case err := <-results:
		t.Fatalf("coalesced tick triggered a catch-up poll: %v", err)
	case <-time.After(30 * time.Millisecond):
	}
	go ticker.fire()
	select {
	case err := <-results:
		if err != managerTimerCoalesced {
			t.Fatalf("later timer poll=%v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("later timer event did not run")
	}
	if calls.Load() != 2 || f.snapshots != 1 || f.turns != 1 {
		t.Fatalf("polls=%d snapshots=%d turns=%d", calls.Load(), f.snapshots, f.turns)
	}
}

// Stop joins the scheduler but does not cancel an in-flight poll or close its
// engine. This proves only scheduler lifecycle, not native-operation shutdown.
func TestManagerTimerSchedulerStopJoinsOnlyScheduler(t *testing.T) {
	e, _ := managerTimerEngineFixture(t)
	ticker := newManagerTimerFixtureTicker(1)
	s, err := newManagerTimerScheduler(e, func(time.Duration) managerTimerTicker { return ticker })
	if err != nil {
		t.Fatal(err)
	}
	entered, release := make(chan struct{}), make(chan struct{})
	pollContext := make(chan error, 1)
	s.poll = func(ctx context.Context) error {
		close(entered)
		<-release
		pollContext <- ctx.Err()
		return nil
	}
	if err := s.start(context.Background()); err != nil {
		t.Fatal(err)
	}
	ticker.fire()
	select {
	case <-entered:
	case <-time.After(time.Second):
		t.Fatal("poll did not start")
	}
	stopped := make(chan struct{})
	go func() { s.stop(); close(stopped) }()
	select {
	case <-stopped:
		t.Fatal("stop returned before the scheduler joined its current poll")
	case <-time.After(30 * time.Millisecond):
	}
	close(release)
	select {
	case <-stopped:
	case <-time.After(time.Second):
		t.Fatal("scheduler stop did not join")
	}
	if err := <-pollContext; err != nil {
		t.Fatalf("scheduler stop cancelled the in-flight poll: %v", err)
	}
	if ticker.stopped.Load() != 1 {
		t.Fatalf("owned ticker stop count=%d", ticker.stopped.Load())
	}
}

// A reviewer cannot start a manager scheduler, and two handles over one
// durable store cannot allocate parallel timers. After the first scheduler
// joins, the store can admit one later owned scheduler.
func TestManagerTimerSchedulerRoleAndSingleton(t *testing.T) {
	e, f := managerTimerEngineFixture(t)
	e.gate.binding["role"] = "reviewer"
	var rejectedFactoryCalls int
	rejected, err := newManagerTimerScheduler(e, func(time.Duration) managerTimerTicker {
		rejectedFactoryCalls++
		return newManagerTimerFixtureTicker(0)
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := rejected.start(context.Background()); err != managerTimerRoleRefused {
		t.Fatalf("reviewer start=%v", err)
	}
	if rejectedFactoryCalls != 0 || f.snapshots != 0 {
		t.Fatal("reviewer allocated a timer or read the goal")
	}

	e, _ = managerTimerEngineFixture(t)
	second, err := newManagerTimerEngine(e.store, e.gate, e.ports)
	if err != nil {
		t.Fatal(err)
	}
	firstTicker, secondTicker := newManagerTimerFixtureTicker(0), newManagerTimerFixtureTicker(0)
	first, err := newManagerTimerScheduler(e, func(time.Duration) managerTimerTicker { return firstTicker })
	if err != nil {
		t.Fatal(err)
	}
	secondScheduler, err := newManagerTimerScheduler(second, func(time.Duration) managerTimerTicker { return secondTicker })
	if err != nil {
		t.Fatal(err)
	}
	if err := first.start(context.Background()); err != nil {
		t.Fatal(err)
	}
	if err := secondScheduler.start(context.Background()); err != managerTimerInvalid {
		t.Fatalf("parallel scheduler start=%v", err)
	}
	first.stop()
	if err := secondScheduler.start(context.Background()); err != nil {
		t.Fatalf("later single scheduler start=%v", err)
	}
	secondScheduler.stop()
}
