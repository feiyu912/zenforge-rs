//! One cron field: its bounds and the explicit set of values it allows.

use crate::error::{Result, ScheduleError};

/// A single cron field's allowed values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Human name, used in error messages.
    pub name: &'static str,
    /// Inclusive lower bound.
    pub min: i64,
    /// Inclusive upper bound.
    pub max: i64,
    /// True for a bare `*`, which matches every bounded value.
    pub any: bool,
    /// Explicit allowed values; sorted and deduplicated.
    pub values: Vec<i64>,
}

impl Field {
    /// Reports whether `value` is allowed. A wildcard allows every bounded
    /// value even though `values` stays empty for it.
    pub fn allows(&self, value: i64) -> bool {
        if self.any {
            return (self.min..=self.max).contains(&value);
        }
        self.values.binary_search(&value).is_ok()
    }

    /// Reports whether this field matches every possible value.
    pub fn is_any(&self) -> bool {
        self.any
    }
}

/// Parses one field.
///
/// Accepted item forms: `*`, `n`, `a-b`, each optionally followed by `/step`
/// (`*/10`, `1-30/5`). Comma separated lists combine any of them.
pub(crate) fn parse_field(name: &'static str, text: &str, min: i64, max: i64) -> Result<Field> {
    let mut field = Field {
        name,
        min,
        max,
        any: false,
        values: Vec::new(),
    };
    if text == "*" {
        field.any = true;
        return Ok(field);
    }

    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err(ScheduleError::Field(format!(
                "{name} field {text:?} has an empty item"
            )));
        }
        let (base, step) = match item.split_once('/') {
            Some((base, step)) => {
                let parsed: i64 = step.trim().parse().map_err(|_| {
                    ScheduleError::Field(format!(
                        "{name} field step {step:?} is not a positive number"
                    ))
                })?;
                if parsed <= 0 {
                    return Err(ScheduleError::Field(format!(
                        "{name} field step {step:?} is not a positive number"
                    )));
                }
                (base.trim(), parsed)
            }
            None => (item, 1),
        };

        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((left, right)) = base.split_once('-') {
            let start: i64 = left.trim().parse().map_err(|_| {
                ScheduleError::Field(format!("{name} field {base:?} is not a number or range"))
            })?;
            let end: i64 = right.trim().parse().map_err(|_| {
                ScheduleError::Field(format!("{name} field {base:?} has a bad range end"))
            })?;
            (start, end)
        } else {
            let value: i64 = base.parse().map_err(|_| {
                ScheduleError::Field(format!(
                    "{name} field {base:?} is not a number, range, or *"
                ))
            })?;
            (value, value)
        };

        if start < min || end > max {
            return Err(ScheduleError::Field(format!(
                "{name} field {base:?} is outside {min}-{max}"
            )));
        }
        if start > end {
            return Err(ScheduleError::Field(format!(
                "{name} field {base:?} has a range that runs backwards"
            )));
        }
        let mut value = start;
        while value <= end {
            field.values.push(value);
            value += step;
        }
    }

    if field.values.is_empty() {
        return Err(ScheduleError::Field(format!(
            "{name} field {text:?} matches nothing"
        )));
    }
    field.values.sort_unstable();
    field.values.dedup();
    Ok(field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_and_ranges_expand_to_explicit_values() {
        let field = parse_field("minute", "*/20", 0, 59).unwrap();
        assert!(!field.is_any());
        assert!(field.allows(0));
        assert!(field.allows(20));
        assert!(field.allows(40));
        assert!(!field.allows(30));

        let ranged = parse_field("hour", "0-6/2", 0, 23).unwrap();
        assert_eq!(ranged.values, vec![0, 2, 4, 6]);

        let listed = parse_field("day of month", "1,15,20-21", 1, 31).unwrap();
        assert_eq!(listed.values, vec![1, 15, 20, 21]);

        let any = parse_field("minute", "*", 0, 59).unwrap();
        assert!(any.is_any());
        assert!(any.allows(59));
    }

    #[test]
    fn refuses_malformed_fields() {
        for text in ["", "1,,2", "1-", "-5", "a", "60", "5-1", "*/0", "*/x"] {
            assert!(
                parse_field("minute", text, 0, 59).is_err(),
                "{text:?} was accepted"
            );
        }
    }
}
