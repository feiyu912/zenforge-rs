use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// One turn of a model conversation.
///
/// `role` and `content` are the historical minimum. The remaining fields let
/// the protocol survive real multi-turn tool calling: `tool_calls` carries the
/// calls an assistant turn requested, `tool_call_id` links a tool result back
/// to the call it answers, and `is_error` marks a failed tool result.
///
/// Every extra field is skipped when empty/default, so messages written by
/// older versions serialize exactly as before and older JSON still parses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
}

/// One image attached to a user message.
///
/// `data_base64` is the raw base64 payload (no `data:` prefix); `artifact_id`
/// optionally links back to a blob in the server's artifact store so history
/// endpoints can reference it by URL without re-sending the bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub media_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            is_error: false,
            images: Vec::new(),
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    pub fn tool(content: impl Into<String>) -> Self {
        Self::new(Role::Tool, content)
    }

    pub fn user_with_images(content: impl Into<String>, images: Vec<ImageAttachment>) -> Self {
        Self {
            images,
            ..Self::new(Role::User, content)
        }
    }

    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self {
            tool_calls,
            ..Self::new(Role::Assistant, content)
        }
    }

    pub fn tool_result(
        call_id: impl Into<String>,
        output: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            tool_call_id: Some(call_id.into()),
            is_error,
            ..Self::new(Role::Tool, output)
        }
    }
}

/// A tool definition passed to the model so it can decide what to call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_json_without_new_fields_still_parses() {
        let msg: Message = serde_json::from_str(r#"{"role":"user","content":"hi"}"#).unwrap();
        assert_eq!(msg.role, Role::User);
        assert!(msg.tool_calls.is_empty());
        assert_eq!(msg.tool_call_id, None);
        assert!(!msg.is_error);
    }

    #[test]
    fn default_fields_are_skipped_when_serializing() {
        let line = serde_json::to_string(&Message::user("hi")).unwrap();
        assert!(!line.contains("tool_calls"));
        assert!(!line.contains("tool_call_id"));
        assert!(!line.contains("is_error"));
        assert!(!line.contains("images"));
    }

    #[test]
    fn user_with_images_roundtrips() {
        let image = ImageAttachment {
            media_type: "image/png".into(),
            data_base64: "aGVsbG8=".into(),
            artifact_id: Some("art_1".into()),
            filename: Some("shot.png".into()),
        };
        let msg = Message::user_with_images("what is this?", vec![image.clone()]);
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.content, "what is this?");
        let line = serde_json::to_string(&msg).unwrap();
        assert!(line.contains("images"));
        let back: Message = serde_json::from_str(&line).unwrap();
        assert_eq!(back, msg);
        assert_eq!(back.images, vec![image]);

        // A minimal image (media_type only) still parses; empty optionals and
        // data are skipped on serialize.
        let bare: ImageAttachment = serde_json::from_str(r#"{"media_type":"image/jpeg"}"#).unwrap();
        assert_eq!(bare.data_base64, "");
        assert_eq!(bare.artifact_id, None);
        let serialized = serde_json::to_string(&bare).unwrap();
        assert_eq!(serialized, r#"{"media_type":"image/jpeg"}"#);
    }

    #[test]
    fn assistant_tool_calls_and_tool_result_roundtrip() {
        let call = ToolCall {
            call_id: "call-1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.txt"}),
        };
        let assistant = Message::assistant_with_tool_calls("", vec![call.clone()]);
        let line = serde_json::to_string(&assistant).unwrap();
        assert!(line.contains("tool_calls"));
        let back: Message = serde_json::from_str(&line).unwrap();
        assert_eq!(back.tool_calls, vec![call]);

        let result = Message::tool_result("call-1", "boom", true);
        assert_eq!(result.role, Role::Tool);
        assert_eq!(result.tool_call_id.as_deref(), Some("call-1"));
        assert!(result.is_error);
    }

    #[test]
    fn tool_spec_roundtrip() {
        let spec = ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: serde_json::json!({"type": "object"}),
        };
        let back: ToolSpec = serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
        assert_eq!(back, spec);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub call_id: String,
    pub name: String,
    pub args: serde_json::Value,
}
