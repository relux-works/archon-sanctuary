#![forbid(unsafe_code)]
//! Go-compatible frontend. Runtime and durable state remain owned by the
//! pinned transport/store APIs; argument validation has no side effects.

pub mod args;
mod bootstrap;
mod commands;
pub use bootstrap::bootstrap;
pub mod duration;
mod host;
pub mod terminal;
pub use commands::run;

#[derive(Debug)]
pub struct CliError {
    pub exit: u8,
    pub message: String,
}
pub type Result<T> = std::result::Result<T, CliError>;
impl CliError {
    pub fn args(message: impl Into<String>) -> Self {
        Self {
            exit: 2,
            message: message.into(),
        }
    }
    pub fn runtime(message: impl Into<String>) -> Self {
        Self {
            exit: 1,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CliError {}
impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::runtime(error.to_string())
    }
}
impl From<serde_json::Error> for CliError {
    fn from(error: serde_json::Error) -> Self {
        Self::runtime(error.to_string())
    }
}
impl From<sanctuary_transport::TransportError> for CliError {
    fn from(error: sanctuary_transport::TransportError) -> Self {
        Self::runtime(error.to_string())
    }
}
impl From<sanctuary_store::StoreError> for CliError {
    fn from(error: sanctuary_store::StoreError) -> Self {
        Self::runtime(error.to_string())
    }
}
pub fn first_env(keys: &[&str]) -> String {
    first_env_with(keys, |key| std::env::var(key).ok())
}
pub fn first_env_with(keys: &[&str], lookup: impl Fn(&str) -> Option<String>) -> String {
    keys.iter()
        .filter_map(|key| lookup(key))
        .map(|s| s.trim().to_owned())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
pub const EXECUTION_ENV: &[&str] = &[
    "HALIGWARD_SESSION_EXECUTION",
    "ARCHON_SESSION_EXECUTION",
    "CURATOR_SESSION_EXECUTION",
];
pub const SELF_TOKEN_ENV: &[&str] = &[
    "HALIGWARD_SESSION_SELF_TOKEN",
    "ARCHON_SESSION_SELF_TOKEN",
    "CURATOR_SESSION_SELF_TOKEN",
];
