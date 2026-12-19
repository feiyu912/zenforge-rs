use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::paths;

/// Write a UTF-8 text file inside the workspace root.
///
/// The parent directory must already exist. Paths are canonicalized and
/// checked against the workspace root, so writes cannot escape it.
pub struct WriteFileTool {
    root: PathBuf,
}

impl WriteFileTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
        })
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create or overwrite a UTF-8 text file relative to the workspace root."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Relative path inside the workspace" },
                "content": { "type": "string", "description": "Full file contents to write" }
            },
            "required": ["path", "content"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `path`".into()))?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `content`".into()))?;
        let target = paths::resolve_in_root_allow_missing(&self.root, path)?;
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(ZfError::Io)?;
        }
        tokio::fs::write(&target, content.as_bytes())
            .await
            .map_err(ZfError::Io)?;
        Ok(format!("wrote {} bytes to {path}", content.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_in(dir: &std::path::Path) -> WriteFileTool {
        WriteFileTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn writes_new_file_relative_to_root() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "path": "note.txt", "content": "hello\n" }))
            .await
            .unwrap();
        assert!(out.contains("6 bytes"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "hello\n"
        );
    }

    #[tokio::test]
    async fn overwrites_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "old contents\n").unwrap();
        let tool = tool_in(dir.path());
        tool.call(serde_json::json!({ "path": "note.txt", "content": "new" }))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "new"
        );
    }

    #[tokio::test]
    async fn writes_into_existing_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let tool = tool_in(dir.path());
        tool.call(serde_json::json!({ "path": "sub/note.txt", "content": "nested" }))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sub/note.txt")).unwrap(),
            "nested"
        );
    }

    #[tokio::test]
    async fn rejects_escaping_paths() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("escaped.txt");
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": target.to_str().unwrap(), "content": "x" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("escapes workspace"));
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn rejects_missing_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": "missing/note.txt", "content": "x" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ZfError::Io(_)));
    }

    #[tokio::test]
    async fn rejects_missing_content_argument() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": "note.txt" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("`content`"));
    }

    #[test]
    fn schema_requires_path_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"][0], "path");
        assert_eq!(schema["required"][1], "content");
    }
}
