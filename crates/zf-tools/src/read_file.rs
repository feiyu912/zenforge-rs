use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;

pub struct ReadFileTool {
    root: PathBuf,
}

impl ReadFileTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().canonicalize().map_err(ZfError::Io)?;
        Ok(Self { root })
    }

    fn resolve(&self, path: &str) -> Result<PathBuf> {
        let canonical = self.root.join(path).canonicalize().map_err(ZfError::Io)?;
        if !canonical.starts_with(&self.root) {
            return Err(ZfError::Tool(format!("path escapes workspace: {path}")));
        }
        Ok(canonical)
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a UTF-8 text file relative to the workspace root."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Relative path inside the workspace" }
            },
            "required": ["path"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `path`".into()))?;
        tokio::fs::read_to_string(self.resolve(path)?)
            .await
            .map_err(ZfError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_in(dir: &std::path::Path) -> ReadFileTool {
        ReadFileTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn reads_file_relative_to_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello from disk\n").unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "path": "note.txt" }))
            .await
            .unwrap();
        assert_eq!(out, "hello from disk\n");
    }

    #[tokio::test]
    async fn rejects_escaping_paths() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "top secret").unwrap();

        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": outside_file.to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("tool error"));
    }

    #[tokio::test]
    async fn rejects_missing_path_argument() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        assert!(tool.call(serde_json::json!({})).await.is_err());
    }

    #[test]
    fn schema_is_object_with_required_path() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"][0], "path");
    }
}
