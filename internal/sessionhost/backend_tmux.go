package sessionhost

import "context"

// TmuxBackend adapts a TmuxDriver (default OSTmuxDriver) behind the
// vendor-neutral InteractiveBackend protocol with zero SPEC-005 regressions.
type TmuxBackend struct {
	driver TmuxDriver
}

func NewTmuxBackend(driver TmuxDriver) *TmuxBackend {
	if driver == nil {
		driver = OSTmuxDriver{}
	}
	return &TmuxBackend{driver: driver}
}

func (b *TmuxBackend) Name() string { return BackendTmux }

func (b *TmuxBackend) Start(ctx context.Context, spec InteractiveStartSpec) error {
	return b.driver.StartSession(ctx, spec.SessionID, spec.WorkDir, spec.Command)
}

func (b *TmuxBackend) Stop(ctx context.Context, sessionID string) error {
	return b.driver.StopSession(ctx, sessionID)
}

func (b *TmuxBackend) IsAlive(ctx context.Context, sessionID string) bool {
	return b.driver.HasSession(ctx, sessionID)
}

func (b *TmuxBackend) ProcessPID(ctx context.Context, sessionID string) int {
	return resolveTmuxPanePID(ctx, sessionID)
}

func (b *TmuxBackend) CaptureScreen(ctx context.Context, sessionID string) (string, error) {
	return b.driver.CapturePane(ctx, sessionID)
}

func (b *TmuxBackend) PasteMessage(ctx context.Context, sessionID, bufferID, payload string) error {
	return deliverTmuxMessage(ctx, b.driver, sessionID, bufferID, payload)
}

func (b *TmuxBackend) SendKeys(ctx context.Context, sessionID, payload string) error {
	return b.driver.SendKeys(ctx, sessionID, payload)
}

func (b *TmuxBackend) Resize(_ context.Context, _ string, _, _ uint16) error {
	return nil
}
