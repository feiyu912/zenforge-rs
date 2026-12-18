use std::path::PathBuf;
use std::time::Duration;

/// Hard limits a single run may not exceed.
///
/// Every limit is optional; `None` (the default) leaves that dimension
/// unbounded. A run that exceeds any configured limit is aborted with
/// [`ZfError::Runtime`](crate::ZfError::Runtime) and records a `RunFailed`
/// event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunBudget {
    /// Maximum cumulative provider-reported tokens (`input + output`).
    pub max_tokens: Option<u64>,
    /// Maximum wall-clock time for the run.
    pub max_wall_time: Option<Duration>,
    /// Maximum number of tool calls executed across the run.
    pub max_tool_calls: Option<usize>,
}

impl RunBudget {
    /// True when no limit is set.
    pub fn is_unlimited(&self) -> bool {
        self.max_tokens.is_none() && self.max_wall_time.is_none() && self.max_tool_calls.is_none()
    }
}

use serde::{Deserialize, Serialize};

/// Default upper bound on model/tool turns per run — generous enough for
/// long-running `/goal`, multi-file coding, and desktop computer-use sessions
/// while still stopping true infinite loops.
pub const DEFAULT_MAX_STEPS: u32 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub max_steps: u32,
    pub workspace_root: PathBuf,
}

impl Config {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            workspace_root: workspace_root.into(),
        }
    }
}
