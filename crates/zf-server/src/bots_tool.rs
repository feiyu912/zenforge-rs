//! `call_bot`: delegate a task or question to a persistent ZenForge Bot.
//!
//! The tool resolves the target by `@handle` (case-insensitive) or exact id,
//! drives that bot on its persistent `thread_run_id` with `trigger =
//! "handoff"`, awaits the run to completion, records the activity and inbox
//! entry the same way a scheduled or manual trigger would, and returns the
//! bot's reply as JSON.
//!
//! Because the tool awaits the run inline, a disabled target or a bot that is
//! already running is reported as a descriptive tool error instead of a
//! detached activity row.

use std::sync::{Arc, OnceLock, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use zf_core::{Result, RunBudget, RunId, ZfError};
use zf_tools::Tool;

use crate::bots::{
    BotActivity, BotDefinition, BotInboxItem, BotSupervisor, STATUS_COMPLETED, STATUS_FAILED,
    STATUS_RUNNING, TRIGGER_HANDOFF, compose_prompt, strip_and_truncate, summarize_inbox,
};
use crate::{AppState, RunStatus};

/// Name the tool is registered under.
pub const CALL_BOT_TOOL_NAME: &str = "call_bot";

/// The `call_bot` tool: delegates to one persistent bot and awaits its reply.
///
/// The tool is registered on the shared registry *before* `AppState` exists
/// (the state owns the [`Runner`] that owns the registry), so the state is
/// late-bound through a shared [`OnceLock`] filled right after construction.
pub struct CallBotTool {
    state: Arc<OnceLock<AppState>>,
    supervisor: Arc<BotSupervisor>,
}

impl CallBotTool {
    /// Builds the tool with an unfilled state slot and the bot supervisor.
    pub fn new(supervisor: Arc<BotSupervisor>) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(OnceLock::new()),
            supervisor,
        })
    }

    /// Binds the constructed server state into the tool.
    pub fn bind_state(&self, state: AppState) {
        let _ = self.state.set(state);
    }
}

#[async_trait]
impl Tool for CallBotTool {
    fn name(&self) -> &str {
        CALL_BOT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Delegate a task or question to a persistent ZenForge Bot by its @handle or id (e.g. '@repo-guardian'), continuing that bot's persistent thread and isolated memory and returning its reply."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "bot": {
                    "type": "string",
                    "description": "Target bot @handle (with or without the '@') or exact bot id."
                },
                "message": {
                    "type": "string",
                    "description": "Task or question to send to the bot."
                }
            },
            "required": ["bot", "message"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let query = args
            .get("bot")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| ZfError::Tool("call_bot requires a `bot` string".to_string()))?;
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .ok_or_else(|| ZfError::Tool("call_bot requires a `message` string".to_string()))?;
        let bot = self.supervisor.find_by_handle_or_id(query).ok_or_else(|| {
            ZfError::Tool(format!(
                "unknown bot `{query}`: pass a registered bot's @handle or id"
            ))
        })?;
        if !bot.enabled {
            return Err(ZfError::Tool(format!(
                "bot `@{}` is disabled; enable it before delegating to it",
                bot.handle
            )));
        }
        let Some(state) = self.state.get() else {
            return Err(ZfError::Tool(
                "call_bot is not bound to a server state yet".to_string(),
            ));
        };
        run_bot_and_await(state, &self.supervisor, bot, message).await
    }
}

/// Runs `bot` on its persistent thread with `trigger = "handoff"` and awaits
/// the outcome, recording the activity row and inbox entry before returning
/// the JSON payload.
async fn run_bot_and_await(
    state: &AppState,
    supervisor: &Arc<BotSupervisor>,
    bot: BotDefinition,
    message: &str,
) -> Result<String> {
    // Atomically claim the bot under the same overlap guard `trigger` uses,
    // so a concurrent schedule/manual run cannot start alongside this handoff.
    {
        let mut in_flight = supervisor
            .in_flight_lock()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if in_flight.contains(&bot.id) {
            return Err(ZfError::Tool(format!(
                "bot `@{}` is already running; wait for it to finish and retry",
                bot.handle
            )));
        }
        in_flight.insert(bot.id.clone());
    }

    let activity_id = Uuid::now_v7().to_string();
    let existing_thread = bot.thread_run_id.clone();
    let run_id = match &existing_thread {
        Some(thread) => RunId(thread.clone()),
        None => RunId::new(),
    };
    if existing_thread.is_none() {
        supervisor.set_thread_run_id(&bot.id, &run_id.0);
    }
    let activity = BotActivity {
        id: activity_id.clone(),
        bot_id: bot.id.clone(),
        run_id: Some(run_id.0.clone()),
        trigger: TRIGGER_HANDOFF.to_string(),
        status: STATUS_RUNNING.to_string(),
        started_at: chrono::Utc::now(),
        finished_at: None,
        summary: None,
        error: None,
    };
    supervisor.record_activity(activity);

    let prompt = compose_prompt(&bot, Some(message));
    state.bind_run_workspace(&run_id.0);
    state.mark_run_status(run_id.0.clone(), RunStatus::Running);
    let registration = state.runner.pre_register(&run_id);
    let budget = RunBudget {
        max_tokens: bot.max_tokens,
        max_tool_calls: bot.max_tool_calls,
        max_wall_time: bot.max_wall_time_secs.map(std::time::Duration::from_secs),
    };
    let namespace = bot.memory_namespace.clone();
    let continuation = existing_thread.is_some();

    let outcome = {
        let _registration = registration;
        crate::memory_tools::SCOPED_MEMORY_NAMESPACE
            .scope(namespace, async {
                if continuation {
                    // A missing checkpoint falls back to a fresh run while
                    // keeping the same thread run id.
                    match state
                        .runner
                        .continue_run_with_budget(&run_id, &prompt, budget.clone())
                        .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(ZfError::Store(_)) => {
                            state
                                .runner
                                .run_with_budget(run_id.clone(), &prompt, budget.clone())
                                .await
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    state
                        .runner
                        .run_with_budget(run_id.clone(), &prompt, budget.clone())
                        .await
                }
            })
            .await
    };

    {
        let mut in_flight = supervisor
            .in_flight_lock()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        in_flight.remove(&bot.id);
    }

    let (status, summary, error, final_status) = match &outcome {
        Ok(outcome) => {
            let content = outcome.content.clone();
            state.mark_run_status(
                run_id.0.clone(),
                RunStatus::Completed {
                    content: content.clone(),
                },
            );
            (
                STATUS_COMPLETED,
                Some(content.clone()),
                None,
                STATUS_COMPLETED,
            )
        }
        Err(error) => {
            let error = error.to_string();
            state.mark_run_status(
                run_id.0.clone(),
                RunStatus::Failed {
                    error: error.clone(),
                },
            );
            (STATUS_FAILED, None, Some(error), STATUS_FAILED)
        }
    };
    supervisor.finish_activity(&activity_id, status, summary.clone(), error.clone());
    record_handoff_inbox(
        supervisor,
        &bot,
        &run_id.0,
        summary.as_deref(),
        error.as_deref(),
    );

    match outcome {
        Ok(outcome) => Ok(json!({
            "bot_id": bot.id,
            "handle": bot.handle,
            "name": bot.name,
            "run_id": run_id.0,
            "status": final_status,
            "output": outcome.content,
        })
        .to_string()),
        Err(error) => Err(ZfError::Tool(format!(
            "bot `@{}` failed: {error}",
            bot.handle
        ))),
    }
}

/// Records the inbox entry for a finished handoff. The handoff reply is
/// consumed by the caller inline, so the entry is marked read and does not
/// bump `unread_count`.
fn record_handoff_inbox(
    supervisor: &Arc<BotSupervisor>,
    bot: &BotDefinition,
    run_id: &str,
    summary: Option<&str>,
    error: Option<&str>,
) {
    if error.is_none() && !bot.notify_on_complete {
        return;
    }
    let (kind, title, body) = match error {
        None => (
            "report",
            format!("{} finished a run", bot.name),
            summarize_inbox(summary),
        ),
        Some(error) => (
            "error",
            format!("{} failed", bot.name),
            strip_and_truncate(error),
        ),
    };
    supervisor.push_inbox(BotInboxItem {
        id: Uuid::now_v7().to_string(),
        bot_id: bot.id.clone(),
        bot_name: bot.name.clone(),
        bot_avatar: bot.avatar.clone(),
        bot_handle: bot.handle.clone(),
        run_id: Some(run_id.to_string()),
        kind: kind.to_string(),
        title,
        summary: body,
        read: true,
        created_at: chrono::Utc::now(),
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use zf_core::Config;
    use zf_model::CompletionResponse;
    use zf_runtime::Runner;
    use zf_store::{JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::{Tool, ToolRegistry};

    use super::*;
    use crate::bots::{BotSupervisor, CreateBotRequest};
    use crate::{AppState, CyclingFakeModel};

    fn tool_state(
        dir: &std::path::Path,
        supervisor: BotSupervisor,
    ) -> (AppState, Arc<CallBotTool>) {
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![
                CompletionResponse::text("guardian reply"),
                CompletionResponse::text("second reply"),
            ])),
            ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        let tool = CallBotTool::new(Arc::new(supervisor.clone()));
        let state = AppState::new(Arc::new(runner), event_log)
            .with_bots(Arc::new(supervisor))
            .with_checkpoints(checkpoints);
        tool.bind_state(state.clone());
        (state, tool)
    }

    #[tokio::test]
    async fn call_bot_delegates_by_handle_and_reuses_persistent_thread() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let target = supervisor
            .create(CreateBotRequest {
                name: "Repo Guardian".to_string(),
                instructions: "watch the repo".to_string(),
                handle: Some("repo-guardian".to_string()),
                ..Default::default()
            })
            .unwrap();
        let (_state, tool) = tool_state(dir.path(), supervisor.clone());

        assert_eq!(tool.name(), "call_bot");
        let schema = tool.parameters_schema();
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&json!("bot")));
        assert!(required.contains(&json!("message")));

        // Delegating by @handle runs the bot's persistent thread and returns JSON.
        let raw = tool
            .call(json!({ "bot": "@repo-guardian", "message": "status?" }))
            .await
            .unwrap();
        let reply: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(reply["bot_id"], target.id.as_str());
        assert_eq!(reply["handle"], "repo-guardian");
        assert_eq!(reply["name"], "Repo Guardian");
        assert_eq!(reply["status"], "completed");
        assert_eq!(reply["output"], "guardian reply");
        let thread_run = reply["run_id"].as_str().unwrap().to_string();
        assert_eq!(
            supervisor.get(&target.id).unwrap().thread_run_id.as_deref(),
            Some(thread_run.as_str())
        );

        // Activity and inbox record the handoff.
        let activity = supervisor.activity(Some(&target.id));
        let handoff = activity
            .iter()
            .find(|entry| entry.trigger == "handoff")
            .expect("handoff activity recorded");
        assert_eq!(handoff.status, "completed");
        assert!(
            supervisor
                .inbox()
                .iter()
                .any(|item| item.bot_id == target.id && item.kind == "report")
        );

        // A second call continues the same persistent thread run id.
        let raw = tool
            .call(json!({ "bot": "repo-guardian", "message": "again" }))
            .await
            .unwrap();
        let second: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(second["run_id"], thread_run.as_str());
        assert_eq!(second["output"], "second reply");

        // Unknown and disabled bots produce descriptive errors.
        let missing = tool
            .call(json!({ "bot": "@nobody", "message": "hi" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(missing.contains("unknown bot"), "{missing}");

        supervisor.toggle(&target.id, Some(false));
        let disabled = tool
            .call(json!({ "bot": "@repo-guardian", "message": "hi" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(disabled.contains("disabled"), "{disabled}");
    }
}
