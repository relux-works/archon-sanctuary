use sanctuary_core::types;
use sanctuary_wire::*;
use serde::{Serialize, de::DeserializeOwned};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn round_trip<T: Serialize + DeserializeOwned>(json: &str) -> TestResult {
    let value: T = serde_json::from_str(json)?;
    assert_eq!(to_go_json(&value)?, json);
    Ok(())
}

#[test]
fn constants_and_closed_enums() -> TestResult {
    assert_eq!(
        (MAX_FRAME_BYTES, MAX_NOTICE_PAYLOAD, MAX_RECORDS),
        (65_536, 32_768, 32)
    );
    assert_eq!(
        (
            MAX_SOCKET_PATH_BYTES,
            MAX_CONCURRENT_RPC,
            MAX_WAIT_SUBSCRIBERS
        ),
        (100, 32, 16)
    );
    assert_eq!(
        (RUNNER_PROTOCOL_VERSION, RUNNER_WRITE_RECEIPT_VERSION),
        (4, 1)
    );
    assert_eq!(
        (
            RUNNER_MAX_OUTPUT,
            RUNNER_MAX_WRITE,
            MAX_RUNTIME_PROVIDER_RESPONSE
        ),
        (69_633, 32_768, 262_144)
    );
    assert_eq!(ControlOp::ALL.len(), 26);
    let expected = [
        "status",
        "observe",
        "enqueue",
        "hold",
        "release",
        "stop",
        "goal.set",
        "goal.clear",
        "goal.status",
        "goal.advance",
        "switch_mode",
        "wait",
        "attach",
        "hook.add",
        "hook.list",
        "hook.remove",
        "hook.clear",
        "reminder.add",
        "reminder.list",
        "reminder.remove",
        "reminder.clear",
        "model.set",
        "model.revert",
        "model.status",
        "freeze",
        "unfreeze",
    ];
    for (op, expected) in ControlOp::ALL.iter().zip(expected) {
        assert_eq!(op.as_str(), expected);
        assert_eq!(expected.parse::<ControlOp>()?, *op);
        assert_eq!(
            serde_json::from_str::<ControlOp>(&format!("\"{expected}\""))?,
            *op
        );
    }
    assert!(serde_json::from_str::<ControlOp>("\"debug\"").is_err());
    assert!(serde_json::from_str::<WireInputState>("\"security_stop\"").is_err());
    assert_eq!(
        to_go_json(&WireInputState::SecurityStop)?,
        "\"security-stop\""
    );
    assert_eq!(
        "supervisor_required".parse::<WakeEvent>()?,
        WakeEvent::InterventionNeeded
    );
    assert_eq!(WakeEvent::ALL.len(), 7);
    for event in WakeEvent::ALL {
        assert_eq!(WakeEvent::try_from(event.core_mask())?, *event);
    }
    assert_eq!(
        WakeEvent::try_from(types::WAKE_ALL_MASK)?,
        WakeEvent::Wildcard
    );
    for value in WireFence::ALL {
        assert_eq!(WireFence::from(types::Fence::from(*value)), *value);
    }
    for value in WireInputState::ALL {
        assert_eq!(
            WireInputState::from(types::InputState::from(*value)),
            *value
        );
    }
    for value in WireRecordState::ALL {
        assert_eq!(
            WireRecordState::from(types::RecordState::from(*value)),
            *value
        );
    }
    for value in WireAccessMode::ALL {
        assert_eq!(
            WireAccessMode::from(types::AccessMode::from(*value)),
            *value
        );
    }
    for value in WireGoalState::ALL {
        assert_eq!(WireGoalState::from(types::GoalState::from(*value)), *value);
    }
    for error in [
        types::CoreError::SequenceExhausted,
        types::CoreError::InvalidCompaction,
        types::CoreError::TimestampOverflow,
        types::CoreError::InvalidGoalSpec,
    ] {
        assert_eq!(RefusalCode::from(error).as_code(), error.as_code());
    }
    Ok(())
}

#[test]
fn notice_validation_utf8_and_byte_bounds() -> TestResult {
    let mut notice = Notice {
        id: "A._:/@+-9".into(),
        prompt: "🦀".repeat(8192),
        ..Notice::default()
    };
    validate_notice(&notice)?;
    notice.reference = "x".into();
    assert_eq!(validate_notice(&notice), Err(NoticeError::InvalidNotice));
    notice.prompt = "\0".into();
    assert!(validate_notice(&notice).is_err());
    notice.prompt.clear();
    notice.reference.clear();
    assert!(validate_notice(&notice).is_err());
    notice.prompt = "\n\t<>&".into();
    for id in ["", "has space", "x\n", "😈", "$(id)"] {
        notice.id = id.into();
        assert!(validate_notice(&notice).is_err());
    }
    notice.id = "x".repeat(129);
    assert!(validate_notice(&notice).is_err());
    assert!(serde_json::from_slice::<Notice>(b"{\"id\":\"a\",\"prompt\":\"\xff\"}").is_err());
    assert!(serde_json::from_str::<Notice>(r#"{"id":"a","prompt":"\ud800"}"#).is_err());
    Ok(())
}

#[test]
fn go_zero_structs_nil_slices_and_base64() -> TestResult {
    round_trip::<Request>(
        r#"{"op":"status","execution":"","epoch":0,"notice":{"id":"","reference":""}}"#,
    )?;
    round_trip::<RunnerPlan>(r#"{"binary":"/bin/cat","args":null,"cwd":"/tmp","env":[]}"#)?;
    round_trip::<AttachFrame>(r#"{"kind":"input","data":"AP9hCg=="}"#)?;
    round_trip::<WireAction>(r#"{"sequence":1,"key":"k","input_id":"","data":null,"digest":""}"#)?;
    let bytes: GoBytes = serde_json::from_str(r#""YQ==\r\n""#)?;
    assert_eq!(&*bytes, b"a");
    assert!(serde_json::from_str::<GoBytes>(r#""%%%""#).is_err());
    assert_eq!(
        &*serde_json::from_str::<GoBytes>("[0,255,3]")?,
        &[0, 255, 3]
    );
    assert!(serde_json::from_str::<GoBytes>("[256]").is_err());
    round_trip::<DriverView>(
        r#"{"InputID":"i","Activity":"security-stop","NativeSession":"s","CurrentTurn":"t"}"#,
    )?;
    round_trip::<DriverAttention>(
        r#"{"Kind":"authority-required","Key":"k","Class":"c","OwnerOnly":true}"#,
    )?;
    round_trip::<DriverUsage>(
        r#"{"InputTokens":1,"OutputTokens":2,"CacheReadTokens":3,"NativeSession":"s","NativeTurn":"t"}"#,
    )?;
    Ok(())
}

#[test]
fn strict_inbound_including_nested_objects() -> TestResult {
    assert!(serde_json::from_str::<Request>("{}").is_err());
    for json in [
        r#"{"op":"status","surprise":1}"#,
        r#"{"op":"enqueue","notice":{"id":"n","prompt":"p","surprise":1}}"#,
        r#"{"op":"goal.set","goal":{"steps":[{"objective":"o","surprise":1}]}}"#,
        r#"{"op":"hook.add","hook":{"surprise":1}}"#,
        r#"{"op":"reminder.add","reminder":{"surprise":1}}"#,
        r#"{"op":"model.set","model_ctrl":{"surprise":1}}"#,
    ] {
        assert!(serde_json::from_str::<Request>(json).is_err(), "{json}");
    }
    let request: Request =
        serde_json::from_str(r#"{"op":"enqueue","notice":{"id":"n","prompt":"p"}}"#)?;
    assert_eq!(request.notice.prompt, "p");
    assert!(serde_json::from_str::<WaitAck>(r#"{"delivery_id":"d","extra":1}"#).is_err());
    assert!(serde_json::from_str::<AttachFrame>(r#"{"kind":"input","extra":1}"#).is_err());
    assert!(
        serde_json::from_str::<LaunchSpec>(r#"{"version":"launch-spec/v1","extra":1}"#).is_err()
    );
    assert!(
        serde_json::from_str::<RuntimeSnapshot>(r#"{"version":"seat-runtime/v1","extra":1}"#)
            .is_err()
    );
    let response: Response = serde_json::from_str(r#"{"code":"future","future_field":42}"#)?;
    assert_eq!(response.code, "future");
    let state = serde_json::to_value(State::default())?;
    let mut future = state.clone();
    future["future_field"] = true.into();
    future["selection"]["future_field"] = true.into();
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<State>(future)?)?,
        state
    );
    Ok(())
}

#[test]
fn goal_timestamps_include_go_zero_time() -> TestResult {
    let omitted: GoalStatus = serde_json::from_str(r#"{"state":"inactive"}"#)?;
    assert_eq!(omitted.idle_since, GO_ZERO_TIME);
    assert_eq!(omitted.last_nudge_at, GO_ZERO_TIME);
    let zero: GoalStatus = serde_json::from_str(
        r#"{"state":"inactive","idle_since":"0001-01-01T00:00:00Z","last_nudge_at":"0001-01-01T00:00:00Z"}"#,
    )?;
    assert_eq!(zero, omitted);
    assert!(to_go_json(&GoalStatus::default())?.contains(GO_ZERO_TIME));
    let timestamp = "2026-12-04T10:11:12.123456789+03:00";
    let goal = GoalStatus {
        idle_since: timestamp.into(),
        ..omitted
    };
    assert_eq!(
        serde_json::from_str::<GoalStatus>(&to_go_json(&goal)?)?,
        goal
    );
    Ok(())
}

#[test]
fn html_escape_preserves_literal_backslash_u() -> TestResult {
    assert_eq!(
        to_go_json(&"<>&\u{2028}\u{2029}\\u003c")?,
        r#""\u003c\u003e\u0026\u2028\u2029\\u003c""#
    );
    Ok(())
}

#[test]
fn raw_checkpoints_preserve_number_lexemes_and_field_order() -> TestResult {
    let raw = GoRawJson::new("{ \"z\": 1e+03, \"a\": -0, \"text\": \"<>&\\n x\\\" y\" }".into())?;
    assert_eq!(raw.get(), r#"{"z":1e+03,"a":-0,"text":"<>&\n x\" y"}"#);
    assert_eq!(
        to_go_json(&raw)?,
        r#"{"z":1e+03,"a":-0,"text":"\u003c\u003e\u0026\n x\" y"}"#
    );
    assert!(GoRawJson::new("{bad}".into()).is_err());
    Ok(())
}

#[test]
fn free_form_wake_events_and_request_strings() -> TestResult {
    for (raw, expected) in [
        ("*", WakeEvent::Wildcard),
        (" Goal_Step ", WakeEvent::GoalStep),
        (" SuPeRvIsOr_ReQuIrEd ", WakeEvent::InterventionNeeded),
    ] {
        assert_eq!(WakeEvent::parse(raw), Some(expected));
    }
    assert_eq!(WakeEvent::parse("future"), None);
    let json =
        r#"{"id":"h","events":["*","GoAl_StEp","supervisor_required","future"],"fired_count":0}"#;
    let hook: WakeHook = serde_json::from_str(json)?;
    assert_eq!(serde_json::to_string(&hook)?, json);
    let reminder: Reminder = serde_json::from_str(r#"{"trigger_event":"SuPeRvIsOr_ReQuIrEd"}"#)?;
    assert_eq!(reminder.trigger_event, "SuPeRvIsOr_ReQuIrEd");
    let request: Request = serde_json::from_str(
        r#"{"op":"future","mode":"future","interactive_backend":"future","notice":null}"#,
    )?;
    assert_eq!(request.parsed_op(), None);
    assert_eq!(request.parsed_mode(), None);
    assert_eq!(request.parsed_interactive_backend(), None);
    assert_eq!(request.notice, Notice::default());
    Ok(())
}
