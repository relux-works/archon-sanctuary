#![forbid(unsafe_code)]
//! Go-compatible Sanctuary persistence and socket contracts (SPEC-011).
//!
//! State and responses accept additive fields. Inbound control frames and local
//! launch/runtime contracts reject unknown fields. Byte slices use Go base64.

mod codec;
mod enums;
mod model;
mod notice;
pub mod osc7501;
mod rpc;

pub use codec::{GO_ZERO_TIME, GoBytes, GoRawJson, GoSlice, to_go_json, to_go_json_pretty};
pub use enums::*;
pub use model::*;
pub use notice::{NoticeError, digest_notice_mode, is_scalar, validate_notice, validate_selection};
pub use osc7501::{
    Osc7501Event, Osc7501Kind, Osc7501State, Osc7501StreamParser, Osc7501StripFilter, ProgramStatus,
};
pub use rpc::*;

pub const MAX_FRAME_BYTES: usize = 65_536;
pub const MAX_NOTICE_PAYLOAD: usize = 32_768;
pub const MAX_RECORDS: usize = 32;
pub const MAX_SOCKET_PATH_BYTES: usize = 100;
pub const MAX_CONCURRENT_RPC: usize = 32;
pub const MAX_WAIT_SUBSCRIBERS: usize = 16;
pub const RUNNER_PROTOCOL_VERSION: i64 = 4;
pub const RUNNER_WRITE_RECEIPT_VERSION: i64 = 1;
pub const RUNNER_MAX_OUTPUT: usize = 69_633;
pub const RUNNER_MAX_WRITE: usize = 32_768;
pub const MAX_RUNTIME_PROVIDER_RESPONSE: usize = 262_144;
