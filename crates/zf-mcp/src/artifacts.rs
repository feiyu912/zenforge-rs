//! Optional persistence for binary content returned by MCP tools.
//!
//! `tools/call` results may carry `content` blocks of type `image`
//! (`data` base64 + `mimeType`) or `resource` (an embedded resource whose
//! `blob` is base64). Dumping those bytes into the model's tool output would
//! flood the context window, so instead each binary block is handed to an
//! [`ArtifactSink`] (when one is configured) and replaced by a compact
//! reference line, or by a size-only omission notice when there is no sink.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;

/// Destination for binary content blocks returned by MCP tools.
///
/// Implementations store the bytes (for example in a content-addressed
/// artifact store) and return an id that the emitted reference line can
/// carry. Object-safe and callable from async code without blocking.
pub trait ArtifactSink: Send + Sync {
    /// Persists `bytes` with `mime_type` and returns the stored artifact id,
    /// or an error message when the bytes could not be stored.
    fn put(&self, mime_type: &str, bytes: &[u8]) -> Result<String, String>;
}

impl ArtifactSink for zf_store::LocalArtifactStore {
    fn put(&self, mime_type: &str, bytes: &[u8]) -> Result<String, String> {
        let ext = mime_type
            .rsplit_once('/')
            .map_or("bin", |(_, subtype)| subtype)
            .split(';')
            .next()
            .unwrap_or("bin");
        let filename = format!("mcp-artifact.{ext}");
        zf_store::LocalArtifactStore::put(self, bytes, mime_type, filename, None)
            .map(|meta| meta.id)
            .map_err(|error| error.to_string())
    }
}

/// One `tools/call` content item, flattened to what the formatter needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentBlock {
    /// A plain text block, kept verbatim.
    Text(String),
    /// A `type: "image"` block: base64 `data` and its declared mime type.
    Image { data: String, mime_type: String },
    /// A `type: "resource"` block carrying a base64 `blob`.
    Resource {
        blob: String,
        mime_type: String,
        uri: String,
    },
}

impl ContentBlock {
    /// Parses one raw `content` item; unknown or malformed items are skipped.
    pub fn from_value(value: &Value) -> Option<Self> {
        match value.get("type").and_then(Value::as_str)? {
            "text" => Some(Self::Text(
                value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )),
            "image" => Some(Self::Image {
                data: value
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                mime_type: value
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_owned(),
            }),
            "resource" => {
                let resource = value.get("resource")?;
                let blob = resource.get("blob").and_then(Value::as_str)?.to_owned();
                let mime_type = resource
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let uri = resource
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                Some(Self::Resource {
                    blob,
                    mime_type,
                    uri,
                })
            }
            _ => None,
        }
    }
}

/// Decodes `data` (base64, surrounding whitespace ignored), stores it via
/// `sink` when present, and returns the compact line that replaces the block.
///
/// * With a sink: `[artifact:image id=<id> url=/artifacts/<id> mime=<mime> bytes=<n>]`
///   (or `artifact:file` for non-image resources).
/// * Without a sink: `[image omitted: <mime>, <n> bytes]` so no base64 ever
///   reaches the model.
pub fn encode_block(
    data: &str,
    mime_type: &str,
    label: &str,
    sink: Option<&dyn ArtifactSink>,
) -> String {
    let bytes = match BASE64.decode(data.trim()) {
        Ok(bytes) => bytes,
        Err(_) => {
            return format!("[{label} omitted: invalid base64, {} chars]", data.len());
        }
    };
    encode_bytes(&bytes, mime_type, label, sink)
}

/// Applies [`encode_block`]'s sink/omission policy to already-decoded bytes.
pub fn encode_bytes(
    bytes: &[u8],
    mime_type: &str,
    label: &str,
    sink: Option<&dyn ArtifactSink>,
) -> String {
    let Some(sink) = sink else {
        return format!("[{label} omitted: {mime_type}, {} bytes]", bytes.len());
    };
    match sink.put(mime_type, bytes) {
        Ok(id) => format!(
            "[artifact:{label} id={id} url=/artifacts/{id} mime={mime_type} bytes={}]",
            bytes.len()
        ),
        Err(error) => format!(
            "[{label} omitted: could not store artifact: {error}; {mime_type}, {} bytes]",
            bytes.len()
        ),
    }
}

/// Converts one [`ContentBlock`] into its model-facing text.
///
/// Text blocks are returned unchanged. Binary blocks go through the sink or
/// become an omission notice; see [`encode_block`].
pub fn render_block(block: &ContentBlock, sink: Option<&dyn ArtifactSink>) -> String {
    match block {
        ContentBlock::Text(text) => text.clone(),
        ContentBlock::Image { data, mime_type } => encode_block(data, mime_type, "image", sink),
        ContentBlock::Resource {
            blob,
            mime_type,
            uri,
        } => {
            let label = if mime_type.starts_with("image/") {
                "image"
            } else {
                "file"
            };
            let rendered = encode_block(blob, mime_type, label, sink);
            if uri.is_empty() {
                rendered
            } else {
                format!("{rendered} source={uri}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_store_implements_the_sink() {
        let dir = tempfile::tempdir().unwrap();
        let store = zf_store::LocalArtifactStore::open(dir.path()).unwrap();
        let id = ArtifactSink::put(&store, "image/png", b"\x89PNGdata").unwrap();
        let (meta, bytes) = store.read_bytes(&id).unwrap().unwrap();
        assert_eq!(meta.mime_type, "image/png");
        assert_eq!(meta.filename, "mcp-artifact.png");
        assert_eq!(bytes, b"\x89PNGdata");
    }
}
