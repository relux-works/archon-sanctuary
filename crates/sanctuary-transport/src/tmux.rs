//! `tmux` interactive backend (`SPEC-006`). Fails closed with an explicit
//! `tmux_unavailable` refusal when the binary is missing (never a silent no-op).

use crate::{TransportError, util::coded};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

const TMUX_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves `tmux` on `PATH`.
pub(crate) fn tmux_binary() -> Result<std::path::PathBuf, TransportError> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("tmux");
        if let Ok(info) = std::fs::metadata(&candidate) {
            use std::os::unix::fs::PermissionsExt;
            if info.is_file() && info.permissions().mode() & 0o111 != 0 {
                return Ok(candidate);
            }
        }
    }
    Err(TransportError::coded(
        "tmux_unavailable",
        "tmux binary not found on PATH",
    ))
}

pub(crate) fn sanitize_buffer_id(id: &str) -> String {
    let mut out: String = id
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if out.is_empty() {
        out = crate::util::now_nanos().to_string();
    }
    out
}

async fn run(args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, TransportError> {
    let bin = tmux_binary()?;
    let mut command = tokio::process::Command::new(bin);
    command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| TransportError::coded("tmux_unavailable", e.to_string()))?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(data).await?;
        drop(pipe);
    }
    let output = tokio::time::timeout(TMUX_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| coded("tmux_timeout"))??;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(TransportError::coded("tmux_command_failed", detail));
    }
    Ok(output.stdout)
}

#[derive(Clone, Debug)]
pub(crate) struct TmuxBackend {
    pub session: String,
}

impl TmuxBackend {
    pub(crate) async fn start(&self, workdir: &Path, command: &[String]) -> Result<(), TransportError> {
        if self.session.is_empty() {
            return Err(coded("invalid_tmux_session"));
        }
        let mut args: Vec<&str> = vec!["new-session", "-d", "-s", &self.session];
        let dir = workdir.to_string_lossy();
        if !workdir.as_os_str().is_empty() {
            args.extend(["-c", &dir]);
        }
        args.extend(command.iter().map(String::as_str));
        run(&args, None).await.map(|_| ())
    }

    pub(crate) async fn stop(&self) -> Result<(), TransportError> {
        run(&["kill-session", "-t", &self.session], None)
            .await
            .map(|_| ())
    }

    pub(crate) async fn is_alive(&self) -> bool {
        run(&["has-session", "-t", &self.session], None)
            .await
            .is_ok()
    }

    pub(crate) async fn capture_screen(&self) -> Result<String, TransportError> {
        let out = run(&["capture-pane", "-p", "-t", &self.session], None).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    pub(crate) async fn process_pid(&self) -> Option<i64> {
        let out = run(
            &["list-panes", "-t", &self.session, "-F", "#{pane_pid}"],
            None,
        )
        .await
        .ok()?;
        String::from_utf8_lossy(&out)
            .lines()
            .find_map(|l| l.trim().parse::<i64>().ok())
    }

    /// Atomic delivery: stdin `load-buffer -b sanctuary-<id> -`, then
    /// `paste-buffer -d -p` (bracketed, auto-delete) and Enter.
    pub(crate) async fn paste(&self, buffer_id: &str, text: &str) -> Result<(), TransportError> {
        let trimmed = text.trim_end_matches('\n');
        if !trimmed.is_empty() {
            let name = format!("sanctuary-{}", sanitize_buffer_id(buffer_id));
            run(&["load-buffer", "-b", &name, "-"], Some(trimmed.as_bytes())).await?;
            if let Err(e) = run(
                &["paste-buffer", "-d", "-p", "-b", &name, "-t", &self.session],
                None,
            )
            .await
            {
                let _ = run(&["delete-buffer", "-b", &name], None).await;
                return Err(e);
            }
            let settle = (150 + trimmed.len() as u64 / 40).min(450);
            tokio::time::sleep(Duration::from_millis(settle)).await;
        }
        run(&["send-keys", "-t", &self.session, "Enter"], None)
            .await
            .map(|_| ())
    }

    pub(crate) async fn send_keys(&self, payload: &str) -> Result<(), TransportError> {
        let submit = payload.ends_with('\n');
        let body = payload.trim_end_matches('\n');
        let mut rest = body;
        let mut literal = String::new();
        let flush = |literal: &mut String| {
            let text = std::mem::take(literal);
            async move {
                if text.is_empty() {
                    Ok(())
                } else {
                    run(&["send-keys", "-t", &self.session, "-l", &text], None)
                        .await
                        .map(|_| ())
                }
            }
        };
        while !rest.is_empty() {
            if rest.starts_with('<')
                && let Some(end) = rest.find('>') {
                    let key = match rest[1..end].to_ascii_lowercase().as_str() {
                        "down" => Some("Down"),
                        "up" => Some("Up"),
                        "left" => Some("Left"),
                        "right" => Some("Right"),
                        "enter" | "cr" => Some("Enter"),
                        "esc" | "escape" => Some("Escape"),
                        "tab" => Some("Tab"),
                        "c-c" | "ctrl-c" => Some("C-c"),
                        "c-u" | "ctrl-u" => Some("C-u"),
                        "c-d" | "ctrl-d" => Some("C-d"),
                        _ => None,
                    };
                    if let Some(key) = key {
                        flush(&mut literal).await?;
                        run(&["send-keys", "-t", &self.session, key], None).await?;
                        rest = &rest[end + 1..];
                        continue;
                    }
                }
            let mut chars = rest.chars();
            if let Some(ch) = chars.next() {
                literal.push(ch);
            }
            rest = chars.as_str();
        }
        flush(&mut literal).await?;
        if submit {
            run(&["send-keys", "-t", &self.session, "Enter"], None).await?;
        }
        Ok(())
    }
}

/// Foreground `tmux attach -t <session>` with inherited stdio.
pub(crate) fn attach(session: &str) -> Result<(), TransportError> {
    if session.trim().is_empty() {
        return Err(coded("invalid_tmux_session"));
    }
    let bin = tmux_binary()?;
    let status = std::process::Command::new(bin)
        .args(["attach", "-t", session])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(TransportError::coded(
            "attach_failed",
            format!("tmux attach exited with {status}"),
        ))
    }
}
