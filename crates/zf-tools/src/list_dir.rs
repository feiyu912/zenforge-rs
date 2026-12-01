use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::paths;

/// List the entries of a directory inside the workspace root.
///
/// Entries are sorted by name; directories carry a trailing slash. Paths are
/// canonicalized and checked against the workspace root, so listings cannot
/// escape it.
pub struct ListDirTool {
    root: PathBuf,
}

impl ListDirTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
        })
    }
}

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List directory entries relative to the workspace root, sorted by name; directories end with `/`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative directory path inside the workspace (default \".\")"
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let dir = paths::resolve_in_root(&self.root, path)?;

        let mut entries = Vec::new();
        let mut reader = tokio::fs::read_dir(&dir).await.map_err(ZfError::Io)?;
        while let Some(entry) = reader.next_entry().await.map_err(ZfError::Io)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().await.map_err(ZfError::Io)?.is_dir();
            entries.push((name, is_dir));
        }
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let lines: Vec<String> = entries
            .into_iter()
            .map(
                |(name, is_dir)| {
                    if is_dir { format!("{name}/") } else { name }
                },
            )
            .collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_in(dir: &std::path::Path) -> ListDirTool {
        ListDirTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn lists_sorted_with_trailing_slash_for_dirs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("beta.txt"), "").unwrap();
        std::fs::write(dir.path().join("alpha.txt"), "").unwrap();
        std::fs::create_dir(dir.path().join("zeta")).unwrap();
        std::fs::create_dir(dir.path().join("gamma")).unwrap();

        let tool = tool_in(dir.path());
        let out = tool.call(serde_json::json!({})).await.unwrap();
        assert_eq!(out, "alpha.txt\nbeta.txt\ngamma/\nzeta/");
    }

    #[tokio::test]
    async fn lists_explicit_subdirectory_by_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/inner.txt"), "").unwrap();

        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "path": "sub" }))
            .await
            .unwrap();
        assert_eq!(out, "inner.txt");
    }

    #[tokio::test]
    async fn rejects_escaping_paths() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": outside.path().to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("escapes workspace"));
    }

    #[tokio::test]
    async fn rejects_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "path": "nope" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ZfError::Io(_)));
    }

    #[test]
    fn schema_takes_optional_path() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert!(schema.get("required").is_none());
        assert_eq!(schema["properties"]["path"]["type"], "string");
    }
}
