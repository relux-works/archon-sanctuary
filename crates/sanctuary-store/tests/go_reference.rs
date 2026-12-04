//! Explicit Go oracle gate. Uses an overlay, never edits a Go source file or
//! accesses a real session. Run with `cargo test -p sanctuary-store --test
//! go_reference -- --ignored --nocapture` on a machine with Go installed.
use sanctuary_store::SessionStore;
use sanctuary_wire::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn exact<T: Serialize + DeserializeOwned>(
    fixtures: &BTreeMap<String, String>,
    key: &str,
) -> TestResult {
    let json = fixtures
        .get(key)
        .ok_or_else(|| format!("missing fixture {key}"))?;
    let decoded: T = serde_json::from_str(json)?;
    assert_eq!(
        to_go_json(&decoded)?,
        *json,
        "Go/Rust byte mismatch for {key}"
    );
    Ok(())
}

#[test]
#[ignore = "explicit Go reference gate; requires Go 1.25.5 or newer"]
fn actual_go_digest_and_state_round_trip() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("workspace missing")?;
    let go_state = SessionStore::open(root.join("go-state"))?;
    let rust_state = SessionStore::open(root.join("rust-state"))?;
    let selection = Selection {
        vendor: "fixture".into(),
        model: "tiny".into(),
        reasoning: "low".into(),
    };
    let notice = Notice {
        id: "rust-1".into(),
        reference: "ref".into(),
        prompt: "<>& 🦀\u{2028}\u{2029}".into(),
        urgent: true,
        interrupt: true,
    };
    rust_state.write(&State {
        version: 1,
        execution: "rust".into(),
        runner_instance: "runner-1".into(),
        adapter: "json-fixture".into(),
        epoch: 7,
        sequence: 100,
        fence: Some(WireFence::Open),
        input_state: Some(WireInputState::Idle),
        records: vec![Record {
            digest: digest_notice_mode("", &notice, &selection),
            notice,
            sequence: 100,
            state: WireRecordState::Applied,
            ..Record::default()
        }]
        .into(),
        selection,
        goal: Some(GoalStatus::default()),
        ..State::default()
    })?;
    let source = root.join("reference_test.go");
    fs::write(&source, GO_ORACLE)?;
    let overlay = root.join("overlay.json");
    let replacement = workspace.join("internal/sessionhost/zz_rust_wire_reference_test.go");
    assert!(!replacement.exists());
    fs::write(
        &overlay,
        serde_json::to_vec(&serde_json::json!({"Replace": {
            replacement.to_string_lossy(): source.to_string_lossy()
        }}))?,
    )?;
    let go = match std::env::var_os("SANCTUARY_GO") {
        Some(value) => value,
        None => "go".into(),
    };
    let output = Command::new(go)
        .current_dir(workspace)
        .env("PWD", workspace)
        .env("RUST_WIRE_FIXTURE_ROOT", root)
        .args(["test", "-count=1", "-vet=off", "-overlay"])
        .arg(&overlay)
        .args([
            "./internal/sessionhost",
            "-run",
            "^TestRustWireReference$",
            "-v",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "Go reference failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("--- PASS: TestRustWireReference"),
        "Go did not execute the overlay oracle:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let vectors: Vec<Value> = serde_json::from_slice(&fs::read(root.join("digests.json"))?)?;
    for vector in vectors {
        let mode = vector["mode"].as_str().ok_or("mode missing")?;
        let notice: Notice = serde_json::from_value(vector["notice"].clone())?;
        let selection: Selection = serde_json::from_value(vector["selection"].clone())?;
        let expected = vector["digest"].as_str().ok_or("digest missing")?;
        assert_eq!(digest_notice_mode(mode, &notice, &selection), expected);
        println!("GO_DIGEST {} {mode:?} {expected}", notice.id);
    }
    let state = go_state.read()?.ok_or("Go state missing")?;
    assert_eq!(
        state.goal.as_ref().ok_or("goal missing")?.idle_since,
        GO_ZERO_TIME
    );
    let go_bytes = fs::read(root.join("go-state/state.json"))?;
    go_state.write(&state)?;
    assert_eq!(fs::read(root.join("go-state/state.json"))?, go_bytes);
    let fixtures: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(root.join("schemas.json"))?)?;
    exact::<State>(&fixtures, "state")?;
    exact::<State>(&fixtures, "protocol_state")?;
    let pretty_protocol = fixtures
        .get("pretty_protocol_state")
        .ok_or("pretty protocol missing")?;
    assert_eq!(
        to_go_json_pretty(&serde_json::from_str::<State>(pretty_protocol)?)?,
        *pretty_protocol
    );
    exact::<Request>(&fixtures, "request")?;
    exact::<Request>(&fixtures, "empty_request")?;
    exact::<Response>(&fixtures, "response")?;
    exact::<Response>(&fixtures, "empty_response")?;
    exact::<WaitDelivery>(&fixtures, "wait_delivery")?;
    exact::<WaitAck>(&fixtures, "wait_ack")?;
    exact::<AttachFrame>(&fixtures, "attach")?;
    exact::<RunnerRequest>(&fixtures, "runner_request")?;
    exact::<RunnerResponse>(&fixtures, "runner_response")?;
    exact::<RunnerPlan>(&fixtures, "runner_plan")?;
    exact::<LaunchSpec>(&fixtures, "launch")?;
    exact::<RuntimeSnapshot>(&fixtures, "runtime")?;
    exact::<GlobalConfig>(&fixtures, "config")?;
    exact::<SessionSummary>(&fixtures, "summary")?;
    exact::<DoctorReport>(&fixtures, "doctor")?;
    exact::<StandaloneTmuxFreezeRecord>(&fixtures, "frozen_tmux")?;
    assert_eq!(
        sanctuary_store::selection_env(&state.selection)?,
        fs::read_to_string(root.join("selection.env"))?
    );
    println!(
        "GO_PARITY 8 digest vectors; 18 schemas; Go store.read(Rust state); Rust store.read/write(Go state): passed"
    );
    Ok(())
}

const GO_ORACLE: &str = r#"package sessionhost

import (
    "encoding/json"
    "fmt"
    "os"
    "path/filepath"
    "testing"
    "time"

    "github.com/relux-works/haligward-sanctuary/internal/goal"
    "github.com/relux-works/haligward-sanctuary/internal/launchspec"
    "github.com/relux-works/haligward-sanctuary/internal/runner"
    ap "github.com/relux-works/haligward-sanctuary/internal/sessiondriver"
)

func TestRustWireReference(t *testing.T) {
    root := os.Getenv("RUST_WIRE_FIXTURE_ROOT")
    if root == "" { t.Fatal("isolated Rust tempfile root required") }
    write := func(name string, value any, newline bool) {
        data, err := json.MarshalIndent(value, "", "  ")
        if err != nil { t.Fatal(err) }
        if newline { data = append(data, '\n') }
        if err := os.WriteFile(filepath.Join(root, name), data, 0600); err != nil { t.Fatal(err) }
    }
    selection := Selection{Vendor: "fixture", Model: "tiny", Reasoning: "low"}
    notices := []Notice{
        {ID:"plain", Reference:"board/story"},
        {ID:"html", Prompt:"<>&"},
        {ID:"urgent", Reference:"ref", Prompt:"<>&", Urgent:true},
        {ID:"interrupt", Reference:"ref", Interrupt:true},
        {ID:"both", Prompt:"<>& 🦀\u2028\u2029", Urgent:true, Interrupt:true},
        {ID:"controls", Reference:"quote\"\\\b\f\n\r\t\x01\x1f", Prompt:"\\u003c"},
        {ID:"work", Reference:"<>&", Prompt:"λ\u2028\u2029", Urgent:true, Interrupt:true},
        {ID:"other", Reference:"ref"},
    }
    modes := []string{"", "synthetic", "", "synthetic", "", "", "work-reference", "future-mode"}
    vectors := make([]map[string]any, 0, len(notices))
    for i, notice := range notices {
        vectors = append(vectors, map[string]any{"mode":modes[i], "notice":notice,
            "selection":selection, "digest":digestNoticeMode(notice, selection, modes[i])})
    }
    write("digests.json", vectors, true)
    restored, ok, err := (&store{dir:filepath.Join(root,"rust-state")}).read()
    if err != nil || !ok || restored.Sequence != 100 { t.Fatalf("Go read Rust state: %v %v %#v", ok, err, restored) }
    state := State{Version:1, Execution:"go", RunnerInstance:"runner-go", Adapter:"json-fixture",
        Selection:selection, SavedSelection:&selection, RevertOnEvent:"goal_step", Epoch:3, Sequence:34,
        Fence:"held", InputState:InputIdle, Mode:"interactive", AccessMode:AccessLocal,
        Features:func() *Features { f:=DefaultFeaturesForAccess(AccessLocal); return &f }(),
        InteractiveBackend:"native", InteractiveScrollbackLines:50000, InteractiveScrollMode:"native",
        InteractiveDetachKey:"ctrl-] d", TmuxSession:"tmux", NativeSession:"native",
        Records:[]Record{{Notice:notices[2], Digest:digestNoticeMode(notices[2],selection,""), Sequence:34, State:"applied"}},
        Goal:&goal.Status{Spec:goal.Spec{ID:"g", Objective:"objective", CheckCmd:"true", AxiloomStory:"s", GraceMs:500,
            MaxNudges:10, SelfGoal:true, Steps:[]goal.GoalStep{{ID:"step",Objective:"next",State:"pending"}}},
            State:"active", Steps:[]goal.GoalStep{{Objective:"next",State:"active"}}, LastNudgeAt:time.Date(2026,12,4,1,2,3,456000000,time.UTC)},
        UnstuckEvents:[]UnstuckEvent{{RuleID:"r",Action:"keys",Payload:"Escape",Attempt:1,Timestamp:"2026-12-04T00:00:00Z"}},
        WakeHooks:[]WakeHook{{ID:"h",Events:[]string{"*","GoAl_StEp","supervisor_required"},TargetExecution:"parent",TargetSocket:"/tmp/p.sock",
            TmuxSession:"t",Command:"true",PromptTemplate:"<>&",Once:true,FiredCount:2,LastFiredAt:"now",LastTriggerKey:"key",LastDeliveryError:"host_unavailable"}},
        Reminders:[]Reminder{{ID:"r",Prompt:"p",EverySeconds:10,AfterSeconds:20,TriggerEvent:"SuPeRvIsOr_ReQuIrEd",NextFireAt:"next",LastFiredAt:"last",FiredCount:1,Once:true,Enabled:true}},
        PendingInteractive:[]InteractiveQueueItem{{ID:"q",Source:"reminder:r",Prompt:"<>&",CreatedAt:"now",Urgent:true}},
        BackgroundWork:2,RunnerPID:1234,Frozen:true,FrozenAt:"now",FreezeReason:"reason",FrozenPIDs:[]int{1235,1236},PreFreezeFence:"open",WaitSubscribers:2}
    write("go-state/state.json", state, true)
    schemas := map[string]string{}
    add := func(name string, v any) { b,err:=json.Marshal(v); if err!=nil {t.Fatal(err)}; schemas[name]=string(b) }
    add("state", state)
    protocolState:=state
    protocolState.Version=3; protocolState.NoticeMode=WorkReference
    protocolState.Protocol=&ProtocolState{BoundaryVersion:1,ObservedRelease:"schematic",Checkpoint:json.RawMessage(`{"cursor":1,"z":1e+03,"a":-0,"text":"<>&"}`),WireSequence:1,
        Pending:[]WireAction{{Sequence:1,Key:"key",InputID:"urgent",Data:[]byte{0,255,'a','\n'},Digest:wireDigest([]byte{0,255,'a','\n'}),Receipt:"write_unknown"}},
        View:ap.View{InputID:"urgent",Activity:ap.Busy,NativeSession:"s",CurrentTurn:"t"},
        Attention:[]ap.Attention{{Kind:ap.AuthorityRequired,Key:"k",Class:"c",OwnerOnly:true}},
        Usage:&ap.Usage{InputTokens:1,OutputTokens:2,CacheReadTokens:3,NativeSession:"s",NativeTurn:"t"}}
    protocolState.Records=[]Record{{Notice:notices[2],Digest:digestNoticeMode(notices[2],selection,WorkReference),Sequence:34,State:"applied",
        NativeAccepted:true,NativeSession:"s",NativeTurn:"t",NativeReceipt:"receipt",Outcome:"completed"}}
    add("protocol_state", protocolState)
    prettyProtocol, err := json.MarshalIndent(protocolState,"","  ")
    if err != nil { t.Fatal(err) }; schemas["pretty_protocol_state"]=string(prettyProtocol)
    req:=Request{Op:"goal.set",Execution:"go",Epoch:3,Notice:notices[4],Offset:5,
        Goal:&GoalControl{Reference:"ref",Objective:"goal",CheckCmd:"true",AxiloomStory:"story",Steps:state.Goal.Spec.Steps,GraceMs:500,MaxNudges:10,SelfGoal:true},
        Hook:&state.WakeHooks[0],HookID:"h",Reminder:&state.Reminders[0],RemID:"r",
        ModelCtrl:&ModelSwitchControl{Vendor:"fixture",Model:"tiny",Reasoning:"low",RevertOnEvent:"goal_step"},
        Mode:"interactive",InteractiveBackend:"native",SelfToken:"token",Reason:"why",WaitTimeoutMs:42,AttachRows:24,AttachCols:80}
    add("request",req); add("empty_request",Request{Op:"status"})
    delivery:=WaitDelivery{DeliveryID:"d",Items:state.PendingInteractive,Combined:"<>&"}
    rr:=runner.Response{ProtocolVersion:4,WriteReceiptVersion:1,Code:"ok",Instance:"r",Epoch:3,PID:123,Exited:true,OutputEnded:true,ExitCode:7,
        Data:[]byte{0,255,'a'},Offset:10,BaseOffset:2,AtTail:true,Overflow:true,Writes:5}
    add("response",Response{Code:"ok",State:state,Runner:&rr,WaitDelivery:&delivery,InterruptedPIDs:[]int{200}})
    add("empty_response",Response{Code:"invalid_request"})
    add("wait_delivery",delivery); add("wait_ack",WaitAck{DeliveryID:"d"})
    add("attach",AttachFrame{Kind:"input",Data:[]byte{0,255,'a'},Rows:24,Cols:80})
    add("runner_request",runner.Request{Op:"write",Execution:"go",Epoch:3,Sequence:42,Data:[]byte{0,255,'a'},Offset:4,Digest:"d"})
    add("runner_response",rr); add("runner_plan",runner.Plan{Binary:"/bin/cat",Args:[]string{},Cwd:"/tmp",Env:[]string{"A=<>&"}})
    add("launch",launchspec.LaunchSpec{Version:"launch-spec/v1",Seat:"s",Environment:"e",Harness:"fixture",Model:"m",Effort:"low",
        Permissions:"p",Cwd:"/tmp",Workspaces:[]string{"/tmp/a"},Resume:"r",Supervisor:"sup",Backend:"native",Tags:[]string{"tag"}})
    zero:=0; add("runtime",launchspec.RuntimeSnapshot{Version:"seat-runtime/v1",Seat:"s",LastConversationID:"c",ProfileRev:"r",StartedAt:"now",ExitStatus:&zero})
    add("config",DefaultGlobalConfig())
    add("summary",SessionSummary{Execution:"go",Adapter:"json-fixture",Mode:"interactive",InputState:InputIdle,Fence:"open",GoalStatus:"active",RunnerAlive:true})
    add("doctor",DoctorReport{HomeDir:"/tmp/test",CheckedAt:"now",SessionsTotal:1,ActiveSessions:1,Healthy:true,
        Findings:[]DoctorFinding{{Code:"ok",Severity:"warn",Execution:"go",Subject:"s",Detail:"detail",Hint:"hint"}},
        Sessions:[]DoctorSessionStatus{{Execution:"go",HostSocketExists:true,HostAlive:true,RunnerAlive:true,RunnerPID:123,WakeHookCount:1}}})
    add("frozen_tmux",StandaloneTmuxFreezeRecord{Session:"s",PanePID:123,PIDs:[]int{124},FrozenAt:"now",Reason:"<>&"})
    write("schemas.json",schemas,true)
    env:=""
    for _,prefix:=range []string{"HALIGWARD","ARCHON"} { env+=fmt.Sprintf("%[1]s_VENDOR=%[2]q\n%[1]s_MODEL=%[3]q\n%[1]s_REASONING=%[4]q\n",prefix,selection.Vendor,selection.Model,selection.Reasoning) }
    if err:=os.WriteFile(filepath.Join(root,"selection.env"),[]byte(env),0600);err!=nil {t.Fatal(err)}
}
"#;
