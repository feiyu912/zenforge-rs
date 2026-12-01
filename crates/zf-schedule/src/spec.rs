//! Parsing schedules: the accepted grammar and its canonical description.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};

use crate::error::{Result, ScheduleError};
use crate::field::{Field, parse_field};
use crate::interval::{describe, named_interval, parse_interval};

/// One parsed schedule: either a fixed interval or five cron fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// Exactly what the user wrote, trimmed.
    pub raw: String,
    /// Set for `every 30m` style schedules.
    pub interval: Option<Duration>,
    /// Set for cron-style schedules: minute, hour, day, month, weekday.
    pub fields: Vec<Field>,
}

impl Spec {
    /// Parses a schedule.
    ///
    /// Accepted forms:
    ///
    /// ```text
    /// every 30s | every 5m | every 2h        fixed interval
    /// @hourly | @daily | @weekly | @monthly  named shorthands
    /// */5 * * * *                            cron subset
    /// ```
    ///
    /// The cron subset supports `*`, numbers, ranges (`1-5`), lists (`1,15`),
    /// and steps (`*/10`, `1-30/5`). Names (`JAN`, `MON`) are not supported: a
    /// schedule that silently misses because of a typo is worse than one that
    /// refuses to parse.
    pub fn parse(spec: &str) -> Result<Self> {
        let raw = spec.trim();
        if raw.is_empty() {
            return Err(ScheduleError::EmptySpec);
        }
        let lower = raw.to_ascii_lowercase();

        if let Some(rest) = lower.strip_prefix("every ") {
            return Ok(Self {
                raw: raw.to_string(),
                interval: Some(parse_interval(rest.trim())?),
                fields: Vec::new(),
            });
        }
        if let Some(interval) = named_interval(&lower) {
            return Ok(Self {
                raw: raw.to_string(),
                interval: Some(interval),
                fields: Vec::new(),
            });
        }
        if lower == "@monthly" {
            // A month is not a fixed duration, so it becomes a real cron
            // schedule instead of an approximation.
            return Self::parse("0 0 1 * *");
        }

        let parts: Vec<&str> = raw.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(ScheduleError::Shape(spec.to_string()));
        }
        let names = ["minute", "hour", "day of month", "month", "day of week"];
        let bounds = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];
        let mut fields = Vec::with_capacity(5);
        for ((name, (min, max)), part) in names.into_iter().zip(bounds).zip(parts) {
            fields.push(parse_field(name, part, min, max)?);
        }
        Ok(Self {
            raw: raw.to_string(),
            interval: None,
            fields,
        })
    }

    /// Renders a schedule for logs.
    pub fn describe(&self) -> String {
        match self.interval {
            Some(duration) => format!("every {}", describe(duration)),
            None => self.raw.split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }
}

/// Parses a fixed UTC instant from `YYYY-MM-DD HH:MM`, for callers that need
/// determinism without a clock.
pub fn parse_utc(text: &str) -> Option<DateTime<Utc>> {
    let naive = chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M").ok()?;
    Some(Utc.from_utc_datetime(&naive))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str) -> Spec {
        Spec::parse(text).unwrap()
    }

    #[test]
    fn parses_intervals_and_shorthands() {
        for (text, secs) in [
            ("every 30s", 30),
            ("every 5m", 300),
            ("every 2h", 7200),
            ("every 5", 300),
            ("EVERY 1h", 3600),
            ("@hourly", 3600),
            ("@daily", 86_400),
            ("@weekly", 604_800),
        ] {
            assert_eq!(
                spec(text).interval,
                Some(Duration::from_secs(secs)),
                "{text}"
            );
        }
        // @monthly is a calendar schedule, not 30 days.
        let monthly = spec("@monthly");
        assert!(monthly.interval.is_none());
        assert_eq!(monthly.fields.len(), 5);
        let next = monthly
            .next(parse_utc("2024-01-31 12:00").unwrap())
            .unwrap();
        assert_eq!(
            next.format("%Y-%m-%d %H:%M").to_string(),
            "2024-02-01 00:00"
        );
        assert_eq!(monthly.describe(), "0 0 1 * *");
    }

    #[test]
    fn refuses_malformed_schedules() {
        for text in [
            "",
            "   ",
            "every",
            "every 0s",
            "every 500ms",
            "every 25h",
            "every soon",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 7",
            "*/0 * * * *",
            "5-1 * * * *",
            "JAN * * * *",
            "* * * * MON",
        ] {
            assert!(Spec::parse(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn describe_normalizes_whitespace_and_intervals() {
        assert_eq!(spec("every 10m").describe(), "every 10m");
        assert_eq!(spec("0   3  * * *").describe(), "0 3 * * *");
        assert!(!spec("0 3 * * *").describe().contains("every"));
    }
}
