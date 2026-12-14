use std::collections::HashMap;

use serde_json::Value;

use crate::types::{StepOutcome, StepStatus};

/// Replaces every `{{<step_id>.output}}` placeholder in the string values of
/// `args` with the referenced step's output.
///
/// The walk is recursive: nested objects and arrays are covered. Only strings
/// are templates; numbers, booleans and null are copied as they are. A
/// placeholder that names a step with no completed output is an error, which
/// the engine turns into that step's failure.
pub(crate) fn substitute(
    args: &Value,
    outcomes: &HashMap<String, StepOutcome>,
) -> Result<Value, String> {
    match args {
        Value::String(text) => Ok(Value::String(substitute_string(text, outcomes)?)),
        Value::Array(items) => {
            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                resolved.push(substitute(item, outcomes)?);
            }
            Ok(Value::Array(resolved))
        }
        Value::Object(fields) => {
            let mut resolved = serde_json::Map::with_capacity(fields.len());
            for (key, value) in fields {
                resolved.insert(key.clone(), substitute(value, outcomes)?);
            }
            Ok(Value::Object(resolved))
        }
        other => Ok(other.clone()),
    }
}

/// Renders one string, rejecting malformed or unresolvable placeholders.
fn substitute_string(
    text: &str,
    outcomes: &HashMap<String, StepOutcome>,
) -> Result<String, String> {
    let mut rendered = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            return Err(format!(
                "unterminated `{{{{` placeholder in template `{text}`"
            ));
        };
        let key = after_open[..end].trim();
        let step_id = key
            .strip_suffix(".output")
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                format!("template reference `{key}` is not a `<step_id>.output` reference")
            })?;
        let output = outcomes
            .get(step_id)
            .and_then(|outcome| match (&outcome.status, &outcome.output) {
                (StepStatus::Completed, Some(output)) => Some(output),
                _ => None,
            })
            .ok_or_else(|| {
                format!("template references step `{step_id}`, which has not produced output")
            })?;
        rendered.push_str(output);
        rest = &after_open[end + 2..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn outcomes() -> HashMap<String, StepOutcome> {
        HashMap::from([
            (
                "a".to_string(),
                StepOutcome::completed("a", "A".to_string()),
            ),
            (
                "b".to_string(),
                StepOutcome::completed("b", "B".to_string()),
            ),
        ])
    }

    #[test]
    fn replaces_every_occurrence_in_one_string() {
        let resolved = substitute(
            &json!("{{a.output}}-{{b.output}}-{{a.output}}"),
            &outcomes(),
        )
        .unwrap();
        assert_eq!(resolved, json!("A-B-A"));
    }

    #[test]
    fn walks_nested_objects_and_arrays() {
        let args = json!({
            "text": "{{a.output}}",
            "nested": {"list": ["x{{b.output}}", 7, null], "flag": true},
            "plain": 3
        });
        let resolved = substitute(&args, &outcomes()).unwrap();
        assert_eq!(
            resolved,
            json!({
                "text": "A",
                "nested": {"list": ["xB", 7, null], "flag": true},
                "plain": 3
            })
        );
    }

    #[test]
    fn tolerates_spaces_inside_placeholders() {
        let resolved = substitute(&json!("{{ a.output }}"), &outcomes()).unwrap();
        assert_eq!(resolved, json!("A"));
    }

    #[test]
    fn rejects_a_step_that_has_not_completed() {
        let mut outcomes = outcomes();
        outcomes.insert(
            "c".to_string(),
            StepOutcome::failed("c", "boom".to_string()),
        );
        let error = substitute(&json!("{{c.output}}"), &outcomes).unwrap_err();
        assert!(error.contains("`c`"), "{error}");
        assert!(error.contains("has not produced output"), "{error}");
    }

    #[test]
    fn rejects_an_unknown_step() {
        let error = substitute(&json!("{{missing.output}}"), &outcomes()).unwrap_err();
        assert!(error.contains("`missing`"), "{error}");
    }

    #[test]
    fn rejects_a_reference_that_is_not_an_output() {
        let error = substitute(&json!("{{a}}"), &outcomes()).unwrap_err();
        assert!(error.contains("`a`"), "{error}");
        assert!(error.contains(".output"), "{error}");
    }

    #[test]
    fn rejects_an_unterminated_placeholder() {
        let error = substitute(&json!("{{a.output"), &outcomes()).unwrap_err();
        assert!(error.contains("unterminated"), "{error}");
    }
}
