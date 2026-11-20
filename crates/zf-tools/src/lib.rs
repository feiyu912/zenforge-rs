pub mod list_dir;
pub mod paths;
pub mod read_file;
pub mod registry;
pub mod shell;
pub mod write_file;

pub use list_dir::ListDirTool;
pub use read_file::ReadFileTool;
pub use registry::ToolRegistry;
pub use shell::ShellTool;
pub use write_file::WriteFileTool;

use async_trait::async_trait;
use serde_json::Value;
use zf_core::Result;

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;
    async fn call(&self, args: Value) -> Result<String>;
}
