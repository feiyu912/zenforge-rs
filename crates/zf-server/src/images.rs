//! Multimodal image inputs accepted by the run and bot message endpoints.
//!
//! Each [`ImageInput`] carries either an `artifact_id` pointing at a blob in
//! the server's artifact store or an inline base64 payload (optionally a
//! `data:<mime>;base64,` URL). Both resolve to a [`zf_core::ImageAttachment`]
//! for the model request, and inline payloads are also persisted to the
//! artifact store when one is configured so history endpoints can reference
//! them by URL without re-sending bytes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use zf_core::ImageAttachment;

use crate::AppState;

/// Default user text attached to an image-only turn (`prompt` was blank).
pub const DEFAULT_IMAGE_PROMPT: &str = "Please inspect the attached image(s).";

/// One image supplied on a request body.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ImageInput {
    #[serde(default)]
    pub artifact_id: Option<String>,
    #[serde(default)]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
}

impl ImageInput {
    fn trimmed_artifact_id(&self) -> Option<&str> {
        self.artifact_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    fn trimmed_data(&self) -> Option<&str> {
        self.data_base64
            .as_deref()
            .map(str::trim)
            .filter(|data| !data.is_empty())
    }

    fn trimmed_media_type(&self) -> Option<&str> {
        self.media_type
            .as_deref()
            .map(str::trim)
            .filter(|mime| !mime.is_empty())
    }

    fn trimmed_filename(&self) -> Option<&str> {
        self.filename
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

/// Finalizes the user text for one turn: keeps a non-blank prompt as-is,
/// substitutes [`DEFAULT_IMAGE_PROMPT`] when the prompt is blank but images
/// are attached, and returns `None` when both are empty so callers can answer
/// `400`.
pub(crate) fn finalize_prompt(prompt: &str, images: &[ImageAttachment]) -> Option<String> {
    let trimmed = prompt.trim();
    if !trimmed.is_empty() {
        return Some(prompt.to_string());
    }
    if images.is_empty() {
        None
    } else {
        Some(DEFAULT_IMAGE_PROMPT.to_string())
    }
}

/// Resolves a list of [`ImageInput`]s into model-ready attachments.
///
/// Unresolvable inputs (unknown artifact id, invalid base64, missing payload)
/// are skipped rather than failing the whole turn so half-broken paste events
/// never block text delivery.
pub(crate) fn resolve(
    state: &AppState,
    inputs: Vec<ImageInput>,
    run_id: Option<&str>,
) -> Vec<ImageAttachment> {
    let mut out = Vec::with_capacity(inputs.len());
    for input in inputs {
        if let Some(attachment) = resolve_one(state, &input, run_id) {
            out.push(attachment);
        }
    }
    out
}

fn resolve_one(
    state: &AppState,
    input: &ImageInput,
    run_id: Option<&str>,
) -> Option<ImageAttachment> {
    let store = state.artifacts.as_deref();

    if let Some(id) = input.trimmed_artifact_id() {
        if let Some(store) = store
            && let Ok(Some((meta, bytes))) = store.read_bytes(id)
        {
            return Some(ImageAttachment {
                media_type: input
                    .trimmed_media_type()
                    .map(str::to_string)
                    .unwrap_or(meta.mime_type),
                data_base64: BASE64.encode(&bytes),
                artifact_id: Some(id.to_string()),
                filename: input
                    .trimmed_filename()
                    .map(str::to_string)
                    .or(Some(meta.filename)),
            });
        }
        // Without a store (or for an unknown id) an inline payload can still
        // carry the bytes alongside the id.
    }

    let raw = input.trimmed_data()?;
    let (detected_media_type, data) = split_data_url(raw);
    let media_type = input
        .trimmed_media_type()
        .map(str::to_string)
        .or(detected_media_type)
        .unwrap_or_else(|| "image/png".to_string());

    // Persist the inline payload so history can reference it by URL.
    let artifact_id = match (store, BASE64.decode(&data)) {
        (Some(store), Ok(bytes)) => {
            let filename = input.trimmed_filename().unwrap_or("image");
            store
                .put(&bytes, media_type.as_str(), filename, run_id)
                .ok()
                .map(|meta| meta.id)
        }
        _ => None,
    };

    Some(ImageAttachment {
        media_type,
        data_base64: data,
        artifact_id,
        filename: input.trimmed_filename().map(str::to_string),
    })
}

/// Strips an optional `data:<mime>;base64,` prefix, returning the declared
/// media type and the raw base64 payload. Plain base64 passes through.
fn split_data_url(raw: &str) -> (Option<String>, String) {
    let Some(rest) = raw.strip_prefix("data:") else {
        return (None, raw.to_string());
    };
    let Some((meta, payload)) = rest.split_once(',') else {
        return (None, raw.to_string());
    };
    let media_type = meta
        .strip_suffix(";base64")
        .or_else(|| meta.split(';').next())
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .map(str::to_string);
    (media_type, payload.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_data_url_handles_data_urls_and_plain_base64() {
        let (mt, data) = split_data_url("data:image/png;base64,aGVsbG8=");
        assert_eq!(mt.as_deref(), Some("image/png"));
        assert_eq!(data, "aGVsbG8=");

        let (mt, data) = split_data_url("data:image/jpeg;base64,AAAA");
        assert_eq!(mt.as_deref(), Some("image/jpeg"));
        assert_eq!(data, "AAAA");

        let (mt, data) = split_data_url("aGVsbG8=");
        assert_eq!(mt, None);
        assert_eq!(data, "aGVsbG8=");

        // A malformed data URL with no comma is left untouched.
        let (mt, data) = split_data_url("data:image/png;base64");
        assert_eq!(mt, None);
        assert_eq!(data, "data:image/png;base64");
    }
}
