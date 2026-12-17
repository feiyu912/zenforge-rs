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
/// File name of the proactive inbox inside the data dir.
pub const BOT_INBOX_FILE: &str = "bot-inbox.json";
/// Most inbox items kept on disk and in memory.
pub const MAX_INBOX: usize = 200;

const TRIGGER_MANUAL: &str = "manual";
const TRIGGER_SCHEDULE: &str = "schedule";
const TRIGGER_CHAT: &str = "chat";
/// Trigger kind used when a bot's condition watcher observes a change.
pub(crate) const TRIGGER_WATCHER: &str = "watcher";
/// Trigger kind used when another agent delegates work via `call_bot`.
pub(crate) const TRIGGER_HANDOFF: &str = "handoff";
const DEFAULT_AVATAR: &str = "🤖";

/// How often the background scheduler wakes to look for due bots.
const SCHEDULER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) const STATUS_RUNNING: &str = "running";
pub(crate) const STATUS_COMPLETED: &str = "completed";
pub(crate) const STATUS_FAILED: &str = "failed";
pub(crate) const STATUS_SKIPPED_OVERLAP: &str = "skipped_overlap";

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
    /// URL-style handle, auto-slugged from `name` when empty.
    #[serde(default)]
    pub handle: String,
    /// Emoji or short glyph shown beside the bot's name.
    #[serde(default = "default_avatar")]
    pub avatar: String,
    /// The bot's dedicated persistent conversation thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_skills: Vec<String>,
    #[serde(default)]
    pub allow_computer_use: bool,
    #[serde(default = "default_true")]
    pub notify_on_complete: bool,
    #[serde(default = "default_true")]
    pub notify_on_approval: bool,
    #[serde(default)]
    pub unread_count: u32,
    /// Condition watchers (`git`, `path`, `web`) that trigger the bot when
    /// their observed fingerprint changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watchers: Vec<crate::bots_watch::BotWatcher>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_timezone() -> String {
    "UTC".to_string()
}

fn default_true() -> bool {
    true
}

fn default_avatar() -> String {
    DEFAULT_AVATAR.to_string()
}

/// Slugifies `name` into a handle: lowercase `[a-z0-9-]`, leading `@`
/// stripped, runs of other characters collapsed to single dashes.
pub(crate) fn slugify_handle(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('@').to_ascii_lowercase();
    let mut slug = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "bot".to_string()
    } else {
        slug
    }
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
    #[serde(default)]
    pub handle: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub enabled_tools: Option<Vec<String>>,
    #[serde(default)]
    pub enabled_skills: Option<Vec<String>>,
    #[serde(default)]
    pub allow_computer_use: Option<bool>,
    #[serde(default)]
    pub notify_on_complete: Option<bool>,
    #[serde(default)]
    pub notify_on_approval: Option<bool>,
    #[serde(default)]
    pub watchers: Vec<crate::bots_watch::BotWatcher>,
}

/// Request body of `POST /bots/{id}`; every field is optional so an operator
/// can change one thing at a time. A field set to `null` clears the
/// corresponding optional field.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct UpdateBotRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub schedule_spec: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub allow_overlap: Option<bool>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_tool_calls: Option<usize>,
    #[serde(default)]
    pub max_wall_time_secs: Option<u64>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub handle: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub enabled_tools: Option<Vec<String>>,
    #[serde(default)]
    pub enabled_skills: Option<Vec<String>>,
    #[serde(default)]
    pub allow_computer_use: Option<bool>,
    #[serde(default)]
    pub notify_on_complete: Option<bool>,
    #[serde(default)]
    pub notify_on_approval: Option<bool>,
    #[serde(default)]
    pub watchers: Option<Vec<crate::bots_watch::BotWatcher>>,
}

/// One proactive inbox entry: a bot report, error, approval prompt or alert.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotInboxItem {
    pub id: String,
    pub bot_id: String,
    #[serde(default)]
    pub bot_name: String,
    #[serde(default)]
    pub bot_avatar: String,
    #[serde(default)]
    pub bot_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// `report`, `error`, `approval` or `alert`.
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub read: bool,
    pub created_at: DateTime<Utc>,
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
    inbox: RwLock<VecDeque<BotInboxItem>>,
    in_flight: Mutex<HashSet<String>>,
    path: PathBuf,
    activity_path: PathBuf,
    inbox_path: PathBuf,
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
        let inbox_path = data_dir.join(BOT_INBOX_FILE);
        let mut bots: BTreeMap<String, BotDefinition> = read_json(&path)?;
        // Older definitions carry no handle: fill it in on load so existing
        // `bots.json` files stay readable and gain a usable handle.
        for bot in bots.values_mut() {
            if bot.handle.trim().is_empty() {
                bot.handle = slugify_handle(&bot.name);
            }
            if bot.avatar.trim().is_empty() {
                bot.avatar = default_avatar();
            }
        }
        let stored: Vec<BotActivity> = read_json(&activity_path)?;
        let mut activity: VecDeque<BotActivity> = stored.into_iter().collect();
        while activity.len() > MAX_ACTIVITY {
            activity.pop_front();
        }
        let stored_inbox: Vec<BotInboxItem> = read_json(&inbox_path)?;
        let mut inbox: VecDeque<BotInboxItem> = stored_inbox.into_iter().collect();
        while inbox.len() > MAX_INBOX {
            inbox.pop_front();
        }
        Ok(Self {
            inner: Arc::new(BotInner {
                bots: RwLock::new(bots),
                activity: RwLock::new(activity),
                inbox: RwLock::new(inbox),
                in_flight: Mutex::new(HashSet::new()),
                path,
                activity_path,
                inbox_path,
            }),
        })
    }

    /// An in-memory supervisor for tests and unconfigured servers.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(BotInner {
                bots: RwLock::new(BTreeMap::new()),
                activity: RwLock::new(VecDeque::new()),
                inbox: RwLock::new(VecDeque::new()),
                in_flight: Mutex::new(HashSet::new()),
                path: PathBuf::new(),
                activity_path: PathBuf::new(),
                inbox_path: PathBuf::new(),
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

    /// Resolves a bot by id (exact) or handle (case-insensitive), ignoring a
    /// leading `@`. `None` when no bot matches either form.
    pub fn find_by_handle_or_id(&self, query: &str) -> Option<BotDefinition> {
        let query = query.trim().trim_start_matches('@');
        if query.is_empty() {
            return None;
        }
        let bots = self
            .inner
            .bots
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(bot) = bots.get(query) {
            return Some(bot.clone());
        }
        let wanted = query.to_ascii_lowercase();
        bots.values()
            .find(|bot| bot.handle.eq_ignore_ascii_case(&wanted))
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
        let handle = request
            .handle
            .map(|handle| slugify_handle(&handle))
            .filter(|handle| !handle.is_empty())
            .unwrap_or_else(|| slugify_handle(&name));
        let avatar = request
            .avatar
            .map(|avatar| avatar.trim().to_string())
            .filter(|avatar| !avatar.is_empty())
            .unwrap_or_else(default_avatar);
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
            handle,
            avatar,
            thread_run_id: None,
            model_override: request
                .model_override
                .map(|model| model.trim().to_string())
                .filter(|model| !model.is_empty()),
            reasoning_effort: request
                .reasoning_effort
                .map(|effort| effort.trim().to_string())
                .filter(|effort| !effort.is_empty()),
            enabled_tools: request.enabled_tools.unwrap_or_default(),
            enabled_skills: request.enabled_skills.unwrap_or_default(),
            allow_computer_use: request.allow_computer_use.unwrap_or(false),
            notify_on_complete: request.notify_on_complete.unwrap_or(true),
            notify_on_approval: request.notify_on_approval.unwrap_or(true),
            unread_count: 0,
            watchers: crate::bots_watch::normalize_watchers(request.watchers),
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
        if let Some(workspace) = request.workspace {
            let workspace = workspace.trim().to_string();
            bot.workspace = (!workspace.is_empty()).then_some(workspace);
        }
        if let Some(spec) = spec {
            bot.schedule_spec = spec;
        }
        if let Some(timezone) = request.timezone {
            let timezone = timezone.trim().to_string();
            if !timezone.is_empty() {
                bot.timezone = timezone;
            }
        }
        if let Some(allow_overlap) = request.allow_overlap {
            bot.allow_overlap = allow_overlap;
        }
        if let Some(max_tokens) = request.max_tokens {
            bot.max_tokens = (max_tokens > 0).then_some(max_tokens);
        }
        if let Some(max_tool_calls) = request.max_tool_calls {
            bot.max_tool_calls = (max_tool_calls > 0).then_some(max_tool_calls);
        }
        if let Some(max_wall_time_secs) = request.max_wall_time_secs {
            bot.max_wall_time_secs = (max_wall_time_secs > 0).then_some(max_wall_time_secs);
        }
        if let Some(enabled) = request.enabled {
            bot.enabled = enabled;
        }
        if let Some(handle) = request.handle {
            let handle = slugify_handle(&handle);
            bot.handle = if handle.is_empty() {
                slugify_handle(&bot.name)
            } else {
                handle
            };
        }
        if let Some(avatar) = request.avatar {
            let avatar = avatar.trim().to_string();
            bot.avatar = if avatar.is_empty() {
                default_avatar()
            } else {
                avatar
            };
        }
        if let Some(model_override) = request.model_override {
            let model = model_override.trim().to_string();
            bot.model_override = (!model.is_empty()).then_some(model);
        }
        if let Some(effort) = request.reasoning_effort {
            let effort = effort.trim().to_string();
            bot.reasoning_effort = (!effort.is_empty()).then_some(effort);
        }
        if let Some(tools) = request.enabled_tools {
            bot.enabled_tools = tools
                .into_iter()
                .map(|tool| tool.trim().to_string())
                .filter(|tool| !tool.is_empty())
                .collect();
        }
        if let Some(skills) = request.enabled_skills {
            bot.enabled_skills = skills
                .into_iter()
                .map(|skill| skill.trim().to_string())
                .filter(|skill| !skill.is_empty())
                .collect();
        }
        if let Some(allow) = request.allow_computer_use {
            bot.allow_computer_use = allow;
        }
        if let Some(notify) = request.notify_on_complete {
            bot.notify_on_complete = notify;
        }
        if let Some(notify) = request.notify_on_approval {
            bot.notify_on_approval = notify;
        }
        if let Some(watchers) = request.watchers {
            bot.watchers = crate::bots_watch::normalize_watchers(watchers);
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

    /// True while `bot_id` has a run in flight under the overlap guard.
    pub fn is_in_flight(&self, bot_id: &str) -> bool {
        self.inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(bot_id)
    }

    /// The shared in-flight set backing the overlap guard, for callers that
    /// drive a bot run inline (e.g. the `call_bot` handoff tool).
    pub(crate) fn in_flight_lock(&self) -> &Mutex<HashSet<String>> {
        &self.inner.in_flight
    }

    /// Records a `running` activity entry for a run started outside
    /// [`trigger`], returning the entry it stored.
    pub(crate) fn record_activity(&self, entry: BotActivity) {
        self.record(entry);
    }

    /// Finalizes the `running` activity entry for `activity_id`.
    pub(crate) fn finish_activity(
        &self,
        activity_id: &str,
        status: &str,
        summary: Option<String>,
        error: Option<String>,
    ) {
        self.finish(activity_id, status, summary, error);
    }

    /// Records `run_id` as the persistent thread of `bot_id`, persisting to
    /// `bots.json` only when the stored value changes.
    pub(crate) fn set_thread_run_id(&self, bot_id: &str, run_id: &str) {
        let snapshot = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(bot) = bots.get_mut(bot_id) else {
                return;
            };
            if bot.thread_run_id.as_deref() == Some(run_id) {
                return;
            }
            bot.thread_run_id = Some(run_id.to_string());
            bot.updated_at = Utc::now();
            bots.clone()
        };
        let _ = self.persist_bots(&snapshot);
    }

    /// The persistent thread run ids of every bot.
    pub fn thread_run_ids(&self) -> Vec<String> {
        self.inner
            .bots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(|bot| bot.thread_run_id.clone())
            .collect()
    }

    /// Clears a bot's unread counter and marks its inbox items read.
    pub fn mark_bot_read(&self, bot_id: &str) -> bool {
        let exists = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(bot) = bots.get_mut(bot_id) else {
                return false;
            };
            bot.unread_count = 0;
            true
        };
        if !exists {
            return false;
        }
        let snapshot = {
            let mut inbox = self
                .inner
                .inbox
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let mut changed = false;
            for item in inbox.iter_mut() {
                if item.bot_id == bot_id && !item.read {
                    item.read = true;
                    changed = true;
                }
            }
            changed.then(|| inbox.clone())
        };
        if let Some(snapshot) = snapshot {
            let _ = self.persist_inbox(&snapshot);
        }
        true
    }

    /// Marks one inbox item read; returns `true` when it exists.
    pub fn mark_inbox_item_read(&self, item_id: &str) -> bool {
        let snapshot = {
            let mut inbox = self
                .inner
                .inbox
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(item) = inbox.iter_mut().find(|item| item.id == item_id) else {
                return false;
            };
            if item.read {
                return true;
            }
            item.read = true;
            inbox.clone()
        };
        let _ = self.persist_inbox(&snapshot);
        true
    }

    /// Stored inbox items, newest first.
    pub fn inbox(&self) -> Vec<BotInboxItem> {
        let inbox = self
            .inner
            .inbox
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        inbox.iter().rev().cloned().collect()
    }

    /// How many stored inbox items are still unread.
    pub fn unread_inbox_count(&self) -> usize {
        self.inner
            .inbox
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|item| !item.read)
            .count()
    }

    /// Pushes one inbox item, trimming the ring to [`MAX_INBOX`].
    pub fn push_inbox(&self, item: BotInboxItem) {
        let snapshot = {
            let mut inbox = self
                .inner
                .inbox
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            inbox.push_front(item);
            while inbox.len() > MAX_INBOX {
                inbox.pop_back();
            }
            inbox.clone()
        };
        let _ = self.persist_inbox(&snapshot);
    }

    /// Increments a bot's `unread_count` and persists it.
    pub fn bump_unread(&self, bot_id: &str) {
        let snapshot = {
            let mut bots = self
                .inner
                .bots
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(bot) = bots.get_mut(bot_id) else {
                return;
            };
            bot.unread_count = bot.unread_count.saturating_add(1);
            bots.clone()
        };
        let _ = self.persist_bots(&snapshot);
    }

    fn persist_inbox(&self, inbox: &VecDeque<BotInboxItem>) -> std::io::Result<()> {
        if self.inner.inbox_path.as_os_str().is_empty() {
            return Ok(());
        }
        persist(&self.inner.inbox_path, inbox)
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

pub(crate) fn compose_prompt(bot: &BotDefinition, trigger_prompt: Option<&str>) -> String {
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
///
/// The bot owns one persistent conversation thread: the first run starts a
/// fresh run and records its id in `bot.thread_run_id`; later runs continue
/// that thread with [`Runner::continue_run_with_budget`] so the bot
/// remembers earlier turns. When the checkpoint for the thread is gone, the
/// trigger falls back to starting a new run and adopts its id.
pub fn trigger(
    state: &AppState,
    bot_id: &str,
    trigger_kind: &str,
    prompt_override: Option<String>,
) -> TriggerOutcome {
    trigger_with_images(state, bot_id, trigger_kind, prompt_override, Vec::new())
}

/// Like [`trigger`] but attaches `images` to this run's opening user turn.
pub fn trigger_with_images(
    state: &AppState,
    bot_id: &str,
    trigger_kind: &str,
    prompt_override: Option<String>,
    images: Vec<zf_core::ImageAttachment>,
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
    // Reuse the bot's persistent thread when one exists; the run id is fixed
    // before the activity entry so the activity, the run-status table and the
    // thread all agree on the same id.
    let existing_thread = bot.thread_run_id.clone();
    let run_id = match &existing_thread {
        Some(thread) => zf_core::RunId(thread.clone()),
        None => zf_core::RunId::new(),
    };
    if existing_thread.is_none() {
        supervisor.set_thread_run_id(&bot.id, &run_id.0);
    }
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

    let prompt = if trigger_kind == TRIGGER_CHAT {
        prompt_override
            .as_deref()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| compose_prompt(&bot, None))
    } else {
        compose_prompt(&bot, prompt_override.as_deref())
    };
    state.bind_run_workspace(&run_id.0);
    state.set_run_status(run_id.0.clone(), RunStatus::Running);
    let registration = state.runner.pre_register(&run_id);

    let drive_state = state.clone();
    let drive_supervisor = supervisor.clone();
    let drive_bot = bot.clone();
    let drive_run = run_id.clone();
    let drive_activity = activity_id.clone();
    let drive_trigger = trigger_kind.to_string();
    let continuation = existing_thread.is_some();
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
                let run = async {
                    if continuation {
                        // A missing checkpoint falls back to a fresh run;
                        // the fresh run adopts the same thread run id so the
                        // bot's thread pointer stays valid.
                        match drive_state
                            .runner
                            .continue_run_with_budget_and_images(
                                &drive_run,
                                &prompt,
                                budget.clone(),
                                images.clone(),
                            )
                            .await
                        {
                            Ok(outcome) => Ok(outcome),
                            Err(zf_core::ZfError::Store(_)) => {
                                drive_state
                                    .runner
                                    .run_with_budget_and_images(
                                        drive_run.clone(),
                                        &prompt,
                                        budget.clone(),
                                        images,
                                    )
                                    .await
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        drive_state
                            .runner
                            .run_with_budget_and_images(
                                drive_run.clone(),
                                &prompt,
                                budget.clone(),
                                images,
                            )
                            .await
                    }
                };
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
        in_flight.remove(&drive_bot.id);
        drop(in_flight);

        let (status, summary, error) = match &outcome {
            Ok(outcome) => {
                drive_state.set_run_status(
                    drive_run.0.clone(),
                    RunStatus::Completed {
                        content: outcome.content.clone(),
                    },
                );
                (
                    STATUS_COMPLETED,
                    Some(outcome.content.clone()),
                    None::<String>,
                )
            }
            Err(error) => {
                let error = error.to_string();
                drive_state.set_run_status(
                    drive_run.0.clone(),
                    RunStatus::Failed {
                        error: error.clone(),
                    },
                );
                (STATUS_FAILED, None, Some(error))
            }
        };
        drive_supervisor.finish(&drive_activity, status, summary.clone(), error.clone());
        record_run_inbox(
            &drive_supervisor,
            &drive_bot,
            &drive_run.0,
            &drive_trigger,
            status,
            summary.as_deref(),
            error.as_deref(),
        );
        if drive_trigger != TRIGGER_CHAT {
            drive_supervisor.bump_unread(&drive_bot.id);
        }
    });

    TriggerOutcome::Started {
        activity,
        run_id: run_id.0,
    }
}

/// Records one proactive inbox entry for a finished bot run and advances the
/// bot's unread counter when the bot opts into completion notifications.
fn record_run_inbox(
    supervisor: &BotSupervisor,
    bot: &BotDefinition,
    run_id: &str,
    trigger_kind: &str,
    status: &str,
    summary: Option<&str>,
    error: Option<&str>,
) {
    if status == STATUS_COMPLETED && !bot.notify_on_complete {
        return;
    }
    let (kind, title, body) = match status {
        STATUS_COMPLETED => (
            "report",
            format!("{} finished a run", bot.name),
            summarize_inbox(summary),
        ),
        _ => (
            "error",
            format!("{} failed", bot.name),
            error
                .map(strip_and_truncate)
                .or_else(|| summary.map(strip_and_truncate))
                .unwrap_or_default(),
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
        // A direct chat reply is shown in the thread itself; it is recorded
        // in the inbox as already read so the inbox counter stays in step
        // with the bot's `unread_count`.
        read: trigger_kind == TRIGGER_CHAT,
        created_at: Utc::now(),
    });
}

const INBOX_SUMMARY_LIMIT: usize = 280;

pub(crate) fn strip_and_truncate(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut result: String = collapsed.chars().take(INBOX_SUMMARY_LIMIT).collect();
    if collapsed.chars().count() > INBOX_SUMMARY_LIMIT {
        result.push('…');
    }
    result
}

pub(crate) fn summarize_inbox(summary: Option<&str>) -> String {
    summary.map(strip_and_truncate).unwrap_or_default()
}

/// Pending approvals whose `run_id` matches `run_id`, if any.
fn pending_approvals_for(
    state: &AppState,
    run_id: Option<&str>,
) -> Vec<zf_approval::ApprovalRequest> {
    let Some(run_id) = run_id else {
        return Vec::new();
    };
    state
        .approvals
        .as_ref()
        .map(|broker| broker.pending())
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.run_id.0 == run_id)
        .collect()
}

/// Computed live status of one bot: `working`, `waiting_approval`, `paused`
/// or `idle`.
fn live_status(state: &AppState, supervisor: &BotSupervisor, bot: &BotDefinition) -> &'static str {
    if supervisor.is_in_flight(&bot.id) {
        return "working";
    }
    if !pending_approvals_for(state, bot.thread_run_id.as_deref()).is_empty() {
        return "waiting_approval";
    }
    if !bot.enabled {
        return "paused";
    }
    "idle"
}

/// Serializes `bot` with its computed `live_status` folded into the JSON.
fn bot_json(state: &AppState, supervisor: &BotSupervisor, bot: &BotDefinition) -> Value {
    let mut value = serde_json::to_value(bot).unwrap_or_else(|_| json!({}));
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "live_status".to_string(),
            Value::String(live_status(state, supervisor, bot).to_string()),
        );
    }
    value
}

/// Routes mounted by `build_router` for the bot supervisor.
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/bots", get(list_bots).post(create_bot))
        .route("/bots/templates", get(bot_templates))
        .route("/bots/parse-natural", post(parse_natural_bot))
        .route("/bots/inbox", get(bot_inbox))
        .route("/bots/inbox/{item_id}/read", post(read_inbox_item))
        .route(
            "/bots/{id}",
            get(get_bot).post(update_bot).delete(delete_bot),
        )
        .route("/bots/{id}/toggle", post(toggle_bot))
        .route("/bots/{id}/trigger", post(trigger_bot))
        .route("/bots/{id}/activity", get(bot_activity))
        .route("/bots/{id}/read", post(read_bot_inbox))
        .route("/bots/{id}/thread", get(bot_thread))
        .route("/bots/{id}/message", post(bot_message))
        .route(
            "/bots/{id}/watchers/check",
            post(crate::bots_watch::check_watchers_endpoint),
        )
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
    let bots: Vec<Value> = supervisor
        .list()
        .iter()
        .map(|bot| bot_json(&state, supervisor, bot))
        .collect();
    Json(json!({ "bots": bots })).into_response()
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
        Ok(bot) => (
            StatusCode::CREATED,
            Json(bot_json(&state, supervisor, &bot)),
        )
            .into_response(),
        Err(error) => bad_request(error),
    }
}

async fn get_bot(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    match supervisor.get(&id) {
        Some(bot) => Json(bot_json(&state, supervisor, &bot)).into_response(),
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
        Ok(Some(bot)) => Json(bot_json(&state, supervisor, &bot)).into_response(),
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
        Some(bot) => Json(bot_json(&state, supervisor, &bot)).into_response(),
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

/// `GET /bots/inbox`: stored inbox items plus any live approval prompts
/// synthesized as unread `"approval"` items.
async fn bot_inbox(State(state): State<AppState>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let mut items = supervisor.inbox();
    for approval in state
        .approvals
        .as_ref()
        .map(|broker| broker.pending())
        .unwrap_or_default()
    {
        let Some(bot) = supervisor
            .list()
            .into_iter()
            .find(|bot| bot.thread_run_id.as_deref() == Some(approval.run_id.0.as_str()))
        else {
            continue;
        };
        if !bot.notify_on_approval {
            continue;
        }
        items.push(BotInboxItem {
            id: format!("approval-{}", approval.id),
            bot_id: bot.id.clone(),
            bot_name: bot.name.clone(),
            bot_avatar: bot.avatar.clone(),
            bot_handle: bot.handle.clone(),
            run_id: Some(approval.run_id.0.clone()),
            kind: "approval".to_string(),
            title: format!("{} needs approval", bot.name),
            summary: approval.reason.clone(),
            read: false,
            created_at: approval.created_at,
        });
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    let unread_count = items.iter().filter(|item| !item.read).count();
    Json(json!({ "items": items, "unread_count": unread_count })).into_response()
}

/// `POST /bots/inbox/{item_id}/read`: marks one inbox item read.
async fn read_inbox_item(
    State(state): State<AppState>,
    UrlPath(item_id): UrlPath<String>,
) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    if supervisor.mark_inbox_item_read(&item_id) {
        Json(json!({ "ok": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown inbox item `{item_id}`") })),
        )
            .into_response()
    }
}

/// `POST /bots/{id}/read`: clears the bot's unread counter and marks its
/// inbox items read.
async fn read_bot_inbox(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    if supervisor.mark_bot_read(&id) {
        Json(json!({ "ok": true })).into_response()
    } else {
        unknown_bot(&id)
    }
}

/// `GET /bots/{id}/thread`: the bot's persistent thread history plus live
/// status and pending approvals.
async fn bot_thread(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let Some(bot) = supervisor.get(&id) else {
        return unknown_bot(&id);
    };
    let history = match bot.thread_run_id.as_deref() {
        Some(run_id) => match crate::sessions::history_value(&state, run_id).await {
            Ok(value) => Some(value),
            Err((StatusCode::NOT_FOUND, _)) => None,
            Err((_, error)) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": error })),
                )
                    .into_response();
            }
        },
        None => None,
    };
    let pending_approvals = pending_approvals_for(&state, bot.thread_run_id.as_deref());
    Json(json!({
        "bot_id": bot.id,
        "thread_run_id": bot.thread_run_id,
        "live_status": live_status(&state, supervisor, &bot),
        "history": history,
        "pending_approvals": pending_approvals,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct BotMessageBody {
    #[serde(default)]
    message: String,
    #[serde(default)]
    images: Vec<crate::ImageInput>,
}

/// `POST /bots/{id}/message`: sends a direct user message into the bot's
/// persistent thread with `trigger = "chat"`.
async fn bot_message(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<BotMessageBody>,
) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return not_configured();
    };
    let Some(bot) = supervisor.get(&id) else {
        return unknown_bot(&id);
    };
    let images = crate::images::resolve(&state, body.images, bot.thread_run_id.as_deref());
    let Some(message) = crate::images::finalize_prompt(&body.message, &images) else {
        return bad_request("message is required");
    };
    supervisor.mark_bot_read(&id);
    match trigger_with_images(&state, &id, TRIGGER_CHAT, Some(message), images) {
        TriggerOutcome::Started { activity, run_id } => (
            StatusCode::ACCEPTED,
            Json(json!({
                "accepted": true,
                "run_id": run_id,
                "activity_id": activity.id,
            })),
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

async fn bot_templates(State(state): State<AppState>) -> Response {
    if state.bots.is_none() {
        return not_configured();
    }
    Json(json!({ "templates": crate::bots_natural::templates() })).into_response()
}

#[derive(Deserialize)]
struct ParseNaturalBody {
    #[serde(default)]
    prompt: String,
}

async fn parse_natural_bot(
    State(state): State<AppState>,
    Json(body): Json<ParseNaturalBody>,
) -> Response {
    if state.bots.is_none() {
        return not_configured();
    }
    if body.prompt.trim().is_empty() {
        return bad_request("prompt is required");
    }
    Json(crate::bots_natural::parse_natural(&body.prompt)).into_response()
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
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text(
                "done",
            )])),
            ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log)
            .with_bots(Arc::new(supervisor))
            .with_checkpoints(checkpoints)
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

    async fn wait_activity_settled(supervisor: &BotSupervisor, bot_id: &str) -> BotActivity {
        tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                // `activity` lists oldest first, so the newest row is last.
                if let Some(entry) = supervisor.activity(Some(bot_id)).last()
                    && entry.status != "running"
                {
                    return entry.clone();
                }
                tokio::time::sleep(POLL_STEP).await;
            }
        })
        .await
        .expect("activity should settle within the timeout")
    }

    #[tokio::test]
    async fn bot_thread_run_id_is_reused_and_thread_endpoint_reports_history() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Persistent", "instructions": "chat with me" }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["handle"], "persistent");
        assert_eq!(created["avatar"], "🤖");
        assert_eq!(created["live_status"], "idle");

        // First trigger creates the persistent thread run id.
        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let first_run = response_json(response).await["run_id"]
            .as_str()
            .unwrap()
            .to_string();
        wait_activity_settled(&supervisor, &id).await;
        let stored = supervisor.get(&id).unwrap();
        assert_eq!(stored.thread_run_id.as_deref(), Some(first_run.as_str()));

        // Second trigger reuses the same thread run id.
        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let second_run = response_json(response).await["run_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(second_run, first_run, "second trigger must reuse thread");
        wait_activity_settled(&supervisor, &id).await;

        // Thread endpoint exposes the history for the shared thread.
        let response = app
            .clone()
            .oneshot(get_request(&format!("/bots/{id}/thread")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let thread = response_json(response).await;
        assert_eq!(thread["bot_id"], id.as_str());
        assert_eq!(thread["thread_run_id"], first_run.as_str());
        assert_eq!(thread["live_status"], "idle");
        assert_eq!(
            thread["history"]["run_id"].as_str(),
            Some(first_run.as_str())
        );
        assert!(
            thread["history"]["turns"]
                .as_array()
                .is_some_and(|turns| turns.len() >= 2),
            "thread should accumulate both turns: {thread}"
        );
        assert!(thread["pending_approvals"].as_array().is_some());
    }

    #[tokio::test]
    async fn bot_message_sends_direct_chat_and_clears_unread() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json("/bots", json!({ "name": "Chatty" })))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();

        // A manual trigger is non-chat: it bumps the unread counter.
        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        wait_activity_settled(&supervisor, &id).await;
        assert_eq!(supervisor.get(&id).unwrap().unread_count, 1);

        let response = app
            .clone()
            .oneshot(post_json(
                &format!("/bots/{id}/message"),
                json!({ "message": "hello bot" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = response_json(response).await;
        assert_eq!(body["accepted"], true);
        assert!(!body["run_id"].as_str().unwrap().is_empty());
        assert!(!body["activity_id"].as_str().unwrap().is_empty());
        // Chat clears the unread counter.
        assert_eq!(supervisor.get(&id).unwrap().unread_count, 0);
        let activity = wait_activity_settled(&supervisor, &id).await;
        assert_eq!(activity.trigger, "chat");
    }

    #[tokio::test]
    async fn inbox_records_finished_runs_and_read_endpoints_clear_it() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json("/bots", json!({ "name": "Notifier" })))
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
        wait_activity_settled(&supervisor, &id).await;

        let response = app
            .clone()
            .oneshot(get_request("/bots/inbox"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let inbox = response_json(response).await;
        let items = inbox["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{inbox}");
        assert_eq!(items[0]["kind"], "report");
        assert_eq!(items[0]["bot_id"], id.as_str());
        assert_eq!(items[0]["read"], false);
        assert!(inbox["unread_count"].as_u64().unwrap() >= 1);
        let item_id = items[0]["id"].as_str().unwrap().to_string();

        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/inbox/{item_id}/read"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["ok"], true);

        let inbox = response_json(
            app.clone()
                .oneshot(get_request("/bots/inbox"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(inbox["unread_count"], 0);
        assert_eq!(inbox["items"][0]["read"], true);

        // A second finished run bumps unread again; POST /bots/{id}/read clears
        // both the bot counter and its inbox items.
        app.clone()
            .oneshot(post_json(&format!("/bots/{id}/trigger"), json!({})))
            .await
            .unwrap();
        wait_activity_settled(&supervisor, &id).await;
        assert!(supervisor.get(&id).unwrap().unread_count >= 1);

        let response = app
            .clone()
            .oneshot(post_json(&format!("/bots/{id}/read"), json!({})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(supervisor.get(&id).unwrap().unread_count, 0);
        let inbox = response_json(
            app.clone()
                .oneshot(get_request("/bots/inbox"))
                .await
                .unwrap(),
        )
        .await;
        assert!(
            inbox["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["read"] == true),
            "{inbox}"
        );
    }

    #[tokio::test]
    async fn templates_and_parse_natural_endpoints_answer() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let response = app
            .clone()
            .oneshot(get_request("/bots/templates"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["templates"].as_array().unwrap().len(), 5);

        let response = app
            .clone()
            .oneshot(post_json(
                "/bots/parse-natural",
                json!({ "prompt": "每天早上9点检查当前工作区 git 状态并总结" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let zh = response_json(response).await;
        assert_eq!(zh["schedule_spec"], "0 9 * * *");
        assert!(zh["handle"].as_str().is_some_and(|h| !h.is_empty()));
        assert_eq!(zh["allow_computer_use"], false);

        let response = app
            .clone()
            .oneshot(post_json(
                "/bots/parse-natural",
                json!({ "prompt": "every 30m monitor https://example.com" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let en = response_json(response).await;
        assert_eq!(en["schedule_spec"], "every 30m");
        assert!(
            en["instructions"]
                .as_str()
                .unwrap()
                .contains("https://example.com")
        );
        assert!(zf_schedule::Spec::parse(en["schedule_spec"].as_str().unwrap()).is_ok());
    }

    #[tokio::test]
    async fn bot_thread_is_hidden_from_runs_listing() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json("/bots", json!({ "name": "Hidden thread" })))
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
        let thread_run = response_json(response).await["run_id"]
            .as_str()
            .unwrap()
            .to_string();
        wait_activity_settled(&supervisor, &id).await;

        let runs = response_json(app.clone().oneshot(get_request("/runs")).await.unwrap()).await;
        let listed = runs["runs"].as_array().unwrap();
        assert!(
            listed
                .iter()
                .all(|run| run["run_id"].as_str() != Some(thread_run.as_str())),
            "bot thread must be hidden from /runs: {runs}"
        );

        // The thread is still reachable through the bot's own endpoint.
        let response = app
            .clone()
            .oneshot(get_request(&format!("/bots/{id}/thread")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn list_bots_reports_live_status_variants() {
        let dir = tempfile::tempdir().unwrap();
        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let app = build_router(state(dir.path(), supervisor.clone()));

        let created = response_json(
            app.clone()
                .oneshot(post_json(
                    "/bots",
                    json!({ "name": "Status", "enabled": false }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["live_status"], "paused");

        let listed = response_json(app.clone().oneshot(get_request("/bots")).await.unwrap()).await;
        assert_eq!(listed["bots"][0]["live_status"], "paused");

        app.clone()
            .oneshot(post_json(
                &format!("/bots/{id}/toggle"),
                json!({ "enabled": true }),
            ))
            .await
            .unwrap();
        let fetched = response_json(
            app.clone()
                .oneshot(get_request(&format!("/bots/{id}")))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(fetched["live_status"], "idle");
    }

    #[test]
    fn slugify_handle_normalizes_names() {
        assert_eq!(slugify_handle("@Daily Reviewer"), "daily-reviewer");
        assert_eq!(slugify_handle("  My  Bot!! "), "my-bot");
        assert_eq!(slugify_handle("???"), "bot");
    }
}
