use crate::{CliError, Result};
use std::time::Duration;

/// Go time.ParseDuration units, decimal components and signed i64 ns bound.
/// Integer arithmetic avoids losing nanoseconds in large compound durations.
pub fn parse_go_duration(value: &str) -> Result<i64> {
    let bad = || CliError::args(format!("invalid_duration: {value}"));
    let (negative, mut rest) = if let Some(s) = value.strip_prefix('-') {
        (true, s)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    if rest == "0" {
        return Ok(0);
    }
    if rest.is_empty() {
        return Err(bad());
    }
    let mut total = 0u128;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .ok_or_else(bad)?;
        let number = &rest[..end];
        rest = &rest[end..];
        let (unit, multiplier) = [
            ("ns", 1u128),
            ("us", 1_000),
            ("µs", 1_000),
            ("μs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))
        .ok_or_else(bad)?;
        rest = &rest[unit.len()..];
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        if (whole.is_empty() && fraction.is_empty())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(bad());
        }
        let whole = if whole.is_empty() {
            0
        } else {
            whole.parse::<u128>().map_err(|_| bad())?
        };
        let fraction = &fraction[..fraction.len().min(24)];
        let fractional = if fraction.is_empty() {
            0
        } else {
            fraction
                .parse::<u128>()
                .map_err(|_| bad())?
                .checked_mul(multiplier)
                .ok_or_else(bad)?
                / 10u128.pow(fraction.len() as u32)
        };
        total = total
            .checked_add(whole.checked_mul(multiplier).ok_or_else(bad)?)
            .and_then(|n| n.checked_add(fractional))
            .ok_or_else(bad)?;
        if total > i64::MAX as u128 + u128::from(negative) {
            return Err(bad());
        }
    }
    let signed = if negative {
        -(total as i128)
    } else {
        total as i128
    };
    i64::try_from(signed).map_err(|_| bad())
}
pub fn duration(value: &str) -> Result<Duration> {
    let nanos = parse_go_duration(value)?;
    Ok(Duration::from_nanos(
        u64::try_from(nanos).map_err(|_| CliError::args("negative_duration"))?,
    ))
}
pub fn reminder_seconds(value: &str) -> Result<i64> {
    let d = duration(value)?;
    if !d.is_zero() && d < Duration::from_secs(1) {
        return Err(CliError::args("reminder_duration_below_one_second"));
    }
    i64::try_from(d.as_secs()).map_err(|_| CliError::args("invalid_reminder_duration"))
}
