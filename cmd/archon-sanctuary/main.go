package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
)

func main() {
	exe, err := os.Executable()
	if err == nil {
		sibling := filepath.Join(filepath.Dir(exe), "swarma-session-host")
		if _, statErr := os.Stat(sibling); statErr == nil {
			_ = syscall.Exec(sibling, append([]string{"curator-session-host"}, os.Args[1:]...), os.Environ())
		}
	}
	if bin, err := exec.LookPath("swarma-session-host"); err == nil {
		_ = syscall.Exec(bin, append([]string{"curator-session-host"}, os.Args[1:]...), os.Environ())
	}
}
