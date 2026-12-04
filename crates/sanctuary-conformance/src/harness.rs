use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Live,
    Mock,
}
impl Backend {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Live => "[backend=live]",
            Self::Mock => "[backend=mock]",
        }
    }
}
pub fn vector_line(id: &str, backend: Backend, verdict: &str, detail: &str) -> String {
    format!(
        "VECTOR {id} {} {verdict} {}",
        backend.tag(),
        detail.replace(['\n', '\r'], " ")
    )
}
pub fn summary_line(backend: Backend, passed: usize, failed: usize, skipped: usize) -> String {
    format!(
        "SUMMARY {} passed={passed} failed={failed} skipped={skipped}",
        backend.tag()
    )
}

/// HAR-02: explicit vectors dir > env vectors dir > runtime manifest dir >
/// compiled manifest dir. Manifest roots resolve to the workspace's docs;
/// explicit vectors paths are already vector directories and are not rewritten.
pub fn resolve_vectors_with(
    explicit: Option<&Path>,
    env: impl Fn(&str) -> Option<OsString>,
    compiled: &Path,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    if let Some(path) = env("SANCTUARY_VECTORS_DIR").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let manifest = env("CARGO_MANIFEST_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| compiled.to_owned());
    // Accept a runtime manifest at either the workspace or crate root.
    if manifest.join("docs/conformance").is_dir() {
        return Ok(manifest.join("docs/conformance"));
    }
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .context("manifest directory has no workspace ancestor")?;
    Ok(workspace.join("docs/conformance"))
}
pub fn resolve_vectors(explicit: Option<&Path>) -> Result<PathBuf> {
    resolve_vectors_with(
        explicit,
        |k| std::env::var_os(k),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
}
pub fn executable(path: Option<&Path>) -> bool {
    path.and_then(|p| std::fs::metadata(p).ok())
        .is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
pub fn require_live(required: bool, go: Option<&Path>, rust: Option<&Path>) -> Result<()> {
    if required && (!executable(go) || !executable(rust)) {
        bail!(
            "SANCTUARY_REQUIRE_LIVE=1: executable --go-bin and --rust-bin are required; mock fallback forbidden"
        );
    }
    Ok(())
}
pub fn distinct_binaries(go: Option<&Path>, rust: Option<&Path>) -> Result<()> {
    if let (Some(go), Some(rust)) = (go, rust)
        && go.exists()
        && rust.exists()
    {
        use sha2::{Digest, Sha256};
        ensure!(
            std::fs::canonicalize(go)? != std::fs::canonicalize(rust)?,
            "--go-bin and --rust-bin must be distinct binaries"
        );
        let digest = |p: &Path| -> Result<_> { Ok(Sha256::digest(std::fs::read(p)?)) };
        ensure!(
            digest(go)? != digest(rust)?,
            "--go-bin and --rust-bin have identical SHA-256"
        );
    }
    Ok(())
}
#[derive(Debug, Deserialize)]
pub struct Suite {
    pub schema_version: u32,
    pub suite_id: String,
    pub vectors: Vec<Vector>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Vector {
    pub id: String,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub expect: Value,
}
pub fn load_suite(dir: &Path, id: &str, file: &str, count: usize, prefix: &str) -> Result<Suite> {
    let suite: Suite = serde_json::from_slice(
        &std::fs::read(dir.join(file))
            .with_context(|| format!("reading {}", dir.join(file).display()))?,
    )?;
    ensure!(
        suite.schema_version == 1 && suite.suite_id == id,
        "wrong suite/schema: {id}"
    );
    let ids = suite
        .vectors
        .iter()
        .map(|v| v.id.clone())
        .collect::<BTreeSet<_>>();
    let expected = (1..=count)
        .map(|n| format!("{prefix}-V{n:02}"))
        .collect::<BTreeSet<_>>();
    ensure!(
        suite.vectors.len() == count && ids == expected,
        "{id}: missing, duplicate, or extra vector IDs"
    );
    Ok(suite)
}
#[derive(Debug)]
pub struct Options {
    pub suite: String,
    pub go: Option<PathBuf>,
    pub rust: Option<PathBuf>,
    pub vectors: Option<PathBuf>,
    pub bench: bool,
    pub allow_skip: bool,
}
impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut o = Self {
            suite: "all".into(),
            go: None,
            rust: None,
            vectors: None,
            bench: false,
            allow_skip: false,
        };
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if arg == "--allow-skip" {
                o.allow_skip = true;
                continue;
            }
            if arg == "--bench" {
                o.bench = true;
                continue;
            }
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
            if !["--suite", "--go-bin", "--rust-bin", "--vectors-dir"].contains(&flag) {
                bail!("unknown flag: {flag}");
            }
            let value = inline
                .or_else(|| iter.next())
                .context("flag value required")?;
            match flag {
                "--suite" => o.suite = value,
                "--go-bin" => o.go = Some(PathBuf::from(value)),
                "--rust-bin" => o.rust = Some(PathBuf::from(value)),
                "--vectors-dir" => o.vectors = Some(PathBuf::from(value)),
                _ => bail!("unknown flag"),
            }
        }
        ensure!(
            ["core", "shell", "all"].contains(&o.suite.as_str()),
            "--suite must be core, shell or all"
        );
        for path in [&mut o.go, &mut o.rust].into_iter().flatten() {
            if path.exists() {
                *path = std::fs::canonicalize(&path)?;
            }
        }
        distinct_binaries(o.go.as_deref(), o.rust.as_deref())?;
        Ok(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn har02_resolver_precedence() -> Result<()> {
        let t = tempfile::Builder::new()
            .prefix("sconf-")
            .tempdir_in("/tmp")?;
        let compiled = t.path().join("compiled/crates/sanctuary-conformance");
        let runtime = t.path().join("runtime/crates/sanctuary-conformance");
        let envdir = t.path().join("env");
        let explicit = t.path().join("explicit");
        let env = |k: &str| match k {
            "SANCTUARY_VECTORS_DIR" => Some(envdir.clone().into_os_string()),
            "CARGO_MANIFEST_DIR" => Some(runtime.clone().into_os_string()),
            _ => None,
        };
        assert_eq!(
            resolve_vectors_with(Some(&explicit), env, &compiled)?,
            explicit
        );
        assert_eq!(resolve_vectors_with(None, env, &compiled)?, envdir);
        assert_eq!(
            resolve_vectors_with(
                None,
                |k| (k == "CARGO_MANIFEST_DIR").then(|| runtime.clone().into_os_string()),
                &compiled
            )?,
            t.path().join("runtime/docs/conformance")
        );
        assert_eq!(
            resolve_vectors_with(None, |_| None, &compiled)?,
            t.path().join("compiled/docs/conformance")
        );
        Ok(())
    }
    #[test]
    fn har06_every_evidence_line_has_a_backend() {
        for b in [Backend::Live, Backend::Mock] {
            assert!(vector_line("SHELL-V01", b, "PASS", "detail\ntext").contains(b.tag()));
            assert_eq!(vector_line("V", b, "FAIL", "two\nlines").lines().count(), 1);
            assert!(summary_line(b, 1, 0, 0).contains(b.tag()));
        }
    }
    #[test]
    fn require_live_negative_control() -> Result<()> {
        let t = tempfile::Builder::new()
            .prefix("sconf-")
            .tempdir_in("/tmp")?;
        let noexec = t.path().join("file");
        std::fs::write(&noexec, b"not executable")?;
        assert!(require_live(true, None, None).is_err());
        assert!(require_live(true, Some(&noexec), Some(&noexec)).is_err());
        assert!(require_live(false, None, None).is_ok());
        std::fs::set_permissions(&noexec, std::fs::Permissions::from_mode(0o700))?;
        assert!(require_live(true, Some(&noexec), None).is_err());
        assert!(require_live(true, Some(&noexec), Some(&noexec)).is_ok());
        Ok(())
    }
}
