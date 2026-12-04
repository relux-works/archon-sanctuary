#![forbid(unsafe_code)]
use std::process::Command;
#[test]
fn live_required_fails_closed_without_binaries() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::Builder::new().prefix("scf-").tempdir_in("/tmp")?;
    let output = Command::new(env!("CARGO_BIN_EXE_sanctuary-conformance"))
        .env_clear()
        .env("HOME", root.path())
        .env("TMPDIR", "/tmp")
        .env("SANCTUARY_REQUIRE_LIVE", "1")
        .args(["--suite", "shell"])
        .output()?;
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("PASS"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("mock fallback forbidden"));
    Ok(())
}
#[test]
#[ignore = "requires merged transport and explicit isolated Go/Rust binaries"]
fn full_live_shell_interop() -> anyhow::Result<()> {
    let go = std::env::var_os("SANCTUARY_GO_BIN")
        .ok_or_else(|| anyhow::anyhow!("SANCTUARY_GO_BIN required"))?;
    let rust = std::env::var_os("SANCTUARY_RUST_BIN")
        .ok_or_else(|| anyhow::anyhow!("SANCTUARY_RUST_BIN required"))?;
    for n in 3..=10 {
        sanctuary_conformance::live::run_vector(
            &format!("SHELL-V{n:02}"),
            Some(std::path::Path::new(&rust)),
            Some(std::path::Path::new(&go)),
        )?;
    }
    Ok(())
}

#[test]
fn skips_fail_unless_allowed_and_identical_binaries_fail() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempfile::Builder::new().prefix("scf-").tempdir_in("/tmp")?;
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sanctuary-conformance"))
            .env_remove("SANCTUARY_REQUIRE_LIVE")
            .args(args)
            .output()
    };
    let skipped = invoke(&["--suite=shell"])?;
    assert!(!skipped.status.success());
    assert!(String::from_utf8_lossy(&skipped.stdout).contains("skipped=8"));
    assert!(invoke(&["--suite=shell", "--allow-skip"])?.status.success());
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::write(&a, b"same")?;
    std::fs::write(&b, b"same")?;
    assert!(sanctuary_conformance::harness::distinct_binaries(Some(&a), Some(&a)).is_err());
    assert!(sanctuary_conformance::harness::distinct_binaries(Some(&a), Some(&b)).is_err());
    std::fs::write(&b, b"different")?;
    assert!(sanctuary_conformance::harness::distinct_binaries(Some(&a), Some(&b)).is_ok());
    Ok(())
}
