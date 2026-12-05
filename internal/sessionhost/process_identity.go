package sessionhost

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const runnerStartTolerance = 2 * time.Second

type procIdentity struct {
	uid            uint32
	startEpochSecs int64
	linuxBootToken string
}

type procProbeKind int

const (
	procDead procProbeKind = iota
	procAlive
	procUnavailable
)

type procProbe struct {
	kind   procProbeKind
	id     procIdentity
	reason string
}

func psBinaryPath() string {
	for _, p := range []string{"/bin/ps", "/usr/bin/ps"} {
		if st, err := os.Stat(p); err == nil && !st.IsDir() {
			return p
		}
	}
	return "ps"
}

func probeProcessIdentity(pid int) procProbe {
	if pid <= 1 {
		return procProbe{kind: procDead}
	}
	if err := syscall.Kill(pid, 0); err != nil {
		if errors.Is(err, syscall.ESRCH) || errors.Is(err, syscall.EPERM) {
			return procProbe{kind: procDead}
		}
		return procProbe{kind: procUnavailable, reason: "kill_probe_failed:" + err.Error()}
	}
	if runtime.GOOS == "linux" {
		return probeLinuxProc(pid)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, psBinaryPath(), "-o", "uid=,stat=,lstart=", "-p", strconv.Itoa(pid))
	cmd.Env = []string{"LC_ALL=C", "TZ=UTC0"}
	var stdout bytes.Buffer
	cmd.Stdout = &stdout
	if err := cmd.Run(); err != nil {
		if errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) {
			return procProbe{kind: procDead}
		}
		return procProbe{kind: procUnavailable, reason: "ps_failed:" + err.Error()}
	}
	return parsePSIdentity(stdout.String(), pid)
}

func parsePSIdentity(raw string, pid int) procProbe {
	var row string
	for _, line := range strings.Split(raw, "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" {
			continue
		}
		if row != "" {
			return procProbe{kind: procUnavailable, reason: "ps_parse_failed"}
		}
		row = trimmed
	}
	if row == "" {
		if errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) {
			return procProbe{kind: procDead}
		}
		return procProbe{kind: procUnavailable, reason: "ps_parse_failed"}
	}
	fields := strings.Fields(row)
	if len(fields) != 7 {
		return procProbe{kind: procUnavailable, reason: "ps_parse_failed"}
	}
	if strings.HasPrefix(fields[1], "Z") || strings.HasPrefix(fields[1], "z") {
		return procProbe{kind: procDead}
	}
	uid, err := strconv.ParseUint(fields[0], 10, 32)
	if err != nil {
		return procProbe{kind: procUnavailable, reason: "ps_parse_failed"}
	}
	t, err := time.Parse("Mon Jan 2 15:04:05 2006", strings.Join(fields[2:], " "))
	if err != nil || t.Weekday().String()[:3] != fields[2] {
		return procProbe{kind: procUnavailable, reason: "ps_parse_failed"}
	}
	return procProbe{
		kind: procAlive,
		id: procIdentity{
			uid:            uint32(uid),
			startEpochSecs: t.UTC().Unix(),
		},
	}
}

func probeLinuxProc(pid int) procProbe {
	statRaw, err := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return procProbe{kind: procDead}
		}
		return procProbe{kind: procUnavailable, reason: "proc_stat_read:" + err.Error()}
	}
	s := string(statRaw)
	closeIdx := strings.LastIndexByte(s, ')')
	if closeIdx < 0 || closeIdx+1 >= len(s) {
		return procProbe{kind: procUnavailable, reason: "proc_stat_parse_failed"}
	}
	fields := strings.Fields(s[closeIdx+1:])
	if len(fields) < 20 {
		return procProbe{kind: procUnavailable, reason: "proc_stat_parse_failed"}
	}
	if fields[0] == "Z" || fields[0] == "z" || fields[0] == "X" || fields[0] == "x" {
		return procProbe{kind: procDead}
	}
	ticks, err := strconv.ParseUint(fields[19], 10, 64)
	if err != nil {
		return procProbe{kind: procUnavailable, reason: "proc_stat_parse_failed"}
	}
	statusRaw, err := os.ReadFile(fmt.Sprintf("/proc/%d/status", pid))
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return procProbe{kind: procDead}
		}
		return procProbe{kind: procUnavailable, reason: "proc_status_read:" + err.Error()}
	}
	uid, ok := parseProcStatusEUID(string(statusRaw))
	if !ok {
		return procProbe{kind: procUnavailable, reason: "proc_status_uid_missing"}
	}
	bootRaw, _ := os.ReadFile("/proc/sys/kernel/random/boot_id")
	bootID := strings.TrimSpace(string(bootRaw))
	token := ""
	if bootID != "" {
		token = fmt.Sprintf("linux:%s:%d", bootID, ticks)
	}
	btimeRaw, err := os.ReadFile("/proc/stat")
	if err != nil {
		return procProbe{kind: procUnavailable, reason: "proc_btime_missing"}
	}
	btime, ok := parseProcBtime(string(btimeRaw))
	if !ok {
		return procProbe{kind: procUnavailable, reason: "proc_btime_missing"}
	}
	return procProbe{
		kind: procAlive,
		id: procIdentity{
			uid:            uid,
			startEpochSecs: btime + int64(ticks/100),
			linuxBootToken: token,
		},
	}
}

func parseProcStatusEUID(raw string) (uint32, bool) {
	for _, line := range strings.Split(raw, "\n") {
		if rest, ok := strings.CutPrefix(line, "Uid:"); ok {
			cols := strings.Fields(rest)
			if len(cols) >= 2 {
				if v, err := strconv.ParseUint(cols[1], 10, 32); err == nil {
					return uint32(v), true
				}
			}
		}
	}
	return 0, false
}

func parseProcBtime(raw string) (int64, bool) {
	for _, line := range strings.Split(raw, "\n") {
		if rest, ok := strings.CutPrefix(line, "btime "); ok {
			if v, err := strconv.ParseInt(strings.TrimSpace(rest), 10, 64); err == nil {
				return v, true
			}
		}
	}
	return 0, false
}

func processStartedAtToken(pid int) string {
	p := probeProcessIdentity(pid)
	if p.kind != procAlive {
		return ""
	}
	if p.id.linuxBootToken != "" {
		return p.id.linuxBootToken
	}
	return time.Unix(p.id.startEpochSecs, 0).UTC().Format(time.RFC3339)
}

func runnerProcessLiveness(pid int, recordedStartedAt string, expectedUID *uint32, stateMtime time.Time, hasMtime bool, hostAlive bool) (alive bool, unverifiable string) {
	p := probeProcessIdentity(pid)
	switch p.kind {
	case procDead:
		return false, ""
	case procUnavailable:
		return false, p.reason
	}
	wantUID := uint32(os.Geteuid())
	if expectedUID != nil {
		wantUID = *expectedUID
	}
	if p.id.uid != wantUID {
		return false, ""
	}
	rec := strings.TrimSpace(recordedStartedAt)
	if strings.HasPrefix(rec, "linux:") {
		return p.id.linuxBootToken == rec, ""
	}
	if rec != "" && rec != "0001-01-01T00:00:00Z" {
		t, err := time.Parse(time.RFC3339, rec)
		if err != nil {
			return false, "invalid_runner_started_at"
		}
		diff := time.Unix(p.id.startEpochSecs, 0).UTC().Sub(t.UTC())
		if diff < 0 {
			diff = -diff
		}
		return diff <= runnerStartTolerance, ""
	}
	if !hostAlive && hasMtime {
		if time.Unix(p.id.startEpochSecs, 0).UTC().After(stateMtime.UTC().Add(runnerStartTolerance)) {
			return false, ""
		}
	}
	return true, ""
}
