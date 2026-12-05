use sanctuary_store::*;
use sanctuary_wire::*;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::Path,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture() -> State {
    let selection = Selection {
        vendor: "fixture".into(),
        model: "tiny".into(),
        reasoning: "low".into(),
    };
    let notice = Notice {
        id: "n-1".into(),
        prompt: "UTF-8 🦀 <>&\n".into(),
        ..Notice::default()
    };
    let digest = digest_notice_mode("", &notice, &selection);
    State {
        version: 1,
        execution: "test".into(),
        runner_instance: "runner-1".into(),
        adapter: "json-fixture".into(),
        epoch: 1,
        sequence: 34,
        selection,
        fence: Some(WireFence::Open),
        input_state: Some(WireInputState::Idle),
        records: vec![Record {
            notice,
            digest,
            sequence: 34,
            state: WireRecordState::Applied,
            ..Record::default()
        }]
        .into(),
        ..State::default()
    }
}

fn put(path: &Path, bytes: &[u8], mode: u32) -> TestResult {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn code<T>(result: Result<T, StoreError>, expected: &str) {
    assert_eq!(result.err().map(|error| error.as_code()), Some(expected));
}

#[test]
fn flock_is_exclusive_and_drop_does_not_unlink() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let dir = temporary.path().join("state");
    let store = SessionStore::open(&dir)?;
    assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(dir.join("host.lock"))?.permissions().mode() & 0o777,
        0o600
    );
    assert!(is_lock_held(&dir)?);
    code(SessionStore::open(&dir), "host_already_active");
    assert_eq!(store.read()?, None);
    store.write(&fixture())?;
    assert_eq!(store.read()?, Some(fixture()));
    assert!(!dir.join("state.pending").exists());
    assert_eq!(
        fs::metadata(dir.join("state.json"))?.permissions().mode() & 0o777,
        0o600
    );
    drop(store);
    assert!(dir.join("host.lock").exists());
    assert!(!is_lock_held(&dir)?);
    let reopened = SessionStore::open(&dir)?;
    assert_eq!(reopened.read()?, Some(fixture()));
    fs::remove_file(dir.join("state.json"))?;
    code(reopened.read(), "state_missing");
    Ok(())
}

#[test]
fn private_directory_and_lock_refusals() -> TestResult {
    let temporary = tempfile::tempdir()?;
    assert!(!is_lock_held(temporary.path().join("absent"))?);
    code(SessionStore::open("relative"), "invalid_state_directory");
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o755))?;
    code(
        SessionStore::open(temporary.path()),
        "state_directory_not_private",
    );
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let lock = temporary.path().join("host.lock");
    put(&lock, b"", 0o644)?;
    code(SessionStore::open(temporary.path()), "invalid_state_lock");
    code(is_lock_held(temporary.path()), "invalid_state_lock");
    fs::remove_file(&lock)?;
    assert!(!is_lock_held(temporary.path())?);
    assert!(!lock.exists());
    let target = temporary.path().join("target");
    put(&target, b"unchanged", 0o600)?;
    symlink(&target, &lock)?;
    code(
        SessionStore::open(temporary.path()),
        "state_lock_unavailable",
    );
    code(is_lock_held(temporary.path()), "state_lock_unavailable");
    assert_eq!(fs::read(&target)?, b"unchanged");
    let directory_link = temporary.path().join("directory-link");
    symlink(temporary.path(), &directory_link)?;
    code(
        SessionStore::open(&directory_link),
        "state_directory_not_private",
    );
    Ok(())
}

#[test]
fn pending_marker_is_fail_closed_even_if_dangling() -> TestResult {
    let temporary = tempfile::tempdir()?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let store = SessionStore::open(temporary.path())?;
    store.write(&fixture())?;
    let prior = fs::read(temporary.path().join("state.json"))?;
    let pending = temporary.path().join("state.pending");
    put(&pending, b"update-in-progress\n", 0o600)?;
    code(store.read(), "state_update_unknown");
    code(store.write(&fixture()), "state_write_failed");
    assert_eq!(fs::read(temporary.path().join("state.json"))?, prior);
    fs::remove_file(&pending)?;
    symlink(temporary.path().join("absent"), &pending)?;
    code(store.read(), "state_update_unknown");
    code(store.write(&fixture()), "state_write_failed");
    assert!(!temporary.path().join("absent").exists());
    Ok(())
}

#[test]
fn state_permissions_symlink_and_nonregular_refusals() -> TestResult {
    let temporary = tempfile::tempdir()?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let store = SessionStore::open(temporary.path())?;
    let state = temporary.path().join("state.json");
    put(&state, b"{}", 0o644)?;
    code(store.read(), "state_not_private");
    fs::remove_file(&state)?;
    fs::create_dir(&state)?;
    code(store.read(), "state_not_private");
    fs::remove_dir(&state)?;
    nix::unistd::mkfifo(
        &state,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )?;
    code(store.read(), "state_not_private");
    fs::remove_file(&state)?;
    let target = temporary.path().join("target");
    put(&target, b"{}", 0o600)?;
    symlink(&target, &state)?;
    code(store.read(), "state_unreadable");
    code(store.write(&fixture()), "state_not_private");
    assert_eq!(fs::read(&target)?, b"{}");
    // The refusal precedes marker creation.
    assert!(!temporary.path().join("state.pending").exists());
    code(store.read(), "state_unreadable");
    Ok(())
}

#[test]
fn exact_frame_capacity_includes_the_final_newline() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let store = SessionStore::open(temporary.path().join("state"))?;
    let mut state = fixture();
    state.pending_interactive = vec![InteractiveQueueItem {
        id: "i".into(),
        prompt: "x".into(),
        ..InteractiveQueueItem::default()
    }]
    .into();
    let initial = to_go_json_pretty(&state)?.len() + 1;
    state.pending_interactive[0].prompt = "x".repeat(MAX_FRAME_BYTES - initial + 1);
    store.write(&state)?;
    assert_eq!(
        fs::metadata(store.state_dir().join("state.json"))?.len(),
        MAX_FRAME_BYTES as u64
    );
    assert_eq!(store.read()?, Some(state.clone()));
    state.pending_interactive[0].prompt.push('x');
    code(store.write(&state), "state_capacity_exceeded");
    assert!(!store.state_dir().join("state.pending").exists());
    assert_eq!(
        fs::metadata(store.state_dir().join("state.json"))?.len(),
        MAX_FRAME_BYTES as u64
    );
    Ok(())
}

#[test]
fn capacity_checks_precede_marker_and_bound_reads() -> TestResult {
    let temporary = tempfile::tempdir()?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let store = SessionStore::open(temporary.path())?;
    store.write(&fixture())?;
    let prior = fs::read(temporary.path().join("state.json"))?;
    let mut oversized = fixture();
    oversized.pending_interactive = vec![InteractiveQueueItem {
        id: "queued".into(),
        prompt: "&".repeat(16_384),
        ..InteractiveQueueItem::default()
    }]
    .into();
    code(store.write(&oversized), "state_capacity_exceeded");
    assert!(!temporary.path().join("state.pending").exists());
    assert_eq!(fs::read(temporary.path().join("state.json"))?, prior);
    put(
        &temporary.path().join("state.json"),
        &vec![b' '; MAX_FRAME_BYTES + 1],
        0o600,
    )?;
    code(store.read(), "state_capacity_exceeded");
    Ok(())
}

#[test]
fn corruption_sequence_digests_and_security_latch() -> TestResult {
    let temporary = tempfile::tempdir()?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let store = SessionStore::open(temporary.path())?;
    for invalid in [b"{".as_slice(), b"{}", b"null", b"{}\n{}"] {
        put(&temporary.path().join("state.json"), invalid, 0o600)?;
        code(store.read(), "state_corrupt");
    }
    let base = fixture();
    let mut cases = Vec::new();
    let mut changed = base.clone();
    changed.version = 5;
    cases.push(changed);
    let mut changed = base.clone();
    changed.epoch = 0;
    cases.push(changed);
    let mut changed = base.clone();
    changed.fence = None;
    cases.push(changed);
    let mut changed = base.clone();
    changed.sequence += 1;
    cases.push(changed);
    let mut changed = base.clone();
    changed.records[0].sequence = 0;
    cases.push(changed);
    let mut changed = base.clone();
    changed.records[0].digest = "00".repeat(32);
    cases.push(changed);
    let mut changed = base.clone();
    changed.records[0].notice.prompt.push('!');
    cases.push(changed);
    let mut changed = base.clone();
    changed.input_state = Some(WireInputState::SecurityStop);
    cases.push(changed);
    let mut changed = base.clone();
    changed.records = vec![base.records[0].clone(); MAX_RECORDS + 1].into();
    cases.push(changed);
    let mut changed = base.clone();
    let mut next = base.records[0].clone();
    next.sequence += 1;
    changed.sequence = next.sequence;
    changed.records.make_mut().push(next);
    cases.push(changed);
    for state in cases {
        code(validate_state(&state), "state_corrupt");
        put(
            &temporary.path().join("state.json"),
            to_go_json_pretty(&state)?.as_bytes(),
            0o600,
        )?;
        code(store.read(), "state_corrupt");
    }
    let mut latched = base.clone();
    latched.input_state = Some(WireInputState::SecurityStop);
    latched.security_stopped = true;
    validate_state(&latched)?;
    // The latch may remain set after input moves back to unknown (Go semantics).
    latched.input_state = Some(WireInputState::Unknown);
    validate_state(&latched)?;
    let mut compacted = base;
    let mut next = compacted.records[0].clone();
    next.sequence += 1;
    next.notice.id = "n-2".into();
    next.digest = digest_notice_mode("", &next.notice, &compacted.selection);
    compacted.sequence = next.sequence;
    compacted.records.make_mut().push(next);
    validate_state(&compacted)?;
    compacted.records[1].sequence += 1;
    compacted.sequence += 1;
    code(validate_state(&compacted), "state_corrupt");
    compacted.records[0].sequence = u64::MAX;
    compacted.records[1].sequence = 0;
    compacted.sequence = 0;
    code(validate_state(&compacted), "state_corrupt");
    Ok(())
}

#[test]
fn config_selection_and_freeze_ledger_are_private_atomic() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path().join("home");
    assert_eq!(load_global_config(&home)?, default_global_config());
    save_global_config(&home, &default_global_config())?;
    assert_eq!(load_global_config(&home)?, default_global_config());
    put(
        &home.join("config.json"),
        br#"{"features":{"external_prompt":false}}"#,
        0o600,
    )?;
    let config = load_global_config(&home)?;
    assert!(!config.features.external_prompt);
    assert!(config.features.reminders);
    assert_eq!(config.features.interactive_detach_key, "ctrl-] d");
    let mut invalid = default_global_config();
    invalid.features.interactive_scrollback_lines = 99;
    code(save_global_config(&home, &invalid), "invalid_feature_value");
    let selection = fixture().selection;
    write_selection_env(&home, &selection)?;
    assert_eq!(
        fs::read_to_string(home.join("selection.env"))?,
        "HALIGWARD_VENDOR=\"fixture\"\nHALIGWARD_MODEL=\"tiny\"\nHALIGWARD_REASONING=\"low\"\nARCHON_VENDOR=\"fixture\"\nARCHON_MODEL=\"tiny\"\nARCHON_REASONING=\"low\"\n"
    );
    code(
        write_selection_env(
            &home,
            &Selection {
                model: "$(touch BAD)".into(),
                ..selection
            },
        ),
        "invalid_model_selection",
    );
    let ledger = vec![StandaloneTmuxFreezeRecord {
        session: "s".into(),
        pane_pid: 123,
        pids: vec![124, 125].into(),
        frozen_at: "2026-12-04T12:34:56Z".into(),
        reason: "test <>&".into(),
    }]
    .into();
    save_frozen_tmux(&home, &ledger)?;
    assert_eq!(load_frozen_tmux(&home)?, ledger);
    for name in ["config.json", "selection.env", "frozen-tmux.json"] {
        assert_eq!(
            fs::metadata(home.join(name))?.permissions().mode() & 0o777,
            0o600
        );
    }
    remove_frozen_tmux(&home)?;
    assert!(load_frozen_tmux(&home)?.is_empty());
    Ok(())
}

#[test]
fn paths_home_precedence_and_shared_socket_fallback() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path();
    let environment = |key: &str| match key {
        "HOME" => Some(home.as_os_str().to_owned()),
        _ => None,
    };
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".haligward/sanctuary")
    );
    fs::create_dir_all(home.join(".archon/sanctuary"))?;
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".archon/sanctuary")
    );
    fs::create_dir_all(home.join(".haligward/sanctuary"))?;
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".haligward/sanctuary")
    );
    for (first, rest) in [
        ("HALIGWARD_SANCTUARY_HOME", "ARCHON_SANCTUARY_HOME"),
        ("ARCHON_SANCTUARY_HOME", "CURATOR_SESSION_HOST_HOME"),
        ("CURATOR_SESSION_HOST_HOME", "HOME"),
    ] {
        assert_eq!(
            default_home_dir_with(
                |key| {
                    if key == first {
                        Some(home.join("winner").into_os_string())
                    } else if key == rest {
                        Some(home.join("loser").into_os_string())
                    } else {
                        None
                    }
                },
                home
            ),
            home.join("winner")
        );
    }
    let state_override = home.join("override");
    let paths = resolve_session_paths(Some(home), "s", Some(&state_override), None, None)?;
    assert_eq!(paths.state_dir, state_override);
    assert_eq!(paths.host_socket, home.join("sessions/s/host.sock"));
    assert_eq!(paths.runner_socket, home.join("sessions/s/runner.sock"));
    let shared = home.join("shared");
    fs::create_dir_all(shared.join("s"))?;
    put(&shared.join("s/host.sock"), b"", 0o600)?;
    assert_eq!(
        resolve_existing_host_socket_in(Some(home), "s", &shared)?,
        shared.join("s/host.sock")
    );
    fs::create_dir_all(paths.host_socket.parent().ok_or("parent missing")?)?;
    put(&paths.host_socket, b"", 0o600)?;
    assert_eq!(
        resolve_existing_host_socket_in(Some(home), "s", &shared)?,
        paths.host_socket
    );
    code(
        resolve_session_paths(Some(home), "../escape", None, None, None),
        "invalid_execution",
    );
    code(
        validate_socket_path(Path::new("relative.sock")),
        "invalid_socket_path",
    );
    code(
        validate_socket_path(&home.join("x".repeat(101))),
        "invalid_socket_path",
    );
    assert_eq!(
        shared_run_socket_path("s")?,
        Some(Path::new("/opt/haligward/run/s/host.sock").to_owned())
    );
    Ok(())
}

// Claim: a neutral deployment with zero HALIGWARD_*/ARCHON_* variables resolves
// its home from CURATOR_SESSION_HOST_HOME, ignores blank values, and never
// touches the filesystem when the override is set. Limit: pure resolution only.
#[test]
fn curator_session_host_home_override_needs_no_legacy_env() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path();
    let neutral = home.join("neutral-home");
    let environment = |key: &str| match key {
        "HOME" => Some(home.as_os_str().to_owned()),
        "CURATOR_SESSION_HOST_HOME" => Some(neutral.as_os_str().to_owned()),
        _ => None,
    };
    assert_eq!(default_home_dir_with(environment, home), neutral);
    // Positive control for the rejection below: only the blank value differs.
    let blank = |key: &str| match key {
        "HOME" => Some(home.as_os_str().to_owned()),
        "CURATOR_SESSION_HOST_HOME" => Some("   ".into()),
        _ => None,
    };
    assert_eq!(
        default_home_dir_with(blank, home),
        home.join(".haligward/sanctuary")
    );
    assert!(!neutral.exists(), "resolution must not create directories");
    // Session paths derive from the neutral home through the same resolver.
    let paths = resolve_session_paths(Some(&neutral), "s", None, None, None)?;
    assert_eq!(paths.host_socket, neutral.join("sessions/s/host.sock"));
    Ok(())
}

// Claim: an existing ~/.curator/session-host is picked up with zero env vars
// when no legacy directory exists, and yields to ~/.archon/sanctuary and then
// ~/.haligward/sanctuary when those exist. Limit: directory existence only.
#[test]
fn curator_session_host_fallback_yields_to_legacy_homes() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let home = temporary.path();
    let environment = |key: &str| match key {
        "HOME" => Some(home.as_os_str().to_owned()),
        _ => None,
    };
    // Nothing exists: historical default is unchanged.
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".haligward/sanctuary")
    );
    fs::create_dir_all(home.join(".curator/session-host"))?;
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".curator/session-host")
    );
    // A bare ~/.curator (no session-host subdirectory) must not trigger it.
    let bare = tempfile::tempdir()?;
    fs::create_dir_all(bare.path().join(".curator"))?;
    let bare_env = |key: &str| match key {
        "HOME" => Some(bare.path().as_os_str().to_owned()),
        _ => None,
    };
    assert_eq!(
        default_home_dir_with(bare_env, bare.path()),
        bare.path().join(".haligward/sanctuary")
    );
    fs::create_dir_all(home.join(".archon/sanctuary"))?;
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".archon/sanctuary")
    );
    fs::create_dir_all(home.join(".haligward/sanctuary"))?;
    assert_eq!(
        default_home_dir_with(environment, home),
        home.join(".haligward/sanctuary")
    );
    // An explicit env override still beats every existing directory.
    let explicit = |key: &str| match key {
        "HOME" => Some(home.as_os_str().to_owned()),
        "CURATOR_SESSION_HOST_HOME" => Some(home.join("explicit").into_os_string()),
        _ => None,
    };
    assert_eq!(default_home_dir_with(explicit, home), home.join("explicit"));
    Ok(())
}

#[test]
fn reject_inconsistent_protocol_and_metadata() -> TestResult {
    let base = fixture();
    let raw = GoRawJson::new("{}".into())?;
    for version in 1..=3 {
        let mut state = base.clone();
        if version == 3 {
            state.notice_mode = "work-reference".into();
            state.protocol = Some(ProtocolState::default());
        }
        if version == 2 {
            state.admission = Some(raw.clone());
        }
        state.version = version;
        state.notification = Some(raw.clone());
        code(validate_state(&state), "state_corrupt");
    }
    let mut state = base.clone();
    state.version = 4;
    state.notice_mode = "work-reference".into();
    state.protocol = Some(ProtocolState::default());
    code(validate_state(&state), "state_corrupt");
    let mut state = base.clone();
    state.debug = Some(raw.clone());
    code(validate_state(&state), "state_corrupt");
    let mut state = base.clone();
    state.version = 2;
    state.admission = Some(raw);
    code(validate_state(&state), "state_corrupt");
    for field in 0..5 {
        let mut state = base.clone();
        match field {
            0 => state.records[0].native_accepted = true,
            1 => state.records[0].native_session = "s".into(),
            2 => state.records[0].native_turn = "t".into(),
            3 => state.records[0].native_receipt = "r".into(),
            _ => state.records[0].outcome = "completed".into(),
        }
        code(validate_state(&state), "state_corrupt");
    }
    let action = WireAction {
        sequence: 130,
        key: "key".into(),
        data: b"abc".to_vec().into(),
        digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        ..WireAction::default()
    };
    let mut valid = base;
    valid.protocol = Some(ProtocolState {
        wire_sequence: 130,
        pending: vec![action.clone()].into(),
        ..ProtocolState::default()
    });
    validate_state(&valid)?;
    for field in 0..4 {
        let mut state = valid.clone();
        let p = state.protocol.as_mut().ok_or("missing protocol")?;
        match field {
            0 => p.pending[0].digest = "bad".into(),
            1 => p.pending[0].data = Vec::new().into(),
            2 => p.pending[0].sequence -= 1,
            _ => {
                p.wire_sequence += 1;
                let mut other = action.clone();
                other.sequence += 1;
                p.pending.make_mut().push(other);
            }
        }
        code(validate_state(&state), "state_corrupt");
    }
    Ok(())
}

#[test]
fn home_permissions_and_config_normalization() -> TestResult {
    let home = tempfile::tempdir()?;
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755))?;
    put(&home.path().join("config.json"), br#"{"default_access":" LoCaL ","max_access":" REMOTE ","features":{"interactive_backend":" TMUX ","interactive_scroll_mode":" Passthrough ","interactive_detach_key":" CTRL-B  CTRL-Q "}}"#, 0o644)?;
    let config = load_global_config(home.path())?;
    assert_eq!(
        config.features.interactive_backend,
        Some(WireInteractiveBackend::Tmux)
    );
    assert_eq!(
        config.features.interactive_scroll_mode,
        Some(WireScrollMode::Passthrough)
    );
    assert_eq!(config.features.interactive_detach_key, "ctrl-b ctrl-q");
    save_global_config(home.path(), &config)?;
    let mut invalid = config;
    invalid.features.interactive_detach_key = "ctrl-?".into();
    code(
        save_global_config(home.path(), &invalid),
        "invalid_detach_key",
    );
    put(
        &home.path().join("config.json"),
        br#"{"default_access":"bad"}"#,
        0o644,
    )?;
    code(load_global_config(home.path()), "unsupported_access_mode");
    put(&home.path().join("frozen-tmux.json"), b"[]", 0o644)?;
    let ledger = load_frozen_tmux(home.path())?;
    save_frozen_tmux(home.path(), &ledger)?;
    remove_frozen_tmux(home.path())?;
    Ok(())
}

#[test]
fn refused_state_destination_leaves_no_marker() -> TestResult {
    let home = tempfile::tempdir()?;
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700))?;
    let store = SessionStore::open(home.path())?;
    put(&home.path().join("state.json"), b"{}", 0o644)?;
    code(store.write(&fixture()), "state_not_private");
    assert!(!home.path().join("state.pending").exists());
    Ok(())
}

// Claim: a legacy compat symlinked Sanctuary home (~/.archon/sanctuary ->
// ~/.curator/session-host, 0700, owned by current euid) succeeds for config
// and frozen-tmux persistence/removal (including chained hops) without
// state_sync_unknown, while non-private targets, dangling/cyclic links, and
// leaf file symlinks inside the target fail closed.
#[test]
fn symlinked_home_resolves_fail_closed_and_protects_leaf_files() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let target = root.join(".curator/session-host");
    fs::create_dir_all(&target)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
    let archon_parent = root.join(".archon");
    fs::create_dir_all(&archon_parent)?;
    let link = archon_parent.join("sanctuary");
    std::os::unix::fs::symlink(&target, &link)?;

    // Chained 2-hop symlink also resolves safely when all hops/target are private.
    let chain = root.join("chain-link");
    std::os::unix::fs::symlink(&link, &chain)?;

    // Positive: config + frozen-tmux round-trip and removal through symlinked home.
    save_global_config(&link, &default_global_config())?;
    assert_eq!(load_global_config(&chain)?, default_global_config());
    let ledger: GoSlice<StandaloneTmuxFreezeRecord> = vec![StandaloneTmuxFreezeRecord {
        session: "standalone".into(),
        pane_pid: 4242,
        pids: vec![4242, 4243].into(),
        frozen_at: "2026-12-05T13:00:00Z".into(),
        reason: "vpn".into(),
    }]
    .into();
    save_frozen_tmux(&link, &ledger)?;
    assert_eq!(load_frozen_tmux(&chain)?, ledger);
    assert_eq!(
        fs::symlink_metadata(target.join("frozen-tmux.json"))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    remove_frozen_tmux(&link)?;
    assert!(load_frozen_tmux(&link)?.is_empty());
    assert!(!target.join("frozen-tmux.json").exists());

    // Negative: leaf symlink inside valid 0700 symlinked home is refused on load/save/remove.
    let decoy = root.join("decoy.json");
    fs::write(&decoy, b"[]")?;
    std::os::unix::fs::symlink(&decoy, target.join("frozen-tmux.json"))?;
    code(load_frozen_tmux(&link), "state_not_private");
    code(save_frozen_tmux(&link, &ledger), "state_not_private");
    code(remove_frozen_tmux(&link), "state_not_private");
    assert!(decoy.exists(), "leaf symlink target must never be unlinked");
    fs::remove_file(target.join("frozen-tmux.json"))?;

    // Negative: symlinked home whose target is not 0700 fails closed, including
    // when invoked with a trailing slash (`link/`).
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    let link_with_slash = std::path::PathBuf::from(format!("{}/", link.display()));
    code(save_frozen_tmux(&link, &ledger), "state_directory_not_private");
    code(save_frozen_tmux(&link_with_slash, &ledger), "state_directory_not_private");
    code(load_frozen_tmux(&link), "state_directory_not_private");
    code(load_frozen_tmux(&link_with_slash), "state_directory_not_private");
    code(remove_frozen_tmux(&link), "state_directory_not_private");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;

    // Positive: relative symlink target (`../.curator/session-host`) and 8-hop chain succeed.
    let rel_link = archon_parent.join("rel-sanctuary");
    std::os::unix::fs::symlink(Path::new("../.curator/session-host"), &rel_link)?;
    save_frozen_tmux(&rel_link, &ledger)?;
    assert_eq!(load_frozen_tmux(&rel_link)?, ledger);
    remove_frozen_tmux(&rel_link)?;

    let mut hop = target.clone();
    for i in 1..=8 {
        let next = root.join(format!("hop-{i}"));
        std::os::unix::fs::symlink(&hop, &next)?;
        hop = next;
    }
    save_frozen_tmux(&hop, &ledger)?;
    remove_frozen_tmux(&hop)?;
    // Negative: 9-hop symlink chain exceeds MAX_SYMLINK_HOPS and fails closed.
    let hop9 = root.join("hop-9");
    std::os::unix::fs::symlink(&hop, &hop9)?;
    code(save_frozen_tmux(&hop9, &ledger), "state_directory_not_private");

    // Negative: dangling symlink and cyclic symlink loop fail closed.
    let dangling = root.join("dangling");
    std::os::unix::fs::symlink(root.join("does-not-exist"), &dangling)?;
    code(save_frozen_tmux(&dangling, &ledger), "state_directory_not_private");
    let loop_a = root.join("loop-a");
    let loop_b = root.join("loop-b");
    std::os::unix::fs::symlink(&loop_b, &loop_a)?;
    std::os::unix::fs::symlink(&loop_a, &loop_b)?;
    code(save_frozen_tmux(&loop_a, &ledger), "state_directory_not_private");
    Ok(())
}
