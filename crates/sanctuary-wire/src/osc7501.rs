//! Pure zero-`unsafe`, zero-panic `OSC 7501` Program Status Protocol codec,
//! bounded streaming PTY parser, and Sanctuary state mapper (`SPEC-012`).

use crate::{State, WireGoalState, WireGoalStepState, WireInputState};
use base64::{
    Engine,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const MAX_SEQUENCE_BYTES: usize = 4096;
pub const MAX_APP_BYTES: usize = 32;
pub const MAX_ID_BYTES: usize = 128;
pub const MAX_ID_SEGMENTS: usize = 8;
pub const MAX_ID_SEGMENT_BYTES: usize = 32;
pub const MAX_TITLE_BYTES: usize = 192;
pub const MAX_MSG_BYTES: usize = 2048;
pub const MAX_PROGRESS: u8 = 100;

pub const PREFIX: &[u8] = b"\x1b]7501;";
pub const ST: &str = "\x1b\\";
pub const CLEAR_SEQUENCE: &str = "\x1b]7501;state=clear\x1b\\";
pub const CAPABILITY_REPLY: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

const B64_DECODER: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(false),
);
const B64_ENCODER: GeneralPurpose =
    GeneralPurpose::new(&STANDARD, GeneralPurposeConfig::new());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Osc7501State {
    #[default]
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

impl Osc7501State {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }

    pub const fn is_transient(self) -> bool {
        matches!(self, Self::Working | Self::Blocked)
    }
}

impl fmt::Display for Osc7501State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Osc7501State {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "idle" => Ok(Self::Idle),
            "working" => Ok(Self::Working),
            "blocked" => Ok(Self::Blocked),
            "done" => Ok(Self::Done),
            "error" => Ok(Self::Error),
            "clear" => Ok(Self::Clear),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Osc7501Kind {
    Permission,
    Question,
    Auth,
}

impl Osc7501Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

impl fmt::Display for Osc7501Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Osc7501Kind {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "permission" => Ok(Self::Permission),
            "question" => Ok(Self::Question),
            "auth" => Ok(Self::Auth),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProgramStatus {
    pub state: Osc7501State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Osc7501Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc7501Event {
    Query,
    Report(ProgramStatus),
}

pub const MAX_KEY_BYTES: usize = 16;

pub fn is_valid_app(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_APP_BYTES
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-' | b'/' | b',')
        })
}

pub fn is_valid_id(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_ID_BYTES {
        return false;
    }
    let mut count = 0usize;
    for seg in s.split('/') {
        count += 1;
        if count > MAX_ID_SEGMENTS || seg.is_empty() || seg.len() > MAX_ID_SEGMENT_BYTES {
            return false;
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
        {
            return false;
        }
    }
    count > 0
}

/// Returns true when `clear_id` clears `current_id` per upstream subtree
/// semantics: empty `clear_id` clears everything; non-empty `clear_id` clears
/// an exact match or slash-delimited descendant (`team` clears `team/task`).
pub fn id_matches_clear(current_id: &str, clear_id: &str) -> bool {
    if clear_id.is_empty() || current_id == clear_id {
        return true;
    }
    current_id
        .strip_prefix(clear_id)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn is_valid_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_KEY_BYTES && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn is_valid_wire_value(s: &str) -> bool {
    s.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
    })
}

fn is_forbidden_text_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn parse_progress(s: &str) -> Option<u8> {
    if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u8>().ok().filter(|&v| v <= MAX_PROGRESS)
}

fn is_canonical_b64_padding(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    match bytes.iter().position(|&b| b == b'=') {
        None => bytes.len() % 4 != 1,
        Some(first_eq) => {
            if !bytes.len().is_multiple_of(4) {
                return false;
            }
            let pad_len = bytes.len() - first_eq;
            (pad_len == 1 || pad_len == 2) && bytes[first_eq..].iter().all(|&b| b == b'=')
        }
    }
}

fn decode_b64_utf8(raw: &str, max_decoded: usize) -> Option<String> {
    let max_encoded = max_decoded.div_ceil(3).saturating_mul(4);
    if raw.is_empty() || raw.len() > max_encoded || !is_canonical_b64_padding(raw) {
        return None;
    }
    let bytes = B64_DECODER.decode(raw.as_bytes()).ok()?;
    if bytes.len() > max_decoded {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.chars().any(is_forbidden_text_char) {
        return None;
    }
    Some(text)
}

/// Parses a complete framed `OSC 7501` sequence (`ESC ] 7501 ; ... (ST|BEL)`),
/// enforcing the hard `4096`-byte total cap fail-closed.
pub fn parse_sequence(seq: &[u8]) -> Option<Osc7501Event> {
    if seq.len() > MAX_SEQUENCE_BYTES {
        return None;
    }
    let rest = seq.strip_prefix(PREFIX)?;
    let payload = rest
        .strip_suffix(b"\x1b\\")
        .or_else(|| rest.strip_suffix(b"\x07"))?;
    parse_payload(payload)
}

/// Parses the body between `ESC ] 7501 ;` and the terminator (`ST` or `BEL`).
/// Caller MUST enforce total sequence length `<= MAX_SEQUENCE_BYTES`.
pub fn parse_payload(payload: &[u8]) -> Option<Osc7501Event> {
    if payload.is_empty() || payload.len() > MAX_SEQUENCE_BYTES - PREFIX.len() - 1 {
        return None;
    }
    if payload == b"?" {
        return Some(Osc7501Event::Query);
    }
    // Wire parameters are strictly printable ASCII (0x20..=0x7E); free-form
    // UTF-8 lives inside Base64-encoded `title` and `msg`.
    if !payload.iter().all(|b| (0x20..=0x7E).contains(b)) {
        return None;
    }
    let text = std::str::from_utf8(payload).ok()?;
    let mut state: Option<Osc7501State> = None;
    let mut kind: Option<Osc7501Kind> = None;
    let mut progress: Option<u8> = None;
    let mut app = String::new();
    let mut id = String::new();
    let mut title = String::new();
    let mut msg = String::new();

    for part in text.split(':') {
        if part.is_empty() {
            return None;
        }
        let (key, val) = part.split_once('=')?;
        if !is_valid_key(key) {
            return None;
        }
        match key {
            "state" => state = Some(val.parse::<Osc7501State>().ok()?),
            "kind" => {
                if val.is_empty() || !is_valid_wire_value(val) || val.len() > 32 {
                    return None;
                }
                // Unknown valid-charset kinds are ignored for forward-compat.
                kind = val.parse::<Osc7501Kind>().ok();
            }
            "progress" => progress = Some(parse_progress(val)?),
            "app" => {
                if !is_valid_app(val) {
                    return None;
                }
                app = val.to_owned();
            }
            "id" => {
                if !is_valid_id(val) {
                    return None;
                }
                id = val.to_owned();
            }
            "title" => title = decode_b64_utf8(val, MAX_TITLE_BYTES)?,
            "msg" => msg = decode_b64_utf8(val, MAX_MSG_BYTES)?,
            _ => {
                if !is_valid_wire_value(val) {
                    return None;
                }
                // Unknown keys with valid [a-z]{1,16} key and wire value are ignored per spec.
            }
        }
    }

    let state = state?;
    if state == Osc7501State::Clear {
        return Some(Osc7501Event::Report(ProgramStatus {
            state,
            id,
            ..ProgramStatus::default()
        }));
    }
    if state != Osc7501State::Blocked {
        kind = None;
    }
    if !matches!(state, Osc7501State::Working | Osc7501State::Blocked) {
        progress = None;
    }
    Some(Osc7501Event::Report(ProgramStatus {
        state,
        kind,
        progress,
        app,
        id,
        title,
        msg,
        updated_at: String::new(),
    }))
}

pub fn sanitize_app(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-' | b'/' | b',') {
            if out.len() >= MAX_APP_BYTES {
                break;
            }
            out.push(char::from(b));
        }
    }
    out
}

pub fn sanitize_id(raw: &str) -> String {
    // Preserve already-valid OSC 7501 IDs verbatim (e.g. `task-` stays `task-`).
    if is_valid_id(raw) {
        return raw.to_owned();
    }
    let mut segments: Vec<String> = Vec::new();
    let mut total = 0usize;
    for raw_seg in raw.split('/') {
        if segments.len() >= MAX_ID_SEGMENTS {
            break;
        }
        let mut seg = String::new();
        for b in raw_seg.bytes() {
            if seg.len() >= MAX_ID_SEGMENT_BYTES {
                break;
            }
            let ch = if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-') {
                char::from(b)
            } else {
                '-'
            };
            seg.push(ch);
        }
        let trimmed = seg.trim_matches('-');
        let seg = if trimmed.is_empty() {
            seg.as_str()
        } else {
            trimmed
        };
        if seg.is_empty() {
            continue;
        }
        let needed = seg.len() + usize::from(!segments.is_empty());
        if total + needed > MAX_ID_BYTES {
            let room = MAX_ID_BYTES.saturating_sub(total + usize::from(!segments.is_empty()));
            if room > 0 {
                segments.push(seg[..room].to_owned());
            }
            break;
        }
        total += needed;
        segments.push(seg.to_owned());
    }
    segments.join("/")
}

pub fn sanitize_text(raw: &str, max_bytes: usize) -> String {
    let mut cleaned = String::new();
    let mut last_space = true;
    for ch in raw.chars() {
        let mapped = if matches!(ch, '\n' | '\r' | '\t') {
            Some(' ')
        } else if is_forbidden_text_char(ch) {
            None
        } else {
            Some(ch)
        };
        let Some(c) = mapped else { continue };
        if c == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if cleaned.len() + c.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(c);
    }
    while cleaned.ends_with(' ') {
        cleaned.pop();
    }
    cleaned
}

/// Encodes a `ProgramStatus` into a canonical `ST`-terminated `OSC 7501`
/// sequence (`<= 4096` bytes), returning `None` if total length exceeds cap.
pub fn encode(status: &ProgramStatus) -> Option<String> {
    let mut out = String::from("\x1b]7501;state=");
    out.push_str(status.state.as_str());
    if status.state == Osc7501State::Clear {
        if !status.id.is_empty() {
            let id = sanitize_id(&status.id);
            if !id.is_empty() {
                out.push_str(":id=");
                out.push_str(&id);
            }
        }
        out.push_str(ST);
        return (out.len() <= MAX_SEQUENCE_BYTES).then_some(out);
    }
    if status.state == Osc7501State::Blocked
        && let Some(kind) = status.kind
    {
        out.push_str(":kind=");
        out.push_str(kind.as_str());
    }
    if matches!(status.state, Osc7501State::Working | Osc7501State::Blocked)
        && let Some(progress) = status.progress
    {
        out.push_str(":progress=");
        out.push_str(&progress.min(MAX_PROGRESS).to_string());
    }
    if !status.app.is_empty() {
        let app = sanitize_app(&status.app);
        if !app.is_empty() {
            out.push_str(":app=");
            out.push_str(&app);
        }
    }
    if !status.id.is_empty() {
        let id = sanitize_id(&status.id);
        if !id.is_empty() {
            out.push_str(":id=");
            out.push_str(&id);
        }
    }
    if !status.title.is_empty() {
        let title = sanitize_text(&status.title, MAX_TITLE_BYTES);
        if !title.is_empty() {
            out.push_str(":title=");
            out.push_str(&B64_ENCODER.encode(title.as_bytes()));
        }
    }
    if !status.msg.is_empty() {
        let msg = sanitize_text(&status.msg, MAX_MSG_BYTES);
        if !msg.is_empty() {
            out.push_str(":msg=");
            out.push_str(&B64_ENCODER.encode(msg.as_bytes()));
        }
    }
    out.push_str(ST);
    (out.len() <= MAX_SEQUENCE_BYTES).then_some(out)
}

pub fn encode_clear(id: Option<&str>) -> String {
    match id.map(sanitize_id).filter(|s| !s.is_empty()) {
        Some(clean) => format!("\x1b]7501;state=clear:id={clean}\x1b\\"),
        None => CLEAR_SEQUENCE.to_owned(),
    }
}

/// Computes optional GoalChain completion percentage (`0..=100`).
pub fn goal_progress(state: &State) -> Option<u8> {
    let goal = state.goal.as_ref()?;
    let total = goal.steps.len();
    if total == 0 {
        return None;
    }
    let done = goal
        .steps
        .iter()
        .filter(|s| s.state == Some(WireGoalStepState::Satisfied))
        .count();
    let pct = done.saturating_mul(100) / total;
    u8::try_from(pct.min(100)).ok()
}

/// Deterministic precedence mapping from Sanctuary `State` to outbound
/// `OSC 7501` status (`HS-OSC7501-010`).
pub fn map_state_to_osc7501(state: &State) -> ProgramStatus {
    let app = "sanctuary".to_owned();
    let id = sanitize_id(&state.execution);
    let child = state.program_status.as_ref();
    let g_progress = goal_progress(state);

    // Rank 1: security_stopped or child error -> error
    if state.security_stopped || state.input_state == Some(WireInputState::SecurityStop) {
        return ProgramStatus {
            state: Osc7501State::Error,
            app,
            id,
            msg: "security_stopped".to_owned(),
            ..ProgramStatus::default()
        };
    }
    if let Some(c) = child.filter(|c| c.state == Osc7501State::Error) {
        return ProgramStatus {
            state: Osc7501State::Error,
            app,
            id,
            title: sanitize_text(&c.title, MAX_TITLE_BYTES),
            msg: sanitize_text(&c.msg, MAX_MSG_BYTES),
            ..ProgramStatus::default()
        };
    }

    // Rank 2: child blocked, approval input state, or GoalChain exhausted/stalled -> blocked
    if let Some(c) = child.filter(|c| c.state == Osc7501State::Blocked) {
        return ProgramStatus {
            state: Osc7501State::Blocked,
            kind: Some(c.kind.unwrap_or(Osc7501Kind::Question)),
            progress: c.progress.or(g_progress),
            app,
            id,
            title: sanitize_text(&c.title, MAX_TITLE_BYTES),
            msg: sanitize_text(&c.msg, MAX_MSG_BYTES),
            ..ProgramStatus::default()
        };
    }
    if state.input_state == Some(WireInputState::Approval) {
        return ProgramStatus {
            state: Osc7501State::Blocked,
            kind: Some(Osc7501Kind::Permission),
            progress: g_progress,
            app,
            id,
            ..ProgramStatus::default()
        };
    }
    if let Some(g) = state
        .goal
        .as_ref()
        .filter(|g| g.state == WireGoalState::Exhausted)
    {
        let reason = sanitize_text(&g.last_reason, MAX_MSG_BYTES);
        return ProgramStatus {
            state: Osc7501State::Blocked,
            kind: Some(Osc7501Kind::Question),
            progress: g_progress,
            app,
            id,
            msg: if reason.is_empty() {
                "goal_stalled".to_owned()
            } else {
                reason
            },
            ..ProgramStatus::default()
        };
    }

    // Rank 3: child done or (idle + goal satisfied/completed) -> done
    if let Some(c) = child.filter(|c| c.state == Osc7501State::Done) {
        return ProgramStatus {
            state: Osc7501State::Done,
            app,
            id,
            title: sanitize_text(&c.title, MAX_TITLE_BYTES),
            msg: sanitize_text(&c.msg, MAX_MSG_BYTES),
            ..ProgramStatus::default()
        };
    }
    if state.input_state == Some(WireInputState::Idle)
        && state.goal.as_ref().is_some_and(|g| {
            matches!(g.state, WireGoalState::Satisfied | WireGoalState::Completed) || g.completed
        })
    {
        return ProgramStatus {
            state: Osc7501State::Done,
            app,
            id,
            ..ProgramStatus::default()
        };
    }

    // Rank 4: child working or input_state busy -> working
    if let Some(c) = child.filter(|c| c.state == Osc7501State::Working) {
        return ProgramStatus {
            state: Osc7501State::Working,
            progress: c.progress.or(g_progress),
            app,
            id,
            title: sanitize_text(&c.title, MAX_TITLE_BYTES),
            msg: sanitize_text(&c.msg, MAX_MSG_BYTES),
            ..ProgramStatus::default()
        };
    }
    if state.input_state == Some(WireInputState::Busy) {
        return ProgramStatus {
            state: Osc7501State::Working,
            progress: g_progress,
            app,
            id,
            ..ProgramStatus::default()
        };
    }

    // Rank 5: idle (including child idle or default)
    ProgramStatus {
        state: Osc7501State::Idle,
        app,
        id,
        title: child
            .filter(|c| c.state == Osc7501State::Idle)
            .map(|c| sanitize_text(&c.title, MAX_TITLE_BYTES))
            .unwrap_or_default(),
        msg: child
            .filter(|c| c.state == Osc7501State::Idle)
            .map(|c| sanitize_text(&c.msg, MAX_MSG_BYTES))
            .unwrap_or_default(),
        ..ProgramStatus::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParserState {
    Ground,
    Esc,
    OscPrefix(usize),
    IgnoreOsc,
    IgnoreOscEsc,
    /// Inside DCS (`ESC P`), APC (`ESC _`), PM (`ESC ^`), or SOS (`ESC X`) —
    /// drained strictly until `ST` (`ESC \`), `CAN` (`0x18`), or `SUB` (`0x1A`)
    /// so embedded `ESC ] 7501 ; ...` bytes inside DCS/tmux passthrough cannot
    /// spoof authoritative status reports.
    IgnoreString,
    IgnoreStringEsc,
    Payload,
    PayloadEsc,
    Overflow,
    OverflowEsc,
}

const OSC_TAG: &[u8; 5] = b"7501;";

/// Bounded streaming `OSC 7501` parser (`HS-OSC7501-005`). Handles arbitrary
/// PTY chunk boundaries (including 1-byte chunks) while capping internal
/// buffering strictly at `MAX_SEQUENCE_BYTES` (`4096` bytes).
#[derive(Debug)]
pub struct Osc7501StreamParser {
    state: ParserState,
    buf: Vec<u8>,
    total_len: usize,
}

impl Default for Osc7501StreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc7501StreamParser {
    pub fn new() -> Self {
        Self {
            state: ParserState::Ground,
            buf: Vec::new(),
            total_len: 0,
        }
    }

    pub fn feed_vec(&mut self, bytes: &[u8]) -> Vec<Osc7501Event> {
        let mut events = Vec::new();
        self.feed(bytes, &mut events);
        events
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Osc7501Event>) {
        for &b in bytes {
            self.step(b, out);
        }
    }

    fn reset_to(&mut self, state: ParserState) {
        self.buf.clear();
        self.total_len = 0;
        self.state = state;
    }

    fn finish_payload(&mut self, terminator_len: usize, out: &mut Vec<Osc7501Event>) {
        if self.total_len.saturating_add(terminator_len) <= MAX_SEQUENCE_BYTES
            && let Some(ev) = parse_payload(&self.buf)
        {
            out.push(ev);
        }
        self.reset_to(ParserState::Ground);
    }

    fn step(&mut self, b: u8, out: &mut Vec<Osc7501Event>) {
        match self.state {
            ParserState::Ground => {
                if b == 0x1b {
                    self.state = ParserState::Esc;
                }
            }
            ParserState::Esc => match b {
                b']' => self.state = ParserState::OscPrefix(0),
                b'P' | b'_' | b'^' | b'X' => self.state = ParserState::IgnoreString,
                0x1b => self.state = ParserState::Esc,
                _ => self.state = ParserState::Ground,
            },
            ParserState::OscPrefix(idx) => {
                if b == OSC_TAG[idx] {
                    if idx + 1 == OSC_TAG.len() {
                        self.buf.clear();
                        self.total_len = PREFIX.len();
                        self.state = ParserState::Payload;
                    } else {
                        self.state = ParserState::OscPrefix(idx + 1);
                    }
                } else {
                    match b {
                        0x07 | 0x18 | 0x1a => self.state = ParserState::Ground,
                        0x1b => self.state = ParserState::IgnoreOscEsc,
                        _ => self.state = ParserState::IgnoreOsc,
                    }
                }
            }
            ParserState::IgnoreOsc => match b {
                0x07 | 0x18 | 0x1a => self.state = ParserState::Ground,
                0x1b => self.state = ParserState::IgnoreOscEsc,
                _ => {}
            },
            ParserState::IgnoreOscEsc => match b {
                b'\\' => self.state = ParserState::Ground,
                b']' => self.state = ParserState::OscPrefix(0),
                b'P' | b'_' | b'^' | b'X' => self.state = ParserState::IgnoreString,
                0x1b => self.state = ParserState::Esc,
                _ => self.state = ParserState::Ground,
            },
            ParserState::IgnoreString => match b {
                0x18 | 0x1a => self.state = ParserState::Ground,
                0x1b => self.state = ParserState::IgnoreStringEsc,
                _ => {}
            },
            ParserState::IgnoreStringEsc => match b {
                b'\\' => self.state = ParserState::Ground,
                0x1b => self.state = ParserState::IgnoreStringEsc,
                _ => self.state = ParserState::IgnoreString,
            },
            ParserState::Payload => match b {
                0x07 => self.finish_payload(1, out),
                0x1b => self.state = ParserState::PayloadEsc,
                0x18 | 0x1a => self.reset_to(ParserState::Ground),
                _ => {
                    // Leave room for at least a 1-byte BEL terminator within 4096 B.
                    if self.total_len + 1 >= MAX_SEQUENCE_BYTES {
                        self.reset_to(ParserState::Overflow);
                    } else {
                        self.buf.push(b);
                        self.total_len += 1;
                    }
                }
            },
            ParserState::PayloadEsc => match b {
                b'\\' => self.finish_payload(2, out),
                b']' => self.reset_to(ParserState::OscPrefix(0)),
                b'P' | b'_' | b'^' | b'X' => self.reset_to(ParserState::IgnoreString),
                0x1b => self.reset_to(ParserState::Esc),
                _ => self.reset_to(ParserState::Ground),
            },
            ParserState::Overflow => match b {
                0x07 | 0x18 | 0x1a => self.state = ParserState::Ground,
                0x1b => self.state = ParserState::OverflowEsc,
                _ => {}
            },
            ParserState::OverflowEsc => match b {
                // Drain overflowing sequence strictly through termination/abort;
                // never accept a nested OSC before the rejected sequence ends.
                b'\\' | 0x18 | 0x1a => self.state = ParserState::Ground,
                0x1b => self.state = ParserState::OverflowEsc,
                _ => self.state = ParserState::Overflow,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StripState {
    Ground,
    Prefix,
    IgnoreOsc,
    IgnoreOscEsc,
    IgnoreString,
    IgnoreStringEsc,
    DropPayload,
    DropPayloadEsc,
}

/// Streaming filter that strips EVERY `ESC ] 7501 ; ... (ST|BEL)` sequence
/// (including queries, reports, and oversized frames) from child PTY output
/// across arbitrary chunk boundaries so Sanctuary remains the sole OSC 7501
/// emitter/responder to the outer terminal (`SPEC-012`).
#[derive(Debug)]
pub struct Osc7501StripFilter {
    state: StripState,
    /// True when entering `Prefix` by aborting a non-7501 OSC whose prefix
    /// bytes were already forwarded; if the new OSC turns out to be 7501,
    /// emit `ST` (`ESC \`) before dropping it so the outer terminal closes the
    /// aborted OSC cleanly.
    from_aborted_osc: bool,
    /// Buffers at most 7 bytes (`\x1b]7501;`) while distinguishing OSC 7501
    /// from other escape sequences.
    pending: Vec<u8>,
}

impl Default for Osc7501StripFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc7501StripFilter {
    pub fn new() -> Self {
        Self {
            state: StripState::Ground,
            from_aborted_osc: false,
            pending: Vec::with_capacity(PREFIX.len()),
        }
    }

    pub const fn is_at_ground(&self) -> bool {
        matches!(self.state, StripState::Ground)
    }

    /// Filters `input`, returning `(forwarded_bytes, stripped_osc7501_count)`.
    pub fn filter(&mut self, input: &[u8]) -> (Vec<u8>, usize) {
        let mut out = Vec::with_capacity(input.len());
        let mut stripped = 0usize;
        for &b in input {
            match self.state {
                StripState::Ground => {
                    if b == 0x1b {
                        self.pending.clear();
                        self.pending.push(b);
                        self.state = StripState::Prefix;
                    } else {
                        out.push(b);
                    }
                }
                StripState::Prefix => {
                    let pos = self.pending.len();
                    if pos < PREFIX.len() && b == PREFIX[pos] {
                        self.pending.push(b);
                        if self.pending.len() == PREFIX.len() {
                            if self.from_aborted_osc {
                                out.extend_from_slice(b"\x1b\\");
                                self.from_aborted_osc = false;
                            }
                            self.pending.clear();
                            self.state = StripState::DropPayload;
                        }
                    } else if pos == 1 && matches!(b, b'P' | b'_' | b'^' | b'X') {
                        self.from_aborted_osc = false;
                        out.append(&mut self.pending);
                        out.push(b);
                        self.state = StripState::IgnoreString;
                    } else if pos == 1 && b == 0x1b {
                        self.from_aborted_osc = false;
                        out.push(0x1b);
                    } else if pos >= 2 {
                        self.from_aborted_osc = false;
                        out.append(&mut self.pending);
                        match b {
                            0x07 | 0x18 | 0x1a => {
                                out.push(b);
                                self.state = StripState::Ground;
                            }
                            0x1b => {
                                self.pending.push(0x1b);
                                self.state = StripState::IgnoreOscEsc;
                            }
                            _ => {
                                out.push(b);
                                self.state = StripState::IgnoreOsc;
                            }
                        }
                    } else {
                        self.from_aborted_osc = false;
                        out.append(&mut self.pending);
                        out.push(b);
                        self.state = StripState::Ground;
                    }
                }
                StripState::IgnoreOsc => match b {
                    0x07 | 0x18 | 0x1a => {
                        out.push(b);
                        self.state = StripState::Ground;
                    }
                    0x1b => {
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = StripState::IgnoreOscEsc;
                    }
                    _ => out.push(b),
                },
                StripState::IgnoreOscEsc => match b {
                    b'\\' => {
                        out.append(&mut self.pending);
                        out.push(b);
                        self.state = StripState::Ground;
                    }
                    b']' => {
                        // Previous OSC was aborted and a new OSC starts here.
                        // Check if the new OSC is 7501 before forwarding.
                        self.from_aborted_osc = true;
                        self.pending.push(b']');
                        self.state = StripState::Prefix;
                    }
                    b'P' | b'_' | b'^' | b'X' => {
                        out.append(&mut self.pending);
                        out.push(b);
                        self.state = StripState::IgnoreString;
                    }
                    0x1b => {
                        out.push(0x1b);
                    }
                    _ => {
                        out.append(&mut self.pending);
                        out.push(b);
                        self.state = StripState::Ground;
                    }
                },
                StripState::IgnoreString => {
                    out.push(b);
                    match b {
                        0x18 | 0x1a => self.state = StripState::Ground,
                        0x1b => self.state = StripState::IgnoreStringEsc,
                        _ => {}
                    }
                }
                StripState::IgnoreStringEsc => {
                    out.push(b);
                    match b {
                        b'\\' => self.state = StripState::Ground,
                        0x1b => {}
                        _ => self.state = StripState::IgnoreString,
                    }
                }
                StripState::DropPayload => match b {
                    0x07 | 0x18 | 0x1a => {
                        stripped += 1;
                        self.state = StripState::Ground;
                    }
                    0x1b => self.state = StripState::DropPayloadEsc,
                    _ => {}
                },
                StripState::DropPayloadEsc => match b {
                    b'\\' => {
                        stripped += 1;
                        self.state = StripState::Ground;
                    }
                    b']' => {
                        stripped += 1;
                        self.pending.clear();
                        self.pending.extend_from_slice(b"\x1b]");
                        self.state = StripState::Prefix;
                    }
                    b'P' | b'_' | b'^' | b'X' => {
                        stripped += 1;
                        out.push(0x1b);
                        out.push(b);
                        self.state = StripState::IgnoreString;
                    }
                    0x1b => {}
                    _ => {
                        stripped += 1;
                        out.push(0x1b);
                        out.push(b);
                        self.state = StripState::Ground;
                    }
                },
            }
        }
        (out, stripped)
    }

    pub fn flush(&mut self) -> Vec<u8> {
        self.state = StripState::Ground;
        self.from_aborted_osc = false;
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GoalSpec, GoalStatus, GoalStep};

    fn b64(s: &str) -> String {
        B64_ENCODER.encode(s.as_bytes())
    }

    #[test]
    fn osc_v01_valid_reports_st_bel_padding_and_unknown_keys() {
        // ST-terminated blocked report with padded base64 + unknown forward-compat key
        let seq = format!(
            "\x1b]7501;state=blocked:kind=permission:progress=50:app=claude-code:id=team/task-1:title={}:msg={}:futurekey=hello\x1b\\",
            b64("Approve tool"),
            b64("Run cargo test?")
        );
        let ev = parse_sequence(seq.as_bytes());
        assert_eq!(
            ev,
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Blocked,
                kind: Some(Osc7501Kind::Permission),
                progress: Some(50),
                app: "claude-code".to_owned(),
                id: "team/task-1".to_owned(),
                title: "Approve tool".to_owned(),
                msg: "Run cargo test?".to_owned(),
                updated_at: String::new(),
            }))
        );

        // BEL-terminated working report with unpadded base64 + duplicate key last-wins
        let unpadded = b64("Hi").trim_end_matches('=').to_owned();
        let seq_bel = format!(
            "\x1b]7501;state=idle:state=working:progress=0:progress=100:msg={unpadded}\x07"
        );
        assert_eq!(
            parse_sequence(seq_bel.as_bytes()),
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Working,
                progress: Some(100),
                msg: "Hi".to_owned(),
                ..ProgramStatus::default()
            }))
        );

        // Unknown valid-identifier kind ignored cleanly -> None; kind ignored on non-blocked
        assert_eq!(
            parse_sequence(b"\x1b]7501;state=blocked:kind=custom_future\x1b\\"),
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Blocked,
                kind: None,
                ..ProgramStatus::default()
            }))
        );
        assert_eq!(
            parse_sequence(b"\x1b]7501;state=done:kind=auth:progress=42\x1b\\"),
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Done,
                kind: None,
                progress: None,
                ..ProgramStatus::default()
            }))
        );

        // Clear with optional id and without id
        assert_eq!(
            parse_sequence(CLEAR_SEQUENCE.as_bytes()),
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Clear,
                ..ProgramStatus::default()
            }))
        );
        assert_eq!(
            parse_sequence(b"\x1b]7501;state=clear:id=a/b\x07"),
            Some(Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Clear,
                id: "a/b".to_owned(),
                ..ProgramStatus::default()
            }))
        );

        // Feature detection query
        assert_eq!(
            parse_sequence(b"\x1b]7501;?\x1b\\"),
            Some(Osc7501Event::Query)
        );
        assert_eq!(parse_sequence(b"\x1b]7501;?\x07"), Some(Osc7501Event::Query));
    }

    #[test]
    fn osc_v02_hard_4096_byte_cap_and_unterminated_overflow_bound() {
        // Construct exact 4096-byte ST sequence using unknown key padding (valid UTF-8/ASCII)
        let prefix = b"\x1b]7501;state=working:pad=";
        let pad_st = MAX_SEQUENCE_BYTES - prefix.len() - 2;
        let mut seq_4096_st = prefix.to_vec();
        seq_4096_st.extend(std::iter::repeat_n(b'a', pad_st));
        seq_4096_st.extend_from_slice(b"\x1b\\");
        assert_eq!(seq_4096_st.len(), MAX_SEQUENCE_BYTES);
        assert!(parse_sequence(&seq_4096_st).is_some());

        let mut parser = Osc7501StreamParser::new();
        assert_eq!(parser.feed_vec(&seq_4096_st).len(), 1);

        // 4097-byte ST sequence MUST be discarded whole
        let mut seq_4097_st = prefix.to_vec();
        seq_4097_st.extend(std::iter::repeat_n(b'a', pad_st + 1));
        seq_4097_st.extend_from_slice(b"\x1b\\");
        assert_eq!(seq_4097_st.len(), MAX_SEQUENCE_BYTES + 1);
        assert!(parse_sequence(&seq_4097_st).is_none());
        assert!(parser.feed_vec(&seq_4097_st).is_empty());

        // Exact 4096-byte BEL sequence passes; 4097-byte BEL fails
        let pad_bel = MAX_SEQUENCE_BYTES - prefix.len() - 1;
        let mut seq_4096_bel = prefix.to_vec();
        seq_4096_bel.extend(std::iter::repeat_n(b'b', pad_bel));
        seq_4096_bel.push(0x07);
        assert_eq!(seq_4096_bel.len(), MAX_SEQUENCE_BYTES);
        assert_eq!(parser.feed_vec(&seq_4096_bel).len(), 1);

        let mut seq_4097_bel = prefix.to_vec();
        seq_4097_bel.extend(std::iter::repeat_n(b'b', pad_bel + 1));
        seq_4097_bel.push(0x07);
        assert_eq!(seq_4097_bel.len(), MAX_SEQUENCE_BYTES + 1);
        assert!(parser.feed_vec(&seq_4097_bel).is_empty());

        // Multi-megabyte unterminated flood stays strictly bounded and recovers
        let mut flood_parser = Osc7501StreamParser::new();
        let _ = flood_parser.feed_vec(b"\x1b]7501;state=working:pad=");
        let block = vec![b'x'; 65_536];
        for _ in 0..32 {
            assert!(flood_parser.feed_vec(&block).is_empty());
            assert!(flood_parser.buf.len() <= MAX_SEQUENCE_BYTES);
        }
        assert!(flood_parser.buf.is_empty());
        // Terminate flood and immediately parse a valid frame
        let events = flood_parser.feed_vec(b"\x07\x1b]7501;state=done\x1b\\");
        assert_eq!(
            events,
            vec![Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Done,
                ..ProgramStatus::default()
            })]
        );
    }

    #[test]
    fn osc_v03_negative_rejections_fail_closed() {
        let long_app = "a".repeat(MAX_APP_BYTES + 1);
        let long_seg = "s".repeat(MAX_ID_SEGMENT_BYTES + 1);
        let nine_segs = "a/b/c/d/e/f/g/h/i";
        let long_id = format!(
            "{}/{}/{}/{}/{}",
            "a".repeat(30),
            "b".repeat(30),
            "c".repeat(30),
            "d".repeat(30),
            "e".repeat(10)
        );
        let title_193 = b64(&"t".repeat(MAX_TITLE_BYTES + 1));
        let msg_2049 = b64(&"m".repeat(MAX_MSG_BYTES + 1));
        let invalid_utf8 = B64_ENCODER.encode([0xff, 0xfe, 0xfd]);
        let c0_nul = b64("bad\0text");
        let c0_esc = b64("bad\x1b]0;pwn\x07");
        let c0_nl = b64("line1\nline2");
        let del_char = b64("bad\x7ftext");
        let c1_csi = b64("bad\u{009b}31m");
        let bidi_rlo = b64("bad\u{202e}spoof");
        let line_sep = b64("line1\u{2028}line2");
        let key_17 = "a".repeat(MAX_KEY_BYTES + 1);

        let invalid_cases: Vec<String> = vec![
            "\x1b]7501;\x1b\\".to_owned(),
            "\x1b]7501;app=demo\x1b\\".to_owned(),
            "\x1b]7501;state=bogus\x1b\\".to_owned(),
            "\x1b]7501;state=working:\x1b\\".to_owned(),
            "\x1b]7501;:state=working\x1b\\".to_owned(),
            "\x1b]7501;state=working::app=x\x1b\\".to_owned(),
            "\x1b]7501;state=working:noequals\x1b\\".to_owned(),
            "\x1b]7501;state=working:=val\x1b\\".to_owned(),
            "\x1b]7501;state=working:app=\x1b\\".to_owned(),
            "\x1b]7501;state=working:progress=101\x1b\\".to_owned(),
            "\x1b]7501;state=working:progress=-1\x1b\\".to_owned(),
            "\x1b]7501;state=working:progress=+5\x1b\\".to_owned(),
            "\x1b]7501;state=working:progress=abc\x1b\\".to_owned(),
            format!("\x1b]7501;state=working:app={long_app}\x1b\\"),
            "\x1b]7501;state=working:app=bad space\x1b\\".to_owned(),
            "\x1b]7501;state=working:app=bad=eq\x1b\\".to_owned(),
            "\x1b]7501;state=working:app=bad$punct\x1b\\".to_owned(),
            format!("\x1b]7501;state=working:id={long_seg}\x1b\\"),
            format!("\x1b]7501;state=working:id={nine_segs}\x1b\\"),
            format!("\x1b]7501;state=working:id={long_id}\x1b\\"),
            "\x1b]7501;state=working:id=/leading\x1b\\".to_owned(),
            "\x1b]7501;state=working:id=trailing/\x1b\\".to_owned(),
            "\x1b]7501;state=working:id=a//b\x1b\\".to_owned(),
            "\x1b]7501;state=working:id=bad$char\x1b\\".to_owned(),
            "\x1b]7501;state=working:msg=!!!not_base64!!!\x1b\\".to_owned(),
            "\x1b]7501;state=working:msg=abcde\x1b\\".to_owned(),
            // Partial padding (`TQ=` has len 3 with `=`) and non-zero trailing bits (`TR==`)
            "\x1b]7501;state=working:msg=TQ=\x1b\\".to_owned(),
            "\x1b]7501;state=working:msg=TR==\x1b\\".to_owned(),
            format!("\x1b]7501;state=working:title={title_193}\x1b\\"),
            format!("\x1b]7501;state=working:msg={msg_2049}\x1b\\"),
            format!("\x1b]7501;state=working:msg={invalid_utf8}\x1b\\"),
            format!("\x1b]7501;state=working:msg={c0_nul}\x1b\\"),
            format!("\x1b]7501;state=working:msg={c0_esc}\x1b\\"),
            format!("\x1b]7501;state=working:msg={c0_nl}\x1b\\"),
            format!("\x1b]7501;state=working:title={del_char}\x1b\\"),
            format!("\x1b]7501;state=working:msg={c1_csi}\x1b\\"),
            format!("\x1b]7501;state=working:msg={bidi_rlo}\x1b\\"),
            format!("\x1b]7501;state=working:msg={line_sep}\x1b\\"),
            format!("\x1b]7501;state=working:{key_17}=1\x1b\\"),
            "\x1b]7501;state=working:bad key=1\x1b\\".to_owned(),
        ];
        for case in &invalid_cases {
            assert_eq!(
                parse_sequence(case.as_bytes()),
                None,
                "invalid OSC 7501 sequence was accepted: {case:?}"
            );
        }
        // Raw control byte inside payload rejected
        assert_eq!(
            parse_sequence(b"\x1b]7501;state=working:app=a\x01b\x1b\\"),
            None
        );
    }

    #[test]
    fn osc_v04_streaming_chunk_splits_aborts_and_other_osc() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"normal output ");
        // Non-7501 OSC containing literal `7501;state=error` must be ignored
        stream.extend_from_slice(b"\x1b]0;title 7501;state=error\x07");
        // DCS passthrough string containing embedded `ESC ] 7501 ; ... BEL` must be ignored
        stream.extend_from_slice(b"\x1bPtmux;\x1b]7501;state=error\x07\x1b\\");
        // Overflowing >4096 B sequence with nested `ESC ] 7501 ; ... ST` before termination
        stream.extend_from_slice(b"\x1b]7501;state=working:pad=");
        stream.extend(std::iter::repeat_n(b'z', 4100));
        stream.extend_from_slice(b"\x1b]7501;state=error\x07");
        // Query
        stream.extend_from_slice(b"\x1b]7501;?\x1b\\");
        // Aborted by CAN (0x18)
        stream.extend_from_slice(b"\x1b]7501;state=error\x18");
        // Aborted by SUB (0x1a)
        stream.extend_from_slice(b"\x1b]7501;state=error\x1a");
        // Valid ST report
        stream.extend_from_slice(b"\x1b]7501;state=working:progress=25:app=codex\x1b\\");
        // Valid BEL report
        stream.extend_from_slice(b"middle\x1b]7501;state=blocked:kind=auth\x07tail");

        let expected = vec![
            Osc7501Event::Query,
            Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Working,
                progress: Some(25),
                app: "codex".to_owned(),
                ..ProgramStatus::default()
            }),
            Osc7501Event::Report(ProgramStatus {
                state: Osc7501State::Blocked,
                kind: Some(Osc7501Kind::Auth),
                ..ProgramStatus::default()
            }),
        ];

        for chunk_size in [1usize, 2, 3, 5, 7, 19, 64, stream.len()] {
            let mut parser = Osc7501StreamParser::new();
            let mut got = Vec::new();
            for chunk in stream.chunks(chunk_size) {
                parser.feed(chunk, &mut got);
            }
            assert_eq!(got, expected, "mismatch at chunk_size={chunk_size}");
        }
    }

    #[test]
    fn osc_v05_encode_roundtrip_sanitizers_and_state_mapping() {
        let st = ProgramStatus {
            state: Osc7501State::Blocked,
            kind: Some(Osc7501Kind::Permission),
            progress: Some(75),
            app: "sanctuary".to_owned(),
            id: "lead/exec-1".to_owned(),
            title: "Need approval".to_owned(),
            msg: "Allow deploy to staging?".to_owned(),
            updated_at: String::new(),
        };
        let encoded = encode(&st);
        assert!(encoded.is_some());
        if let Some(wire) = encoded {
            assert!(wire.starts_with("\x1b]7501;"));
            assert!(wire.ends_with("\x1b\\"));
            assert!(wire.len() <= MAX_SEQUENCE_BYTES);
            assert_eq!(parse_sequence(wire.as_bytes()), Some(Osc7501Event::Report(st)));
        }

        // Sanitizers enforce charset, preserve already-valid IDs (incl. hyphens),
        // handle UTF-8 boundaries, and strip C0/C1/bidi controls.
        assert_eq!(sanitize_id("task-"), "task-");
        assert_eq!(sanitize_id("-lead/sub-"), "-lead/sub-");
        assert_eq!(sanitize_id("my exec/sub$1///"), "my-exec/sub-1");
        assert!(is_valid_id(&sanitize_id(&"x".repeat(300))));
        assert!(id_matches_clear("team/task", "team"));
        assert!(id_matches_clear("team/task/sub", "team/task"));
        assert!(!id_matches_clear("team2/task", "team"));
        let cleaned = sanitize_text("hello\n\x1b[31mworld\u{0085}\u{202e}\u{2028}!", MAX_TITLE_BYTES);
        assert!(!cleaned.chars().any(is_forbidden_text_char));
        assert!(cleaned.contains("hello"));

        // StripFilter removes all OSC 7501 (queries, reports, oversized) across
        // 1-byte chunks while preserving normal text and non-7501 OSC/DCS.
        let mixed = b"A\x1b]0;win\x07B\x1b]7501;?\x1b\\C\x1b]7501;state=blocked:kind=auth\x07D\x1b[32mE";
        for step in [1usize, 2, 3, 7, mixed.len()] {
            let mut f = Osc7501StripFilter::new();
            let mut out = Vec::new();
            let mut stripped = 0usize;
            for ch in mixed.chunks(step) {
                let (bytes, n) = f.filter(ch);
                out.extend_from_slice(&bytes);
                stripped += n;
            }
            out.extend_from_slice(&f.flush());
            assert_eq!(out, b"A\x1b]0;win\x07BCD\x1b[32mE", "step={step}");
            assert_eq!(stripped, 2, "step={step}");
        }

        // State mapping precedence:
        // 1. Busy + GoalChain 1/4 -> working:progress=25
        let mut s = State {
            execution: "haligward lead:01".to_owned(),
            input_state: Some(WireInputState::Busy),
            goal: Some(GoalStatus {
                spec: GoalSpec {
                    id: "g1".to_owned(),
                    ..GoalSpec::default()
                },
                steps: vec![
                    GoalStep {
                        state: Some(WireGoalStepState::Satisfied),
                        ..GoalStep::default()
                    },
                    GoalStep {
                        state: Some(WireGoalStepState::Active),
                        ..GoalStep::default()
                    },
                    GoalStep {
                        state: Some(WireGoalStepState::Pending),
                        ..GoalStep::default()
                    },
                    GoalStep {
                        state: Some(WireGoalStepState::Pending),
                        ..GoalStep::default()
                    },
                ]
                .into(),
                state: WireGoalState::Active,
                ..GoalStatus::default()
            }),
            ..State::default()
        };
        let m1 = map_state_to_osc7501(&s);
        assert_eq!(m1.state, Osc7501State::Working);
        assert_eq!(m1.progress, Some(25));
        assert_eq!(m1.app, "sanctuary");
        assert_eq!(m1.id, "haligward-lead-01");

        // 2. Idle + goal satisfied -> done
        s.input_state = Some(WireInputState::Idle);
        if let Some(g) = s.goal.as_mut() {
            g.state = WireGoalState::Satisfied;
            g.completed = true;
        }
        assert_eq!(map_state_to_osc7501(&s).state, Osc7501State::Done);

        // 3. Goal stalled (exhausted) -> blocked:kind=question
        if let Some(g) = s.goal.as_mut() {
            g.state = WireGoalState::Exhausted;
            g.completed = false;
            g.last_reason = "check_cmd exit 1".to_owned();
        }
        let m_stalled = map_state_to_osc7501(&s);
        assert_eq!(m_stalled.state, Osc7501State::Blocked);
        assert_eq!(m_stalled.kind, Some(Osc7501Kind::Question));

        // 4. Child blocked preserves child's kind=permission
        s.program_status = Some(ProgramStatus {
            state: Osc7501State::Blocked,
            kind: Some(Osc7501Kind::Permission),
            app: "claude".to_owned(),
            msg: "Approve bash".to_owned(),
            ..ProgramStatus::default()
        });
        let m_child_blocked = map_state_to_osc7501(&s);
        assert_eq!(m_child_blocked.state, Osc7501State::Blocked);
        assert_eq!(m_child_blocked.kind, Some(Osc7501Kind::Permission));
        assert_eq!(m_child_blocked.msg, "Approve bash");

        // 5. security_stopped beats everything -> error
        s.security_stopped = true;
        let m_sec = map_state_to_osc7501(&s);
        assert_eq!(m_sec.state, Osc7501State::Error);
        assert_eq!(m_sec.msg, "security_stopped");
    }
}
