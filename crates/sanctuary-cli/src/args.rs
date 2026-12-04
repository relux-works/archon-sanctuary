use crate::{CliError, Result, duration::duration};
use std::{collections::BTreeMap, time::Duration};

/// Go flags: one or two dashes, no bundles, last scalar wins, repeated values
/// retain order. Also accepts flags after positional feature keys / seat names.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    values: BTreeMap<String, Vec<String>>,
    pub positional: Vec<String>,
}
impl Flags {
    pub fn parse(args: &[String], strings: &str, booleans: &str) -> Result<Self> {
        let mut result = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                result.positional.extend(iter.cloned());
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                result.positional.push(arg.clone());
                continue;
            }
            let raw = arg
                .strip_prefix("--")
                .or_else(|| arg.strip_prefix('-'))
                .unwrap_or(arg);
            let (name, inline) = match raw.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (raw, None),
            };
            let is_bool = booleans.split_whitespace().any(|s| s == name);
            if !is_bool && !strings.split_whitespace().any(|s| s == name) {
                return Err(CliError::args(format!("unknown_flag: {name}")));
            }
            let value = if is_bool {
                parse_bool(inline.unwrap_or("true"))?.to_string()
            } else {
                inline
                    .map(str::to_owned)
                    .or_else(|| iter.next().cloned())
                    .ok_or_else(|| CliError::args(format!("missing_flag_value: {name}")))?
            };
            let canonical = match name {
                "session" => "execution",
                "target-socket" => "notify-socket",
                _ => name,
            };
            result
                .values
                .entry(canonical.into())
                .or_default()
                .push(value);
        }
        Ok(result)
    }
    pub fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .and_then(|v| v.last())
            .map(String::as_str)
    }
    pub fn value<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }
    pub fn string(&self, key: &str) -> String {
        self.value(key, "").to_owned()
    }
    pub fn optional(&self, key: &str) -> Option<String> {
        self.get(key).filter(|s| !s.is_empty()).map(str::to_owned)
    }
    pub fn all(&self, key: &str) -> &[String] {
        self.values.get(key).map(Vec::as_slice).unwrap_or(&[])
    }
    pub fn boolean(&self, key: &str, default: bool) -> bool {
        self.get(key).map_or(default, |s| s == "true")
    }
    pub fn number(&self, key: &str, default: i64) -> Result<i64> {
        self.get(key).map_or(Ok(default), |s| {
            s.parse()
                .map_err(|_| CliError::args(format!("invalid_{key}")))
        })
    }
    pub fn duration(&self, key: &str, default: &str) -> Result<Duration> {
        duration(self.value(key, default))
    }
    pub fn no_positionals(&self) -> Result<()> {
        if self.positional.is_empty() {
            Ok(())
        } else {
            Err(CliError::args("unexpected_arguments"))
        }
    }
}
pub fn parse_bool(value: &str) -> Result<bool> {
    match value {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err(CliError::args("invalid_boolean")),
    }
}
