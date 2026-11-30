//! The model's JSON answer and the tolerant reader for it.

use serde::Deserialize;

use crate::error::{MemoryError, Result};
use crate::format::single_line;

/// One wire memory from the model's JSON answer.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WireMemory {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub citations: Vec<String>,
}

#[derive(Deserialize)]
struct WireMemories {
    #[serde(default)]
    memories: Vec<WireMemory>,
}

/// Reads the model's JSON, tolerating a fenced code block, which models
/// produce even when asked not to, and surrounding prose.
pub fn parse_memories(output: &str) -> Result<Vec<WireMemory>> {
    let text = strip_fence(output.trim());
    let start = text.find('{').ok_or(MemoryError::NoJson)?;
    let end = text.rfind('}').ok_or(MemoryError::NoJson)?;
    if end < start {
        return Err(MemoryError::NoJson);
    }
    let wire: WireMemories = serde_json::from_str(&text[start..=end])?;
    Ok(wire.memories)
}

fn strip_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = match rest.find('\n') {
        Some(index) => &rest[index + 1..],
        None => rest,
    };
    rest.trim()
        .strip_suffix("```")
        .map(str::trim)
        .unwrap_or_else(|| rest.trim())
}

/// Flattens each label and drops the ones that became empty.
pub(crate) fn clean_list(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| single_line(value))
        .filter(|value| !value.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_fenced_answers() {
        let plain = parse_memories(r#"{"memories":[{"text":"a"}]}"#).unwrap();
        assert_eq!(plain.len(), 1);

        let fenced = parse_memories("```json\n{\"memories\":[{\"text\":\"b\"}]}\n```").unwrap();
        assert_eq!(fenced[0].text, "b");

        let empty = parse_memories(r#"{"memories":[]}"#).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn rejects_answers_without_a_json_object() {
        let err = parse_memories("nothing here").unwrap_err();
        assert!(matches!(err, MemoryError::NoJson));
        let err = parse_memories("{ not json }").unwrap_err();
        assert!(matches!(err, MemoryError::InvalidJson(_)));
        assert_eq!(clean_list(&[" a ".into(), "  ".into()]), vec!["a"]);
    }
}
