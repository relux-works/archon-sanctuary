//! Verified Sanctuary protocol core (`SPEC-010`): pure, `no_std`, zero-dependency session-host
//! state machines extracted to Lean 4 via Charon + Aeneas (`lean/SanctuaryCore/`).
#![no_std]
#![forbid(unsafe_code)]
// Refusal guards keep one branch per condition (mirroring the spec's precedence lists) so the
// Aeneas extraction stays one linear `if` per guard; merging equal branches would hide that.
#![allow(clippy::if_same_then_else)]

pub mod fence;
pub mod goal;
pub mod hooks;
pub mod mailbox;
pub mod reminders;
pub mod types;

pub use fence::*;
pub use goal::*;
pub use hooks::*;
pub use mailbox::*;
pub use reminders::*;
pub use types::*;
