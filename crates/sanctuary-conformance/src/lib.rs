#![forbid(unsafe_code)]
//! Executable CONF-006/CONF-007 harness. Missing process backends are explicit
//! skips, never passing mock evidence. SANCTUARY_REQUIRE_LIVE fails closed.
pub mod core_vectors;
pub mod harness;
pub mod live;
pub mod shell;
