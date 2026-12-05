//! Black-box E2E: drives only the compiled `haligward-sanctuary` binary (detached
//! `json-fixture` hosts + CLI RPCs) to cover the headless delivery fence and
//! repeatable WakeHooks. Every host lives under a private `/tmp/sbbf-*` home.
#![forbid(unsafe_code)]
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;
const BIN: &str = env!("CARGO_BIN_EXE_haligward-sanctuary");
const RUNNER_PATH: &str = "PATH=/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin";

// Runner that spawns a real descendant BEFORE acking `*SLOW*`, keeping it alive
// until `LEAD_RELEASE_FILE` appears (deterministic handshake, zero timing flake).
const LEAD_SH: &str = r#"echo '{"kind":"ready"}'
while IFS= read -r line; do
  case "$line" in
    *SLOW*)
      /bin/sh -c 'echo ok > "$1"; while [ ! -f "$2" ]; do /bin/sleep 0.05; done' _ "$LEAD_READY_FILE" "$LEAD_RELEASE_FILE" &
      child_pid=$!
      while [ ! -f "$LEAD_READY_FILE" ]; do /bin/sleep 0.02; done
      echo "$line" | sed 's/"kind":"notice"/"kind":"applied"/'
      wait "$child_pid"
      ;;
    *)
      [ -n "$line" ] && echo "$line" | sed 's/"kind":"notice"/"kind":"applied"/'
      ;;
  esac
done"#;

// Runner that holds the `applied` ACK for `*DELAY*` until `ACK_RELEASE_FILE`
// exists, guaranteeing deterministic observation of `fence=unknown` and
// `release` fail-closed `reconciliation_required` under any CPU load.
const SLOW_ACK_SH: &str = r#"exec python3 -u -c '
import json, os, sys, time
gate = os.environ["ACK_RELEASE_FILE"]
print("{\"kind\":\"ready\"}", flush=True)
for line in sys.stdin:
    if not line.strip():
        continue
    obj = json.loads(line)
    if "DELAY" in obj.get("notice", {}).get("id", ""):
        while not os.path.exists(gate):
            time.sleep(0.05)
    obj["kind"] = "applied"
    print(json.dumps(obj, separators=(",", ":")), flush=True)
'"#;

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Res<Self> {
        let dir = tempfile::Builder::new().prefix("sbbf-").tempdir_in("/tmp")?;
        Ok(Self { dir })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs the binary with a scrubbed environment (no `HALIGWARD_*`/`ARCHON_*`/`CURATOR_*`).
    fn run(&self, args: &[&str]) -> Res<Output> {
        Ok(Command::new(BIN)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.path())
            .env("TMPDIR", "/tmp")
            .args(args)
            .arg("--home")
            .arg(self.dir.path())
            .output()?)
    }

    fn cli(&self, exec: &str, args: &[&str]) -> Res<Output> {
        let mut full = args.to_vec();
        full.extend(["--execution", exec]);
        self.run(&full)
    }

    fn json(&self, exec: &str, args: &[&str]) -> Res<Value> {
        let out = self.cli(exec, args)?;
        Ok(serde_json::from_slice(&out.stdout).map_err(|e| {
            format!(
                "{args:?}: {e}; stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })?)
    }

    fn status(&self, exec: &str) -> Res<Value> {
        Ok(self.json(exec, &["status"])?["state"].clone())
    }

    /// Polls `status` until `pred(state)` holds; the error carries the last state.
    fn wait(&self, exec: &str, secs: u64, pred: impl Fn(&Value) -> bool) -> Res<Value> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let state = self.status(exec)?;
            if pred(&state) {
                return Ok(state);
            }
            if Instant::now() > deadline {
                return Err(format!("timeout waiting on {exec}: {state}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_log(&self, log: &Path, secs: u64, pred: impl Fn(&str) -> bool) -> Res<String> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let text = std::fs::read_to_string(log).unwrap_or_default();
            if pred(&text) {
                return Ok(text);
            }
            if Instant::now() > deadline {
                return Err(format!("timeout waiting on {}: {text:?}", log.display()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Starts a detached headless `json-fixture` host running `script` and
    /// returns a guard that stops it (with PID kill fallback) on drop.
    fn start(&self, exec: &str, script: &str, extra: &[&str], env: &[String]) -> Res<Host<'_>> {
        let script_path = self.path(&format!("{exec}.sh"));
        std::fs::write(&script_path, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;
        let mut runner_env = vec![RUNNER_PATH.to_owned()];
        runner_env.extend(env.iter().cloned());
        let plan = self.path(&format!("{exec}-plan.json"));
        std::fs::write(
            &plan,
            json!({"binary":"/bin/sh","args":[script_path],"cwd":self.dir.path(),"env":runner_env})
                .to_string(),
        )?;
        let plan = plan.to_str().ok_or("utf8 plan path")?;
        let mut args = vec![
            "start", "--adapter", "json-fixture", "--plan", plan, "--io-timeout", "300ms",
            "--poll-interval", "100ms", "--fresh", "--detach",
        ];
        args.extend(extra);
        let out = self.cli(exec, &args)?;
        if !out.status.success() {
            return Err(format!(
                "start {exec} failed: {} {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        let host_pid = serde_json::from_slice::<Value>(&out.stdout)
            .ok()
            .and_then(|v| v["host_pid"].as_i64());
        let guard = Host { sb: self, exec: exec.to_owned(), host_pid };
        self.wait(exec, 10, |s| s["execution"] == exec)?;
        Ok(guard)
    }
}

struct Host<'a> {
    sb: &'a Sandbox,
    exec: String,
    host_pid: Option<i64>,
}

impl Host<'_> {
    fn cli(&self, args: &[&str]) -> Res<Output> {
        self.sb.cli(&self.exec, args)
    }
    fn json(&self, args: &[&str]) -> Res<Value> {
        self.sb.json(&self.exec, args)
    }
    fn status(&self) -> Res<Value> {
        self.sb.status(&self.exec)
    }
    fn wait(&self, secs: u64, pred: impl Fn(&Value) -> bool) -> Res<Value> {
        self.sb.wait(&self.exec, secs, pred)
    }
    fn enqueue(&self, id: &str) -> Res<()> {
        let v = self.json(&["enqueue", "--id", id, "--prompt", "work"])?;
        (v["code"] == "ok")
            .then_some(())
            .ok_or_else(|| format!("enqueue {id}: {v}").into())
    }
    fn hook(&self, id: &str, on: &str, log: &Path) -> Res<()> {
        let cmd = format!(
            "printf '%s\\n' \"$HALIGWARD_WAKE_EVENT|$HALIGWARD_WAKE_MESSAGE\" >> {}",
            log.display()
        );
        let v = self.json(&["hooks", "add", "--id", id, "--on", on, "--repeatable", "--command", &cmd])?;
        (v["code"] == "ok")
            .then_some(())
            .ok_or_else(|| format!("hooks add {id}: {v}").into())
    }
}

impl Drop for Host<'_> {
    fn drop(&mut self) {
        let stopped = self
            .sb
            .cli(&self.exec, &["stop"])
            .is_ok_and(|o| o.status.success());
        if !stopped
            && let Some(pid) = self.host_pid
            && let Ok(raw) = i32::try_from(pid)
            && raw > 1
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

fn rec_state<'v>(state: &'v Value, id: &str) -> Option<&'v str> {
    state["records"]
        .as_array()?
        .iter()
        .find(|r| r["notice"]["id"] == id)?["state"]
        .as_str()
}

fn hook_of<'v>(state: &'v Value, id: &str) -> Option<&'v Value> {
    state["wake_hooks"].as_array()?.iter().find(|h| h["id"] == id)
}

// Claim: with a real detached host, a runner child that outlives the delivery
// timeout never flips the fence to `unknown` and never receives the next notice
// early (descendant gate); a runner that is slow to ack does fence `unknown`,
// fires `intervention_needed`, makes `release` fail closed with
// `reconciliation_required`, and then auto-reconciles once `applied` arrives;
// `hold`/`release` queue and flush notices. Limit: timing-based, one platform run.
#[test]
fn e2e_headless_descendant_gate_delayed_reconcile_and_hold_release() -> Res<()> {
    let sb = Sandbox::new()?;

    // (a) descendant gate: NEXT-2 must wait while the real child is held open
    // via sentinel handshake, and fence stays open.
    let lead_ready = sb.path("lead-ready");
    let lead_release = sb.path("lead-release");
    let lead_env = [
        format!("LEAD_READY_FILE={}", lead_ready.display()),
        format!("LEAD_RELEASE_FILE={}", lead_release.display()),
    ];
    let lead = sb.start("lead", LEAD_SH, &[], &lead_env)?;
    lead.enqueue("SLOW-1")?;
    lead.enqueue("NEXT-2")?;
    let mid = lead.wait(5, |s| rec_state(s, "SLOW-1") == Some("applied"))?;
    assert!(lead_ready.exists(), "descendant child did not start before applied");
    assert_eq!(mid["fence"], "open", "{mid}");
    assert_eq!(rec_state(&mid, "NEXT-2"), Some("queued"), "{mid}");
    // Hold child longer than 3 x 300ms io_timeout to prove descendant gate keeps fence open.
    std::thread::sleep(Duration::from_millis(1100));
    let during = lead.status()?;
    assert_eq!(during["fence"], "open", "child must not trip the fence: {during}");
    assert_eq!(rec_state(&during, "NEXT-2"), Some("queued"), "{during}");
    std::fs::write(&lead_release, b"go")?;
    let done = lead.wait(10, |s| rec_state(s, "NEXT-2") == Some("applied"))?;
    assert_eq!(done["fence"], "open", "{done}");
    drop(lead);

    // (b) slow ack gated on sentinel: unknown fence, alert, fail-closed release,
    // then deterministic release of delayed applied -> auto-reconcile.
    let ack_release = sb.path("ack-release");
    let slow_env = [format!("ACK_RELEASE_FILE={}", ack_release.display())];
    let slow = sb.start("slow", SLOW_ACK_SH, &[], &slow_env)?;
    let log = sb.path("hooks.log");
    slow.hook("sup-fence", "intervention_needed", &log)?;
    slow.enqueue("DELAY-1")?;
    slow.enqueue("AFTER-2")?;
    let fenced = slow.wait(5, |s| s["fence"] == "unknown")?;
    assert_eq!(rec_state(&fenced, "AFTER-2"), Some("queued"), "{fenced}");
    let alert = sb.wait_log(&log, 5, |t| t.contains("intervention_needed"))?;
    assert!(alert.contains("fence transitioned to unknown"), "{alert:?}");
    let refused = slow.cli(&["release"])?;
    assert!(!refused.status.success(), "release must fail while unacked");
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("reconciliation_required"),
        "{}",
        String::from_utf8_lossy(&refused.stdout)
    );
    std::fs::write(&ack_release, b"go")?;
    let healed = slow.wait(10, |s| {
        s["fence"] == "open" && rec_state(s, "AFTER-2") == Some("applied")
    })?;
    assert_eq!(rec_state(&healed, "DELAY-1"), Some("applied"), "{healed}");

    // (c) explicit hold: fence held + alert, notice stays queued until release.
    let held = slow.json(&["hold"])?;
    assert_eq!(held["code"], "ok", "{held}");
    assert_eq!(slow.status()?["fence"], "held");
    sb.wait_log(&log, 5, |t| t.contains("fence transitioned to held"))?;
    slow.enqueue("HELD-3")?;
    std::thread::sleep(Duration::from_millis(400));
    let still = slow.status()?;
    assert_eq!(still["fence"], "held", "{still}");
    assert_eq!(rec_state(&still, "HELD-3"), Some("queued"), "{still}");
    let rel = slow.json(&["release"])?;
    assert_eq!(rel["code"], "ok", "{rel}");
    let flushed = slow.wait(5, |s| rec_state(s, "HELD-3") == Some("applied"))?;
    assert_eq!(flushed["fence"], "open", "{flushed}");
    Ok(())
}

// Claim: repeatable WakeHooks fire on `goal_stalled` and on `goal_completed`
// across two goal cycles (staying registered, `fired_count >= 2`), and a hook
// whose target host is `--access locked` records `access_locked` in
// `last_delivery_error` without being removed or delivering anything.
#[test]
fn e2e_repeatable_wakehooks_goal_lifecycle_and_failure_logging() -> Res<()> {
    let sb = Sandbox::new()?;
    let host = sb.start("goals", LEAD_SH, &[], &[])?;
    let log = sb.path("events.log");
    host.hook("h-int", "intervention_needed", &log)?;
    host.hook("h-stall", "goal_stalled", &log)?;
    host.hook("h-done", "goal_completed", &log)?;

    // max-nudges 1 + failing check => exhausted immediately => goal_stalled.
    let set = host.json(&[
        "goal", "set", "--objective", "never-green", "--grace-ms", "200", "--max-nudges", "1",
        "--check-cmd", "false",
    ])?;
    assert_eq!(set["code"], "ok", "{set}");
    sb.wait_log(&log, 10, |t| t.contains("goal_stalled|"))?;
    let st = host.wait(5, |s| hook_of(s, "h-stall").is_some_and(|h| h["fired_count"] == 1))?;
    assert_eq!(hook_of(&st, "h-done").map(|h| &h["fired_count"]), Some(&json!(0)), "{st}");

    // Two completed goals => the same repeatable hook fires twice and survives.
    for n in 1..=2 {
        let obj = format!("cycle-{n}");
        let set = host.json(&["goal", "set", "--objective", &obj, "--grace-ms", "60000"])?;
        assert_eq!(set["code"], "ok", "{set}");
        let adv = host.json(&["goal", "advance"])?;
        assert_eq!(adv["code"], "ok", "{adv}");
        host.wait(5, |s| hook_of(s, "h-done").is_some_and(|h| h["fired_count"] == n))?;
    }
    let log_text = sb.wait_log(&log, 5, |t| t.matches("goal_completed|").count() >= 2)?;
    assert!(log_text.contains("goal_stalled|"), "{log_text:?}");
    let st = host.status()?;
    let done = hook_of(&st, "h-done").ok_or("repeatable hook was removed")?;
    assert!(done["fired_count"].as_i64().unwrap_or(0) >= 2, "{st}");

    // Failing target: a locked host refuses the delivery; the hook is retained with the error.
    let sock_out = sb.run(&[
        "start", "--execution", "locked", "--access", "locked", "--adapter", "json-fixture",
        "--plan", sb.path("goals-plan.json").to_str().ok_or("utf8")?, "--fresh", "--detach",
    ])?;
    let receipt: Value = serde_json::from_slice(&sock_out.stdout)?;
    let _locked = Host {
        sb: &sb,
        exec: "locked".into(),
        host_pid: receipt["host_pid"].as_i64(),
    };
    let socket = receipt["socket"].as_str().ok_or("locked host socket missing")?;
    let add = host.json(&[
        "hooks", "add", "--id", "h-locked", "--on", "goal_completed", "--repeatable",
        "--notify-socket", socket,
    ])?;
    assert_eq!(add["code"], "ok", "{add}");
    let set = host.json(&["goal", "set", "--objective", "cycle-3", "--grace-ms", "60000"])?;
    assert_eq!(set["code"], "ok", "{set}");
    assert_eq!(host.json(&["goal", "advance"])?["code"], "ok");
    let st = host.wait(10, |s| {
        hook_of(s, "h-locked").is_some_and(|h| h["last_delivery_error"].as_str().is_some_and(|e| !e.is_empty()))
    })?;
    let failed = hook_of(&st, "h-locked").ok_or("failing hook removed")?;
    let error = failed["last_delivery_error"].as_str().unwrap_or_default();
    assert!(error.contains("access_locked"), "{failed}");
    assert!(hook_of(&st, "h-done").is_some_and(|h| h["fired_count"] == 3), "{st}");
    let target = sb.status("locked")?;
    assert_eq!(target["execution"], "locked", "{target}");
    assert_eq!(target["access_mode"], "locked", "{target}");
    assert!(
        target["records"].as_array().is_none_or(Vec::is_empty),
        "locked target must not record a delivery: {target}"
    );
    Ok(())
}
