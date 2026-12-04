//! Test harness crate for `sanctuary-core`: unit tests, proptest FSM invariants and the executable
//! `CONF-006` vector runner live under `tests/`.
#![forbid(unsafe_code)]

/// The crate under test, re-exported for harness code.
pub use sanctuary_core as core_under_test;
