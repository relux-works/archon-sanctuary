// Package goal implements the Quiescence-Aware Goal Controller.
// It nudges an agent session ONLY on True Quiescence:
// (1) InputState == idle, (2) ActiveBackgroundWork == 0 (no descendant child
// processes or active background tasks), and (3) external GoalPredicate == false.
package goal

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"time"
)

// ListDescendantPIDs returns all live (non-zombie) descendant PIDs rooted under
// rootPID (excluding rootPID itself). If rootPID <= 0, it returns nil.
func ListDescendantPIDs(rootPID int) []int {
	if rootPID <= 0 {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "ps", "-axo", "pid=,ppid=,stat=")
	out, err := cmd.Output()
	if err != nil {
		return nil
	}
	childrenMap := make(map[int][]int)
	for _, line := range strings.Split(string(out), "\n") {
		fields := strings.Fields(line)
		if len(fields) < 3 {
			continue
		}
		pid, err1 := strconv.Atoi(fields[0])
		ppid, err2 := strconv.Atoi(fields[1])
		stat := fields[2]
		if err1 != nil || err2 != nil || pid <= 0 {
			continue
		}
		if strings.HasPrefix(stat, "Z") || strings.HasPrefix(stat, "z") {
			continue
		}
		childrenMap[ppid] = append(childrenMap[ppid], pid)
	}
	var descendants []int
	queue := append([]int(nil), childrenMap[rootPID]...)
	visited := map[int]bool{rootPID: true}
	for len(queue) > 0 {
		curr := queue[0]
		queue = queue[1:]
		if visited[curr] {
			continue
		}
		visited[curr] = true
		descendants = append(descendants, curr)
		queue = append(queue, childrenMap[curr]...)
	}
	return descendants
}

// CountDescendantProcesses returns the number of live (non-zombie) descendant
// processes rooted under rootPID. If rootPID <= 0, it returns 0.
func CountDescendantProcesses(rootPID int) int {
	return len(ListDescendantPIDs(rootPID))
}

// EvalPredicate evaluates the zero-token external completion condition.
// Returns (satisfied, reason).
func EvalPredicate(ctx context.Context, spec Spec, workDir string) (bool, string) {
	if spec.CheckCmd != "" {
		cctx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		cmd := exec.CommandContext(cctx, "/bin/sh", "-c", spec.CheckCmd)
		if workDir != "" {
			cmd.Dir = workDir
		}
		if err := cmd.Run(); err == nil {
			return true, "check_cmd_passed"
		}
		return false, "check_cmd_pending"
	}
	if spec.AxiloomStory != "" {
		if checkAxiloomStoryDone(ctx, spec.AxiloomStory, workDir) {
			return true, "axiloom_story_completed"
		}
		return false, "axiloom_story_pending"
	}
	return false, "no_external_predicate"
}

func checkAxiloomStoryDone(ctx context.Context, storyKey, workDir string) bool {
	cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	bins := []string{"axiloom"}
	if home, err := os.UserHomeDir(); err == nil && home != "" {
		bins = append([]string{
			home + "/.haligward/global/bin/axiloom",
			home + "/.archon/global/bin/axiloom",
			home + "/.curator/global/bin/axiloom",
			home + "/.local/bin/axiloom",
		}, bins...)
	}
	var bin string
	for _, candidate := range bins {
		if p, err := exec.LookPath(candidate); err == nil {
			bin = p
			break
		}
	}
	if bin == "" {
		return false
	}
	cmd := exec.CommandContext(cctx, bin, "q", "detail("+storyKey+")")
	if workDir != "" {
		cmd.Dir = workDir
	}
	out, err := cmd.Output()
	if err != nil {
		return false
	}
	var payload struct {
		Node struct {
			State string `json:"state"`
		} `json:"node"`
	}
	if json.Unmarshal(bytes.TrimSpace(out), &payload) != nil {
		return false
	}
	st := strings.ToLower(strings.TrimSpace(payload.Node.State))
	return st == "accepted" || st == "done" || st == "verified" || st == "released" || st == "closed"
}
