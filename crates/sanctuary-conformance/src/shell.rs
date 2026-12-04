use anyhow::{Result, ensure};
use sanctuary_store::{SessionStore, is_lock_held};
use sanctuary_wire::*;
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

pub fn temporary() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new().prefix("scf-").tempdir_in("/tmp")
}
pub fn fixture() -> State {
    let selection = Selection {
        vendor: "fixture".into(),
        model: "tiny".into(),
        reasoning: "low".into(),
    };
    let notice = Notice {
        id: "n-1".into(),
        reference: "ref".into(),
        prompt: "<>& 🦀\u{2028}\u{2029}".into(),
        ..Default::default()
    };
    State {
        version: 1,
        execution: "fixture".into(),
        runner_instance: "runner-1".into(),
        adapter: "json-fixture".into(),
        epoch: 1,
        sequence: 1,
        fence: Some(WireFence::Open),
        input_state: Some(WireInputState::Idle),
        records: vec![Record {
            digest: digest_notice_mode("", &notice, &selection),
            notice,
            sequence: 1,
            state: WireRecordState::Applied,
            ..Default::default()
        }]
        .into(),
        selection,
        ..Default::default()
    }
}
pub fn wire_parity() -> Result<()> {
    // Independent expected digests captured by the Go oracle in
    // sanctuary-store/tests/go_reference.rs, not calculated by the DUT.
    let selection = Selection {
        vendor: "fixture".into(),
        model: "tiny".into(),
        reasoning: "low".into(),
    };
    for (id, reference, prompt, urgent, interrupt, mode, expected) in [
        (
            "plain",
            "board/story",
            "",
            false,
            false,
            "",
            "9845142455a4dfbc47f267886f937010a7868ddfca53c39a126904b0891dd636",
        ),
        (
            "html",
            "",
            "<>&",
            false,
            false,
            "synthetic",
            "d835a536b6d932243943cda94359543e37e6b997761dd30c06b61f000afdb8a6",
        ),
        (
            "urgent",
            "ref",
            "<>&",
            true,
            false,
            "",
            "e6a6431c9731e5203f3b10a28d3ef6dc606cdf32f1370204dc98d2feb4af16a0",
        ),
        (
            "interrupt",
            "ref",
            "",
            false,
            true,
            "synthetic",
            "481a904dce2a26dfa405411f3829aa090c7fe6d0397fbbb429c91ac74465f736",
        ),
        (
            "both",
            "",
            "<>& 🦀\u{2028}\u{2029}",
            true,
            true,
            "",
            "bc918efd67b5cffbeadbe83b18ab89fb7094c29d1a2623e91cd2e1d849379110",
        ),
        (
            "controls",
            "quote\"\\\u{8}\u{c}\n\r\t\u{1}\u{1f}",
            "\\u003c",
            false,
            false,
            "",
            "b7fd0a1f18b8800dbf18440069aaea9db0a11d1e1792bc93f93ccdcaefceefcf",
        ),
        (
            "work",
            "<>&",
            "λ\u{2028}\u{2029}",
            true,
            true,
            "work-reference",
            "9cea3de47590f9d9b2ed18a3d8e2d8da8aa40358b2ab93fd9b47c366b502a861",
        ),
    ] {
        let notice = Notice {
            id: id.into(),
            reference: reference.into(),
            prompt: prompt.into(),
            urgent,
            interrupt,
        };
        ensure!(
            digest_notice_mode(mode, &notice, &selection) == expected,
            "Go digest mismatch: {id}"
        );
    }
    // Go's concrete State zero struct: mandatory fields, null slices, empty
    // string enums, omission of additive optional fields, and field order.
    const GO_ZERO_STATE: &str = r#"{"version":0,"execution":"","runner_instance":"","adapter":"","selection":{"vendor":"","model":"","reasoning":""},"epoch":0,"sequence":0,"fence":"","records":null,"stop_requested":false,"input_state":"","security_stopped":false}"#;
    let zero: State = serde_json::from_str(GO_ZERO_STATE)?;
    ensure!(
        to_go_json(&zero)? == GO_ZERO_STATE,
        "Go state schema mismatch"
    );
    let mut state = fixture();
    state.goal = Some(GoalStatus::default());
    state.wake_hooks = vec![WakeHook {
        id: "hook".into(),
        events: vec!["goal_step".into()].into(),
        ..Default::default()
    }]
    .into();
    state.reminders = vec![Reminder {
        id: "reminder".into(),
        trigger_event: "goal_step".into(),
        enabled: true,
        ..Default::default()
    }]
    .into();
    let encoded = to_go_json(&state)?;
    ensure!(
        encoded.contains("\\u003c\\u003e\\u0026") && encoded.contains(GO_ZERO_TIME),
        "Go HTML/time encoding mismatch"
    );
    let decoded: State = serde_json::from_str(&encoded)?;
    ensure!(
        to_go_json(&decoded)? == encoded,
        "state schema round trip changed"
    );
    Ok(())
}
pub fn store_durability() -> Result<()> {
    let temp = temporary()?;
    let dir = temp.path().join("state");
    let store = SessionStore::open(&dir)?;
    ensure!(
        fs::metadata(&dir)?.permissions().mode() & 0o777 == 0o700,
        "state dir mode"
    );
    ensure!(
        fs::metadata(dir.join("host.lock"))?.permissions().mode() & 0o777 == 0o600,
        "lock mode"
    );
    ensure!(is_lock_held(&dir)?, "flock not held");
    ensure!(
        SessionStore::open(&dir).err().map(|e| e.as_code()) == Some("host_already_active"),
        "concurrent flock admitted"
    );
    let mut state = fixture();
    store.write(&state)?;
    ensure!(
        !dir.join("state.pending").exists(),
        "commit left pending marker"
    );
    ensure!(
        fs::metadata(dir.join("state.json"))?.permissions().mode() & 0o777 == 0o600,
        "state mode"
    );
    let before = fs::read(dir.join("state.json"))?;
    state.records[0].digest = "corrupt".into();
    ensure!(store.write(&state).is_err(), "corrupt state committed");
    ensure!(
        fs::read(dir.join("state.json"))? == before,
        "failed commit replaced durable state"
    );
    drop(store);
    let store = SessionStore::open(&dir)?;
    ensure!(store.read()? == Some(fixture()), "durable reopen mismatch");
    let mut pending = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("state.pending"))?;
    pending.write_all(b"update-in-progress\n")?;
    pending.sync_all()?;
    ensure!(
        store.read().err().map(|e| e.as_code()) == Some("state_update_unknown"),
        "pending marker did not fail closed"
    );
    drop(store);
    let public = temp.path().join("public");
    fs::create_dir(&public)?;
    fs::set_permissions(&public, fs::Permissions::from_mode(0o755))?;
    ensure!(
        SessionStore::open(&public).err().map(|e| e.as_code())
            == Some("state_directory_not_private"),
        "public state directory admitted"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn shell_v01() -> anyhow::Result<()> {
        super::wire_parity()
    }
    #[test]
    fn shell_v02() -> anyhow::Result<()> {
        super::store_durability()
    }
}
