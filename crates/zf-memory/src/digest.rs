//! A deliberately lossy digest of what a finished run is worth remembering.

use std::collections::HashSet;

use serde_json::Value;

/// Caps the rendered event trail.
pub const MAX_DIGEST_EVENTS: usize = 200;
/// Caps each collected list.
const MAX_DIGEST_LIST: usize = 100;

/// What a distiller is given about a finished run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    pub run_id: String,
    pub project: String,
    pub task: String,
    pub output: String,
    pub commands: Vec<String>,
    pub failures: Vec<String>,
    pub files: Vec<String>,
    /// The run's event trail, already rendered as text and bounded.
    pub events: String,
}

/// Folds run events into the shape of the run: what was attempted, what
/// failed, what changed. Unknown events are counted but not interpreted, so a
/// new event type cannot break memory.
#[derive(Debug, Clone, Default)]
pub struct RunDigest {
    task: String,
    output: String,
    commands: Vec<String>,
    failures: Vec<String>,
    files: Vec<String>,
    events: Vec<String>,
}

impl RunDigest {
    /// Starts a digest for a task.
    pub fn new(task: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            ..Self::default()
        }
    }

    /// Folds one run event into the digest.
    pub fn observe(&mut self, event_type: &str, payload: &Value) {
        match event_type {
            "run.done" => {
                if let Some(output) = payload.get("output").and_then(Value::as_str) {
                    self.output = output.to_string();
                }
            }
            "tool.call" => {
                let command = match payload.get("arguments") {
                    Some(arguments) => command_from_arguments(arguments),
                    None => String::new(),
                };
                if !command.trim().is_empty() {
                    push_bounded(&mut self.commands, command);
                }
            }
            "tool.error" => {
                let message = payload
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .or_else(|| payload.get("message").and_then(Value::as_str))
                    .unwrap_or_default();
                if !message.is_empty() {
                    push_bounded(&mut self.failures, message.to_string());
                }
            }
            "workspace.changed" => {
                let path = payload
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|path| !path.is_empty());
                if let Some(path) = path {
                    push_bounded(&mut self.files, path.to_string());
                }
            }
            _ => {}
        }
        if self.events.len() < MAX_DIGEST_EVENTS {
            self.events.push(event_type.to_string());
        }
    }

    /// Renders the digest for a distiller.
    pub fn summary(&self, run_id: &str, project: &str) -> RunSummary {
        let mut seen = HashSet::new();
        let files = self
            .files
            .iter()
            .filter(|path| seen.insert(path.as_str()))
            .cloned()
            .collect();
        RunSummary {
            run_id: run_id.to_string(),
            project: project.to_string(),
            task: self.task.clone(),
            output: self.output.clone(),
            commands: self.commands.clone(),
            failures: self.failures.clone(),
            files,
            events: self.events.join(" "),
        }
    }
}

/// Extracts a shell command from a tool call's arguments. Unknown shapes are
/// ignored rather than guessed at.
fn command_from_arguments(raw: &Value) -> String {
    match raw {
        Value::Object(map) => {
            for key in ["command", "cmd", "script"] {
                let text = map.get(key).and_then(Value::as_str);
                if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                    return text.to_string();
                }
            }
            String::new()
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(decoded) => command_from_arguments(&decoded),
                Err(_) => String::new(),
            }
        }
        _ => String::new(),
    }
}

fn push_bounded(values: &mut Vec<String>, value: String) {
    if values.len() < MAX_DIGEST_LIST {
        values.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn digest_collects_the_shape_of_the_run() {
        let mut digest = RunDigest::new("fix the build");
        digest.observe(
            "tool.call",
            &json!({"arguments": {"command": "cargo test"}}),
        );
        digest.observe(
            "tool.call",
            &json!({"arguments": "{\"cmd\":\"cargo clippy\"}"}),
        );
        digest.observe("tool.error", &json!({"error": "test failed"}));
        digest.observe("workspace.changed", &json!({"path": "src/lib.rs"}));
        digest.observe("workspace.changed", &json!({"path": "src/lib.rs"}));
        digest.observe("run.done", &json!({"output": "green"}));
        digest.observe("custom.event", &json!({}));

        let summary = digest.summary("run_1", "/repo/a");
        assert_eq!(summary.task, "fix the build");
        assert_eq!(summary.output, "green");
        assert_eq!(summary.commands, vec!["cargo test", "cargo clippy"]);
        assert_eq!(summary.failures, vec!["test failed"]);
        assert_eq!(summary.files, vec!["src/lib.rs"]);
        assert!(summary.events.contains("custom.event"));
        assert_eq!(summary.run_id, "run_1");
        assert_eq!(summary.project, "/repo/a");
    }
}
