//! Fixed-interval schedule shorthands: `every 5m`, `@hourly`, `@daily`.

use std::time::Duration;

use crate::error::{Result, ScheduleError};

/// Longest interval accepted, so a schedule cannot become a hot loop.
const MAX_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Lower bound for an interval.
const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// Maps the named shorthands to an interval.
///
/// `@monthly` is deliberately absent: a month is not a fixed duration, so the
/// caller turns it into a cron schedule instead of an approximation.
pub(crate) fn named_interval(text: &str) -> Option<Duration> {
    match text {
        "@hourly" => Some(Duration::from_secs(60 * 60)),
        "@daily" | "@midnight" => Some(Duration::from_secs(24 * 60 * 60)),
        "@weekly" => Some(Duration::from_secs(7 * 24 * 60 * 60)),
        _ => None,
    }
}

/// Parses the text after `every `.
///
/// A bare number means minutes, matching how people write it (`every 5`).
pub(crate) fn parse_interval(text: &str) -> Result<Duration> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ScheduleError::Duration(String::new()));
    }
    let normalized = if trimmed.chars().all(|c| c.is_ascii_digit()) {
        format!("{trimmed}m")
    } else {
        trimmed.to_string()
    };
    let duration = parse_human_duration(&normalized)
        .ok_or_else(|| ScheduleError::Duration(normalized.clone()))?;
    if duration < MIN_INTERVAL {
        return Err(ScheduleError::IntervalTooShort(render(duration)));
    }
    if duration > MAX_INTERVAL {
        return Err(ScheduleError::IntervalTooLong(render(duration)));
    }
    Ok(duration)
}

/// Renders an interval the way `Describe` reports it.
pub(crate) fn render(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        // Go prints whole durations without a fractional part.
        return format!("{}s", duration.as_secs());
    }
    format!("{:.3}s", duration.as_secs_f64())
}

/// Renders an interval as the compact form a log line wants (`5m`, `2h`, `30s`).
pub(crate) fn describe(duration: Duration) -> String {
    let secs = duration.as_secs();
    if duration.subsec_nanos() != 0 {
        return render(duration);
    }
    if secs.is_multiple_of(24 * 60 * 60) {
        format!("{}h", secs / (24 * 60 * 60) * 24)
    } else if secs.is_multiple_of(60 * 60) {
        format!("{}h", secs / (60 * 60))
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Parses Go-style durations (`300ms`, `90s`, `1h30m`) into a `Duration`.
///
/// This is a small, strict subset of Go's `time.ParseDuration`: only `ms`,
/// `s`, `m`, and `h` units are accepted, each optionally fractional, and the
/// whole text must be consumed.
fn parse_human_duration(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut total = 0f64;
    let mut any = false;
    while !rest.is_empty() {
        let number_end = rest
            .char_indices()
            .find(|(_, c)| c.is_ascii_alphabetic())
            .map(|(index, _)| index)?;
        let number: f64 = rest[..number_end].parse().ok()?;
        rest = &rest[number_end..];
        let unit_end = rest
            .char_indices()
            .find(|(_, c)| !c.is_ascii_alphabetic())
            .map(|(index, _)| index)
            .unwrap_or(rest.len());
        let (unit, tail) = rest.split_at(unit_end);
        let scale = match unit {
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        total += number * scale;
        any = true;
        rest = tail;
    }
    if !any {
        return None;
    }
    Duration::try_from_secs_f64(total).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_intervals_with_and_without_units() {
        assert_eq!(parse_interval("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_interval("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_interval("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_interval("5").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_interval("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(named_interval("@hourly"), Some(Duration::from_secs(3600)));
        assert_eq!(named_interval("@monthly"), None);
    }

    #[test]
    fn rejects_intervals_outside_the_bounds() {
        for text in ["", "0s", "500ms", "25h", "soon", "1d", "-5m", "5x"] {
            assert!(parse_interval(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn describe_prefers_the_coarsest_whole_unit() {
        assert_eq!(describe(Duration::from_secs(600)), "10m");
        assert_eq!(describe(Duration::from_secs(7200)), "2h");
        assert_eq!(describe(Duration::from_secs(172_800)), "48h");
        assert_eq!(describe(Duration::from_secs(45)), "45s");
        assert_eq!(render(Duration::from_secs(600)), "600s");
    }
}
