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
