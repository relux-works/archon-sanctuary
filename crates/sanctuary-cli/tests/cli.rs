#![forbid(unsafe_code)]
use serde_json::Value;
use std::process::Command;

#[test]
fn binary_args_config_and_env_are_isolated() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::Builder::new()
        .prefix("scli-")
        .tempdir_in("/tmp")?;
    let invoke = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_haligward-sanctuary"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("TMPDIR", "/tmp")
            .args(args)
            .arg("--home")
            .arg(home.path());
        c.output()
    };
    let list = invoke(&["features", "list"])?;
    assert!(list.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&list.stdout)?["code"], "ok");
    assert!(
        invoke(&["features", "set", "interactive_backend", "tmux"])?
            .status
            .success()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(
            &invoke(&["features", "get", "interactive_backend"])?.stdout
        )?["value"],
        "tmux"
    );
    assert_eq!(
        invoke(&["wait", "--format=invalid"])?.status.code(),
        Some(2)
    );
    assert_eq!(invoke(&["doctor", "--bogus"])?.status.code(), Some(2));
    let guide = invoke(&["guide"])?;
    assert!(guide.status.success());
    assert!(String::from_utf8(guide.stdout)?.contains("Tier 1"));
    let list = invoke(&["list"])?;
    assert!(list.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout)?,
        serde_json::json!([])
    );
    Ok(())
}

#[test]
fn provider_bridge_executes_literal_argv() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::Builder::new()
        .prefix("scli-")
        .tempdir_in("/tmp")?;
    let provider = root.path().join("provider with spaces");
    std::fs::write(&provider, b"#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o700))?;
    let context = serde_json::json!({"executable":provider,"prefix":[],"env":{},"native_release":"literal-$(false)","permission_policy":"yolo"});
    let bridge = root.path().join("sanctuary-provider-bridge");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_haligward-sanctuary"), &bridge)?;
    std::fs::write(root.path().join("context.json"), context.to_string())?;
    let output = Command::new(&bridge)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path())
        .env("TMPDIR", "/tmp")
        .args([
            "driver",
            "--driver",
            "codex",
            "--config",
            r#"{"Workspace":"/tmp"}"#,
        ])
        .output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    let args = stdout.lines().collect::<Vec<_>>();
    assert_eq!(args[0], "driver");
    assert_eq!(
        serde_json::from_str::<Value>(args[4])?["NativeRelease"],
        "literal-$(false)"
    );
    assert_eq!(&args[5..], &["--permission-policy", "yolo"]);
    Ok(())
}

// Regression test for BUG-005 (P0-C): `haligward-sanctuary wait` invoked with
// default `--timeout 0` (unlimited wait, no --timeout flag supplied) must
// connect with a healthy I/O timeout, block waiting, receive an enqueued
// notice, ACK cleanly (emptying pending_interactive), print text, and exit 0.
#[test]
fn cli_wait_default_zero_timeout_delivers_acks_and_exits_zero()
-> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let home = tempfile::Builder::new()
        .prefix("scli-wait-")
        .tempdir_in("/tmp")?;
    let bin = env!("CARGO_BIN_EXE_haligward-sanctuary");
    let base_cmd = || {
        let mut c = Command::new(bin);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("TMPDIR", "/tmp")
            .env("HALIGWARD_SANCTUARY_HOME", home.path())
            .env("ARCHON_SANCTUARY_HOME", home.path());
        c
    };

    // Ensure the detached host is stopped even if start or any assertion fails.
    struct StopGuard<'a> {
        bin: &'a str,
        home: &'a std::path::Path,
    }
    impl Drop for StopGuard<'_> {
        fn drop(&mut self) {
            if let Some(h) = self.home.to_str() {
                let _ = Command::new(self.bin)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", self.home)
                    .env("TMPDIR", "/tmp")
                    .args(["stop", "--execution", "wait-cli", "--home", h])
                    .output();
            }
        }
    }
    struct ChildGuard(Option<std::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let _host_guard = StopGuard {
        bin,
        home: home.path(),
    };

    let home_str = home.path().to_str().ok_or("utf8 home")?;
    let started = base_cmd()
        .args([
            "start",
            "--execution",
            "wait-cli",
            "--home",
            home_str,
            "--mode",
            "interactive",
            "--interactive-backend",
            "native",
            "--cmd",
            "/bin/sh -c 'sleep 30'",
            "--fresh",
            "--detach",
        ])
        .output()?;
    assert!(
        started.status.success(),
        "start failed: stdout={} stderr={}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );

    let mut waiter_guard = ChildGuard(Some(
        base_cmd()
            .args([
                "wait",
                "--execution",
                "wait-cli",
                "--home",
                home_str,
                "--format",
                "text",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    ));

    // Confirm `wait` connected and registered as a live waiter instead of
    // exiting immediately with `host_response_unknown`.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut subscribed = false;
    while Instant::now() < deadline {
        if let Some(waiter) = waiter_guard.0.as_mut()
            && let Some(status) = waiter.try_wait()?
        {
            let child = waiter_guard.0.take().ok_or("missing waiter")?;
            let out = child.wait_with_output()?;
            return Err(format!(
                "wait exited early ({status:?}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        let st = base_cmd()
            .args(["status", "--execution", "wait-cli", "--home", home_str])
            .output()?;
        if st.status.success() {
            let v: Value = serde_json::from_slice(&st.stdout)?;
            if v["state"]["wait_subscribers"].as_i64().unwrap_or(0) >= 1 {
                subscribed = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(subscribed, "wait CLI never registered as wait_subscriber");

    let enq = base_cmd()
        .args([
            "enqueue",
            "--execution",
            "wait-cli",
            "--home",
            home_str,
            "--id",
            "p0c-1",
            "--prompt",
            "hello-from-p0c",
        ])
        .output()?;
    assert!(
        enq.status.success(),
        "enqueue failed: {}",
        String::from_utf8_lossy(&enq.stderr)
    );

    let wait_deadline = Instant::now() + Duration::from_secs(10);
    while waiter_guard
        .0
        .as_mut()
        .ok_or("missing waiter")?
        .try_wait()?
        .is_none()
    {
        if Instant::now() >= wait_deadline {
            return Err("wait CLI did not exit after enqueue".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = waiter_guard
        .0
        .take()
        .ok_or("missing waiter")?
        .wait_with_output()?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "wait failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout)?;
    assert!(
        stdout.contains("hello-from-p0c"),
        "missing delivered prompt in stdout: {stdout:?}"
    );
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify two-phase ACK cleared pending_interactive on a valid status payload.
    let st = base_cmd()
        .args(["status", "--execution", "wait-cli", "--home", home_str])
        .output()?;
    assert!(st.status.success());
    let v: Value = serde_json::from_slice(&st.stdout)?;
    assert_eq!(v["code"], "ok", "unexpected status response: {v}");
    let state = v["state"].as_object().ok_or("missing state object")?;
    match state.get("pending_interactive") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            assert!(items.is_empty(), "pending_interactive not cleared: {v}");
        }
        Some(other) => {
            return Err(format!("unexpected pending_interactive shape: {other}").into());
        }
    }
    Ok(())
}
