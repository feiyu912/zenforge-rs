//! Policy backend trait and the HTTP VLM policy implementation.
//!
//! The policy layer sits at the medium-speed loop: it receives the current
//! perception snapshot, the goal, recent step history and an optional
//! mid-session steering message, and returns a [`PolicyDecision`]. The HTTP
//! backend asks an OpenAI-compatible vision/text endpoint for one strict JSON
//! decision and maps it onto the unified [`ActionBatch`] protocol or a
//! Dexter-1 VLA delegation.

use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http_vlm::{
    VlmHttpConfig, build_client_for_endpoint, extract_json_object, post_chat, post_chat_stream,
};
use crate::perception::PerceptionSnapshot;
use crate::runtime::now_ms;
use crate::types::{
    ActionBatch, ComputerAction, ComputerError, FrameObservation, Result, TimedAction,
};

/// Default VLA cycles delegated when the policy omits `max_cycles`.
pub const DEFAULT_VLA_DELEGATE_CYCLES: usize = 30;
/// Default lifetime of a policy-issued batch before it is considered stale.
pub const DEFAULT_DECISION_TTL_MS: u64 = 5000;

/// High-level decision returned by a [`PolicyBackend`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecision {
    /// Execute a bounded batch of timed input actions.
    ExecuteBatch(ActionBatch),
    /// Hand fine-grained control to the Dexter-1 VLA loop.
    DelegateVla {
        instruction: String,
        max_cycles: usize,
    },
    /// The goal is complete.
    Done { summary: String },
    /// The goal cannot be completed on the current screen.
    Impossible { reason: String },
}

/// Pluggable policy backend (medium-speed loop, decision stage).
#[async_trait]
pub trait PolicyBackend: Send + Sync {
    /// Human-readable backend name.
    fn name(&self) -> &str;

    /// Chooses the next decision for `goal` from `perception`, recent step
    /// `history` and an optional mid-session `steer` message.
    async fn decide(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        history: &[String],
        steer: Option<&str>,
    ) -> Result<PolicyDecision>;

    /// Variant of [`PolicyBackend::decide`] that also carries the raw frame
    /// (so vision policy backends can send the screenshot). Defaults to
    /// calling `decide` for backends that only need the perception snapshot.
    async fn decide_with_frame(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        frame: Option<&FrameObservation>,
        history: &[String],
        steer: Option<&str>,
    ) -> Result<PolicyDecision> {
        let _ = frame;
        self.decide(goal, perception, history, steer).await
    }

    /// Streams one or more decisions for `goal`, sending each as it becomes
    /// available so the caller can act immediately instead of waiting for the
    /// full reply. Defaults to a single [`PolicyBackend::decide_with_frame`]
    /// call forwarded over `tx`.
    async fn decide_stream(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        frame: Option<&FrameObservation>,
        history: &[String],
        steer: Option<&str>,
        tx: tokio::sync::mpsc::UnboundedSender<PolicyDecision>,
    ) -> Result<()> {
        let decision = self
            .decide_with_frame(goal, perception, frame, history, steer)
            .await?;
        let _ = tx.send(decision);
        Ok(())
    }
}

/// OpenAI-compatible vision/text policy backend.
pub struct HttpVlmPolicyBackend {
    config: VlmHttpConfig,
    client: reqwest::Client,
    decision_ttl_ms: u64,
}

impl HttpVlmPolicyBackend {
    /// Creates an HTTP VLM policy backend.
    pub fn new(
        name: impl Into<String>,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        timeout_ms: u64,
    ) -> Self {
        Self::from_config(VlmHttpConfig::new(name, endpoint, model, timeout_ms))
    }

    /// Creates a policy backend from a shared HTTP VLM configuration.
    pub fn from_config(config: VlmHttpConfig) -> Self {
        let client = build_client_for_endpoint(config.timeout_ms, &config.endpoint);
        Self {
            config,
            client,
            decision_ttl_ms: DEFAULT_DECISION_TTL_MS,
        }
    }

    /// Attaches a bearer API key.
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.config.api_key = Some(api_key.into());
        self
    }

    /// Overrides how long a returned batch stays fresh before becoming stale.
    pub fn with_decision_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.decision_ttl_ms = ttl_ms.max(1);
        self
    }

    /// Overrides the `max_tokens` budget sent to the chat-completions endpoint.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.config.max_tokens = max_tokens;
        self
    }

    /// Enables or disables model thinking on endpoints that support it.
    pub fn with_thinking(mut self, thinking: bool) -> Self {
        self.config.thinking = thinking;
        self
    }

    /// The configured endpoint URL.
    pub fn endpoint(&self) -> &str {
        &self.config.endpoint
    }

    /// The configured model name.
    pub fn model(&self) -> &str {
        &self.config.model
    }

    fn user_text(
        goal: &str,
        perception: &PerceptionSnapshot,
        history: &[String],
        steer: Option<&str>,
    ) -> String {
        let history_text = if history.is_empty() {
            "(none)".to_string()
        } else {
            let start = history.len().saturating_sub(8);
            history[start..]
                .iter()
                .map(|step| format!("- {step}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let steer_text = steer
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| format!("\nOperator steer (highest priority): {text}"))
            .unwrap_or_default();
        let elements =
            serde_json::to_string(&perception.elements).unwrap_or_else(|_| "[]".to_string());
        format!(
            "Goal: {}\nFrame seq={} {}x{} changed={}\nPerception summary: {}\nElements: {}{}\nRecent steps:\n{}\nOutput 1 to 6 compact single-line JSON actions (NDJSON, no prose) to execute immediately.",
            goal.trim(),
            perception.seq,
            perception.width,
            perception.height,
            perception.frame_changed,
            perception.summary,
            elements,
            steer_text,
            history_text
        )
    }
}

const POLICY_SYSTEM_PROMPT: &str = "You are the policy stage of a computer-use runtime. \
You can see the screenshot directly: analyze it and decide the next actions in ONE reply, without \
any separate perception step. \
Output compact NDJSON: one single-line JSON action per line, no prose, no markdown fences. Each \
line is executed immediately as it streams, so order the lines exactly as they should run. \
Coordinates: every (x, y) MUST be in logical screen points matching the Frame WxH reported in the \
user message, with a top-left origin, so 0 <= x <= W and 0 <= y <= H. \
Each line uses `action` (or `kind`): \
{\"action\":\"click\",\"x\":0,\"y\":0}; \
{\"action\":\"double_click\",\"x\":0,\"y\":0}; \
{\"action\":\"right_click\",\"x\":0,\"y\":0}; \
{\"action\":\"move\",\"x\":0,\"y\":0}; \
{\"action\":\"key\",\"key\":\"return\"} or {\"action\":\"key\",\"keys\":[\"cmd\",\"l\"]}; \
{\"action\":\"key_chord\",\"keys\":[\"cmd\",\"shift\",\"t\"],\"hold_ms\":100}; \
{\"action\":\"type\",\"text\":\"...\"}; \
{\"action\":\"scroll\",\"dx\":0,\"dy\":-3}; \
{\"action\":\"open_url\",\"url\":\"https://...\"}; \
{\"action\":\"open_app\",\"app\":\"Google Chrome\"}; \
{\"action\":\"wait\",\"ms\":300}; \
{\"action\":\"batch\",\"steps\":[{\"action\":\"click\",\"x\":0,\"y\":0},{\"action\":\"type\",\"text\":\"hi\"},{\"action\":\"key\",\"key\":\"return\"}]}; \
{\"action\":\"vla_delegate\",\"instruction\":\"...\",\"max_cycles\":20}; \
{\"action\":\"done\",\"summary\":\"...\"}; \
{\"action\":\"impossible\",\"reason\":\"...\"}. \
Prefer direct, instant actions (click, key, type, scroll, batch) for buttons, popups such as \
X close icons, forms, and keyboard games (for example 2048 arrow keys: up, down, left, right). \
Emit multi-action bursts of 3 to 6 lines per turn whenever consecutive actions are predictable \
without re-observing the screen: click a field then type then press Return; close a popup X then \
start the next action; in keyboard/arcade games like 2048, output a burst of 4 to 6 arrow-key \
moves per look (e.g. {\"action\":\"key\",\"key\":\"down\"} then {\"action\":\"key\",\"key\":\"left\"} \
...) so gameplay is fast and fluid, then re-observe the updated board. \
Use a single line only for uncertain clicks or navigation, `done`, and `impossible`. Only use \
vla_delegate for continuous visual pointer tracking or dragging. \
Before calling open_url or open_app, check the screenshot first: if the target website or app is already visible on screen, NEVER call open_url or open_app again — interact with it directly.";

#[async_trait]
impl PolicyBackend for HttpVlmPolicyBackend {
    fn name(&self) -> &str {
        &self.config.name
    }

    async fn decide(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        history: &[String],
        steer: Option<&str>,
    ) -> Result<PolicyDecision> {
        self.decide_with_frame(goal, perception, None, history, steer)
            .await
    }

    async fn decide_with_frame(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        frame: Option<&FrameObservation>,
        history: &[String],
        steer: Option<&str>,
    ) -> Result<PolicyDecision> {
        let started = Instant::now();
        let user_text = Self::user_text(goal, perception, history, steer);
        let image = frame.map(|frame| frame.png_bytes.as_slice());
        let content = post_chat(
            &self.client,
            &self.config.endpoint,
            self.config.api_key.as_deref(),
            &self.config.model,
            POLICY_SYSTEM_PROMPT,
            &user_text,
            image,
            self.config.max_tokens,
            self.config.thinking,
        )
        .await
        .map_err(|error| {
            ComputerError::Policy(format!("{}: {error}", started.elapsed().as_millis()))
        })?;

        let decision = parse_policy_content(&content, now_ms() + self.decision_ttl_ms)?;
        Ok(decision)
    }

    async fn decide_stream(
        &self,
        goal: &str,
        perception: &PerceptionSnapshot,
        frame: Option<&FrameObservation>,
        history: &[String],
        steer: Option<&str>,
        tx: tokio::sync::mpsc::UnboundedSender<PolicyDecision>,
    ) -> Result<()> {
        let started = Instant::now();
        let user_text = Self::user_text(goal, perception, history, steer);
        let image = frame.map(|frame| frame.png_bytes.as_slice());
        let mut emitted_any = false;
        let full_text = post_chat_stream(
            &self.client,
            &self.config.endpoint,
            self.config.api_key.as_deref(),
            &self.config.model,
            POLICY_SYSTEM_PROMPT,
            &user_text,
            image,
            self.config.max_tokens,
            self.config.thinking,
            |line| {
                let trimmed = line.trim();
                if trimmed.starts_with('{')
                    && trimmed.ends_with('}')
                    && let Ok(decision) =
                        parse_policy_content(trimmed, now_ms() + self.decision_ttl_ms)
                {
                    emitted_any = true;
                    let _ = tx.send(decision);
                }
            },
        )
        .await
        .map_err(|error| {
            ComputerError::Policy(format!("{}: {error}", started.elapsed().as_millis()))
        })?;
        if !emitted_any {
            let decision = parse_policy_content(&full_text, now_ms() + self.decision_ttl_ms)?;
            let _ = tx.send(decision);
        }
        Ok(())
    }
}

/// Parses model text into a [`PolicyDecision`].
pub fn parse_policy_content(content: &str, default_deadline_ms: u64) -> Result<PolicyDecision> {
    let json_text = extract_json_object(content).ok_or_else(|| {
        ComputerError::Policy(format!(
            "policy response did not contain a JSON object: {}",
            content.trim()
        ))
    })?;
    let value: Value = serde_json::from_str(json_text)
        .map_err(|error| ComputerError::Policy(format!("invalid policy JSON: {error}")))?;
    parse_policy_decision(&value, default_deadline_ms)
}

/// Maps one declarative policy JSON object onto [`PolicyDecision`].
///
/// In addition to single actions, it accepts `{"action":"batch","steps":[...]}`
/// (or a bare `{"steps":[...]}` envelope) whose steps are each parsed with the
/// same single-action grammar and executed as one timed [`ActionBatch`].
pub fn parse_policy_decision(value: &Value, default_deadline_ms: u64) -> Result<PolicyDecision> {
    if let Ok(decision) = serde_json::from_value::<PolicyDecision>(value.clone()) {
        return Ok(decision);
    }
    let deadline_ms = value
        .get("deadline_ms")
        .and_then(Value::as_u64)
        .unwrap_or(default_deadline_ms);
    // A `batch` (or `steps`) decision carries an ordered list of sub-actions;
    // a bare `{"steps":[...]}` envelope without `action` is accepted too.
    let steps_envelope = value_action(value)
        .map(|action| action == "batch" || action == "steps")
        .unwrap_or_else(|_| value.get("steps").is_some());
    if steps_envelope {
        let items = value
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ComputerError::Policy("`batch` policy action requires a `steps` array".into())
            })?;
        let steps = parse_batch_steps(items)?;
        return Ok(PolicyDecision::ExecuteBatch(ActionBatch {
            steps,
            deadline_ms,
        }));
    }

    match parse_single_action(value)? {
        ParsedAction::Decision(decision) => Ok(decision),
        ParsedAction::Batch(steps) => Ok(PolicyDecision::ExecuteBatch(ActionBatch {
            steps,
            deadline_ms,
        })),
    }
}

/// Extracts the normalized lowercase `action`/`kind`/`type` discriminator.
fn value_action(value: &Value) -> Result<String> {
    value
        .get("action")
        .or_else(|| value.get("kind"))
        .or_else(|| value.get("type"))
        .and_then(Value::as_str)
        .map(|text| text.trim().to_ascii_lowercase())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| ComputerError::Policy("policy JSON is missing string field `action`".into()))
}

/// Parses an ordered `steps` array into a flat list of timed actions.
fn parse_batch_steps(items: &[Value]) -> Result<Vec<TimedAction>> {
    let mut steps = Vec::with_capacity(items.len());
    for item in items {
        match parse_single_action(item)? {
            ParsedAction::Batch(nested) => steps.extend(nested),
            ParsedAction::Decision(_) => {
                return Err(ComputerError::Policy(
                    "`batch` steps must each be a concrete input action".into(),
                ));
            }
        }
    }
    if steps.is_empty() {
        return Err(ComputerError::Policy(
            "`batch` policy action requires at least one step".into(),
        ));
    }
    Ok(steps)
}

/// Internal result of parsing one action object: either a terminal decision
/// (delegation/done/impossible) or a concrete action step to batch.
enum ParsedAction {
    Decision(PolicyDecision),
    Batch(Vec<TimedAction>),
}

/// Parses one single-action JSON object into a [`ParsedAction`].
fn parse_single_action(value: &Value) -> Result<ParsedAction> {
    let action = value_action(value)?;

    let step = |action: ComputerAction| -> ParsedAction {
        ParsedAction::Batch(vec![TimedAction {
            action,
            delay_ms: value_u64(value, "delay_ms").unwrap_or(0),
        }])
    };

    if action == "batch" || action == "steps" {
        let items = value
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ComputerError::Policy("`batch` policy action requires a `steps` array".into())
            })?;
        return Ok(ParsedAction::Batch(parse_batch_steps(items)?));
    }

    match action.as_str() {
        "click" => Ok(step(ComputerAction::Click {
            x: required_i32(value, "x")?,
            y: required_i32(value, "y")?,
        })),
        "double_click" => Ok(step(ComputerAction::DoubleClick {
            x: required_i32(value, "x")?,
            y: required_i32(value, "y")?,
        })),
        "right_click" => Ok(step(ComputerAction::RightClick {
            x: required_i32(value, "x")?,
            y: required_i32(value, "y")?,
        })),
        "move" => Ok(step(ComputerAction::Move {
            x: required_i32(value, "x")?,
            y: required_i32(value, "y")?,
        })),
        "key" => {
            let keys = key_list(value)?;
            Ok(step(ComputerAction::KeyCombo { keys }))
        }
        "key_down" => Ok(step(ComputerAction::KeyDown {
            key: required_string(value, "key")?,
        })),
        "key_up" => Ok(step(ComputerAction::KeyUp {
            key: required_string(value, "key")?,
        })),
        "key_chord" => {
            let keys = key_list(value)?;
            let hold_ms = value_u64(value, "hold_ms").unwrap_or(0);
            Ok(step(ComputerAction::KeyChord { keys, hold_ms }))
        }
        "type" | "type_text" => Ok(step(ComputerAction::TypeText {
            text: required_string(value, "text")?,
        })),
        "scroll" => {
            let dx = value_i32(value, "dx").unwrap_or(0);
            let dy = value_i32(value, "dy").unwrap_or(0);
            if dx == 0 && dy == 0 {
                return Err(ComputerError::Policy(
                    "`scroll` policy action requires non-zero `dx` or `dy`".into(),
                ));
            }
            Ok(step(ComputerAction::Scroll { dx, dy }))
        }
        "wait" => Ok(step(ComputerAction::Wait {
            ms: value_u64(value, "ms").unwrap_or(0),
        })),
        "open_url" => Ok(step(ComputerAction::OpenUrl {
            url: required_string(value, "url")?,
        })),
        "open_app" => Ok(step(ComputerAction::OpenApp {
            app: optional_string(value, "app")
                .or_else(|| optional_string(value, "name"))
                .ok_or_else(|| {
                    ComputerError::Policy("policy action requires non-empty string `app`".into())
                })?,
        })),
        "vla_delegate" | "delegate_vla" => {
            let instruction = required_string(value, "instruction")?;
            let max_cycles = value_u64(value, "max_cycles")
                .map(|cycles| cycles as usize)
                .filter(|cycles| *cycles > 0)
                .unwrap_or(DEFAULT_VLA_DELEGATE_CYCLES);
            Ok(ParsedAction::Decision(PolicyDecision::DelegateVla {
                instruction,
                max_cycles,
            }))
        }
        "done" => Ok(ParsedAction::Decision(PolicyDecision::Done {
            summary: optional_string(value, "summary").unwrap_or_default(),
        })),
        "impossible" => Ok(ParsedAction::Decision(PolicyDecision::Impossible {
            reason: optional_string(value, "reason").unwrap_or_default(),
        })),
        other => Err(ComputerError::Policy(format!(
            "unsupported policy action `{other}`"
        ))),
    }
}

fn required_string(value: &Value, field: &str) -> Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ComputerError::Policy(format!("policy action requires non-empty string `{field}`"))
        })
}

fn optional_string(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn key_list(value: &Value) -> Result<Vec<String>> {
    if let Some(keys) = value.get("keys").and_then(Value::as_array) {
        let keys: Vec<String> = keys
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .collect();
        if !keys.is_empty() {
            return Ok(keys);
        }
    }
    if let Some(key) = value
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        return Ok(vec![key.to_string()]);
    }
    Err(ComputerError::Policy(
        "policy key action requires `key` or `keys`".into(),
    ))
}

fn required_i32(value: &Value, field: &str) -> Result<i32> {
    value_i32(value, field)
        .ok_or_else(|| ComputerError::Policy(format!("policy action requires integer `{field}`")))
}

fn value_i32(value: &Value, field: &str) -> Option<i32> {
    value
        .get(field)
        .and_then(Value::as_i64)
        .and_then(|number| i32::try_from(number).ok())
}

fn value_u64(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(Value::as_u64)
}

/// Convenience shared handle for a policy backend.
pub type SharedPolicyBackend = std::sync::Arc<dyn PolicyBackend>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_click_key_chord_type_scroll_wait_and_control_decisions() {
        let deadline = 1_000_000;
        let click = parse_policy_decision(
            &json!({"action":"click","x":10,"y":20,"delay_ms":50}),
            deadline,
        )
        .unwrap();
        match click {
            PolicyDecision::ExecuteBatch(batch) => {
                assert_eq!(batch.deadline_ms, deadline);
                assert_eq!(batch.steps.len(), 1);
                assert_eq!(batch.steps[0].delay_ms, 50);
                assert_eq!(
                    batch.steps[0].action,
                    ComputerAction::Click { x: 10, y: 20 }
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        let chord = parse_policy_decision(
            &json!({"kind":"key_chord","keys":["cmd","shift","t"],"hold_ms":120}),
            deadline,
        )
        .unwrap();
        assert!(matches!(
            chord,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::KeyChord {
                    keys: vec!["cmd".into(), "shift".into(), "t".into()],
                    hold_ms: 120,
                }
        ));

        let key = parse_policy_decision(&json!({"action":"key","key":"return"}), deadline).unwrap();
        assert!(matches!(
            key,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::KeyCombo { keys: vec!["return".into()] }
        ));

        let typed =
            parse_policy_decision(&json!({"action":"type","text":"hello"}), deadline).unwrap();
        assert!(matches!(
            typed,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::TypeText { text: "hello".into() }
        ));

        let scroll = parse_policy_decision(&json!({"action":"scroll","dy":-3}), deadline).unwrap();
        assert!(matches!(
            scroll,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::Scroll { dx: 0, dy: -3 }
        ));

        let wait = parse_policy_decision(&json!({"action":"wait","ms":250}), deadline).unwrap();
        assert!(matches!(
            wait,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::Wait { ms: 250 }
        ));

        let vla = parse_policy_decision(
            &json!({"action":"vla_delegate","instruction":"drag slider","max_cycles":12}),
            deadline,
        )
        .unwrap();
        assert_eq!(
            vla,
            PolicyDecision::DelegateVla {
                instruction: "drag slider".into(),
                max_cycles: 12
            }
        );

        let done =
            parse_policy_decision(&json!({"action":"done","summary":"all set"}), deadline).unwrap();
        assert_eq!(
            done,
            PolicyDecision::Done {
                summary: "all set".into()
            }
        );

        let impossible =
            parse_policy_decision(&json!({"action":"impossible","reason":"blocked"}), deadline)
                .unwrap();
        assert_eq!(
            impossible,
            PolicyDecision::Impossible {
                reason: "blocked".into()
            }
        );
    }

    #[test]
    fn parses_batch_of_multiple_actions_in_order() {
        let deadline = 1_000_000;
        let batch = parse_policy_decision(
            &json!({
                "action": "batch",
                "steps": [
                    {"action": "click", "x": 10, "y": 20},
                    {"action": "type", "text": "hello", "delay_ms": 30},
                    {"action": "key", "key": "return"}
                ]
            }),
            deadline,
        )
        .unwrap();
        match batch {
            PolicyDecision::ExecuteBatch(batch) => {
                assert_eq!(batch.deadline_ms, deadline);
                assert_eq!(batch.steps.len(), 3);
                assert_eq!(
                    batch.steps[0].action,
                    ComputerAction::Click { x: 10, y: 20 }
                );
                assert_eq!(
                    batch.steps[1].action,
                    ComputerAction::TypeText {
                        text: "hello".into()
                    }
                );
                assert_eq!(batch.steps[1].delay_ms, 30);
                assert_eq!(
                    batch.steps[2].action,
                    ComputerAction::KeyCombo {
                        keys: vec!["return".into()]
                    }
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Multiple key presses in one turn (e.g. a keyboard game).
        let keys = parse_policy_decision(
            &json!({
                "action": "batch",
                "steps": [
                    {"action": "key", "key": "up"},
                    {"action": "key", "key": "left"},
                    {"action": "key", "key": "down"}
                ]
            }),
            deadline,
        )
        .unwrap();
        assert!(matches!(
            keys,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. }) if steps.len() == 3
                && steps[0].action == ComputerAction::KeyCombo { keys: vec!["up".into()] }
                && steps[2].action == ComputerAction::KeyCombo { keys: vec!["down".into()] }
        ));

        // A bare `steps` envelope (no `action`) is also accepted.
        let envelope = parse_policy_decision(
            &json!({"steps": [{"action": "click", "x": 1, "y": 2}, {"action": "wait", "ms": 5}]}),
            deadline,
        )
        .unwrap();
        assert!(matches!(
            envelope,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. }) if steps.len() == 2
        ));

        // An empty batch is rejected.
        assert!(parse_policy_decision(&json!({"action": "batch", "steps": []}), deadline).is_err());
    }

    #[test]
    fn parses_open_url_and_open_app_actions() {
        let deadline = 1_000_000;
        let url = parse_policy_decision(
            &json!({"action": "open_url", "url": "https://example.com"}),
            deadline,
        )
        .unwrap();
        assert!(matches!(
            url,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::OpenUrl { url: "https://example.com".into() }
        ));
        assert!(parse_policy_decision(&json!({"action": "open_url"}), deadline).is_err());
        assert!(
            parse_policy_decision(&json!({"action": "open_url", "url": "   "}), deadline).is_err()
        );

        let app = parse_policy_decision(
            &json!({"action": "open_app", "app": "Google Chrome"}),
            deadline,
        )
        .unwrap();
        assert!(matches!(
            app,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::OpenApp { app: "Google Chrome".into() }
        ));
        // `name` is accepted as a fallback key for `app`.
        let name =
            parse_policy_decision(&json!({"action": "open_app", "name": "Safari"}), deadline)
                .unwrap();
        assert!(matches!(
            name,
            PolicyDecision::ExecuteBatch(ActionBatch { ref steps, .. })
                if steps[0].action == ComputerAction::OpenApp { app: "Safari".into() }
        ));
        assert!(parse_policy_decision(&json!({"action": "open_app"}), deadline).is_err());
        assert!(
            parse_policy_decision(&json!({"action": "open_app", "app": "  "}), deadline).is_err()
        );

        // Both parse cleanly inside a `batch`.
        let batch = parse_policy_decision(
            &json!({
                "action": "batch",
                "steps": [
                    {"action": "open_app", "app": "Google Chrome"},
                    {"action": "open_url", "url": "https://example.com"}
                ]
            }),
            deadline,
        )
        .unwrap();
        match batch {
            PolicyDecision::ExecuteBatch(batch) => {
                assert_eq!(batch.steps.len(), 2);
                assert_eq!(
                    batch.steps[0].action,
                    ComputerAction::OpenApp {
                        app: "Google Chrome".into()
                    }
                );
                assert_eq!(
                    batch.steps[1].action,
                    ComputerAction::OpenUrl {
                        url: "https://example.com".into()
                    }
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_and_malformed_policy_actions() {
        assert!(parse_policy_decision(&json!({"x":1}), 0).is_err());
        assert!(parse_policy_decision(&json!({"action":"bogus"}), 0).is_err());
        assert!(parse_policy_decision(&json!({"action":"click","x":1}), 0).is_err());
        assert!(parse_policy_decision(&json!({"action":"scroll","dx":0,"dy":0}), 0).is_err());
        assert!(parse_policy_content("no json at all", 0).is_err());
        assert!(parse_policy_content("```json\n{\"action\":\"done\"}\n```", 0).is_ok());
    }

    #[tokio::test]
    async fn decide_stream_emits_multiple_ndjson_decisions_in_order() {
        use crate::perception::PerceptionSnapshot;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            // Drain the request headers/body (best effort) before replying.
            let mut scratch = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut scratch).await;
            let chunks = [
                json!({"choices":[{"delta":{"content":"{\"action\":\"click\",\"x\":1,\"y\":2}\n"}}]}),
                json!({"choices":[{"delta":{"content":"{\"action\":\"click\",\"x\":3,\"y\":4}\n"}}]}),
                json!({"choices":[{"delta":{"content":"{\"action\":\"done\",\"summary\":\"ok\"}"}}]}),
            ];
            let mut body = String::new();
            for chunk in chunks {
                body.push_str(&format!("data: {chunk}\n\n"));
            }
            body.push_str("data: [DONE]\n\n");
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, header.as_bytes()).await;
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, body.as_bytes()).await;
        });

        let backend =
            HttpVlmPolicyBackend::new("stub", format!("http://{addr}"), "stub-model", 5000);
        let perception = PerceptionSnapshot {
            seq: 1,
            timestamp_ms: 0,
            width: 100,
            height: 50,
            summary: "test".into(),
            elements: Vec::new(),
            structured: None,
            frame_changed: true,
            latency_ms: 0,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        backend
            .decide_stream("goal", &perception, None, &[], None, tx)
            .await
            .unwrap();

        let mut decisions = Vec::new();
        while let Ok(decision) = rx.try_recv() {
            decisions.push(decision);
        }
        assert_eq!(decisions.len(), 3, "got {decisions:?}");
        assert!(matches!(
            &decisions[0],
            PolicyDecision::ExecuteBatch(ActionBatch { steps, .. })
                if steps[0].action == ComputerAction::Click { x: 1, y: 2 }
        ));
        assert!(matches!(
            &decisions[1],
            PolicyDecision::ExecuteBatch(ActionBatch { steps, .. })
                if steps[0].action == ComputerAction::Click { x: 3, y: 4 }
        ));
        assert_eq!(
            decisions[2],
            PolicyDecision::Done {
                summary: "ok".into()
            }
        );
    }
}
