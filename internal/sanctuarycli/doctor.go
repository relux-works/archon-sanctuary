package sanctuarycli

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func doctorCmd(args []string) {
	flags := flag.NewFlagSet("doctor", flag.ExitOnError)
	var homeDir, execution string
	var activeOnly, checkCLIs, jsonOut, strict bool
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory")
	flags.StringVar(&execution, "execution", "", "audit a single execution ID")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.BoolVar(&activeOnly, "active-only", false, "audit only active sessions with live host or runner")
	flags.BoolVar(&checkCLIs, "check-clis", true, "audit installed agent CLIs for version-window and flag/schema drift")
	flags.BoolVar(&jsonOut, "json", false, "emit structured JSON report")
	flags.BoolVar(&strict, "strict", false, "exit non-zero on warnings as well as errors")
	flags.DurationVar(&timeout, "timeout", 500*time.Millisecond, "per-socket status probe timeout")
	flags.Parse(args)
	if flags.NArg() != 0 || timeout <= 0 {
		fail("invalid_request", 2)
	}

	report, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:      homeDir,
		Execution:    execution,
		ActiveOnly:   activeOnly,
		CheckCLIs:    checkCLIs,
		ProbeTimeout: timeout,
	})
	if err != nil {
		fail(err.Error(), 1)
	}
	if jsonOut {
		enc := json.NewEncoder(os.Stdout)
		enc.SetIndent("", "  ")
		_ = enc.Encode(report)
	} else {
		fmt.Print(sessionhost.RenderDoctorReport(report))
	}
	if report.ErrorCount > 0 || (strict && report.WarnCount > 0) {
		os.Exit(1)
	}
}
