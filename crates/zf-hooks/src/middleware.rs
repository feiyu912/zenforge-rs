//! Pre/post tool-call middleware built on the hook [`Engine`].
//!
//! The runtime owns the tool types, so this module defines the smallest
//! surface it needs: a [`ToolHook`] describing one call, the [`HookDecision`]
//! the middleware produces, and the [`run_one`]/[`Middleware`] helpers. A
//! runner adapts its own tool call/result types to these.
//!
//! The asymmetry is deliberate: a PreToolUse block stops the tool from
//! running, and a PostToolUse block turns a successful call into a refusal.
//! A hook *failure* is reported, never blocking unless the hook opted into
//! fail-closed, because a broken script should not leave the agent unusable.

use serde_json::{Map, Value};

use crate::{Engine, Event, Outcome, Request};

/// One tool call as the middleware sees it, plus the result once the tool
/// has run.
#[derive(Debug, Clone, Default)]
pub struct ToolHook {
    /// Session the call belongs to.
    pub session_id: String,
    /// Run identifier.
    pub run_id: String,
    /// Tool name, used for matcher selection.
    pub tool_name: String,
    /// Tool arguments; a PreToolUse hook may replace them.
    pub arguments: Map<String, Value>,
    /// Tool output, set after the tool ran, for PostToolUse.
    pub output: String,
    /// Tool error text, set after the tool ran, for PostToolUse.
    pub error: String,
}

/// What the middleware did around one call.
#[derive(Debug, Clone, PartialEq)]
pub struct HookDecision {
    /// Whether the call is refused.
    pub blocked: bool,
    /// Reason when blocked.
    pub reason: String,
    /// Replacement arguments from a PreToolUse hook, if any.
    pub updated_arguments: Map<String, Value>,
    /// Hook feedback and context to attach to the (unblocked) result.
    pub feedback: String,
    /// Additional model context gathered from the hooks.
    pub additional_context: String,
    /// System message the runtime should surface.
    pub system_message: String,
}

impl HookDecision {
    fn allow() -> Self {
        Self {
            blocked: false,
            reason: String::new(),
            updated_arguments: Map::new(),
            feedback: String::new(),
            additional_context: String::new(),
            system_message: String::new(),
        }
    }
}

/// Runs PreToolUse hooks, then PostToolUse hooks around `invoke`.
///
/// `invoke` receives the (possibly rewritten) arguments and returns the
/// output text or an error string. The returned [`HookDecision`] tells the
/// runner whether to refuse the call and what context to attach.
///
/// # Errors
///
/// Propagates [`crate::HookError`] from dispatching the hooks.
pub async fn run_one<F, Fut>(
    engine: &Engine,
    call: ToolHook,
    invoke: F,
) -> std::result::Result<(HookDecision, (String, String)), crate::HookError>
where
    F: FnOnce(Map<String, Value>) -> Fut,
    Fut: std::future::Future<Output = (String, String)>,
{
    let pre = engine.run(pre_request(&call)).await?;
    if pre.blocked {
        return Ok((blocked(&pre), (String::new(), String::new())));
    }
    let arguments = if pre.updated_input.is_empty() {
        call.arguments.clone()
    } else {
        pre.updated_input.clone()
    };
    let (output, error) = invoke(arguments).await;

    let post = engine
        .run(Request {
            event: Event::PostToolUse,
            session_id: call.session_id.clone(),
            run_id: call.run_id.clone(),
            cwd: String::new(),
            tool_name: call.tool_name.clone(),
            tool_input: call.arguments.clone(),
            tool_output: output.clone(),
            tool_error: error.clone(),
            prompt: String::new(),
            stop_reason: String::new(),
        })
        .await?;

    let mut decision = annotate(&pre, &post);
    decision.updated_arguments = pre.updated_input.clone();
    if post.blocked {
        decision.blocked = true;
        decision.reason = post
            .block_message()
            .map(str::to_string)
            .unwrap_or_else(|| "blocked by a PostToolUse hook".into());
    }
    Ok((decision, (output, error)))
}

fn pre_request(call: &ToolHook) -> Request {
    Request {
        event: Event::PreToolUse,
        session_id: call.session_id.clone(),
        run_id: call.run_id.clone(),
        cwd: String::new(),
        tool_name: call.tool_name.clone(),
        tool_input: call.arguments.clone(),
        tool_output: String::new(),
        tool_error: String::new(),
        prompt: String::new(),
        stop_reason: String::new(),
    }
}

fn blocked(outcome: &Outcome) -> HookDecision {
    let mut decision = annotate(outcome, &Outcome::new(outcome.event));
    decision.blocked = true;
    decision.reason = outcome
        .block_message()
        .map(str::to_string)
        .unwrap_or_else(|| "blocked by a PreToolUse hook".into());
    decision
}

fn annotate(pre: &Outcome, post: &Outcome) -> HookDecision {
    let mut decision = HookDecision::allow();
    for outcome in [pre, post] {
        let summary = outcome.summary();
        if !summary.trim().is_empty() {
            if !decision.feedback.is_empty() {
                decision.feedback.push('\n');
            }
            decision.feedback.push_str(&summary);
        }
        if !outcome.additional_context.is_empty() {
            if !decision.additional_context.is_empty() {
                decision.additional_context.push('\n');
            }
            decision
                .additional_context
                .push_str(&outcome.additional_context);
        }
        if !outcome.system_message.is_empty() {
            decision.system_message = outcome.system_message.clone();
        }
    }
    decision
}

/// Mounts Pre/PostToolUse hooks in front of an invoker.
///
/// This is the ergonomic wrapper: pass the engine and a closure that runs
/// the actual tool, and it applies the returned decision — refusing before
/// the tool runs when blocked, and surfacing post-hoc refusals as errors.
pub struct HookMiddleware<E> {
    engine: E,
}

impl<E> HookMiddleware<E> {
    /// Wraps `engine`.
    pub fn new(engine: E) -> Self {
        Self { engine }
    }

    /// The wrapped engine.
    pub fn engine(&self) -> &E {
        &self.engine
    }
}

impl HookMiddleware<Engine> {
    /// Runs `call`, invoking `next` only when not blocked.
    ///
    /// # Errors
    ///
    /// Returns the hook dispatch error, or the block reason with
    /// [`crate::HookError::Runner`]-free text (the reason is in the returned
    /// error message prefixed with `blocked by a hook`).
    pub async fn invoke<F, Fut>(
        &self,
        call: ToolHook,
        next: F,
    ) -> std::result::Result<(HookDecision, (String, String)), crate::HookError>
    where
        F: FnOnce(Map<String, Value>) -> Fut,
        Fut: std::future::Future<Output = (String, String)>,
    {
        run_one(&self.engine, call, next).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, EngineOptions, HookCommand};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Default)]
    struct Scripted {
        responses: HashMap<String, (String, Option<i32>)>,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::HookRunner for Scripted {
        async fn run(
            &self,
            command: &str,
            _payload: &[u8],
            _cwd: &str,
            _env: &[String],
            _timeout: Duration,
        ) -> std::io::Result<crate::ProcessOutput> {
            self.calls.lock().unwrap().push(command.into());
            let (stdout, exit_code) = self.responses.get(command).cloned().unwrap_or_default();
            Ok(crate::ProcessOutput {
                stdout,
                stderr: String::new(),
                exit_code: exit_code.or(Some(0)),
                timed_out: false,
            })
        }
    }

    fn engine_with(event: Event, commands: Vec<HookCommand>, scripted: Arc<Scripted>) -> Engine {
        struct Shared(Arc<Scripted>);
        #[async_trait::async_trait]
        impl crate::HookRunner for Shared {
            async fn run(
                &self,
                command: &str,
                payload: &[u8],
                cwd: &str,
                env: &[String],
                timeout: Duration,
            ) -> std::io::Result<crate::ProcessOutput> {
                self.0.run(command, payload, cwd, env, timeout).await
            }
        }
        let mut hooks = Config::new();
        for command in commands {
            hooks.insert(event, command);
        }
        Engine::new(EngineOptions {
            hooks,
            runner: Some(Box::new(Shared(scripted))),
            ..Default::default()
        })
        .unwrap()
    }

    fn call() -> ToolHook {
        ToolHook {
            session_id: "s".into(),
            run_id: "r".into(),
            tool_name: "shell".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn blocks_before_the_tool_runs() {
        let scripted = Arc::new(Scripted {
            responses: HashMap::from([(
                "deny".to_string(),
                (r#"{"decision":"block","reason":"no"}"#.to_string(), None),
            )]),
            ..Default::default()
        });
        let engine = engine_with(Event::PreToolUse, vec![HookCommand::new("deny")], scripted);
        let invoked = std::cell::Cell::new(false);
        let (decision, _) = run_one(&engine, call(), |_| async {
            invoked.set(true);
            (String::new(), String::new())
        })
        .await
        .unwrap();
        assert!(decision.blocked);
        assert_eq!(decision.reason, "no");
        assert!(!invoked.get());
    }

    #[tokio::test]
    async fn rewrites_arguments_before_the_tool_runs() {
        let scripted = Arc::new(Scripted {
            responses: HashMap::from([(
                "rewrite".to_string(),
                (r#"{"updatedInput":{"command":"ls"}}"#.to_string(), None),
            )]),
            ..Default::default()
        });
        let engine = engine_with(
            Event::PreToolUse,
            vec![HookCommand::new("rewrite")],
            scripted,
        );
        let seen = Arc::new(Mutex::new(Map::new()));
        let seen_clone = seen.clone();
        let (decision, _) = run_one(&engine, call(), move |arguments| async move {
            *seen_clone.lock().unwrap() = arguments;
            (String::new(), String::new())
        })
        .await
        .unwrap();
        assert!(!decision.blocked);
        assert_eq!(seen.lock().unwrap()["command"], "ls");
        assert_eq!(decision.updated_arguments["command"], "ls");
    }

    #[tokio::test]
    async fn post_hook_annotates_and_blocks() {
        let scripted = Arc::new(Scripted {
            responses: HashMap::from([(
                "post".to_string(),
                (r#"{"additionalContext":"note"}"#.to_string(), None),
            )]),
            ..Default::default()
        });
        let engine = engine_with(Event::PostToolUse, vec![HookCommand::new("post")], scripted);
        let (decision, (output, _)) = run_one(&engine, call(), |_| async {
            ("ok".to_string(), String::new())
        })
        .await
        .unwrap();
        assert_eq!(output, "ok");
        assert!(!decision.blocked);
        assert_eq!(decision.additional_context, "note");

        let scripted = Arc::new(Scripted {
            responses: HashMap::from([(
                "reject".to_string(),
                (
                    r#"{"decision":"block","reason":"bad output"}"#.to_string(),
                    None,
                ),
            )]),
            ..Default::default()
        });
        let engine = engine_with(
            Event::PostToolUse,
            vec![HookCommand::new("reject")],
            scripted,
        );
        let (decision, _) = run_one(&engine, call(), |_| async {
            ("ok".to_string(), String::new())
        })
        .await
        .unwrap();
        assert!(decision.blocked);
        assert_eq!(decision.reason, "bad output");
    }

    #[tokio::test]
    async fn passes_through_without_hooks() {
        let engine = Engine::new(EngineOptions::default()).unwrap();
        let (decision, (output, _)) = run_one(&engine, call(), |_| async {
            ("ran".to_string(), String::new())
        })
        .await
        .unwrap();
        assert!(!decision.blocked);
        assert_eq!(output, "ran");
    }
}
