use crate::{
    CliError, EXECUTION_ENV, Result, SELF_TOKEN_ENV,
    args::{Flags, parse_bool},
    duration::reminder_seconds,
    first_env, host, terminal,
};
use sanctuary_store as store;
use sanctuary_transport::{
    self as transport, ControlClient, DoctorOptions, UnstuckRule, UpOptions, WaitResult,
};
use sanctuary_wire::*;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const COMMON: &str = "home execution session socket timeout";
const REMOTE: &str = "home execution session socket timeout remote identity";
pub(crate) fn emit(value: &impl Serialize) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", to_go_json(value)?)?;
    Ok(())
}
pub(crate) fn home(f: &Flags) -> PathBuf {
    f.optional("home")
        .map(PathBuf::from)
        .unwrap_or_else(store::default_home_dir)
}
pub(crate) fn execution(f: &Flags) -> String {
    f.optional("execution")
        .unwrap_or_else(|| first_env(EXECUTION_ENV))
}
pub(crate) fn enum_flag<T: std::str::FromStr>(value: &str, code: &str) -> Result<T> {
    value
        .trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|_| CliError::args(code))
}
pub(crate) fn timeout(f: &Flags, default: &str, zero: bool) -> Result<Duration> {
    let timeout = f.duration("timeout", default)?;
    if !zero && timeout.is_zero() {
        return Err(CliError::args("invalid_timeout"));
    }
    Ok(timeout)
}
pub(crate) fn client(f: &Flags, duration: Duration) -> Result<ControlClient> {
    if let Some(remote) = f.optional("remote") {
        let identity = f
            .optional("identity")
            .ok_or_else(|| CliError::args("identity_required"))?;
        return Ok(ControlClient::tls(remote, identity, duration));
    }
    let socket = if let Some(socket) = f.optional("socket") {
        PathBuf::from(socket)
    } else {
        let execution = execution(f);
        if execution.is_empty() {
            return Err(CliError::args(
                "invalid_request: execution or socket required",
            ));
        }
        // An explicit home is an isolation boundary: never fall back to the
        // machine's shared /opt fleet when it is supplied.
        if f.has("home") {
            store::resolve_session_paths(Some(&home(f)), &execution, None, None, None)?.host_socket
        } else {
            store::resolve_existing_host_socket(Some(&home(f)), &execution)?
        }
    };
    store::validate_socket_path(&socket).map_err(|e| CliError::args(e.to_string()))?;
    Ok(ControlClient::unix(socket, duration))
}
fn response_exit(response: &Response) -> u8 {
    u8::from(response.code != "ok")
}
async fn status(client: &ControlClient) -> Result<Response> {
    let response = client
        .request(&Request {
            op: "status".into(),
            ..Default::default()
        })
        .await?;
    if response.code != "ok" {
        return Err(CliError::runtime(response.code));
    }
    Ok(response)
}
fn subcommand(args: &[String]) -> Result<(&str, &[String])> {
    let (sub, rest) = args
        .split_first()
        .ok_or_else(|| CliError::args("subcommand_required"))?;
    Ok((sub, rest))
}
fn parse(args: &[String], strings: &str, booleans: &str) -> Result<Flags> {
    let flags = Flags::parse(args, strings, booleans)?;
    flags.no_positionals()?;
    Ok(flags)
}
pub async fn run(args: &[String]) -> Result<u8> {
    let (command, args) = subcommand(args)?;
    match command {
        "__nop-runner" => {
            parse(args, "", "")?;
            transport::run_nop_runner()?;
            Ok(0)
        }
        "start" | "serve" => host::run(command, args).await,
        "features" => {
            let (sub, args) = subcommand(args)?;
            let f = Flags::parse(args, "home", "")?;
            emit(&features(sub, &f)?)?;
            Ok(0)
        }
        "rules" => rules(args),
        "guide" => guide(args).await,
        "list" => {
            let f = parse(args, "home timeout", "active")?;
            let sessions = transport::list_sessions(
                &home(&f),
                f.boolean("active", false),
                timeout(&f, "500ms", false)?,
            )
            .await?;
            emit(&sessions)?;
            Ok(0)
        }
        "doctor" => doctor(args).await,
        "up" => up(args).await,
        "wait" => wait(args).await,
        "request" => {
            let f = parse(args, "socket timeout", "")?;
            let timeout = timeout(&f, "0", false)?;
            if timeout > Duration::from_secs(60) {
                return Err(CliError::args("invalid_timeout"));
            }
            let client = client(&f, timeout)?;
            let mut raw = Vec::new();
            std::io::stdin()
                .take(MAX_FRAME_BYTES as u64 + 1)
                .read_to_end(&mut raw)?;
            if raw.len() > MAX_FRAME_BYTES {
                return Err(CliError::args("frame_too_large"));
            }
            let _: Request =
                serde_json::from_slice(&raw).map_err(|_| CliError::args("invalid_frame"))?;
            let response = client.raw_request(&raw).await?;
            emit(&response)?;
            Ok(response_exit(&response))
        }
        "inspect" => {
            let f = parse(args, REMOTE, "")?;
            let response = status(&client(&f, timeout(&f, "5s", false)?)?).await?;
            emit(&inspection(
                &response,
                &store::load_global_config(home(&f))?.features,
            ))?;
            Ok(0)
        }
        "attach" => attach(args).await,
        "freeze" | "unfreeze" => freeze(command, args).await,
        "status" | "observe" | "enqueue" | "send" | "hold" | "release" | "stop"
        | "switch-mode" | "goal" | "hooks" | "reminders" | "model" => rpc(command, args).await,
        "help" | "--help" | "-help" | "-h" => {
            println!("{}", render_guide(None, "default"));
            Ok(0)
        }
        _ => Err(CliError::args("unknown_command")),
    }
}

pub(crate) fn features(sub: &str, f: &Flags) -> Result<Value> {
    let expected = match sub {
        "list" => 0,
        "get" => 1,
        "set" => 2,
        _ => return Err(CliError::args("unknown_features_subcommand")),
    };
    if f.positional.len() != expected {
        return Err(CliError::args("invalid_features_arguments"));
    }
    let mut cfg = store::load_global_config(home(f))?;
    let mut values = serde_json::to_value(&cfg.features)?;
    if sub == "list" {
        return Ok(json!({"code":"ok", "features":values}));
    }
    let key = f.positional[0]
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_");
    let slot = values
        .get_mut(&key)
        .ok_or_else(|| CliError::args("unknown_feature"))?;
    if sub == "set" {
        let raw = f.positional[1].trim();
        *slot = if slot.is_boolean() {
            json!(parse_feature_bool(raw)?)
        } else if key == "interactive_scrollback_lines" {
            let lines: i64 = raw
                .parse()
                .map_err(|_| CliError::args("invalid_interactive_scrollback_lines"))?;
            if !(100..=500_000).contains(&lines) {
                return Err(CliError::args("invalid_interactive_scrollback_lines"));
            }
            json!(lines)
        } else {
            let normalized = raw.to_ascii_lowercase();
            match key.as_str() {
                "interactive_backend" => {
                    enum_flag::<WireInteractiveBackend>(
                        &normalized,
                        "unsupported_interactive_backend",
                    )?;
                }
                "interactive_scroll_mode" => {
                    enum_flag::<WireScrollMode>(
                        &normalized,
                        "unsupported_interactive_scroll_mode",
                    )?;
                }
                "interactive_detach_key" => {
                    terminal::DetachFilter::new(&normalized)?;
                }
                _ => return Err(CliError::args("unknown_feature")),
            }
            json!(normalized)
        };
        cfg.features = serde_json::from_value(values)?;
        store::save_global_config(home(f), &cfg).map_err(|e| CliError::args(e.to_string()))?;
        cfg = store::load_global_config(home(f))?;
        values = serde_json::to_value(&cfg.features)?;
    }
    let value = values
        .get(&key)
        .cloned()
        .ok_or_else(|| CliError::args("unknown_feature"))?;
    if sub == "set" {
        Ok(json!({"code":"ok","key":f.positional[0],"value":value,"features":values}))
    } else {
        Ok(json!({"code":"ok","key":f.positional[0],"value":value}))
    }
}
fn parse_feature_bool(raw: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "on" | "yes" | "enabled" => Ok(true),
        "off" | "no" | "disabled" => Ok(false),
        _ => parse_bool(raw),
    }
}
fn rules(args: &[String]) -> Result<u8> {
    let (sub, args) = subcommand(args)?;
    let (extra, boolean) = match sub {
        "list" => ("", ""),
        "add" => (
            "id harness match action payload cooldown-ms max-retries suggested-action",
            "notify-supervisor match-when-modal",
        ),
        "test" => ("harness text", ""),
        _ => return Err(CliError::args("unknown_rules_subcommand")),
    };
    let f = parse(args, &format!("config home {extra}"), boolean)?;
    let path = f
        .optional("config")
        .map(PathBuf::from)
        .or_else(|| f.has("home").then(|| home(&f).join("unstuck.json")));
    match sub {
        "list" => {
            let rules = transport::load_unstuck_rules(path.as_deref())?;
            let values = rules.iter().map(rule_json).collect::<Result<Vec<_>>>()?;
            emit(&values)?;
        }
        "add" => {
            let rule = rule_from_flags(&f)?;
            transport::add_unstuck_rule(path.as_deref(), rule.clone())?;
            emit(&json!({"code":"ok","rule":rule_json(&rule)?}))?;
        }
        "test" => {
            let found = transport::test_unstuck_text(
                path.as_deref(),
                f.value("harness", "*"),
                f.value("text", ""),
            )?;
            emit(&json!({"matched":found.is_some(),"result":found}))?;
            return Ok(u8::from(found.is_none()));
        }
        _ => return Err(CliError::args("unknown_rules_subcommand")),
    }
    Ok(0)
}
fn rule_json(rule: &UnstuckRule) -> Result<Value> {
    let mut value = serde_json::to_value(rule)?;
    if let Some(fields) = value.as_object_mut()
        && let Some(pattern) = fields.remove("match_regex")
    {
        fields.insert("match".into(), pattern);
    }
    Ok(value)
}
pub(crate) fn rule_from_flags(f: &Flags) -> Result<UnstuckRule> {
    let rule = UnstuckRule {
        id: f.string("id"),
        harness: f.value("harness", "*").into(),
        match_regex: f.string("match"),
        action: f.value("action", "keys").into(),
        payload: f.string("payload"),
        cooldown_ms: f.number("cooldown-ms", 5000)?,
        max_retries: f.number("max-retries", 3)?,
        notify_supervisor: f.boolean("notify-supervisor", false),
        match_when_modal: f.boolean("match-when-modal", false),
        suggested_action: f.string("suggested-action"),
    };
    if rule.id.is_empty()
        || rule.match_regex.is_empty()
        || rule.cooldown_ms < 0
        || rule.max_retries < 0
        || !["text", "keys", "continue", "notify_supervisor"].contains(&rule.action.as_str())
    {
        return Err(CliError::args("invalid_unstuck_rule"));
    }
    Ok(rule)
}

pub(crate) fn render_guide(state: Option<&State>, execution: &str) -> String {
    let default = State::default();
    let s = state.unwrap_or(&default);
    let execution = if s.execution.is_empty() {
        execution
    } else {
        &s.execution
    };
    let access = s.access_mode.unwrap_or_default();
    let backend = s.interactive_backend.unwrap_or_default();
    let mode = s.mode.unwrap_or_default();
    let mut text = format!(
        "Sanctuary session: {execution}\nMode: {mode}; interactive backend: {backend}; access: {access}\n\nhaligward-sanctuary guide --execution {execution}\nhaligward-sanctuary status --execution {execution}\nhaligward-sanctuary inspect --execution {execution}\n\nTier 1: haligward-sanctuary wait --execution {execution} --timeout 30m --format json\nWait delivers and ACKs notices out of band. Exit 0: delivery; 124: timeout; 1: host error; 2: invalid arguments.\nTier 2: when no wait subscriber is connected, interactive delivery uses an atomic paste after the empty-input draft guard.\nUse enqueue/send --prompt TEXT; --urgent prioritizes the notice, and --interrupt implies urgent and preempts the active turn.\n"
    );
    if access == WireAccessMode::Locked {
        text.push_str("External attach, prompts, and goals are locked; use the injected self-token for authorized self goals.\n");
    }
    text.push_str("\nCommands: start serve up list doctor guide status inspect features wait enqueue send observe hold release stop request rules goal hooks reminders model freeze unfreeze switch-mode attach\nGoal: set --objective TEXT [--step 'objective::check-command'], status, advance/complete, clear.\nHooks: add/subscribe-supervisor, list, remove --id ID, clear. Default events: intervention_needed,goal_stalled,goal_completed.\nReminders: add --prompt TEXT (--every 30m | --after 1h | --on goal_step), list, remove, clear.\nFeatures: list, get KEY, set KEY VALUE. Attach detach chord: ctrl-] d; send the prefix twice for a literal byte.\n");
    if let Some(goal) = &s.goal {
        text.push_str(&format!(
            "\nGoal: {} ({}; step {})\n",
            goal.spec.objective, goal.state, goal.current_index
        ));
    }
    text
}
async fn guide(args: &[String]) -> Result<u8> {
    let f = parse(args, COMMON, "")?;
    let execution = execution(&f);
    let timeout = timeout(&f, "3s", false)?;
    let state = if execution.is_empty() && f.optional("socket").is_none() {
        None
    } else {
        Some(status(&client(&f, timeout)?).await?.state)
    };
    let execution = if execution.is_empty() {
        "default"
    } else {
        &execution
    };
    let text = transport::render_guide(state.as_ref(), &home(&f), execution);
    print!(
        "{}",
        if text.is_empty() {
            render_guide(state.as_ref(), execution)
        } else {
            text
        }
    );
    Ok(0)
}
pub(crate) fn doctor_exit(report: &DoctorReport, strict: bool) -> u8 {
    u8::from(report.error_count > 0 || strict && report.warn_count > 0)
}
async fn doctor(args: &[String]) -> Result<u8> {
    let f = parse(
        args,
        "home execution session timeout runtime-provider",
        "active-only check-clis json strict",
    )?;
    let report = transport::run_doctor(DoctorOptions {
        home_dir: home(&f),
        execution: f.optional("execution"),
        active_only: f.boolean("active-only", false),
        check_clis: f.boolean("check-clis", true),
        timeout: timeout(&f, "500ms", false)?,
        runtime_provider: provider(&f),
    })
    .await?;
    if f.boolean("json", false) {
        println!("{}", to_go_json_pretty(&report)?);
    } else {
        println!(
            "Sanctuary Doctor: {} (home={} sessions={} active={} errors={} warnings={})",
            if report.error_count > 0 {
                "UNHEALTHY"
            } else if report.warn_count > 0 {
                "WARN"
            } else {
                "OK"
            },
            report.home_dir,
            report.sessions_total,
            report.active_sessions,
            report.error_count,
            report.warn_count
        );
        for finding in report.findings.iter() {
            println!(
                "{} {} {}: {}",
                finding.severity, finding.execution, finding.code, finding.detail
            );
            if !finding.hint.is_empty() {
                println!("  {}", finding.hint);
            }
        }
    }
    Ok(doctor_exit(&report, f.boolean("strict", false)))
}
pub(crate) fn provider(f: &Flags) -> Option<String> {
    f.optional("runtime-provider").or_else(|| {
        let env = first_env(&[
            "HALIGWARD_RUNTIME_PROVIDER",
            "ARCHON_RUNTIME_PROVIDER",
            "CURATOR_RUNTIME_PROVIDER",
        ]);
        (!env.is_empty()).then_some(env)
    })
}
async fn up(args: &[String]) -> Result<u8> {
    let f = Flags::parse(
        args,
        "home seat tag backend timeout runtime-provider haligward-bin",
        "all restart dry-run json",
    )?;
    if f.positional.len() > 1 || !f.positional.is_empty() && f.has("seat") {
        return Err(CliError::args("invalid_seat_arguments"));
    }
    let seats = f
        .optional("seat")
        .or_else(|| f.positional.first().cloned())
        .into_iter()
        .collect::<Vec<_>>();
    if f.boolean("all", false) && !seats.is_empty() {
        return Err(CliError::args("invalid_seat_selection"));
    }
    if f.has("haligward-bin") {
        return Err(CliError::args(
            "unsupported_haligward_bin: use --runtime-provider",
        ));
    }
    let home_dir = home(&f);
    let dry_run = f.boolean("dry-run", false);
    let results = transport::run_up(UpOptions {
        home_dir: home_dir.clone(),
        seats,
        all: f.boolean("all", false),
        tag: f.optional("tag"),
        backend: f
            .optional("backend")
            .map(|b| enum_flag(&b, "unsupported_interactive_backend"))
            .transpose()?,
        restart: f.boolean("restart", false),
        dry_run: f.boolean("dry-run", false),
        timeout: timeout(&f, "500ms", false)?,
        runtime_provider: provider(&f),
    })
    .await?;
    if f.boolean("json", false) {
        #[derive(Serialize)]
        struct UpReport<'a> {
            home_dir: &'a std::path::Path,
            dry_run: bool,
            seats: &'a [transport::UpSeatResult],
        }
        println!(
            "{}",
            to_go_json_pretty(&UpReport {
                home_dir: &home_dir,
                dry_run,
                seats: &results
            })?
        );
    } else {
        if results.is_empty() {
            println!(
                "haligward-sanctuary up: no declarative seats found under {}/sessions/*/launch.json",
                home_dir.display()
            );
        }
        for r in &results {
            if !r.ok {
                eprintln!("[ERROR] {}: {}", r.seat, r.message);
            } else {
                let label = match r.action.as_str() {
                    "already_running" | "running" => "RUNNING",
                    "dry_run" | "dry-run" => "DRY-RUN",
                    _ => "STARTED",
                };
                println!(
                    "[{label}] {}{}",
                    r.seat,
                    if r.message.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", r.message)
                    }
                );
            }
        }
    }
    Ok(u8::from(results.iter().any(|r| !r.ok)))
}

pub(crate) fn wait_output(result: WaitResult, format: &str) -> Result<(u8, String)> {
    if format != "json" && format != "text" {
        return Err(CliError::args("invalid_wait_format"));
    }
    match result {
        WaitResult::Timeout { state } => Ok((
            124,
            if format == "json" {
                format!(
                    "{}\n",
                    to_go_json(
                        &json!({"code":"timeout","execution":state.execution,"count":0,"items":[]})
                    )?
                )
            } else {
                String::new()
            },
        )),
        WaitResult::Delivered { delivery, state } => {
            let text = if format == "json" {
                format!(
                    "{}\n",
                    to_go_json(
                        &json!({"code":"ok","execution":state.execution,"delivery_id":delivery.delivery_id,"count":delivery.items.len(),"items":delivery.items,"combined":delivery.combined})
                    )?
                )
            } else {
                delivery
                    .items
                    .iter()
                    .map(|item| {
                        format!(
                            "{}{}{}\n",
                            if item.urgent { "[URGENT] " } else { "" },
                            if item.source.is_empty() {
                                String::new()
                            } else {
                                format!("[{}] ", item.source)
                            },
                            item.prompt
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((0, text))
        }
    }
}
const DEFAULT_WAIT_IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn wait_client_and_deadline(f: &Flags) -> Result<(ControlClient, Duration)> {
    let deadline = timeout(f, "0", true)?;
    let client = client(f, DEFAULT_WAIT_IO_TIMEOUT)?;
    Ok((client, deadline))
}

async fn wait(args: &[String]) -> Result<u8> {
    let f = parse(args, &format!("{COMMON} format"), "")?;
    let format = f.value("format", "json").trim().to_ascii_lowercase();
    if !["json", "text"].contains(&format.as_str()) {
        return Err(CliError::args("invalid_wait_format"));
    }
    let (client, deadline) = wait_client_and_deadline(&f)?;
    let result = client.wait(&execution(&f), deadline).await?;
    let (code, text) = wait_output(result, &format)?;
    print!("{text}");
    Ok(code)
}
fn csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parse and validate before contacting a host. Tests inspect the actual DTO
/// used by dispatch; status supplies execution/epoch immediately before send.
pub(crate) fn rpc_request(command: &str, args: &[String]) -> Result<(Flags, Request)> {
    let (sub, args) = if matches!(command, "goal" | "hooks" | "reminders" | "model") {
        subcommand(args)?
    } else {
        ("", args)
    };
    let (extra, booleans, op) = match (command, sub) {
        ("status", _) => ("", "", "status"),
        ("observe", _) => ("offset", "", "observe"),
        ("enqueue" | "send", _) => ("id ref prompt", "urgent interrupt", "enqueue"),
        ("hold", _) => ("", "", "hold"),
        ("release", _) => ("", "", "release"),
        ("stop", _) => ("", "", "stop"),
        ("switch-mode", _) => ("mode interactive-backend", "", "switch_mode"),
        ("goal", "set") => (
            "self-token objective check-cmd axiloom-story step grace-ms max-nudges",
            "",
            "goal.set",
        ),
        ("goal", "status") => ("self-token", "", "goal.status"),
        ("goal", "advance" | "complete") => ("self-token", "", "goal.advance"),
        ("goal", "clear") => ("self-token", "", "goal.clear"),
        ("hooks", "add" | "subscribe-supervisor") => (
            "id on notify-execution notify-socket target-socket tmux command prompt",
            "once repeatable",
            "hook.add",
        ),
        ("hooks", "list") => ("", "", "hook.list"),
        ("hooks", "remove") => ("id", "", "hook.remove"),
        ("hooks", "clear") => ("", "", "hook.clear"),
        ("reminders", "add") => ("id prompt every after on", "once", "reminder.add"),
        ("reminders", "list") => ("", "", "reminder.list"),
        ("reminders", "remove") => ("id", "", "reminder.remove"),
        ("reminders", "clear") => ("", "", "reminder.clear"),
        ("model", "set") => ("vendor model reasoning revert-on", "", "model.set"),
        ("model", "status") => ("", "", "model.status"),
        ("model", "revert") => ("", "", "model.revert"),
        _ => return Err(CliError::args(format!("unknown_{command}_subcommand"))),
    };
    let remote = if matches!(
        command,
        "status" | "observe" | "enqueue" | "send" | "hold" | "release" | "stop"
    ) {
        REMOTE
    } else {
        COMMON
    };
    let f = parse(args, &format!("{remote} {extra}"), booleans)?;
    let mut req = Request {
        op: op.into(),
        ..Default::default()
    };
    if command == "goal" {
        req.self_token = f
            .get("self-token")
            .map(str::to_owned)
            .unwrap_or_else(|| first_env(SELF_TOKEN_ENV));
    }
    match op {
        "enqueue" => {
            let id = f.optional("id").unwrap_or_else(|| {
                format!(
                    "msg-{}",
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                )
            });
            req.notice = Notice {
                id,
                reference: f.string("ref"),
                prompt: f.string("prompt"),
                urgent: f.boolean("urgent", false) || f.boolean("interrupt", false),
                interrupt: f.boolean("interrupt", false),
            };
        }
        "observe" => {
            req.offset = f.number("offset", 0)?;
            if req.offset < 0 {
                return Err(CliError::args("invalid_offset"));
            }
        }
        "goal.set" => {
            let steps = f
                .all("step")
                .iter()
                .map(|s| {
                    let (objective, check) = s.split_once("::").unwrap_or((s, ""));
                    GoalStep {
                        objective: objective.trim().into(),
                        check_cmd: check.trim().into(),
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>();
            let grace_ms = f.number("grace-ms", 500)?;
            let max_nudges = f.number("max-nudges", 10)?;
            if grace_ms < 0
                || max_nudges < 0
                || steps.iter().any(|s| s.objective.is_empty())
                || steps.is_empty() && f.string("objective").trim().is_empty()
            {
                return Err(CliError::args("invalid_goal_objective"));
            }
            req.goal = Some(GoalControl {
                objective: f.string("objective"),
                check_cmd: f.string("check-cmd"),
                axiloom_story: f.string("axiloom-story"),
                steps: steps.into(),
                grace_ms,
                max_nudges,
                ..Default::default()
            });
        }
        "hook.add" => {
            let mut id = f.string("id");
            if id.is_empty() && sub == "subscribe-supervisor" {
                let supervisor = f
                    .optional("notify-execution")
                    .or_else(|| f.optional("tmux"))
                    .unwrap_or_else(|| "supervisor".into());
                id = format!("sup-{supervisor}-"); // execution is appended after status
            }
            req.hook = Some(WakeHook {
                id,
                events: csv(f.value("on", "intervention_needed,goal_stalled,goal_completed"))
                    .into(),
                target_execution: f.string("notify-execution"),
                target_socket: f.string("notify-socket"),
                tmux_session: f.string("tmux"),
                command: f.string("command"),
                prompt_template: f.string("prompt"),
                once: f.boolean("once", false) || !f.boolean("repeatable", true),
                ..Default::default()
            });
        }
        "hook.remove" => {
            req.hook_id = f
                .optional("id")
                .ok_or_else(|| CliError::args("hook_id_required"))?
        }
        "reminder.add" => {
            req.reminder = Some(Reminder {
                id: f.string("id"),
                prompt: f.string("prompt"),
                every_seconds: reminder_seconds(f.value("every", "0"))?,
                after_seconds: reminder_seconds(f.value("after", "0"))?,
                trigger_event: f.string("on"),
                once: f.boolean("once", false),
                enabled: true,
                ..Default::default()
            });
        }
        "reminder.remove" => {
            req.reminder_id = f
                .optional("id")
                .ok_or_else(|| CliError::args("reminder_id_required"))?
        }
        "model.set" => {
            req.model_ctrl = Some(ModelSwitchControl {
                vendor: f.string("vendor"),
                model: f.string("model"),
                reasoning: f.string("reasoning"),
                revert_on_event: f.string("revert-on"),
            })
        }
        "switch_mode" => {
            req.mode = enum_flag::<WireMode>(f.value("mode", ""), "unsupported_mode")?.to_string();
            if let Some(b) = f.optional("interactive-backend") {
                req.interactive_backend =
                    enum_flag::<WireInteractiveBackend>(&b, "unsupported_interactive_backend")?
                        .to_string();
            }
        }
        _ => (),
    }
    Ok((f, req))
}
async fn rpc(command: &str, args: &[String]) -> Result<u8> {
    let (f, mut req) = rpc_request(command, args)?;
    let timeout = timeout(&f, "5s", false)?;
    if timeout > Duration::from_secs(60) {
        return Err(CliError::args("invalid_timeout"));
    }
    let client = client(&f, timeout)?;
    if !matches!(req.op.as_str(), "status" | "observe") {
        let st = status(&client).await?.state;
        req.execution = st.execution;
        req.epoch = st.epoch;
        if let Some(hook) = &mut req.hook
            && args.first().is_some_and(|s| s == "subscribe-supervisor")
            && f.string("id").is_empty()
        {
            hook.id.push_str(&req.execution);
        }
        match req.op.as_str() {
            "hook.list" => {
                emit(&st.wake_hooks)?;
                return Ok(0);
            }
            "reminder.list" => {
                emit(
                    &json!({"reminders":st.reminders,"pending_interactive":st.pending_interactive}),
                )?;
                return Ok(0);
            }
            "model.status" => {
                emit(
                    &json!({"selection":st.selection,"saved_selection":st.saved_selection,"revert_on_event":st.revert_on_event}),
                )?;
                return Ok(0);
            }
            _ => (),
        }
    }
    let response = client.request(&req).await?;
    emit(&response)?;
    Ok(response_exit(&response))
}
pub(crate) fn inspection(response: &Response, features: &Features) -> Value {
    let s = &response.state;
    json!({"code":response.code,"execution":s.execution,"mode":s.mode,
        "interactive_backend":s.interactive_backend.or(features.interactive_backend).unwrap_or_default(),
        "interactive_scrollback_lines":if s.interactive_scrollback_lines > 0 { s.interactive_scrollback_lines } else { features.interactive_scrollback_lines },
        "interactive_scroll_mode":s.interactive_scroll_mode.or(features.interactive_scroll_mode).unwrap_or_default(),
        "interactive_detach_key":if s.interactive_detach_key.is_empty() { &features.interactive_detach_key } else { &s.interactive_detach_key },
        "tmux_session":s.tmux_session,"native_session":s.native_session,"access_mode":s.access_mode,"runner_pid":s.runner_pid,"wait_subscribers":s.wait_subscribers,
        "pending_interactive_count":s.pending_interactive.len(),"frozen":s.frozen,"features":s.features,"state":s})
}
async fn freeze(command: &str, args: &[String]) -> Result<u8> {
    let f = parse(args, &format!("{COMMON} except reason"), "all include-tmux")?;
    let all = f.boolean("all", false);
    if all && (f.has("execution") || f.has("socket")) || !all && f.has("except") {
        return Err(CliError::args("invalid_freeze_selection"));
    }
    let deadline = timeout(&f, "5s", false)?;
    if all {
        let except = csv(f.value("except", ""));
        let result = if command == "freeze" {
            transport::freeze_fleet(
                &home(&f),
                &except,
                f.value("reason", "operator_vpn_switch"),
                f.boolean("include-tmux", true),
                deadline,
            )
            .await?
        } else {
            transport::unfreeze_fleet(
                &home(&f),
                &except,
                f.boolean("include-tmux", true),
                deadline,
            )
            .await?
        };
        emit(&result)?;
        return Ok(u8::from(
            result
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "ok"),
        ));
    }
    let client = client(&f, deadline)?;
    let st = status(&client).await?.state;
    let response = client
        .request(&Request {
            op: command.into(),
            execution: st.execution,
            epoch: st.epoch,
            reason: if command == "freeze" {
                f.value("reason", "operator_vpn_switch").into()
            } else {
                f.string("reason")
            },
            ..Default::default()
        })
        .await?;
    emit(
        &json!({"code":response.code,"operation":command,"sessions":[{"execution":response.state.execution,"code":response.code,"frozen":response.state.frozen,"freeze_reason":response.state.freeze_reason,"frozen_pids":response.state.frozen_pids}],"standalone_tmux":null}),
    )?;
    Ok(response_exit(&response))
}
async fn attach(args: &[String]) -> Result<u8> {
    let f = parse(
        args,
        &format!("{REMOTE} interactive-backend scroll-mode detach-key osc7501"),
        "",
    )?;
    let osc_mode = f
        .optional("osc7501")
        .map(|v| enum_flag::<terminal::Osc7501Mode>(&v, "invalid_osc7501_mode"))
        .transpose()?
        .unwrap_or_default();
    let client = client(&f, timeout(&f, "5s", false)?)?;
    let s = status(&client).await?.state;
    if s.access_mode == Some(WireAccessMode::Locked)
        || s.features.as_ref().is_some_and(|f| !f.external_attach)
    {
        return Err(CliError::runtime("access_locked"));
    }
    let global = store::load_global_config(home(&f))?.features;
    let backend = f
        .optional("interactive-backend")
        .map(|v| enum_flag::<WireInteractiveBackend>(&v, "unsupported_interactive_backend"))
        .transpose()?
        .or(s.interactive_backend)
        .or(global.interactive_backend)
        .unwrap_or_default();
    if backend == WireInteractiveBackend::Tmux {
        if f.has("remote") {
            return Err(CliError::args("tmux_remote_attach_unsupported"));
        }
        let session = if s.tmux_session.is_empty() {
            format!("curator-{}", s.execution)
        } else {
            s.tmux_session.clone()
        };
        transport::run_tmux_attach(&session)?;
    } else {
        let scroll = f
            .optional("scroll-mode")
            .map(|v| enum_flag::<WireScrollMode>(&v, "unsupported_interactive_scroll_mode"))
            .transpose()?
            .or(s.interactive_scroll_mode)
            .or(global.interactive_scroll_mode)
            .unwrap_or_default();
        let key = f.optional("detach-key").unwrap_or({
            if s.interactive_detach_key.is_empty() {
                global.interactive_detach_key
            } else {
                s.interactive_detach_key
            }
        });
        terminal::attach(&client, &s.execution, scroll, &key, osc_mode).await?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests;
