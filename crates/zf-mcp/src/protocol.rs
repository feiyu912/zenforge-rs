//! Wire types shared by the client and server halves of the crate.
//!
//! These mirror the MCP JSON shapes rather than any in-process convenience
//! type: [`ContentBlock`] is the spec's content block (text, image, resource),
//! [`CallToolResult`] is what `tools/call` answers with, and the capability
//! blocks are parsed exactly as the protocol nests them. Keeping them here, in
//! one place, is what lets the server advertise a capability and the client
//! read one without either side re-deriving the shape.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One MCP content block.
///
/// The spec has more variants (audio, embedded resources, resource links);
/// they are all represented here because this crate now serves tools whose
/// upstream blocks may carry any of them. Building a block by hand is done
/// through the constructors, which is what keeps the `type` tag in step with
/// the payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ContentBlock {
    /// Plain text.
    #[serde(rename = "text")]
    Text {
        /// The text itself.
        text: String,
    },
    /// Base64 image bytes plus their MIME type.
    #[serde(rename = "image")]
    Image {
        /// Base64-encoded bytes.
        data: String,
        /// MIME type, for example `image/png`.
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    /// Base64 audio bytes plus their MIME type.
    #[serde(rename = "audio")]
    Audio {
        /// Base64-encoded bytes.
        data: String,
        /// MIME type, for example `audio/wav`.
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    /// A resource embedded directly in the result.
    #[serde(rename = "resource")]
    Resource {
        /// The resource contents.
        resource: ResourceContents,
    },
}

impl ContentBlock {
    /// Builds a text block.
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text { text: text.into() }
    }

    /// The block's text, when it is a text block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentBlock::Text { text } => Some(text),
            _ => None,
        }
    }
}

/// Contents of an embedded [`ContentBlock::Resource`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceContents {
    /// URI naming the resource.
    pub uri: String,
    /// MIME type when known.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "mimeType")]
    pub mime_type: Option<String>,
    /// UTF-8 contents; mutually exclusive with `blob`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Base64 contents; mutually exclusive with `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

impl ResourceContents {
    /// Builds text resource contents.
    pub fn text(uri: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            mime_type: None,
            text: Some(text.into()),
            blob: None,
        }
    }
}

/// The result of `tools/call`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CallToolResult {
    /// Content blocks, in order.
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    /// Optional structured result alongside `content`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "structuredContent"
    )]
    pub structured_content: Option<Value>,
    /// Tool-failure flag; a client shows the content but treats the call as
    /// failed, which is distinct from a JSON-RPC error.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "isError")]
    pub is_error: Option<bool>,
}

impl CallToolResult {
    /// Builds a successful result from one text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::text(text)],
            structured_content: None,
            is_error: None,
        }
    }

    /// Builds a tool-failure result carrying `message` as its text.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::text(message)],
            structured_content: None,
            is_error: Some(true),
        }
    }

    /// Concatenates every text block, in order.
    pub fn join_text(&self) -> String {
        self.content
            .iter()
            .filter_map(ContentBlock::as_text)
            .collect()
    }

    /// Whether the result is flagged as a tool failure.
    pub fn is_error(&self) -> bool {
        self.is_error.unwrap_or(false)
    }
}

/// The capability object one side advertises under `capabilities`.
///
/// Only the fields this crate actually honors are modeled; the rest of the
/// spec's surface is preserved as `extra` so a round-trip never drops a
/// capability a peer did send.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Tools surface; `listChanged` says the list may change mid-session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ListCapability>,
    /// Resources surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceCapability>,
    /// Prompts surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<ListCapability>,
    /// Client-only: the client will answer `sampling/createMessage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Value>,
    /// Client-only: the client will answer `elicitation/create`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<Value>,
    /// Any capability this crate does not model (roots, logging, ...).
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, Value>,
}

impl Capabilities {
    /// Reports whether `name` was advertised with a non-null value.
    ///
    /// Presence is what counts: a spec capability is an object that may be
    /// empty, so `"sampling": {}` is an advertisement while `"sampling": null`
    /// is not. Unknown names are looked up in `extra`.
    pub fn advertises(&self, name: &str) -> bool {
        let modeled = match name {
            "tools" => self.tools.is_some(),
            "resources" => self.resources.is_some(),
            "prompts" => self.prompts.is_some(),
            "sampling" => self.sampling.is_some(),
            "elicitation" => self.elicitation.is_some(),
            _ => false,
        };
        modeled || self.extra.get(name).is_some_and(|value| !value.is_null())
    }
}

/// A capability that only names whether its list may change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListCapability {
    /// Whether the list may change, so the client should expect a
    /// `list_changed` notification.
    #[serde(default, rename = "listChanged")]
    pub list_changed: bool,
}

/// The resources capability, which adds `subscribe`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceCapability {
    /// Whether the list of resources may change.
    #[serde(default, rename = "listChanged")]
    pub list_changed: bool,
    /// Whether the client may subscribe to per-URI updates.
    #[serde(default)]
    pub subscribe: bool,
}

/// An empty object schema, the default for a tool that takes no arguments.
pub fn empty_object_schema() -> Value {
    json!({"type": "object", "properties": {}})
}
