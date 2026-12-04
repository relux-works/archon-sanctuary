#![forbid(unsafe_code)]
//! Private, crash-durable persistence for Sanctuary (SPEC-011).
//! No process signalling, socket reclamation, or session state transitions live
//! here. Callers supply states admitted by the core; the store checks integrity.

mod config;
mod error;
mod paths;
mod session;

pub use config::*;
pub use error::StoreError;
pub use paths::*;
pub use session::{HostLockGuard, SessionStore, is_lock_held, validate_state};
