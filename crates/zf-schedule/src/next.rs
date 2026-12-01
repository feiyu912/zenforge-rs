//! Answering "when does this schedule run next?" and "does it fire now?".

use chrono::{DateTime, Datelike, Days, TimeZone, Timelike, Utc};

use crate::spec::Spec;

/// How far [`Spec::next`] searches before declaring a schedule dead.
const HORIZON_YEARS: u32 = 5;

impl Spec {
    /// Returns the next firing strictly after `after`, or `None` when the
    /// schedule can never match again (an impossible date such as 31
    /// February). A caller must treat `None` as "stop", not "wait forever".
    ///
    /// The search jumps whole days, hours and minutes at a time instead of
    /// stepping one minute at a time, so even a sparse schedule such as
    /// `0 0 29 2 *` resolves quickly; the horizon still bounds the scan so an
    /// impossible schedule terminates.
    pub fn next(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if let Some(interval) = self.interval {
            let millis = i64::try_from(interval.as_millis()).ok()?;
            return after.checked_add_signed(chrono::TimeDelta::milliseconds(millis));
        }
        if self.fields.len() != 5 {
            return None;
        }
        let base = after.with_second(0)?.with_nanosecond(0)?;
        let mut candidate = base.checked_add_signed(chrono::TimeDelta::minutes(1))?;
        let horizon = candidate.checked_add_months(chrono::Months::new(HORIZON_YEARS * 12))?;
        while candidate < horizon {
            let [minute, hour, day, month, weekday] = &self.fields[..] else {
                return None;
            };
            if !month.allows(i64::from(candidate.month()))
                || !day.allows(i64::from(candidate.day()))
                || !weekday.allows(i64::from(candidate.weekday().num_days_from_sunday()))
            {
                candidate = next_midnight(candidate)?;
                continue;
            }
            if !hour.allows(i64::from(candidate.hour())) {
                candidate = candidate
                    .with_minute(0)?
                    .checked_add_signed(chrono::TimeDelta::hours(1))?;
                continue;
            }
            if !minute.allows(i64::from(candidate.minute())) {
                candidate = candidate.checked_add_signed(chrono::TimeDelta::minutes(1))?;
                continue;
            }
            return Some(candidate);
        }
        None
    }

    /// Reports whether `when` falls on a minute this schedule fires on.
    ///
    /// Interval schedules fire at no particular minute, so they never match.
    pub fn matches(&self, when: DateTime<Utc>) -> bool {
        if self.interval.is_some() || self.fields.len() != 5 {
            return false;
        }
        let values = [
            i64::from(when.minute()),
            i64::from(when.hour()),
            i64::from(when.day()),
            i64::from(when.month()),
            i64::from(when.weekday().num_days_from_sunday()),
        ];
        self.fields
            .iter()
            .zip(values)
            .all(|(field, value)| field.allows(value))
    }
}

/// The first instant of the following day.
fn next_midnight(at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let date = at.date_naive().checked_add_days(Days::new(1))?;
    Some(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?))
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::spec::parse_utc;

    fn spec(text: &str) -> Spec {
        Spec::parse(text).unwrap()
    }

    fn at(text: &str) -> DateTime<Utc> {
        parse_utc(text).unwrap()
    }

    fn minute(at: DateTime<Utc>) -> String {
        at.format("%Y-%m-%d %H:%M").to_string()
    }

    #[test]
    fn next_follows_cron_fields() {
        let base = at("2024-03-01 10:00"); // Friday
        for (text, want) in [
            ("*/15 * * * *", "2024-03-01 10:15"),
            ("5 3 * * *", "2024-03-02 03:05"),
            ("0 0 1 * *", "2024-04-01 00:00"),
            ("30 9 * * 1", "2024-03-04 09:30"),
            ("0 12 1,15 * *", "2024-03-01 12:00"),
            ("0 0-6/2 * * *", "2024-03-02 00:00"),
        ] {
            assert_eq!(minute(spec(text).next(base).unwrap()), want, "{text}");
        }
        // The next match is always strictly after the given instant, so a
        // scheduler that fires exactly on the minute does not fire twice.
        let exact = at("2024-03-01 10:15");
        assert!(spec("* * * * *").next(exact).unwrap() > exact);
        // An impossible date terminates instead of scanning forever.
        assert!(spec("0 0 31 2 *").next(base).is_none());
        // Interval schedules step from the instant they are asked about.
        let interval = spec("every 10m");
        assert_eq!(interval.next(base).unwrap() - base, TimeDelta::minutes(10));
    }

    #[test]
    fn matches_reads_every_field() {
        let schedule = spec("30 9 1,15 * 1");
        // Monday the 1st at 09:30 matches.
        assert!(schedule.matches(at("2024-01-01 09:30")));
        // Wrong minute, hour, day of month, and weekday do not.
        assert!(!schedule.matches(at("2024-01-01 09:31")));
        assert!(!schedule.matches(at("2024-01-01 10:30")));
        assert!(!schedule.matches(at("2024-01-08 09:30")));
        assert!(!schedule.matches(at("2024-02-01 09:30")));
        // Interval schedules fire at no particular minute.
        assert!(!spec("every 10m").matches(at("2024-01-01 09:30")));
    }
}
