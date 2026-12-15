use serde::{Deserialize, Serialize};

/// A reference to a stored artifact (a binary or text blob kept out of the
/// conversation itself).
///
/// Only the metadata travels with a message or event; the bytes live in an
/// artifact store keyed by `id` and addressed back through `sha256`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub id: String,
    pub sha256: String,
    pub mime_type: String,
    pub filename: String,
    pub size_bytes: u64,
}

/// One part of a multimodal tool output.
///
/// The historical tool output is a plain string; `Text` keeps that shape
/// usable alongside structured data and artifact references. Serialized as
/// `{"type": "<kind>", "value": <payload>}` where the kind is `"text"`,
/// `"structured"`, `"image_ref"` or `"file_ref"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ToolOutputPart {
    Text(String),
    Structured(serde_json::Value),
    ImageRef(ArtifactRef),
    FileRef(ArtifactRef),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ref() -> ArtifactRef {
        ArtifactRef {
            id: "art_abc123".into(),
            sha256: "deadbeef".into(),
            mime_type: "image/png".into(),
            filename: "shot.png".into(),
            size_bytes: 42,
        }
    }

    #[test]
    fn artifact_ref_roundtrips() {
        let artifact = sample_ref();
        let line = serde_json::to_string(&artifact).unwrap();
        let back: ArtifactRef = serde_json::from_str(&line).unwrap();
        assert_eq!(back, artifact);
    }

    #[test]
    fn tool_output_parts_are_tagged_and_roundtrip() {
        let parts = vec![
            ToolOutputPart::Text("hello".into()),
            ToolOutputPart::Structured(serde_json::json!({ "rows": 2 })),
            ToolOutputPart::ImageRef(sample_ref()),
            ToolOutputPart::FileRef(sample_ref()),
        ];
        let lines: Vec<String> = parts
            .iter()
            .map(|part| serde_json::to_string(part).unwrap())
            .collect();
        for (line, tag) in lines.iter().zip([
            "\"type\":\"text\",\"value\":\"hello\"",
            "\"type\":\"structured\"",
            "\"type\":\"image_ref\"",
            "\"type\":\"file_ref\"",
        ]) {
            assert!(line.contains(tag), "{line} missing {tag}");
        }
        for (line, part) in lines.iter().zip(&parts) {
            let back: ToolOutputPart = serde_json::from_str(line).unwrap();
            assert_eq!(&back, part);
        }
    }
}
