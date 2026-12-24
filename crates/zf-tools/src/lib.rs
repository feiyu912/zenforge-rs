pub mod apply_patch;
pub mod diff;
pub mod html_text;
pub mod list_dir;
pub mod paths;
pub mod read_file;
pub mod registry;
pub mod shell;
pub mod shared_cache;
pub mod web_fetch;
pub mod web_search;
pub mod workspace;
pub mod write_file;

pub use apply_patch::ApplyPatchTool;
pub use list_dir::ListDirTool;
pub use read_file::ReadFileTool;
pub use registry::ToolRegistry;
pub use shared_cache::{SharedToolCache, ToolCacheStats};
pub use shell::ShellTool;
pub use web_fetch::WebFetchTool;
pub use web_search::WebSearchTool;
pub use workspace::{FindFilesTool, GrepFilesTool};
pub use write_file::WriteFileTool;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use zf_core::Result;

impl ToolRegistry {
    /// Build a registry holding every built-in workspace tool bound to `root`.
    ///
    /// Registers the file, search, patch and web tools, all confined to
    /// `root` (the shell tool only by working directory).
    pub fn with_builtins(root: impl AsRef<Path>) -> Result<ToolRegistry> {
        let root = root.as_ref();
        let mut registry = ToolRegistry::new();
        register_workspace_tools(&mut registry, root)?;
        registry.register(Arc::new(ShellTool::new(root)?));
        Ok(registry)
    }

    /// Like [`ToolRegistry::with_builtins`] but every shell command is routed
    /// through the given sandbox backend.
    pub fn with_builtins_sandboxed(
        root: impl AsRef<Path>,
        sandbox: Arc<dyn zf_sandbox::Sandbox>,
    ) -> Result<ToolRegistry> {
        let root = root.as_ref();
        let mut registry = ToolRegistry::new();
        register_workspace_tools(&mut registry, root)?;
        registry.register(Arc::new(ShellTool::with_sandbox(root, sandbox)?));
        Ok(registry)
    }
}

/// Register every root-bound tool that does not depend on a shell backend.
fn register_workspace_tools(registry: &mut ToolRegistry, root: &Path) -> Result<()> {
    registry.register(Arc::new(ReadFileTool::new(root)?));
    registry.register(Arc::new(WriteFileTool::new(root)?));
    registry.register(Arc::new(ListDirTool::new(root)?));
    registry.register(Arc::new(ApplyPatchTool::new(root)?));
    registry.register(Arc::new(GrepFilesTool::new(root)?));
    registry.register(Arc::new(FindFilesTool::new(root)?));
    registry.register(Arc::new(WebFetchTool::new()));
    registry.register(Arc::new(WebSearchTool::new()));
    Ok(())
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;

    /// Whether this tool only reads state and never mutates the workspace.
    ///
    /// Read-only tools are safe to schedule concurrently; mutating tools must
    /// run serially. Defaults to `false` so a new tool is treated as unsafe
    /// until it opts in.
    fn is_read_only(&self) -> bool {
        false
    }

    async fn call(&self, args: Value) -> Result<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_builtins_registers_all_tools() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::with_builtins(dir.path()).unwrap();
        let expected = [
            "apply_patch",
            "find_files",
            "grep_files",
            "list_dir",
            "read_file",
            "shell",
            "web_fetch",
            "web_search",
            "write_file",
        ];
        assert_eq!(registry.names(), expected);
        for name in expected {
            assert!(registry.get(name).is_some(), "missing `{name}`");
        }
    }

    #[tokio::test]
    async fn with_builtins_tools_share_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::with_builtins(dir.path()).unwrap();

        registry
            .get("write_file")
            .unwrap()
            .call(serde_json::json!({ "path": "note.txt", "content": "hi\n" }))
            .await
            .unwrap();

        let read_back = registry
            .get("read_file")
            .unwrap()
            .call(serde_json::json!({ "path": "note.txt" }))
            .await
            .unwrap();
        assert_eq!(read_back, "hi\n");

        let listing = registry
            .get("list_dir")
            .unwrap()
            .call(serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(listing, "note.txt");

        let ran = registry
            .get("shell")
            .unwrap()
            .call(serde_json::json!({ "command": "cat note.txt" }))
            .await
            .unwrap();
        assert_eq!(ran, "hi\n");
    }

    #[test]
    fn with_builtins_requires_an_existing_root() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(ToolRegistry::with_builtins(missing).is_err());
    }

    #[test]
    fn read_only_tools_are_marked_and_mutators_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::with_builtins(dir.path()).unwrap();
        for name in [
            "read_file",
            "list_dir",
            "grep_files",
            "find_files",
            "web_fetch",
            "web_search",
        ] {
            assert!(
                registry.get(name).unwrap().is_read_only(),
                "`{name}` should be read-only"
            );
        }
        for name in ["write_file", "shell", "apply_patch"] {
            assert!(
                !registry.get(name).unwrap().is_read_only(),
                "`{name}` should be treated as a mutator"
            );
        }
    }
}
