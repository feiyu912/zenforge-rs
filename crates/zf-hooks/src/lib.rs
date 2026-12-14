//! Lifecycle hooks (Wave 2C port of `zenforge/hooks`).
//!
//! A hook is an operator-configured command that runs at a lifecycle point and
//! may observe, annotate, rewrite or refuse what the agent is about to do.
//! The contract mirrors the Go implementation:
//!
//! - the engine writes a JSON event payload to the hook's stdin;
//! - exit `0` with empty stdout means "no opinion";
//! - exit `0` with a JSON object on stdout selects `allow`/`block`, may inject
//!   context or rewrite a tool call's arguments;
//! - exit `2` blocks, using stderr as the reason;
//! - any other exit code is a failure. A failure only blocks when the hook
//!   opted into [`HookCommand::fail_closed`], so one broken script cannot make
//!   the agent unusable by default.
//!
//! The engine is independent of the agent runtime: it takes a [`Request`] and
//! returns an [`Outcome`]. [`HookMiddleware`] is the small mounting surface a
//! runner uses for `PreToolUse`/`PostToolUse`; model and run-end hooks use
//! [`Engine::run`] directly.
//!
//! Supported events are [`Event::SessionStart`], [`Event::UserPromptSubmit`],
//! [`Event::PreToolUse`], [`Event::PostToolUse`], [`Event::PreModel`],
//! [`Event::PostModel`], [`Event::Stop`] and [`Event::OnRunEnd`].

mod engine;
mod middleware;

pub use engine::{Engine, EngineOptions, HookRunner, ProcessOutput, ProcessRunner};
pub use middleware::{HookDecision, HookMiddleware, ToolHook, run_one as run_tool_hook};

use std::collections::BTreeMap;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

/// Default bound on one hook run when neither the hook nor the engine sets
/// one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default cap on captured hook output kept in an [`Entry`].
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// A lifecycle point a hook can run at.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "PascalCase")]
pub enum Event {
    /// Runs once when a run begins.
    #[default]
    SessionStart,
    /// Runs when a task is submitted, before the model sees it.
    UserPromptSubmit,
    /// Runs before a tool call; may block or rewrite the arguments.
    PreToolUse,
    /// Runs after a tool call; may add context or reject the result.
    PostToolUse,
    /// Runs before a model request.
    PreModel,
    /// Runs after a model response.
    PostModel,
    /// Runs when the agent is about to finish; may block that.
    Stop,
    /// Runs once when a run ends, after the terminal event.
    OnRunEnd,
}

impl Event {
    /// Every supported event.
    pub const ALL: [Event; 8] = [
        Event::SessionStart,
        Event::UserPromptSubmit,
        Event::PreToolUse,
        Event::PostToolUse,
        Event::PreModel,
        Event::PostModel,
        Event::Stop,
        Event::OnRunEnd,
    ];

    /// The events whose matcher is applied, because they name a tool.
    pub const MATCHER_EVENTS: [Event; 2] = [Event::PreToolUse, Event::PostToolUse];

    /// The wire name, for example `"PreToolUse"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Event::SessionStart => "SessionStart",
            Event::UserPromptSubmit => "UserPromptSubmit",
            Event::PreToolUse => "PreToolUse",
            Event::PostToolUse => "PostToolUse",
            Event::PreModel => "PreModel",
            Event::PostModel => "PostModel",
            Event::Stop => "Stop",
            Event::OnRunEnd => "OnRunEnd",
        }
    }

    /// Reports whether a matcher is meaningful for this event.
    pub fn has_matcher(self) -> bool {
        Self::MATCHER_EVENTS.contains(&self)
    }
}

/// Resolves an event name case- and separator-insensitively.
///
/// `PreToolUse`, `pre_tool_use`, `pre-tool-use` and `pretooluse` all name the
/// same event, because hook configuration is written by hand.
///
/// # Errors
///
/// Returns [`HookError::Config`] for an unknown name.
pub fn parse_event(name: &str) -> std::result::Result<Event, HookError> {
    let normalized = normalize_name(name);
    for event in Event::ALL {
        if normalize_name(event.as_str()) == normalized {
            return Ok(event);
        }
    }
    // A convenient alias for the run-end hook.
    if normalized == "runend" {
        return Ok(Event::OnRunEnd);
    }
    let known: Vec<&str> = Event::ALL.iter().map(|event| event.as_str()).collect();
    Err(HookError::Config(format!(
        "unknown hook event {name:?} (want {})",
        known.join(", ")
    )))
}

fn normalize_name(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|ch| !matches!(ch, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// One configured hook.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookCommand {
    /// Restricts the hook to tool names (a regular expression). Only
    /// `PreToolUse` and `PostToolUse` consult it; empty matches everything.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub matcher: String,
    /// Shell command line to run. Required.
    pub command: String,
    /// Human-readable description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Per-hook timeout; `None` uses the engine default.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "timeout_wire"
    )]
    pub timeout: Option<Duration>,
    /// Turns a hook failure into a block. Off by default.
    #[serde(rename = "failClosed", alias = "fail_closed", default)]
    pub fail_closed: bool,
}

impl HookCommand {
    /// Builds a hook running `command`.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            matcher: String::new(),
            command: command.into(),
            description: String::new(),
            timeout: None,
            fail_closed: false,
        }
    }

    /// Restricts the hook to tools matching `matcher`.
    pub fn with_matcher(mut self, matcher: impl Into<String>) -> Self {
        self.matcher = matcher.into();
        self
    }

    /// Sets a per-hook timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Makes hook failures refuse the action.
    pub fn fail_closed(mut self, fail_closed: bool) -> Self {
        self.fail_closed = fail_closed;
        self
    }
}

/// A validated set of hooks per event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Config {
    hooks: BTreeMap<Event, Vec<HookCommand>>,
}

impl Config {
    /// An empty configuration (no hooks, nothing blocks).
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one hook for `event`.
    pub fn insert(&mut self, event: Event, command: HookCommand) -> &mut Self {
        self.hooks.entry(event).or_default().push(command);
        self
    }

    /// The hooks configured for `event`, in insertion order.
    pub fn get(&self, event: Event) -> &[HookCommand] {
        self.hooks.get(&event).map_or(&[], Vec::as_slice)
    }

    /// Iterates over every event that has hooks.
    pub fn iter(&self) -> impl Iterator<Item = (&Event, &Vec<HookCommand>)> {
        self.hooks.iter()
    }

    /// Reports whether no hook is configured.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// Number of configured events.
    pub fn len(&self) -> usize {
        self.hooks.len()
    }

    /// Rejects a configuration the engine cannot honour.
    ///
    /// # Errors
    ///
    /// Returns [`HookError::Config`] for an empty command, a matcher on an
    /// event that never names a tool, or a negative timeout, and
    /// [`HookError::Matcher`] for an invalid regex.
    pub fn validate(&self) -> std::result::Result<(), HookError> {
        for (event, commands) in &self.hooks {
            if commands.is_empty() {
                return Err(HookError::Config(format!(
                    "hook event {} has no commands",
                    event.as_str()
                )));
            }
            for (index, command) in commands.iter().enumerate() {
                if command.command.trim().is_empty() {
                    return Err(HookError::Config(format!(
                        "{} hook {index} has an empty command",
                        event.as_str()
                    )));
                }
                if !command.matcher.is_empty() && !event.has_matcher() {
                    return Err(HookError::Config(format!(
                        "{} hook {index} sets a matcher, which only {} hooks use",
                        event.as_str(),
                        Event::MATCHER_EVENTS
                            .iter()
                            .map(|event| event.as_str())
                            .collect::<Vec<_>>()
                            .join(" and ")
                    )));
                }
                if let Some(timeout) = command.timeout
                    && timeout.is_zero()
                {
                    return Err(HookError::Config(format!(
                        "{} hook {index} has a zero timeout",
                        event.as_str()
                    )));
                }
                if !command.matcher.is_empty() {
                    Regex::new(&command.matcher).map_err(|source| HookError::Matcher {
                        matcher: command.matcher.clone(),
                        source,
                    })?;
                }
            }
        }
        Ok(())
    }
}

impl From<BTreeMap<Event, Vec<HookCommand>>> for Config {
    fn from(hooks: BTreeMap<Event, Vec<HookCommand>>) -> Self {
        Self { hooks }
    }
}

/// One hook dispatch.
#[derive(Debug, Clone)]
pub struct Request {
    /// The lifecycle point.
    pub event: Event,
    /// Session the run belongs to.
    pub session_id: String,
    /// Run identifier.
    pub run_id: String,
    /// Working directory hooks run in.
    pub cwd: String,
    /// Tool name for the tool events.
    pub tool_name: String,
    /// Tool arguments for the tool events.
    pub tool_input: Map<String, Value>,
    /// Tool output for `PostToolUse`.
    pub tool_output: String,
    /// Tool error for `PostToolUse`.
    pub tool_error: String,
    /// Submitted task for `UserPromptSubmit` and model events.
    pub prompt: String,
    /// Why the agent intends to stop, for `Stop`/`OnRunEnd`.
    pub stop_reason: String,
}

impl Request {
    /// Builds an empty request for `event`.
    pub fn new(event: Event) -> Self {
        Self {
            event,
            session_id: String::new(),
            run_id: String::new(),
            cwd: String::new(),
            tool_name: String::new(),
            tool_input: Map::new(),
            tool_output: String::new(),
            tool_error: String::new(),
            prompt: String::new(),
            stop_reason: String::new(),
        }
    }

    /// Sets the session id.
    pub fn with_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = session_id.into();
        self
    }

    /// Sets the run id.
    pub fn with_run(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    /// Sets the tool identity and arguments.
    pub fn with_tool(mut self, name: impl Into<String>, input: Map<String, Value>) -> Self {
        self.tool_name = name.into();
        self.tool_input = input;
        self
    }

    /// Sets the tool output.
    pub fn with_tool_output(mut self, output: impl Into<String>) -> Self {
        self.tool_output = output.into();
        self
    }

    /// Sets the tool error.
    pub fn with_tool_error(mut self, error: impl Into<String>) -> Self {
        self.tool_error = error.into();
        self
    }

    /// Sets the submitted prompt.
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = prompt.into();
        self
    }

    /// Sets the stop reason.
    pub fn with_stop_reason(mut self, reason: impl Into<String>) -> Self {
        self.stop_reason = reason.into();
        self
    }
}

/// How one hook run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The hook ran and its decision was applied.
    Success,
    /// The hook blocked the action.
    Blocked,
    /// The hook could not produce a decision.
    Failed,
    /// The hook did not match the dispatch.
    Skipped,
}

/// The outcome of one configured hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Configured command line.
    pub command: String,
    /// Configured matcher.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub matcher: String,
    /// Per-hook status.
    pub status: Status,
    /// Exit code when the hook ran.
    #[serde(rename = "exitCode", default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why the hook blocked or failed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Human-readable stdout from the hook.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub feedback: String,
    /// Captured stderr.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stderr: String,
    /// Wall-clock duration in milliseconds.
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    /// Whether the hook was killed by its timeout.
    #[serde(rename = "timedOut", default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
}

impl Entry {
    fn skipped(command: &HookCommand) -> Self {
        Self {
            command: command.command.clone(),
            matcher: command.matcher.clone(),
            status: Status::Skipped,
            exit_code: None,
            reason: String::new(),
            feedback: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            timed_out: false,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The aggregate decision of every matching hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// The dispatched event.
    pub event: Event,
    /// Per-hook results, in configuration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
    /// Whether any matching hook blocked the action.
    pub blocked: bool,
    /// Why the action was blocked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Whether the agent may continue (the wire `continue` field).
    #[serde(rename = "continue")]
    pub should_continue: bool,
    /// Reason attached to `continue: false`.
    #[serde(
        rename = "stopReason",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub stop_reason: String,
    /// Message for the user.
    #[serde(
        rename = "systemMessage",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub system_message: String,
    /// Ask the runtime to hide the hook output.
    #[serde(rename = "suppressOutput", default)]
    pub suppress_output: bool,
    /// Extra context for the conversation.
    #[serde(
        rename = "additionalContext",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub additional_context: String,
    /// Replacement tool arguments from a `PreToolUse` hook.
    #[serde(
        rename = "updatedInput",
        default,
        skip_serializing_if = "Map::is_empty"
    )]
    pub updated_input: Map<String, Value>,
}

impl Outcome {
    /// A non-blocking outcome that lets processing continue.
    pub fn new(event: Event) -> Self {
        Self {
            event,
            entries: Vec::new(),
            blocked: false,
            reason: String::new(),
            should_continue: true,
            stop_reason: String::new(),
            system_message: String::new(),
            suppress_output: false,
            additional_context: String::new(),
            updated_input: Map::new(),
        }
    }

    /// The refusal message, or `None` when not blocked.
    pub fn block_message(&self) -> Option<&str> {
        if !self.blocked {
            return None;
        }
        Some(if self.reason.trim().is_empty() {
            "blocked by a hook"
        } else {
            &self.reason
        })
    }

    /// The hooks that failed.
    pub fn failed(&self) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.status == Status::Failed)
            .collect()
    }

    /// A stable, sorted summary for logs and model context.
    pub fn summary(&self) -> String {
        let mut lines: Vec<String> = self
            .entries
            .iter()
            .filter_map(|entry| match entry.status {
                Status::Blocked => Some(format!(
                    "hook blocked ({}): {}",
                    entry.command, entry.reason
                )),
                Status::Failed => {
                    Some(format!("hook failed ({}): {}", entry.command, entry.reason))
                }
                Status::Success => {
                    let feedback = entry.feedback.trim();
                    (!feedback.is_empty())
                        .then(|| format!("hook feedback ({}): {feedback}", entry.command))
                }
                Status::Skipped => None,
            })
            .collect();
        lines.sort();
        lines.join("\n")
    }
}

/// Failures raised while loading or running hooks.
#[derive(Debug, Error)]
pub enum HookError {
    /// The configuration is structurally invalid.
    #[error("invalid hook configuration: {0}")]
    Config(String),
    /// A matcher is not a valid regular expression.
    #[error("invalid hook matcher `{matcher}`: {source}")]
    Matcher {
        /// The offending matcher.
        matcher: String,
        /// Regex compilation error.
        #[source]
        source: regex::Error,
    },
    /// The payload could not be encoded.
    #[error("hook payload serialization failed: {0}")]
    Payload(#[from] serde_json::Error),
    /// The runner could not execute the hook.
    #[error("hook runner failed: {0}")]
    Runner(String),
    /// I/O failed while running a hook.
    #[error("hook I/O error: {0}")]
    Io(#[from] std::io::Error),
}

mod timeout_wire {
    use std::time::Duration;

    use serde::de::{self, Deserializer};
    use serde::{Deserialize, Serializer};

    pub(super) fn serialize<S>(
        value: &Option<Duration>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(duration) => serializer.serialize_str(&format!("{}ms", duration.as_millis())),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D>(
        deserializer: D,
    ) -> std::result::Result<Option<Duration>, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Nanos(u64),
        }

        match Option::<Raw>::deserialize(deserializer)? {
            None => Ok(None),
            Some(Raw::Nanos(nanos)) => Ok(Some(Duration::from_nanos(nanos))),
            Some(Raw::Text(text)) => parse_duration(&text).map(Some).map_err(de::Error::custom),
        }
    }

    fn parse_duration(input: &str) -> std::result::Result<Duration, String> {
        let trimmed = input.trim();
        let split = trimmed
            .char_indices()
            .find(|(_, ch)| !ch.is_ascii_digit() && *ch != '.')
            .map(|(index, _)| index)
            .unwrap_or(trimmed.len());
        let (number, unit) = trimmed.split_at(split);
        if number.is_empty() {
            return Err(format!("invalid duration {trimmed:?}"));
        }
        let value: f64 = number
            .parse()
            .map_err(|_| format!("invalid duration {trimmed:?}"))?;
        let seconds = match unit {
            "ns" => value / 1_000_000_000.0,
            "us" | "µs" => value / 1_000_000.0,
            "ms" => value / 1_000.0,
            "s" => value,
            "m" => value * 60.0,
            "h" => value * 3600.0,
            "" => return Err(format!("duration {trimmed:?} needs a unit")),
            other => return Err(format!("unknown duration unit {other:?}")),
        };
        Duration::try_from_secs_f64(seconds).map_err(|_| format!("duration {trimmed:?} is invalid"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names_normalise_case_and_separators() {
        for name in ["PreToolUse", "pre_tool_use", "pre-tool-use", "pretooluse"] {
            assert_eq!(parse_event(name).unwrap(), Event::PreToolUse, "{name}");
        }
        assert_eq!(parse_event("on_run_end").unwrap(), Event::OnRunEnd);
        assert_eq!(parse_event("run-end").unwrap(), Event::OnRunEnd);
        assert!(parse_event("nope").is_err());
    }

    #[test]
    fn config_validation_rejects_invalid_hooks() {
        let mut config = Config::new();
        config.insert(Event::PreToolUse, HookCommand::new(""));
        assert!(matches!(config.validate(), Err(HookError::Config(_))));

        let mut config = Config::new();
        config.insert(
            Event::SessionStart,
            HookCommand::new("true").with_matcher(".*"),
        );
        assert!(matches!(config.validate(), Err(HookError::Config(_))));

        let mut config = Config::new();
        config.insert(
            Event::PreToolUse,
            HookCommand::new("true").with_matcher("("),
        );
        assert!(matches!(config.validate(), Err(HookError::Matcher { .. })));

        let mut config = Config::new();
        config.insert(
            Event::PreToolUse,
            HookCommand::new("true").with_matcher("shell"),
        );
        config.validate().unwrap();
    }

    #[test]
    fn config_round_trips_as_a_map() {
        let mut config = Config::new();
        config.insert(
            Event::PreToolUse,
            HookCommand::new("echo allow")
                .with_matcher("shell")
                .with_timeout(Duration::from_secs(5)),
        );
        let encoded = serde_json::to_string(&config).unwrap();
        assert!(encoded.contains("\"PreToolUse\""));
        assert!(encoded.contains("\"failClosed\":false"));
        let decoded: Config = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn timeout_accepts_a_duration_string_or_nanoseconds() {
        let hook: HookCommand =
            serde_json::from_str(r#"{"command":"true","timeout":"5s"}"#).unwrap();
        assert_eq!(hook.timeout, Some(Duration::from_secs(5)));

        let hook: HookCommand =
            serde_json::from_str(r#"{"command":"true","timeout":250000000}"#).unwrap();
        assert_eq!(hook.timeout, Some(Duration::from_millis(250)));

        let error = serde_json::from_str::<HookCommand>(r#"{"command":"true","timeout":"30x"}"#)
            .unwrap_err();
        assert!(
            error.to_string().contains("unknown duration unit"),
            "{error}"
        );
        let error = serde_json::from_str::<HookCommand>(r#"{"command":"true","timeout":"300"}"#)
            .unwrap_err();
        assert!(error.to_string().contains("needs a unit"), "{error}");
    }

    #[test]
    fn outcome_summary_is_sorted_and_explains_blocks() {
        let mut outcome = Outcome::new(Event::PreToolUse);
        outcome.blocked = true;
        outcome.reason = "no".into();
        outcome.entries.push(Entry {
            command: "b".into(),
            matcher: String::new(),
            status: Status::Success,
            exit_code: Some(0),
            reason: String::new(),
            feedback: "note".into(),
            stderr: String::new(),
            duration_ms: 1,
            timed_out: false,
        });
        outcome.entries.push(Entry {
            command: "a".into(),
            matcher: String::new(),
            status: Status::Blocked,
            exit_code: Some(2),
            reason: "no".into(),
            feedback: String::new(),
            stderr: "no".into(),
            duration_ms: 1,
            timed_out: false,
        });
        assert_eq!(
            outcome.summary(),
            "hook blocked (a): no\nhook feedback (b): note"
        );
        assert_eq!(outcome.block_message(), Some("no"));
    }

    #[test]
    fn skipped_entries_are_recorded_with_their_matcher() {
        let command = HookCommand::new("true").with_matcher("shell");
        let entry = Entry::skipped(&command);
        assert_eq!(entry.status, Status::Skipped);
        assert_eq!(entry.matcher, "shell");
    }
}
