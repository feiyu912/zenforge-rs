//! "Show it how it's done": turn a finished conversation run into a reusable
//! bot routine.
//!
//! `POST /runs/{run_id}/save-as-bot` reads the run's persisted history,
//! distills its goal and observed tool steps into a structured Markdown
//! workflow, and either returns a preview draft (`create: false`) or creates
//! a new bot from it (`create: true`, the default).
//!
//! The distillation is deterministic: no model call, no clock, no I/O beyond
//! the history read. The same run always yields the same draft, and an
//! optional `schedule_spec` is validated against [`zf_schedule::Spec::parse`]
//! before it lands on the returned draft.

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::bots::{CreateBotRequest, slugify_handle};

/// Longest bot name derived from a run title.
const NAME_LIMIT: usize = 48;
/// Longest one-line description kept in the draft.
const DESCRIPTION_LIMIT: usize = 160;
/// Longest argument snippet rendered per step.
const ARG_SNIPPET_LIMIT: usize = 120;
/// Most steps rendered into the workflow when listing observed steps.
const MAX_STEPS: usize = 40;

/// Optional body of `POST /runs/{run_id}/save-as-bot`. Every field is
/// optional: omitted values default to the distilled ones, and `create`
/// defaults to `true`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SaveAsBotRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub schedule_spec: Option<String>,
    #[serde(default)]
    pub create: Option<bool>,
}

/// The bot-shaped draft distilled from a run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotRoutineDraft {
    pub name: String,
    pub handle: String,
    pub avatar: String,
    pub description: String,
    pub instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub allow_computer_use: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
}

/// One observed tool step pulled from the run's history turns.
#[derive(Clone, Debug)]
struct ObservedStep {
    name: String,
    args_summary: String,
}

/// Distills a run's history JSON (the shape `sessions::history_value`
/// produces) into a bot routine draft.
pub fn distill(history: &Value, request: &SaveAsBotRequest) -> Result<BotRoutineDraft, String> {
    let title = history
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let workspace = history
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let mut user_goals: Vec<String> = Vec::new();
    let mut steps: Vec<ObservedStep> = Vec::new();
    let mut final_answers: Vec<String> = Vec::new();
    let mut used_desktop = false;
    let mut used_web = false;

    if let Some(turns) = history.get("turns").and_then(Value::as_array) {
        for turn in turns {
            if let Some(user) = turn.get("user").and_then(Value::as_str)
                && !user.trim().is_empty()
            {
                user_goals.push(user.trim().to_string());
            }
            if let Some(answer) = turn.get("answer").and_then(Value::as_str)
                && !answer.trim().is_empty()
            {
                final_answers.push(answer.trim().to_string());
            }
            if let Some(turn_steps) = turn.get("steps").and_then(Value::as_array) {
                for step in turn_steps {
                    let Some(name) = step.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = name.trim().to_string();
                    if name.is_empty() {
                        continue;
                    }
                    if name.starts_with("desktop_") {
                        used_desktop = true;
                    }
                    if name.starts_with("web_") {
                        used_web = true;
                    }
                    if steps.len() < MAX_STEPS {
                        let args_summary = summarize_args(step.get("args"));
                        steps.push(ObservedStep { name, args_summary });
                    }
                }
            }
        }
    }
    // Fall back to the plain `messages` transcript when `turns` is absent
    // (legacy history shape): first user message becomes the goal.
    if user_goals.is_empty()
        && let Some(messages) = history.get("messages").and_then(Value::as_array)
    {
        for message in messages {
            if message.get("role").and_then(Value::as_str) == Some("user")
                && let Some(content) = message.get("content").and_then(Value::as_str)
                && !content.trim().is_empty()
            {
                user_goals.push(content.trim().to_string());
                break;
            }
        }
    }

    let derived_name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| clean_name(&title));
    let handle = slugify_handle(&derived_name);
    let avatar = if used_desktop {
        "🖥️"
    } else if used_web {
        "🔍"
    } else {
        "⚙️"
    };
    let goal = user_goals.first().cloned().unwrap_or_else(|| title.clone());
    let description = describe(&derived_name, &goal, steps.len());
    let instructions = build_instructions(
        &goal,
        &user_goals,
        &steps,
        &final_answers,
        &request.schedule_spec,
    );

    let schedule_spec = request
        .schedule_spec
        .as_deref()
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .map(str::to_string);
    if let Some(spec) = &schedule_spec {
        zf_schedule::Spec::parse(spec).map_err(|error| error.to_string())?;
    }

    Ok(BotRoutineDraft {
        name: derived_name,
        handle,
        avatar: avatar.to_string(),
        description,
        instructions,
        workspace,
        allow_computer_use: used_desktop,
        schedule_spec,
    })
}

/// Cleans a run title into a bot name: collapses whitespace, trims trailing
/// punctuation and caps at [`NAME_LIMIT`] characters.
fn clean_name(title: &str) -> String {
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed
        .trim_matches(|ch: char| ch == ':' || ch == '·' || ch == '-' || ch == '…')
        .trim();
    let mut name: String = trimmed.chars().take(NAME_LIMIT).collect();
    if name.trim().is_empty() {
        name = "Recurring routine".to_string();
    }
    name
}

/// One-line summary of the routine.
fn describe(name: &str, goal: &str, step_count: usize) -> String {
    let single_line = goal.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut description = if single_line.is_empty() {
        format!("Repeats the routine: {name}.")
    } else if step_count > 0 {
        format!(
            "Repeats the routine: {single_line} ({step_count} observed step{}).",
            if step_count == 1 { "" } else { "s" }
        )
    } else {
        format!("Repeats the routine: {single_line}")
    };
    if description.chars().count() > DESCRIPTION_LIMIT {
        description = description.chars().take(DESCRIPTION_LIMIT - 1).collect();
        description.push('…');
    }
    description
}

/// Renders a compact one-line rendering of a tool call's arguments.
fn summarize_args(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    let text = match args {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > ARG_SNIPPET_LIMIT {
        let mut snippet: String = collapsed.chars().take(ARG_SNIPPET_LIMIT).collect();
        snippet.push('…');
        snippet
    } else {
        collapsed
    }
}

/// Builds the structured Markdown workflow: overview, goal, numbered
/// observed key steps in order, and expected outcome.
fn build_instructions(
    goal: &str,
    user_goals: &[String],
    steps: &[ObservedStep],
    final_answers: &[String],
    schedule_spec: &Option<String>,
) -> String {
    let mut lines: Vec<String> = vec!["# Routine".to_string(), String::new()];
    lines.push("You are replaying a proven workflow. Follow the steps below in order, adapting only as the current context requires.".to_string());
    lines.push(String::new());
    lines.push("## Goal".to_string());
    if goal.trim().is_empty() {
        lines.push("Repeat the routine described by these steps.".to_string());
    } else {
        lines.push(goal.trim().to_string());
    }
    if user_goals.len() > 1 {
        lines.push(String::new());
        lines.push("Additional user requests to cover:".to_string());
        for extra in user_goals.iter().skip(1).take(10) {
            let one_line = extra.split_whitespace().collect::<Vec<_>>().join(" ");
            lines.push(format!("- {one_line}"));
        }
    }
    lines.push(String::new());
    lines.push("## Workflow".to_string());
    if steps.is_empty() {
        lines.push("1. Reproduce the goal directly and report the result.".to_string());
    } else {
        for (index, step) in steps.iter().enumerate() {
            if step.args_summary.is_empty() {
                lines.push(format!("{}. Call `{}`", index + 1, step.name));
            } else {
                lines.push(format!(
                    "{}. Call `{}` with {}",
                    index + 1,
                    step.name,
                    step.args_summary
                ));
            }
        }
    }
    if let Some(spec) = schedule_spec
        && !spec.trim().is_empty()
    {
        lines.push(String::new());
        lines.push("## Schedule".to_string());
        lines.push(format!("Run this routine on schedule: `{}`.", spec.trim()));
    }
    if let Some(answer) = final_answers.last()
        && !answer.trim().is_empty()
    {
        lines.push(String::new());
        lines.push("## Expected output".to_string());
        let mut preview: String = answer.trim().chars().take(400).collect();
        if answer.trim().chars().count() > 400 {
            preview.push('…');
        }
        lines.push(preview);
    }
    lines.push(String::new());
    lines.push("Finish with a concise summary of what you found or did.".to_string());
    lines.join("\n")
}

/// `POST /runs/{run_id}/save-as-bot`: distills a persisted run into a bot
/// routine draft, then creates the bot unless `create` is `false`.
pub(crate) async fn save_run_as_bot(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
    body: Option<Json<SaveAsBotRequest>>,
) -> Response {
    let request = body.map(|Json(body)| body).unwrap_or_default();
    let history = match crate::sessions::history_value(&state, &run_id).await {
        Ok(history) => history,
        Err((StatusCode::NOT_FOUND, error)) => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": error }))).into_response();
        }
        Err((_, error)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error })),
            )
                .into_response();
        }
    };
    let draft = match distill(&history, &request) {
        Ok(draft) => draft,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
        }
    };
    let create = request.create.unwrap_or(true);
    if !create {
        return Json(json!({ "created": false, "draft": draft })).into_response();
    }
    let Some(supervisor) = state.bots.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "bots are not configured" })),
        )
            .into_response();
    };
    let create_request = CreateBotRequest {
        name: draft.name.clone(),
        description: draft.description.clone(),
        instructions: draft.instructions.clone(),
        workspace: draft.workspace.clone(),
        schedule_spec: draft.schedule_spec.clone(),
        handle: Some(draft.handle.clone()),
        avatar: Some(draft.avatar.clone()),
        allow_computer_use: Some(draft.allow_computer_use),
        ..Default::default()
    };
    match supervisor.create(create_request) {
        Ok(bot) => {
            let mut bot_value = serde_json::to_value(&bot).unwrap_or_else(|_| json!({}));
            if let Some(object) = bot_value.as_object_mut() {
                object.insert("live_status".to_string(), Value::String("idle".into()));
            }
            (
                StatusCode::CREATED,
                Json(json!({ "created": true, "bot": bot_value })),
            )
                .into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;
    use zf_core::{Config, Message, RunId, ToolCall};
    use zf_model::CompletionResponse;
    use zf_runtime::Runner;
    use zf_store::{
        Checkpoint, CheckpointState, CheckpointStore, JsonlEventLog, MemoryCheckpointStore,
    };
    use zf_tools::ToolRegistry;

    use super::{SaveAsBotRequest, distill};
    use crate::bots::BotSupervisor;
    use crate::{AppState, CyclingFakeModel, build_router};

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn post_json(uri: &str, body: serde_json::Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// Saves a completed checkpoint whose single turn used `desktop_screenshot`.
    async fn seed_desktop_run(
        state: &AppState,
        run_id: &str,
        checkpoints: &Arc<MemoryCheckpointStore>,
    ) {
        let call = ToolCall {
            call_id: "call-shot".into(),
            name: "desktop_screenshot".into(),
            args: json!({ "display": 1 }),
        };
        let messages = vec![
            Message::user("take a screenshot of the desktop and summarize what is open"),
            Message::assistant_with_tool_calls("", vec![call]),
            Message::tool_result("call-shot", "screenshot saved", false),
            Message::assistant("The desktop shows a browser and a terminal."),
        ];
        checkpoints
            .save(&Checkpoint {
                run_id: RunId(run_id.to_string()),
                seq: 6,
                state: CheckpointState::Completed,
                messages,
            })
            .await
            .unwrap();
        let _ = state;
    }

    fn routine_state(
        dir: std::path::PathBuf,
        supervisor: BotSupervisor,
    ) -> (AppState, Arc<MemoryCheckpointStore>) {
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("ok")])),
            ToolRegistry::with_builtins(&dir).unwrap(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.clone(),
            },
        );
        let state = AppState::new(Arc::new(runner), event_log)
            .with_bots(Arc::new(supervisor))
            .with_checkpoints(checkpoints.clone());
        (state, checkpoints)
    }

    #[tokio::test]
    async fn save_as_bot_preview_and_create_from_a_desktop_run() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let (state, checkpoints) = routine_state(dir.path().to_path_buf(), supervisor.clone());
        let app = build_router(state.clone());

        let run_id = RunId::new().0;
        seed_desktop_run(&state, &run_id, &checkpoints).await;

        // Preview: create: false returns the draft without saving a bot.
        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/runs/{run_id}/save-as-bot"),
                json!({ "create": false, "schedule_spec": "every 1h" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let preview = response_json(response).await;
        assert_eq!(preview["created"], false);
        let draft = &preview["draft"];
        assert_eq!(draft["allow_computer_use"], true, "{preview}");
        assert_eq!(draft["avatar"], "🖥️", "{preview}");
        assert_eq!(draft["schedule_spec"], "every 1h");
        assert!(
            draft["instructions"]
                .as_str()
                .unwrap()
                .contains("desktop_screenshot")
        );
        assert!(
            draft["instructions"]
                .as_str()
                .unwrap()
                .contains("take a screenshot")
        );
        assert!(draft["handle"].as_str().is_some_and(|h| !h.is_empty()));
        assert!(
            supervisor.list().is_empty(),
            "preview must not create a bot"
        );

        // Create: the default `create` is true and returns 201 with the bot.
        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/runs/{run_id}/save-as-bot"),
                json!({ "name": "Desktop Routine", "schedule_spec": "every 2h" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = response_json(response).await;
        assert_eq!(created["created"], true);
        let bot = &created["bot"];
        assert_eq!(bot["name"], "Desktop Routine");
        assert_eq!(bot["handle"], "desktop-routine");
        assert_eq!(bot["avatar"], "🖥️");
        assert_eq!(bot["allow_computer_use"], true);
        assert_eq!(bot["schedule_spec"], "every 2h");
        assert!(
            bot["instructions"]
                .as_str()
                .unwrap()
                .contains("desktop_screenshot")
        );
        assert_eq!(supervisor.list().len(), 1);

        // Unknown runs answer 404; invalid schedule specs are rejected.
        let response = app
            .clone()
            .oneshot(post_json(
                "/runs/missing-run/save-as-bot",
                json!({ "create": false }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .oneshot(post_json(
                &format!("/runs/{run_id}/save-as-bot"),
                json!({ "create": false, "schedule_spec": "whenever" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn distill_picks_web_avatar_and_defaults() {
        let history = json!({
            "title": "Check the docs:",
            "workspace": "/tmp/work",
            "turns": [{
                "user": "check the docs page",
                "steps": [{ "name": "web_fetch", "args": { "url": "https://example.com" } }],
                "answer": "It is fine."
            }]
        });
        let draft = distill(&history, &SaveAsBotRequest::default()).unwrap();
        assert_eq!(draft.avatar, "🔍");
        assert!(!draft.allow_computer_use);
        assert_eq!(draft.name, "Check the docs");
        assert_eq!(draft.handle, "check-the-docs");
        assert_eq!(draft.workspace.as_deref(), Some("/tmp/work"));
        assert!(draft.instructions.contains("web_fetch"));
        assert!(draft.instructions.contains("https://example.com"));
    }
}
