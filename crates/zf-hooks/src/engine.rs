//! The hook dispatcher: matching, payload, process execution, and decision
//! merging.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::{
    Config, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT, Entry, Event, HookCommand, HookError,
    Outcome, Request, Status,
};

/// Hard cap on bytes read from one hook stream, independent of the engine's
/// truncation limit, so a runaway hook cannot exhaust memory first.
const HARD_OUTPUT_LIMIT: usize = 1 << 20;

/// Executes one hook command. Injectable so the contract is testable without
/// spawning processes.
#[async_trait]
pub trait HookRunner: Send + Sync {
    /// Runs `command` with `payload` on stdin, returning `(stdout, stderr)`.
    /// `timeout` bounds the whole run; the implementation kills the process
    /// when it elapses.
    async fn run(
        &self,
        command: &str,
        payload: &[u8],
        cwd: &str,
        env: &[String],
        timeout: Duration,
    ) -> std::io::Result<ProcessOutput>;
}

/// The captured result of one hook process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessOutput {
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Exit code, or `None` when the process was signalled or killed.
    pub exit_code: Option<i32>,
    /// Whether the process was killed by its timeout.
    pub timed_out: bool,
}

/// The real runner: `powershell.exe -Command <command>` on Windows,
/// `/bin/sh -c <command>` elsewhere, with the payload on stdin.
pub struct ProcessRunner {
    shell: String,
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessRunner {
    /// A runner that shells out to the platform's default shell.
    pub fn new() -> Self {
        Self {
            shell: default_shell().to_string(),
        }
    }

    /// A runner using `shell` (for example `/bin/bash`).
    pub fn with_shell(shell: impl Into<String>) -> Self {
        Self {
            shell: shell.into(),
        }
    }
}

#[cfg(target_os = "windows")]
fn default_shell() -> &'static str {
    "powershell.exe"
}

#[cfg(not(target_os = "windows"))]
fn default_shell() -> &'static str {
    "/bin/sh"
}

#[cfg(target_os = "windows")]
fn shell_args(shell: &str) -> &'static [&'static str] {
    if ["powershell.exe", "powershell", "pwsh", "pwsh.exe"]
        .iter()
        .any(|name| shell.eq_ignore_ascii_case(name))
    {
        &["-NoProfile", "-NonInteractive", "-Command"]
    } else {
        &["-c"]
    }
}

#[cfg(not(target_os = "windows"))]
fn shell_args(_shell: &str) -> &'static [&'static str] {
    &["-c"]
}

#[async_trait]
impl HookRunner for ProcessRunner {
    async fn run(
        &self,
        command: &str,
        payload: &[u8],
        cwd: &str,
        env: &[String],
        timeout: Duration,
    ) -> std::io::Result<ProcessOutput> {
        let mut command_process = Command::new(&self.shell);
        command_process
            .args(shell_args(&self.shell))
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if !cwd.is_empty() {
            command_process.current_dir(cwd);
        }
        if !env.is_empty() {
            command_process.env_clear();
            for entry in env {
                command_process.env(entry, "");
            }
        }
        let mut child = command_process.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let owned = payload.to_vec();
            tokio::spawn(async move {
                let _ = stdin.write_all(&owned).await;
                let _ = stdin.shutdown().await;
            });
        }
        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let mut stderr_pipe = child.stderr.take().expect("piped stderr");
        let stdout_task = tokio::spawn(async move { read_capped(&mut stdout_pipe).await });
        let stderr_task = tokio::spawn(async move { read_capped(&mut stderr_pipe).await });

        let timed_out = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(status) => {
                let status = status?;
                return finish(stdout_task, stderr_task, status.code(), false).await;
            }
            Err(_) => {
                child.start_kill().ok();
                let status = child.wait().await.ok();
                (true, status.and_then(|status| status.code()))
            }
        };
        finish(stdout_task, stderr_task, timed_out.1, true).await
    }
}

async fn finish(
    stdout_task: tokio::task::JoinHandle<std::io::Result<String>>,
    stderr_task: tokio::task::JoinHandle<std::io::Result<String>>,
    exit_code: Option<i32>,
    timed_out: bool,
) -> std::io::Result<ProcessOutput> {
    let stdout = stdout_task.await.unwrap_or_else(|_| Ok(String::new()))?;
    let stderr = stderr_task.await.unwrap_or_else(|_| Ok(String::new()))?;
    Ok(ProcessOutput {
        stdout,
        stderr,
        exit_code,
        timed_out,
    })
}

async fn read_capped<R: AsyncReadExt + Unpin>(reader: &mut R) -> std::io::Result<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        if buffer.len() < HARD_OUTPUT_LIMIT {
            let room = HARD_OUTPUT_LIMIT - buffer.len();
            buffer.extend_from_slice(&chunk[..read.min(room)]);
        }
    }
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// Options for [`Engine::new`].
#[derive(Default)]
pub struct EngineOptions {
    /// The configured hook set.
    pub hooks: Config,
    /// Replaces real process execution.
    pub runner: Option<Box<dyn HookRunner>>,
    /// Working directory hooks run in.
    pub cwd: String,
    /// Environment hooks receive; empty inherits the engine's.
    pub env: Vec<String>,
    /// Bounds a hook whose entry sets no timeout.
    pub default_timeout: Option<Duration>,
    /// Caps one hook's captured output.
    pub max_output_bytes: Option<usize>,
    /// Shell used by the default runner.
    pub shell: Option<String>,
}

/// Dispatches hook commands for each event and aggregates their decisions.
pub struct Engine {
    config: Config,
    runner: Box<dyn HookRunner>,
    cwd: String,
    env: Vec<String>,
    timeout: Duration,
    max_output_bytes: usize,
    compiled: Mutex<HashMap<String, Regex>>,
}

impl Engine {
    /// Builds an engine, validating the hook set.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Config::validate`] rejects, for example an invalid
    /// matcher.
    pub fn new(options: EngineOptions) -> std::result::Result<Self, HookError> {
        options.hooks.validate()?;
        let runner = options.runner.unwrap_or_else(|| {
            Box::new(match options.shell {
                Some(shell) => ProcessRunner::with_shell(shell),
                None => ProcessRunner::new(),
            })
        });
        Ok(Self {
            config: options.hooks,
            runner,
            cwd: options.cwd,
            env: options.env,
            timeout: options
                .default_timeout
                .filter(|timeout| !timeout.is_zero())
                .unwrap_or(DEFAULT_TIMEOUT),
            max_output_bytes: options
                .max_output_bytes
                .filter(|limit| *limit > 0)
                .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
            compiled: Mutex::new(HashMap::new()),
        })
    }

    /// Reports whether any hook is registered for `event`.
    pub fn configured(&self, event: Event) -> bool {
        !self.config.get(event).is_empty()
    }

    /// Dispatches every matching hook for the request's event.
    ///
    /// A `None` engine and an event with no hooks both return a
    /// non-blocking outcome, so callers never need a null check.
    ///
    /// # Errors
    ///
    /// Returns [`HookError::Payload`] when the payload cannot be encoded and
    /// [`HookError::Matcher`] when a configured matcher no longer compiles.
    pub async fn run(&self, request: Request) -> std::result::Result<Outcome, HookError> {
        let mut outcome = Outcome::new(request.event);
        let commands = self.config.get(request.event);
        if commands.is_empty() {
            return Ok(outcome);
        }
        let payload = self.payload(&request)?;
        for command in commands {
            if !self.matches(request.event, command, &request.tool_name)? {
                outcome.entries.push(Entry::skipped(command));
                continue;
            }
            let (entry, decision) = self.run_one(&request, command, &payload).await;
            outcome.entries.push(entry);
            merge(&mut outcome, command);
            apply_decision(&mut outcome, &decision);
        }
        Ok(outcome)
    }

    fn matches(
        &self,
        event: Event,
        command: &HookCommand,
        tool: &str,
    ) -> std::result::Result<bool, HookError> {
        if command.matcher.is_empty() || !event.has_matcher() {
            return Ok(true);
        }
        let mut compiled = self.compiled.lock().expect("matcher cache");
        if let Some(pattern) = compiled.get(&command.matcher) {
            return Ok(pattern.is_match(tool));
        }
        let pattern = Regex::new(&command.matcher).map_err(|source| HookError::Matcher {
            matcher: command.matcher.clone(),
            source,
        })?;
        let matched = pattern.is_match(tool);
        compiled.insert(command.matcher.clone(), pattern);
        Ok(matched)
    }

    fn payload(&self, request: &Request) -> std::result::Result<Vec<u8>, HookError> {
        let event = request.event.as_str();
        let mut document = Map::new();
        document.insert("hookEventName".into(), json!(event));
        document.insert("hook_event_name".into(), json!(event));
        document.insert("event".into(), json!(event));
        document.insert("sessionId".into(), json!(request.session_id));
        document.insert("session_id".into(), json!(request.session_id));
        document.insert("runId".into(), json!(request.run_id));
        document.insert("cwd".into(), json!(self.cwd));
        if !request.tool_name.is_empty() {
            document.insert("toolName".into(), json!(request.tool_name));
            document.insert("tool_name".into(), json!(request.tool_name));
        }
        if !request.tool_input.is_empty() {
            let input = Value::Object(request.tool_input.clone());
            document.insert("toolInput".into(), input.clone());
            document.insert("tool_input".into(), input);
        }
        if !request.tool_output.is_empty() {
            document.insert("toolOutput".into(), json!(request.tool_output));
            document.insert("tool_output".into(), json!(request.tool_output));
        }
        if !request.tool_error.is_empty() {
            document.insert("toolError".into(), json!(request.tool_error));
            document.insert("tool_error".into(), json!(request.tool_error));
        }
        if !request.prompt.is_empty() {
            document.insert("prompt".into(), json!(request.prompt));
        }
        if !request.stop_reason.is_empty() {
            document.insert("stopReason".into(), json!(request.stop_reason));
            document.insert("stop_reason".into(), json!(request.stop_reason));
        }
        Ok(serde_json::to_vec(&Value::Object(document))?)
    }

    async fn run_one(
        &self,
        request: &Request,
        command: &HookCommand,
        payload: &[u8],
    ) -> (Entry, Decision) {
        let timeout = command.timeout.unwrap_or(self.timeout);
        let started = Instant::now();
        let output = self
            .runner
            .run(&command.command, payload, &self.cwd, &self.env, timeout)
            .await;
        let elapsed = started.elapsed();
        let mut entry = Entry {
            command: command.command.clone(),
            matcher: command.matcher.clone(),
            status: Status::Failed,
            exit_code: None,
            reason: String::new(),
            feedback: String::new(),
            stderr: String::new(),
            duration_ms: elapsed.as_millis() as u64,
            timed_out: false,
        };

        let output = match output {
            Ok(output) => output,
            Err(error) => {
                entry.reason = format!("hook could not run: {error}");
                return (entry, Decision::default());
            }
        };
        entry.stderr = truncate(&output.stderr, self.max_output_bytes);
        entry.exit_code = output.exit_code;

        if output.timed_out {
            entry.timed_out = true;
            entry.reason = format!("hook exceeded its {}ms timeout", timeout.as_millis());
            return (entry, Decision::default());
        }

        match output.exit_code {
            Some(0) => {
                let decision = match parse_decision(&output.stdout) {
                    Ok(decision) => decision,
                    Err(error) => {
                        entry.reason = error;
                        return (entry, Decision::default());
                    }
                };
                entry.status = Status::Success;
                entry.feedback = truncate(output.stdout.trim(), self.max_output_bytes);
                if decision.block {
                    entry.status = Status::Blocked;
                    entry.reason = decision.reason.clone();
                }
                (entry, decision)
            }
            Some(2) => {
                // The reference's blocking convention: exit 2 blocks and
                // stderr is the reason. A bare exit 2 with no reason is a
                // failed hook, because an unexplained refusal cannot be acted
                // on.
                let reason = output.stderr.trim();
                if reason.is_empty() {
                    entry.reason = format!(
                        "{} hook exited with code 2 but wrote no reason to stderr",
                        request.event.as_str()
                    );
                    return (entry, Decision::default());
                }
                entry.status = Status::Blocked;
                entry.reason = reason.to_string();
                (
                    entry,
                    Decision {
                        block: true,
                        reason: reason.to_string(),
                        ..Decision::default()
                    },
                )
            }
            other => {
                entry.reason = match other {
                    Some(code) => format!("hook exited with code {code}"),
                    None => "hook was terminated by a signal".to_string(),
                };
                (entry, Decision::default())
            }
        }
    }
}

/// The parsed hook decision.
#[derive(Debug, Default)]
struct Decision {
    block: bool,
    reason: String,
    should_continue: Option<bool>,
    stop_reason: String,
    system_message: String,
    suppress_output: bool,
    additional_context: String,
    updated_input: Map<String, Value>,
}

/// The JSON document a hook may print on stdout.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WireDecision {
    #[serde(default)]
    r#continue: Option<bool>,
    #[serde(default)]
    #[serde(rename = "stopReason")]
    stop_reason: String,
    #[serde(default)]
    #[serde(rename = "systemMessage")]
    system_message: String,
    #[serde(default)]
    #[serde(rename = "suppressOutput")]
    suppress_output: bool,
    #[serde(default)]
    decision: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    #[serde(rename = "additionalContext")]
    additional_context: String,
    #[serde(default)]
    #[serde(rename = "updatedInput")]
    updated_input: Option<Map<String, Value>>,
}

fn parse_decision(stdout: &str) -> std::result::Result<Decision, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Decision::default());
    }
    if !trimmed.starts_with('{') {
        return Err(format!(
            "hook wrote non-JSON output: {}",
            truncate(trimmed, 200)
        ));
    }
    let wire: WireDecision = serde_json::from_str(trimmed)
        .map_err(|error| format!("hook wrote invalid JSON output: {error}"))?;
    let mut decision = Decision {
        reason: wire.reason,
        should_continue: wire.r#continue,
        stop_reason: wire.stop_reason,
        system_message: wire.system_message,
        suppress_output: wire.suppress_output,
        additional_context: wire.additional_context,
        updated_input: wire.updated_input.unwrap_or_default(),
        ..Decision::default()
    };
    match wire.decision.trim().to_ascii_lowercase().as_str() {
        "" | "allow" => {}
        "block" | "deny" => {
            decision.block = true;
            if decision.reason.trim().is_empty() {
                return Err("hook returned a block decision without a reason".into());
            }
        }
        other => return Err(format!("hook returned unknown decision {other:?}")),
    }
    Ok(decision)
}

fn merge(outcome: &mut Outcome, command: &HookCommand) {
    let Some(entry) = outcome.entries.last() else {
        return;
    };
    match entry.status {
        Status::Blocked => {
            outcome.blocked = true;
            if outcome.reason.is_empty() {
                outcome.reason = entry.reason.clone();
            }
        }
        Status::Failed if command.fail_closed => {
            outcome.blocked = true;
            if outcome.reason.is_empty() {
                outcome.reason =
                    format!("{} hook failed: {}", outcome.event.as_str(), entry.reason);
            }
        }
        Status::Failed | Status::Success | Status::Skipped => {}
    }
}

fn apply_decision(outcome: &mut Outcome, decision: &Decision) {
    if decision.should_continue == Some(false) {
        outcome.should_continue = false;
        if outcome.stop_reason.is_empty() {
            outcome.stop_reason = decision.stop_reason.clone();
        }
    }
    if !decision.system_message.is_empty() {
        outcome.system_message = decision.system_message.clone();
    }
    if decision.suppress_output {
        outcome.suppress_output = true;
    }
    if !decision.additional_context.is_empty() {
        if !outcome.additional_context.is_empty() {
            outcome.additional_context.push('\n');
        }
        outcome
            .additional_context
            .push_str(&decision.additional_context);
    }
    if !decision.updated_input.is_empty() {
        outcome.updated_input = decision.updated_input.clone();
    }
}

fn truncate(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_string();
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &value[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HookCommand;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A runner that answers from a script and records every dispatch.
    #[derive(Default)]
    struct ScriptedRunner {
        responses: HashMap<String, Response>,
        calls: Mutex<Vec<String>>,
        payloads: Mutex<Vec<String>>,
        last_timeout: Mutex<Option<Duration>>,
    }

    struct Response {
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
        timed_out: bool,
    }

    impl Response {
        fn stdout(stdout: &str) -> Self {
            Self {
                stdout: stdout.into(),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
            }
        }

        fn exit(code: i32, stderr: &str) -> Self {
            Self {
                stdout: String::new(),
                stderr: stderr.into(),
                exit_code: Some(code),
                timed_out: false,
            }
        }
    }

    #[async_trait]
    impl HookRunner for ScriptedRunner {
        async fn run(
            &self,
            command: &str,
            payload: &[u8],
            _cwd: &str,
            _env: &[String],
            timeout: Duration,
        ) -> std::io::Result<ProcessOutput> {
            self.calls.lock().unwrap().push(command.to_string());
            self.payloads
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(payload).into_owned());
            *self.last_timeout.lock().unwrap() = Some(timeout);
            match self.responses.get(command) {
                Some(response) => Ok(ProcessOutput {
                    stdout: response.stdout.clone(),
                    stderr: response.stderr.clone(),
                    exit_code: response.exit_code,
                    timed_out: response.timed_out,
                }),
                None => Ok(ProcessOutput::default()),
            }
        }
    }

    fn engine_with(commands: Vec<HookCommand>, runner: ScriptedRunner) -> Engine {
        let mut hooks = Config::new();
        for command in commands {
            hooks.insert(Event::PreToolUse, command);
        }
        Engine::new(EngineOptions {
            hooks,
            runner: Some(Box::new(runner)),
            cwd: "/tmp".into(),
            env: Vec::new(),
            default_timeout: Some(Duration::from_secs(1)),
            max_output_bytes: None,
            shell: None,
        })
        .unwrap()
    }

    fn request(tool: &str) -> Request {
        Request::new(Event::PreToolUse)
            .with_session("run-1")
            .with_tool(tool, Map::new())
    }

    #[tokio::test]
    async fn matcher_selects_hooks_and_records_skips() {
        let runner = ScriptedRunner {
            responses: HashMap::from([
                ("shell-hook".to_string(), Response::stdout("{}")),
                ("all-hook".to_string(), Response::stdout("{}")),
            ]),
            ..Default::default()
        };
        let engine = engine_with(
            vec![
                HookCommand::new("shell-hook").with_matcher("^shell$"),
                HookCommand::new("all-hook"),
            ],
            runner,
        );
        let outcome = engine.run(request("shell")).await.unwrap();
        assert_eq!(outcome.entries.len(), 2);

        let outcome = engine.run(request("apply_patch")).await.unwrap();
        assert_eq!(outcome.entries[0].status, Status::Skipped);
        assert_eq!(outcome.entries[1].status, Status::Success);
    }

    #[tokio::test]
    async fn exit_zero_json_decisions_merge() {
        let runner = ScriptedRunner {
            responses: HashMap::from([
                (
                    "block".to_string(),
                    Response::stdout(r#"{"decision":"block","reason":"no writes"}"#),
                ),
                (
                    "context".to_string(),
                    Response::stdout(
                        r#"{"additionalContext":"adr","systemMessage":"heads up","suppressOutput":true}"#,
                    ),
                ),
                (
                    "stop".to_string(),
                    Response::stdout(r#"{"continue":false,"stopReason":"tests failed"}"#),
                ),
                (
                    "rewrite".to_string(),
                    Response::stdout(r#"{"updatedInput":{"command":"ls"}}"#),
                ),
            ]),
            ..Default::default()
        };
        let engine = engine_with(
            vec![
                HookCommand::new("block"),
                HookCommand::new("context"),
                HookCommand::new("stop"),
                HookCommand::new("rewrite"),
            ],
            runner,
        );
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(outcome.blocked);
        assert_eq!(outcome.reason, "no writes");
        assert!(!outcome.should_continue);
        assert_eq!(outcome.stop_reason, "tests failed");
        assert_eq!(outcome.additional_context, "adr");
        assert_eq!(outcome.system_message, "heads up");
        assert!(outcome.suppress_output);
        assert_eq!(outcome.updated_input["command"], "ls");
    }

    #[tokio::test]
    async fn malformed_decisions_fail_without_blocking() {
        let stdout_cases = [
            r#"{"decision":"block"}"#,
            r#"{"decision":"maybe","reason":"x"}"#,
            r#"{"decision":"allow","somethingElse":true}"#,
            "I think this should be blocked",
            "{oops",
        ];
        let mut commands = Vec::new();
        let mut runner = ScriptedRunner::default();
        for (index, stdout) in stdout_cases.into_iter().enumerate() {
            let name = format!("hook-{index}");
            runner
                .responses
                .insert(name.clone(), Response::stdout(stdout));
            commands.push(HookCommand::new(name));
        }
        let engine = engine_with(commands, runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(!outcome.blocked, "{outcome:?}");
        assert_eq!(outcome.failed().len(), 5);
        for entry in outcome.failed() {
            assert!(!entry.reason.is_empty());
        }
    }

    #[tokio::test]
    async fn exit_zero_with_empty_stdout_is_no_opinion() {
        let runner = ScriptedRunner {
            responses: HashMap::from([("empty".to_string(), Response::stdout("  \n"))]),
            ..Default::default()
        };
        let engine = engine_with(vec![HookCommand::new("empty")], runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(!outcome.blocked);
        assert_eq!(outcome.entries[0].status, Status::Success);
        assert!(outcome.entries[0].feedback.is_empty());
    }

    #[tokio::test]
    async fn exit_two_blocks_with_stderr_and_bare_exit_two_fails() {
        let runner = ScriptedRunner {
            responses: HashMap::from([
                ("deny".to_string(), Response::exit(2, "denied by policy\n")),
                ("bare".to_string(), Response::exit(2, "")),
            ]),
            ..Default::default()
        };
        let engine = engine_with(vec![HookCommand::new("deny")], runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(outcome.blocked);
        assert_eq!(outcome.reason, "denied by policy");

        let runner = ScriptedRunner {
            responses: HashMap::from([("bare".to_string(), Response::exit(2, ""))]),
            ..Default::default()
        };
        let engine = engine_with(vec![HookCommand::new("bare")], runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(!outcome.blocked);
        assert_eq!(outcome.failed().len(), 1);
    }

    #[tokio::test]
    async fn other_exit_codes_fail_and_fail_closed_is_opt_in() {
        let runner = ScriptedRunner {
            responses: HashMap::from([("exit 7".to_string(), Response::exit(7, ""))]),
            ..Default::default()
        };
        let engine = engine_with(vec![HookCommand::new("exit 7")], runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(!outcome.blocked);
        assert!(outcome.entries[0].reason.contains("code 7"));

        let runner = ScriptedRunner {
            responses: HashMap::from([("exit 7".to_string(), Response::exit(7, ""))]),
            ..Default::default()
        };
        let engine = engine_with(vec![HookCommand::new("exit 7").fail_closed(true)], runner);
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(outcome.blocked);
        assert!(outcome.reason.contains("hook failed"));
    }

    #[tokio::test]
    async fn timeouts_fail_and_close_when_asked() {
        let runner = ScriptedRunner {
            responses: HashMap::from([(
                "slow".to_string(),
                Response {
                    stdout: "{}".into(),
                    stderr: String::new(),
                    exit_code: None,
                    timed_out: true,
                },
            )]),
            ..Default::default()
        };
        let engine = engine_with(
            vec![HookCommand::new("slow").with_timeout(Duration::from_millis(20))],
            runner,
        );
        let outcome = engine.run(request("shell")).await.unwrap();
        assert!(outcome.entries[0].timed_out);
        assert!(outcome.entries[0].reason.contains("timeout"));
        assert!(!outcome.blocked);
    }

    #[tokio::test]
    async fn payload_carries_both_naming_styles() {
        let runner: std::sync::Arc<ScriptedRunner> = std::sync::Arc::new({
            let mut runner = ScriptedRunner {
                responses: HashMap::from([("hook".to_string(), Response::stdout("{}"))]),
                ..Default::default()
            };
            runner.payloads = Mutex::new(Vec::new());
            runner
        });
        let mut hooks = Config::new();
        hooks.insert(Event::PreToolUse, HookCommand::new("hook"));
        struct Shared(std::sync::Arc<ScriptedRunner>);
        #[async_trait]
        impl HookRunner for Shared {
            async fn run(
                &self,
                command: &str,
                payload: &[u8],
                cwd: &str,
                env: &[String],
                timeout: Duration,
            ) -> std::io::Result<ProcessOutput> {
                self.0.run(command, payload, cwd, env, timeout).await
            }
        }
        let engine = Engine::new(EngineOptions {
            hooks,
            runner: Some(Box::new(Shared(runner.clone()))),
            cwd: "/tmp".into(),
            ..Default::default()
        })
        .unwrap();
        let mut input = Map::new();
        input.insert("command".into(), json!("ls"));
        engine
            .run(
                Request::new(Event::PreToolUse)
                    .with_session("s")
                    .with_tool("shell", input),
            )
            .await
            .unwrap();

        let guard = runner.payloads.lock().unwrap();
        let payload: Value = serde_json::from_str(&guard[0]).unwrap();
        assert_eq!(payload["hook_event_name"], "PreToolUse");
        assert_eq!(payload["hookEventName"], "PreToolUse");
        assert_eq!(payload["tool_name"], "shell");
        assert_eq!(payload["toolName"], "shell");
        assert_eq!(payload["tool_input"]["command"], "ls");
        assert_eq!(payload["cwd"], "/tmp");
    }

    #[tokio::test]
    async fn truncation_keeps_output_bounded() {
        let long = "x".repeat(100);
        assert_eq!(
            truncate(&long, 10),
            format!("{}\n[truncated]", "x".repeat(10))
        );
        assert_eq!(truncate("short", 10), "short");
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use crate::HookCommand;

    fn real_engine(commands: Vec<HookCommand>) -> Engine {
        let mut hooks = Config::new();
        for command in commands {
            hooks.insert(Event::PreToolUse, command);
        }
        Engine::new(EngineOptions {
            hooks,
            runner: None,
            cwd: String::new(),
            env: Vec::new(),
            default_timeout: Some(Duration::from_secs(5)),
            max_output_bytes: None,
            shell: None,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn real_engine_runs_a_command() {
        let engine = real_engine(vec![HookCommand::new(
            r#"printf '{"additionalContext":"real"}'"#,
        )]);
        let outcome = engine
            .run(Request::new(Event::PreToolUse).with_tool("shell", Map::new()))
            .await
            .unwrap();
        assert!(!outcome.blocked);
        assert_eq!(outcome.additional_context, "real");
    }

    #[tokio::test]
    async fn real_engine_delivers_the_payload_on_stdin() {
        let engine = real_engine(vec![HookCommand::new(r#"grep -q '"tool_name":"shell"'"#)]);
        let outcome = engine
            .run(Request::new(Event::PreToolUse).with_tool("shell", Map::new()))
            .await
            .unwrap();
        assert_eq!(outcome.entries[0].status, Status::Success);
        assert_eq!(outcome.entries[0].exit_code, Some(0));
    }

    #[tokio::test]
    async fn real_engine_blocks_on_exit_two() {
        let engine = real_engine(vec![HookCommand::new("echo nope >&2; exit 2")]);
        let outcome = engine
            .run(Request::new(Event::PreToolUse).with_tool("shell", Map::new()))
            .await
            .unwrap();
        assert!(outcome.blocked);
        assert_eq!(outcome.reason, "nope");
    }

    #[tokio::test]
    async fn real_engine_kills_a_hung_hook() {
        let engine = real_engine(vec![
            HookCommand::new("sleep 5").with_timeout(Duration::from_millis(100)),
        ]);
        let outcome = engine
            .run(Request::new(Event::PreToolUse).with_tool("shell", Map::new()))
            .await
            .unwrap();
        assert!(outcome.entries[0].timed_out, "{:?}", outcome.entries[0]);
        assert!(!outcome.blocked);
    }
}
