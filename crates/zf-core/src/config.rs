use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub max_steps: u32,
    pub workspace_root: PathBuf,
}

impl Config {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            max_steps: 16,
            workspace_root: workspace_root.into(),
        }
    }
}
