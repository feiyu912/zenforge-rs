pub mod read_file;
pub mod registry;

pub use read_file::ReadFileTool;
pub use registry::ToolRegistry;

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
