//! Durable personal agents ("bots"): definitions, trigger runs and activity.
//!
//! A bot is a named prompt template plus its own long-term-memory namespace.
//! Triggering one drives a real [`Runner`] run on the shared server runner,
//! composing the bot's instructions with the trigger prompt, and records the
//! attempt in a bounded activity ring so the console can show what ran and
//! how it ended. An overlap guard refuses a second concurrent run of the same
//! bot unless `allow_overlap` is set.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{AppState, RunStatus};

/// File name of the bot definitions inside the data dir.
pub const BOTS_FILE: &str = "bots.json";
/// File name of the bounded activity log inside the data dir.
pub const BOT_ACTIVITY_FILE: &str = "bot-activity.json";
/// Most recent activity entries kept on disk and in memory.
pub const MAX_ACTIVITY: usize = 200;

const TRIGGER_MANUAL: &str = "manual";
const TRIGGER_SCHEDULE: &str = "schedule";

/// How often the background scheduler wakes to look for due bots.
const SCHEDULER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

const STATUS_RUNNING: &str = "running";
const STATUS_COMPLETED: &str = "completed";
const STATUS_FAILED: &str = "failed";
const STATUS_SKIPPED_OVERLAP: &str = "skipped_overlap";

/// One bot definition as stored in `bots.json` and served on `/bots`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotDefinition {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    /// Long-term-memory namespace, defaulting to the bot id so each bot's
    /// remembered state stays isolated from other bots and from the user.
    #[serde(default)]
    pub memory_namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Optional schedule spec (`every 1h`, `@daily`, cron), validated by
    /// `zf-schedule` when present and non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_time_secs: Option<u64>,
    #[serde(default)]
    pub allow_overlap: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Last time the background scheduler fired this bot's schedule. The
    /// scheduler measures the next fire from here (falling back to
    /// `created_at` when it has never fired).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scheduled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_timezone() -> String {
    "UTC".to_string()
}

fn default_true() -> bool {
    true
}

/// Request body of `POST /bots`; `id` and timestamps are assigned by the
/// supervisor, and the memory namespace falls back to the new id.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CreateBotRequest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub memory_namespace: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub schedule_spec: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_tool_calls: Option<usize>,
    #[serde(default)]
    pub max_wall_time_secs: Option<u64>,
    #[serde(default)]
    pub allow_overlap: bool,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Request body of `POST /bots/{id}`; every field is optional so an operator
/// can change one thing at a time.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct UpdateBotRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub schedule_spec: Option<String>,
    #[serde(default)]
    pub allow_overlap: Option<bool>,
    #[serde(default)]
    pub max_wall_time_secs: Option<u64>,
}

/// One trigger attempt recorded by the supervisor.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotActivity {
    pub id: String,
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// `manual` or `schedule`.
    pub trigger: String,
    /// `running`, `completed`, `failed` or `skipped_overlap`.
    pub status: String,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct BotInner {
    bots: RwLock<BTreeMap<String, BotDefinition>>,
    activity: RwLock<VecDeque<BotActivity>>,
    in_flight: Mutex<HashSet<String>>,
    path: PathBuf,
    activity_path: PathBuf,
}

/// Durable bot definitions and activity plus the in-flight overlap guard.
///
/// Cheap to clone; clones share the same tables and paths.
#[derive(Clone)]
pub struct BotSupervisor {
    inner: Arc<BotInner>,
}

impl BotSupervisor {
    /// Opens the supervisor under `data_dir`; missing files start empty.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let data_dir = data_dir.into();
        let path = data_dir.join(BOTS_FILE);
        let activity_path = data_dir.join(BOT_ACTIVITY_FILE);
        let bots: BTreeMap<String, BotDefinition> = read_json(&path)?;
        let stored: Vec<BotActivity> = read_json(&activity_path)?;
        let mut activity: VecDeque<BotActivity> = stored.into_iter().collect();
        while activity.len() > MAX_ACTIVITY {
            activity.pop_front();
        }
        Ok(Self {
            inner: Arc::new(BotInner {
                bots: RwLock::new(bots),
                activity: RwLock::new(activity),
                in_flight: Mutex::new(HashSet::new()),
                path,
                activity_path,
            }),
        })
    }

    /// An in-memory supervisor for tests and unconfigured servers.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(BotInner {
                bots: RwLock::new(BTreeMap::new()),
                activity: RwLock::new(VecDeque::new()),
                in_flight: Mutex::new(HashSet::new()),
                path: PathBuf::new(),
                activity_path: PathBuf::new(),
            }),
        }
    }

    /// Every bot, newest first.
    pub fn list(&self) -> Vec<BotDefinition> {
        let mut bots: Vec<BotDefinition> = self
            .inner
            .bots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        bots.sort_by_key(|bot| std::cmp::Reverse(bot.updated_at));
        bots
    }

    /// One bot by id, if it exists.
    pub fn get(&self, id: &str) -> Option<BotDefinition> {
        self.inner
            .bots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Creates a bot, validating its name and optional schedule spec.
    pub fn create(&self, request: CreateBotRequest) -> Result<BotDefinition, String> {
        let name = request.name.trim().to_string();
        if name.is_empty() {
            return Err("bot name is required".to_string());
        }
        let id = Uuid::now_v7().to_string();
        let spec = normalize_spec(request.schedule_spec);
        if let Some(spec) = &spec {
            zf_schedule::Spec::parse(spec).map_err(|error| error.to_string())?;
        }
        let now = Utc::now();
        let bot = BotDefinition {
            memory_namespace: request
                .memory_namespace
                .map(|ns| ns.trim().to_string())
                .filter(|ns| !ns.is_empty())
                .unwrap_or_else(|| id.clone()),
            id,
            name,
            description: request.description.trim().to_string(),
            instructions: request.instructions,
            workspace: request
                .workspace
                .map(|ws| ws.trim().to_string())
                .filter(|ws| !ws.is_empty()),
            schedule_spec: spec,
            timezone: request
                .timezone
                .map(|tz| tz.trim().to_string())
                .filter(|tz| !tz.is_empty())
                .unwrap_or_else(default_timezone),
            max_tokens: request.max_tokens,
            max_tool_calls: request.max_tool_calls,
            max_wall_time_secs: request.max_wall_time_secs,
            allow_overlap: request.allow_overlap,
            enabled: request.enabled.unwrap_or(true),
            last_scheduled_at: None,
            created_at: now,
            updated_at: now,
        };
        let snapshot = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            bots.insert(bot.id.clone(), bot.clone());
            bots.clone()
        };
        let _ = self.persist_bots(&snapshot);
        Ok(bot)
    }

    /// Updates the editable fields of an existing bot, persisting to
    /// `bots.json`. Omitted fields keep their stored values; a present but
    /// blank `name` or an invalid `schedule_spec` is rejected.
    pub fn update(
        &self,
        id: &str,
        request: UpdateBotRequest,
    ) -> Result<Option<BotDefinition>, String> {
        if let Some(name) = request.name.as_deref()
            && name.trim().is_empty()
        {
            return Err("bot name is required".to_string());
        }
        let spec = match request.schedule_spec {
            Some(spec) => {
                let spec = normalize_spec(Some(spec));
                if let Some(spec) = &spec {
                    zf_schedule::Spec::parse(spec).map_err(|error| error.to_string())?;
                }
                Some(spec)
            }
            None => None,
        };
        let mut bots = self
            .inner
            .bots
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(bot) = bots.get_mut(id) else {
            return Ok(None);
        };
        if let Some(name) = request.name {
            bot.name = name.trim().to_string();
        }
        if let Some(description) = request.description {
            bot.description = description.trim().to_string();
        }
        if let Some(instructions) = request.instructions {
            bot.instructions = instructions;
        }
        if let Some(spec) = spec {
            bot.schedule_spec = spec;
        }
        if let Some(allow_overlap) = request.allow_overlap {
            bot.allow_overlap = allow_overlap;
        }
        if let Some(max_wall_time_secs) = request.max_wall_time_secs {
            bot.max_wall_time_secs = Some(max_wall_time_secs);
        }
        bot.updated_at = Utc::now();
        let updated = bot.clone();
        let snapshot = bots.clone();
        drop(bots);
        let _ = self.persist_bots(&snapshot);
        Ok(Some(updated))
    }

    /// Flips a bot's `enabled` flag (or sets it to `enabled` when given).
    pub fn toggle(&self, id: &str, enabled: Option<bool>) -> Option<BotDefinition> {
        let snapshot = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let bot = bots.get_mut(id)?;
            bot.enabled = enabled.unwrap_or(!bot.enabled);
            bot.updated_at = Utc::now();
            let updated = bot.clone();
            let snapshot = bots.clone();
            drop(bots);
            let _ = self.persist_bots(&snapshot);
            updated
        };
        Some(snapshot)
    }

    /// Deletes a bot and returns it; `None` when no bot carries `id`.
    pub fn delete(&self, id: &str) -> Option<BotDefinition> {
        let (removed, snapshot) = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let removed = bots.remove(id)?;
            (removed, bots.clone())
        };
        let _ = self.persist_bots(&snapshot);
        Some(removed)
    }

    /// Fires every enabled bot whose schedule is due at `now` and returns the
    /// ids that were triggered.
    ///
    /// A bot is due when its `schedule_spec` parses and the next fire after
    /// `last_scheduled_at.unwrap_or(created_at)` is at or before `now`. Each
    /// fired bot's `last_scheduled_at` is advanced to `now` atomically under
    /// the bots write lock, so a second `tick_due` at the same instant does
    /// not fire it again. Triggering goes through [`trigger`] with the
    /// `schedule` kind, which enforces `allow_overlap` (a still-running bot is
    /// recorded as `skipped_overlap` rather than started twice).
    pub fn tick_due(state: &AppState, now: DateTime<Utc>) -> Vec<String> {
        let Some(supervisor) = state.bots.clone() else {
            return Vec::new();
        };
        let mut triggered = Vec::new();
        let snapshot = {
            let mut bots = supervisor
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            for bot in bots.values_mut() {
                if !bot.enabled {
                    continue;
                }
                let Some(spec_text) = bot.schedule_spec.as_deref() else {
                    continue;
                };
                let spec_text = spec_text.trim();
                if spec_text.is_empty() {
                    continue;
                }
                let Ok(spec) = zf_schedule::Spec::parse(spec_text) else {
                    continue;
                };
                let anchor = bot.last_scheduled_at.unwrap_or(bot.created_at);
                let due = spec.next(anchor).is_some_and(|next| next <= now);
                if !due {
                    continue;
                }
                bot.last_scheduled_at = Some(now);
                bot.updated_at = now;
                triggered.push(bot.id.clone());
            }
            bots.clone()
        };
        if triggered.is_empty() {
            return triggered;
        }
        let _ = supervisor.persist_bots(&snapshot);
        for bot_id in &triggered {
            let _ = trigger(state, bot_id, TRIGGER_SCHEDULE, None);
        }
        triggered
    }

    /// Spawns the background scheduler loop: every 30 seconds it calls
    /// [`Self::tick_due`] with the current time.
    pub fn spawn_scheduler(self: Arc<Self>, state: AppState) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SCHEDULER_INTERVAL);
            loop {
                ticker.tick().await;
                Self::tick_due(&state, Utc::now());
            }
        })
    }

    /// Latest activity entries, newest first, optionally filtered by bot.
    pub fn activity(&self, bot_id: Option<&str>) -> Vec<BotActivity> {
        let activity = self
            .inner
            .activity
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        activity
            .iter()
            .rev()
            .filter(|entry| bot_id.is_none_or(|id| entry.bot_id == id))
            .cloned()
            .collect()
    }

    fn record(&self, entry: BotActivity) {
        let snapshot = {
            let mut activity = self
                .inner
                .activity
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            activity.push_front(entry);
            while activity.len() > MAX_ACTIVITY {
                activity.pop_back();
            }
            activity.clone()
        };
        let _ = self.persist_activity(&snapshot);
    }

    /// Finalizes the `running` activity entry for `activity_id`.
    fn finish(
        &self,
        activity_id: &str,
        status: &str,
        summary: Option<String>,
        error: Option<String>,
    ) {
        let snapshot = {
            let mut activity = self
                .inner
                .activity
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = activity.iter_mut().find(|entry| entry.id == activity_id) else {
                return;
            };
            entry.status = status.to_string();
            entry.finished_at = Some(Utc::now());
            entry.summary = summary;
            entry.error = error;
            activity.clone()
        };
        let _ = self.persist_activity(&snapshot);
    }

    fn persist_bots(&self, bots: &BTreeMap<String, BotDefinition>) -> std::io::Result<()> {
        if self.inner.path.as_os_str().is_empty() {
            return Ok(());
        }
        persist(&self.inner.path, bots)
    }

    fn persist_activity(&self, activity: &VecDeque<BotActivity>) -> std::io::Result<()> {
        if self.inner.activity_path.as_os_str().is_empty() {
            return Ok(());
        }
        persist(&self.inner.activity_path, activity)
    }
}

fn normalize_spec(spec: Option<String>) -> Option<String> {
    spec.map(|spec| spec.trim().to_string())
        .filter(|spec| !spec.is_empty())
}

fn read_json<T: Default + serde::de::DeserializeOwned>(path: &Path) -> std::io::Result<T> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
            std::io::Error::new(
                ErrorKind::InvalidData,
                format!("parse {}: {error}", path.display()),
            )
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

/// Writes `value` to `path` atomically (temp file + rename).
fn persist<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
}

/// Outcome of a trigger request: either started or skipped on overlap.
pub enum TriggerOutcome {
    Started {
        activity: BotActivity,
        run_id: String,
    },
    Skipped {
        activity: BotActivity,
    },
    NotFound,
    Disabled,
}

fn compose_prompt(bot: &BotDefinition, trigger_prompt: Option<&str>) -> String {
    let mut sections: Vec<String> = Vec::new();
    let instructions = bot.instructions.trim();
    if !instructions.is_empty() {
        sections.push(instructions.to_string());
    }
    sections.push(format!("[memory_namespace: {}]", bot.memory_namespace));
    let trigger = trigger_prompt
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .unwrap_or("Run your task now.");
    sections.push(trigger.to_string());
    sections.join("\n\n")
}

/// Starts one bot run on `state.runner`.
///
/// Checks that the bot exists (and for `schedule` triggers that it is
/// enabled), enforces the overlap guard, persists a `running` activity entry
/// and spawns the run. The spawning task updates the activity to `completed`
/// or `failed` when the run ends.
pub fn trigger(
    state: &AppState,
    bot_id: &str,
    trigger_kind: &str,
    prompt_override: Option<String>,
) -> TriggerOutcome {
    let Some(supervisor) = state.bots.clone() else {
        return TriggerOutcome::NotFound;
    };
    let Some(bot) = supervisor.get(bot_id) else {
        return TriggerOutcome::NotFound;
    };
    if trigger_kind == TRIGGER_SCHEDULE && !bot.enabled {
        return TriggerOutcome::Disabled;
    }

    if !bot.allow_overlap {
        let mut in_flight = supervisor
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if in_flight.contains(bot_id) {
            drop(in_flight);
            let activity = BotActivity {
                id: Uuid::now_v7().to_string(),
                bot_id: bot.id.clone(),
                run_id: None,
                trigger: trigger_kind.to_string(),
                status: STATUS_SKIPPED_OVERLAP.to_string(),
                started_at: Utc::now(),
                finished_at: Some(Utc::now()),
                summary: Some("bot is already running".to_string()),
                error: None,
            };
            supervisor.record(activity.clone());
            return TriggerOutcome::Skipped { activity };
        }
        in_flight.insert(bot_id.to_string());
    }

    let activity_id = Uuid::now_v7().to_string();
    let run_id = zf_core::RunId::new();
    let activity = BotActivity {
        id: activity_id.clone(),
        bot_id: bot.id.clone(),
        run_id: Some(run_id.0.clone()),
        trigger: trigger_kind.to_string(),
        status: STATUS_RUNNING.to_string(),
        started_at: Utc::now(),
        finished_at: None,
        summary: None,
        error: None,
    };
    supervisor.record(activity.clone());

    let prompt = compose_prompt(&bot, prompt_override.as_deref());
    state.bind_run_workspace(&run_id.0);
    state.set_run_status(run_id.0.clone(), RunStatus::Running);
    let registration = state.runner.pre_register(&run_id);

    let drive_state = state.clone();
    let drive_supervisor = supervisor.clone();
    let drive_bot_id = bot.id.clone();
    let drive_run = run_id.clone();
    let drive_activity = activity_id.clone();
    let budget = zf_core::RunBudget {
        max_tokens: bot.max_tokens,
        max_tool_calls: bot.max_tool_calls,
        max_wall_time: bot.max_wall_time_secs.map(std::time::Duration::from_secs),
    };
    let namespace = bot.memory_namespace.clone();
    let max_wall_time = budget.max_wall_time;
    tokio::spawn(async move {
        let _registration = registration;
        let outcome = crate::memory_tools::SCOPED_MEMORY_NAMESPACE
            .scope(namespace, async {
                let run = drive_state
                    .runner
                    .run_with_budget(drive_run.clone(), &prompt, budget);
                tokio::pin!(run);
                // The runner's own wall-time enforcement aborts the drive and
                // records a failed checkpoint; this select is a hard outer
                // guard so an unchecked await can never outlive the limit.
                match max_wall_time {
                    Some(limit) => tokio::select! {
                        outcome = &mut run => outcome,
                        _ = tokio::time::sleep(limit + std::time::Duration::from_secs(1)) => {
                            drive_state.runner.cancel_run(&drive_run);
                            let _ = (&mut run).await;
                            Err(zf_core::ZfError::Runtime(format!(
                                "budget exceeded: wall time > limit {}s",
                                limit.as_secs()
                            )))
                        }
                    },
                    None => (&mut run).await,
                }
            })
            .await;

        let mut in_flight = drive_supervisor
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        in_flight.remove(&drive_bot_id);
        drop(in_flight);

        match outcome {
            Ok(outcome) => {
                drive_state.set_run_status(
                    drive_run.0.clone(),
                    RunStatus::Completed {
                        content: outcome.content.clone(),
                    },
                );
                drive_supervisor.finish(
                    &drive_activity,
                    STATUS_COMPLETED,
                    Some(outcome.content),
                    None,
                );
            }
            Err(error) => {
                let error = error.to_string();
                drive_state.set_run_status(
                    drive_run.0.clone(),
                    RunStatus::Failed {
                        error: error.clone(),
                    },
                );
                drive_supervisor.finish(&drive_activity, STATUS_FAILED, None, Some(error));
            }
        }
    });

    TriggerOutcome::Started {
        activity,
        run_id: run_id.0,
    }
}

/// Routes mounted by `build_router` for the bot supervisor.
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/bots", get(list_bots).post(create_bot))
        .route(
            "/bots/{id}",
            get(get_bot).post(update_bot).delete(delete_bot),
        )
        .route("/bots/{id}/toggle", post(toggle_bot))
        .route("/bots/{id}/trigger", post(trigger_bot))
        .route("/bots/{id}/activity", get(bot_activity))
}

fn not_configured() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "bots are not configured" })),
    )
        .into_response()
}

fn bad_request(error: impl ToString) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error.to_string() })),
    )
        .into_response()
}

fn unknown_bot(id: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": format!("unknown bot `{id}`") })),
    )
        .into_response()
}

async fn list_bots(State(state): State<AppState>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    Json(json!({ "bots": supervisor.list() })).into_response()
}

async fn create_bot(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let request: CreateBotRequest = match serde_json::from_value(body) {
        Ok(request) => request,
        Err(error) => return bad_request(error),
    };
    match supervisor.create(request) {
        Ok(bot) => (StatusCode::CREATED, Json(bot)).into_response(),
        Err(error) => bad_request(error),
    }
}

async fn get_bot(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    match supervisor.get(&id) {
        Some(bot) => Json(bot).into_response(),
        None => unknown_bot(&id),
    }
}

async fn update_bot(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let request: UpdateBotRequest = match serde_json::from_value(body) {
        Ok(request) => request,
        Err(error) => return bad_request(error),
    };
    match supervisor.update(&id, request) {
        Ok(Some(bot)) => Json(bot).into_response(),
        Ok(None) => unknown_bot(&id),
        Err(error) => bad_request(error),
    }
}

async fn toggle_bot(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    body: Option<Json<Value>>,
) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let enabled = body.and_then(|Json(body)| body.get("enabled").and_then(Value::as_bool));
    match supervisor.toggle(&id, enabled) {
        Some(bot) => Json(bot).into_response(),
        None => unknown_bot(&id),
    }
}

async fn delete_bot(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    match supervisor.delete(&id) {
        Some(_) => Json(json!({ "ok": true })).into_response(),
        None => unknown_bot(&id),
    }
}

async fn bot_activity(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    if supervisor.get(&id).is_none() {
        return unknown_bot(&id);
    }
    Json(json!({ "activity": supervisor.activity(Some(&id)) })).into_response()
}

#[derive(Default, Deserialize)]
struct TriggerBody {
    #[serde(default)]
    prompt: Option<String>,
}

async fn trigger_bot(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    body: Option<Json<TriggerBody>>,
) -> Response {
    if state.bots.is_none() {
        return not_configured();
    }
    let prompt = body.and_then(|Json(body)| body.prompt);
    match trigger(&state, &id, TRIGGER_MANUAL, prompt) {
        TriggerOutcome::Started { activity, run_id } => (
            StatusCode::ACCEPTED,
            Json(json!({ "activity": activity, "run_id": run_id })),
        )
            .into_response(),
        TriggerOutcome::Skipped { activity } => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "bot is already running", "activity": activity })),
        )
            .into_response(),
        TriggerOutcome::NotFound => unknown_bot(&id),
        TriggerOutcome::Disabled => bad_request("bot is disabled"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use zf_core::Config;
    use zf_model::{CompletionRequest, CompletionResponse, ModelClient};
    use zf_runtime::Runner;
    use zf_store::{JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    use super::*;
    use crate::{AppState, CyclingFakeModel, build_router};

    const POLL_STEP: Duration = Duration::from_millis(20);
    const TEST_TIMEOUT: Duration = Duration::from_secs(10);

    fn state(dir: &Path, supervisor: BotSupervisor) -> AppState {
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text(
                "done",
            )])),
            ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log).with_bots(Arc::new(supervisor))
    }

    fn post_json(uri: &str, body: serde_json::Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn get_request(uri: &str) -> Request<Body> {
        Request::builder().uri(uri).body(Body::empty()).unwrap()
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn bot_crud_and_reopen_persist() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor));

        let response = app
            .clone()
            .oneshot(post_json(
                "/bots",
                json!({
                    "name": "Daily Reviewer",
                    "instructions": "review the repo",
                    "schedule_spec": "every 1h",
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = response_json(response).await;
        let id = created["id"].as_str().unwrap().to_string();
        assert!(!id.is_empty());
        assert_eq!(created["enabled"], true);
        assert_eq!(created["allow_overlap"], false);
        assert_eq!(created["timezone"], "UTC");
        assert_eq!(created["memory_namespace"], id.as_str());

        let response = app.clone().oneshot(get_request("/bots")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listed = response_json(response).await;
        assert_eq!(listed["bots"].as_array().unwrap().len(), 1);

        let response = app
            .clone()
            .oneshot(get_request(&format!("/bots/{id}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["name"], "Daily Reviewer");

        // Invalid schedule specs and blank names are rejected.
        let response = app
            .clone()
            .oneshot(post_json(
                "/bots",
                json!({ "name": "Bad", "schedule_spec": "whenever" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = app
            .clone()
            .oneshot(post_json("/bots", json!({ "name": "   " })))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Reopening the supervisor reads the persisted definition back.
        let reopened = BotSupervisor::open(dir.path()).unwrap();
        let bots = reopened.list();
        assert_eq!(bots.len(), 1);
        assert_eq!(bots[0].id, id);
        assert_eq!(bots[0].schedule_spec.as_deref(), Some("every 1h"));
        assert!(reopened.activity(None).is_empty());
    }

    #[tokio::test]
    async fn update_bot_persists_new_fields() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Before", "instructions": "old prompt" }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/bots/{id}"),
                json!({
                    "name": "After",
                    "description": "updated desc",
                    "instructions": "new prompt",
                    "schedule_spec": "every 30m",
                    "allow_overlap": true,
                    "max_wall_time_secs": 120,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let updated = response_json(response).await;
        assert_eq!(updated["id"], id.as_str());
        assert_eq!(updated["name"], "After");
        assert_eq!(updated["description"], "updated desc");
        assert_eq!(updated["instructions"], "new prompt");
        assert_eq!(updated["schedule_spec"], "every 30m");
        assert_eq!(updated["allow_overlap"], true);
        assert_eq!(updated["max_wall_time_secs"], 120);

        // The updated fields survive reopening the supervisor.
        let reopened = BotSupervisor::open(dir.path()).unwrap();
        let persisted = reopened.get(&id).expect("persisted bot");
        assert_eq!(persisted.name, "After");
        assert_eq!(persisted.description, "updated desc");
        assert_eq!(persisted.instructions, "new prompt");
        assert_eq!(persisted.schedule_spec.as_deref(), Some("every 30m"));
        assert!(persisted.allow_overlap);
        assert_eq!(persisted.max_wall_time_secs, Some(120));

        // Blank names and invalid schedule specs are rejected, unknown ids 404.
        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}"), json!({ "name": "  " })))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/bots/{id}"),
                json!({ "schedule_spec": "whenever" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = app
            .oneshot(post_json("/bots/missing", json!({ "name": "Nope" })))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn manual_trigger_runs_runner_and_records_completed_activity() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Hello", "instructions": "say hi" }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let triggered = response_json(response).await;
        let run_id = triggered["run_id"].as_str().unwrap().to_string();
        assert!(!run_id.is_empty());
        assert_eq!(triggered["activity"]["status"], "running");
        assert_eq!(triggered["activity"]["trigger"], "manual");

        let activity = tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                let list = supervisor.activity(Some(&id));
                if let Some(entry) = list.first()
                    && entry.status != "running"
                {
                    return entry.clone();
                }
                tokio::time::sleep(POLL_STEP).await;
            }
        })
        .await
        .expect("bot activity should settle within the timeout");
        assert_eq!(activity.status, "completed", "{activity:?}");
        assert_eq!(activity.summary.as_deref(), Some("done"));
        assert_eq!(activity.run_id.as_deref(), Some(run_id.as_str()));
        assert!(activity.finished_at.is_some());

        // The activity endpoint serves the same record.
        let response = app
            .oneshot(get_request(&format!("/bots/{id}/activity")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listed = response_json(response).await;
        assert_eq!(listed["activity"][0]["status"], "completed");
    }

    struct BlockingModel;

    #[async_trait::async_trait]
    impl ModelClient for BlockingModel {
        async fn complete(
            &self,
            _request: CompletionRequest,
        ) -> zf_core::Result<CompletionResponse> {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    #[tokio::test]
    async fn overlap_is_rejected_with_409_while_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(BlockingModel),
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(
            AppState::new(Arc::new(runner), event_log).with_bots(Arc::new(supervisor.clone())),
        );

        let created = response_json(
            app.clone()
                .oneshot(post_json("/bots", json!({ "name": "Busy" })))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        let first = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::ACCEPTED);

        let second = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::CONFLICT);
        let body = response_json(second).await;
        assert_eq!(body["activity"]["status"], "skipped_overlap");

        let activity = supervisor.activity(Some(&id));
        assert_eq!(activity.len(), 2);
        assert!(
            activity
                .iter()
                .any(|entry| entry.status == "skipped_overlap")
        );
    }

    #[tokio::test]
    async fn tick_due_fires_a_due_bot_once_and_advances_last_scheduled_at() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let created = supervisor
            .create(CreateBotRequest {
                name: "Every Hour".to_string(),
                instructions: "ping".to_string(),
                schedule_spec: Some("every 1h".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(created.last_scheduled_at.is_none());
        let base = created.created_at;
        let app_state = state(dir.path(), supervisor.clone());

        // One second after creation the hourly window has not opened yet.
        assert!(
            BotSupervisor::tick_due(&app_state, base + chrono::TimeDelta::seconds(1)).is_empty()
        );
        assert!(
            supervisor
                .get(&created.id)
                .unwrap()
                .last_scheduled_at
                .is_none()
        );

        // An hour on, the bot is due: it fires once and the watermark moves.
        let due_at = base + chrono::TimeDelta::hours(1);
        let fired = BotSupervisor::tick_due(&app_state, due_at);
        assert_eq!(fired, vec![created.id.clone()]);
        assert_eq!(
            supervisor.get(&created.id).unwrap().last_scheduled_at,
            Some(due_at)
        );
        // A second tick at the same instant must not fire the bot again.
        assert!(BotSupervisor::tick_due(&app_state, due_at).is_empty());
        let activity = supervisor.activity(Some(&created.id));
        assert_eq!(
            activity.len(),
            1,
            "exactly one schedule trigger: {activity:?}"
        );
        assert_eq!(activity[0].trigger, "schedule");
    }

    #[tokio::test]
    async fn tick_due_skips_disabled_and_unscheduled_bots() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let disabled = supervisor
            .create(CreateBotRequest {
                name: "Disabled".to_string(),
                schedule_spec: Some("every 1m".to_string()),
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        let unscheduled = supervisor
            .create(CreateBotRequest {
                name: "No schedule".to_string(),
                ..Default::default()
            })
            .unwrap();
        let enabled = supervisor
            .create(CreateBotRequest {
                name: "Enabled".to_string(),
                schedule_spec: Some("every 1m".to_string()),
                ..Default::default()
            })
            .unwrap();
        let app_state = state(dir.path(), supervisor.clone());
        let now = enabled.created_at + chrono::TimeDelta::minutes(5);

        let fired = BotSupervisor::tick_due(&app_state, now);
        assert_eq!(fired, vec![enabled.id.clone()]);
        assert!(
            supervisor
                .get(&disabled.id)
                .unwrap()
                .last_scheduled_at
                .is_none()
        );
        assert!(
            supervisor
                .get(&unscheduled.id)
                .unwrap()
                .last_scheduled_at
                .is_none()
        );
        assert_eq!(
            supervisor.get(&enabled.id).unwrap().last_scheduled_at,
            Some(now)
        );
        assert!(supervisor.activity(Some(&disabled.id)).is_empty());
    }

    #[tokio::test]
    async fn toggle_and_delete_bot() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json("/bots", json!({ "name": "Toggle me" })))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["enabled"], true);

        // Blank body toggles the flag.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/bots/{id}/toggle"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["enabled"], false);

        // Explicit boolean sets it.
        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/bots/{id}/toggle"),
                json!({ "enabled": true }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["enabled"], true);

        // A disabled bot refuses schedule triggers but still accepts manual ones.
        let _ = app
            .clone()
            .oneshot(post_json(
                &format!("/bots/{id}/toggle"),
                json!({ "enabled": false }),
            ))
            .await
            .unwrap();
        assert!(matches!(
            trigger(
                &state(dir.path(), supervisor.clone()),
                &id,
                "schedule",
                None
            ),
            TriggerOutcome::Disabled
        ));
        assert!(matches!(
            trigger(&state(dir.path(), supervisor.clone()), &id, "manual", None),
            TriggerOutcome::Started { .. }
        ));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/bots/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["ok"], true);

        assert!(supervisor.get(&id).is_none());
        assert!(BotSupervisor::open(dir.path()).unwrap().get(&id).is_none());
        assert!(matches!(
            trigger(&state(dir.path(), supervisor), &id, "manual", None),
            TriggerOutcome::NotFound
        ));
    }

    #[tokio::test]
    async fn bot_endpoints_report_404_without_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("ok")])),
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let app = build_router(AppState::new(Arc::new(runner), event_log));

        let response = app.clone().oneshot(get_request("/bots")).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(post_json("/bots", json!({ "name": "x" })))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn wall_time_budget_marks_the_activity_failed() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(BlockingModel),
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(
            AppState::new(Arc::new(runner), event_log).with_bots(Arc::new(supervisor.clone())),
        );

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Slow", "max_wall_time_secs": 1 }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        let response = app
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let activity = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(entry) = supervisor.activity(Some(&id)).first()
                    && entry.status != "running"
                {
                    return entry.clone();
                }
                tokio::time::sleep(POLL_STEP).await;
            }
        })
        .await
        .expect("activity should settle after the wall-time budget");
        assert_eq!(activity.status, "failed", "{activity:?}");
        assert!(
            activity
                .error
                .as_deref()
                .is_some_and(|error| error.contains("budget exceeded")),
            "{activity:?}"
        );
    }

    struct UsageModel;

    #[async_trait::async_trait]
    impl ModelClient for UsageModel {
        async fn complete(
            &self,
            _request: CompletionRequest,
        ) -> zf_core::Result<CompletionResponse> {
            Ok(CompletionResponse::text("costly").with_usage(zf_core::TokenUsage::new(40, 10, 0)))
        }
    }

    #[tokio::test]
    async fn token_budget_marks_the_activity_failed() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(UsageModel),
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(
            AppState::new(Arc::new(runner), event_log).with_bots(Arc::new(supervisor.clone())),
        );

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Penny", "max_tokens": 1 }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        let response = app
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let activity = tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                if let Some(entry) = supervisor.activity(Some(&id)).first()
                    && entry.status != "running"
                {
                    return entry.clone();
                }
                tokio::time::sleep(POLL_STEP).await;
            }
        })
        .await
        .expect("activity should settle after the token budget");
        assert_eq!(activity.status, "failed", "{activity:?}");
        assert!(
            activity
                .error
                .as_deref()
                .is_some_and(|error| error.contains("budget exceeded")),
            "{activity:?}"
        );
    }
}
