use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_tools::Tool;

/// Tool name for posting a peer message onto the shared [`MessageBoard`].
pub const BOARD_POST_TOOL_NAME: &str = "board_post";
/// Tool name for reading recent peer messages from the shared [`MessageBoard`].
pub const BOARD_READ_TOOL_NAME: &str = "board_read";

/// What a [`BoardMessage`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// An instruction from the lead to a worker (or to the whole team).
    Directive,
    /// A worker asking the lead (or a peer) for input.
    Question,
    /// A worker reporting a finished piece of work.
    Result,
    /// A progress or lifecycle note.
    Status,
    /// A peer-to-peer knowledge note posted by a collaborating agent.
    Knowledge,
}

/// One entry on a team's [`MessageBoard`].
///
/// Agents exchange information only through these entries: the board is the
/// single shared surface, so a worker's context is never a sibling's mutable
/// memory. `to: None` addresses the whole team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMessage {
    /// Monotonic board-wide id, assigned on [`MessageBoard::post`].
    pub id: u64,
    /// Team the message belongs to.
    pub team_id: String,
    /// Sender name (a role or `"lead"`).
    pub from: String,
    /// Recipient name, or `None` for a broadcast to the team.
    pub to: Option<String>,
    /// Message category.
    pub kind: MessageKind,
    /// Message text.
    pub body: String,
    /// Optional topic/channel label. `None` (the default) is untopic'd; peer
    /// agents can filter `board_read` by topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// When the message was posted.
    pub created_at: DateTime<Utc>,
}

/// A thread-safe, append-only message board shared by a team.
///
/// Ids start at 1 and never repeat; `after_id` reads are exclusive cursors, so
/// a reader that remembers the last id it saw only ever receives new entries.
#[derive(Debug, Default)]
pub struct MessageBoard {
    messages: Mutex<Vec<BoardMessage>>,
}

impl MessageBoard {
    /// Creates an empty board.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a message and returns the stored entry with its assigned id.
    ///
    /// # Panics
    ///
    /// Panics if the internal lock is poisoned, which requires another
    /// thread to have panicked while holding it.
    pub fn post(
        &self,
        team_id: impl Into<String>,
        from: impl Into<String>,
        to: Option<String>,
        kind: MessageKind,
        body: impl Into<String>,
    ) -> BoardMessage {
        self.post_with_topic(team_id, from, to, kind, body, None)
    }

    /// Like [`MessageBoard::post`] but tags the entry with a `topic` channel.
    pub fn post_with_topic(
        &self,
        team_id: impl Into<String>,
        from: impl Into<String>,
        to: Option<String>,
        kind: MessageKind,
        body: impl Into<String>,
        topic: Option<String>,
    ) -> BoardMessage {
        let mut messages = self.messages.lock().expect("board mutex poisoned");
        let id = messages.last().map_or(1, |last| last.id + 1);
        let message = BoardMessage {
            id,
            team_id: team_id.into(),
            from: from.into(),
            to,
            kind,
            body: body.into(),
            topic,
            created_at: Utc::now(),
        };
        messages.push(message.clone());
        message
    }

    /// Returns every message for `team_id` with an id greater than `after_id`,
    /// in posting order.
    pub fn list(&self, team_id: &str, after_id: u64) -> Vec<BoardMessage> {
        self.lock()
            .iter()
            .filter(|message| message.team_id == team_id && message.id > after_id)
            .cloned()
            .collect()
    }

    /// Returns every message on the board, in posting order.
    pub fn snapshot(&self) -> Vec<BoardMessage> {
        self.lock().clone()
    }

    /// Returns messages for `team_id` posted after `after_id`, filtered to
    /// `topic` when given, capped to the most recent `limit` entries (in
    /// posting order).
    pub fn recent(&self, team_id: &str, topic: Option<&str>, limit: usize) -> Vec<BoardMessage> {
        let mut messages: Vec<BoardMessage> = self
            .lock()
            .iter()
            .filter(|message| {
                message.team_id == team_id
                    && topic.is_none_or(|topic| message.topic.as_deref() == Some(topic))
            })
            .cloned()
            .collect();
        if messages.len() > limit {
            let start = messages.len() - limit;
            messages.drain(..start);
        }
        messages
    }

    /// Returns the messages `recipient` should see: broadcasts (`to: None`)
    /// plus messages addressed to it by name.
    pub fn for_recipient(
        &self,
        team_id: &str,
        recipient: &str,
        after_id: u64,
    ) -> Vec<BoardMessage> {
        self.lock()
            .iter()
            .filter(|message| {
                message.team_id == team_id
                    && message.id > after_id
                    && message.to.as_deref().is_none_or(|to| to == recipient)
            })
            .cloned()
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<BoardMessage>> {
        self.messages.lock().expect("board mutex poisoned")
    }
}

/// Default number of messages `board_read` returns when no `limit` is given.
const BOARD_READ_DEFAULT_LIMIT: usize = 20;
/// Hard upper bound on `board_read` results so a runaway agent cannot dump the
/// whole board into its context.
const BOARD_READ_MAX_LIMIT: usize = 200;

/// Built-in `board_post` tool: publishes a live message onto the shared
/// [`MessageBoard`] so concurrently running peer Swarm agents can read it.
#[derive(Debug, Clone)]
pub struct BoardPostTool {
    board: Arc<MessageBoard>,
    team_id: String,
    sender: String,
}

impl BoardPostTool {
    /// Binds the tool to `board`, tagging posts with `team_id` and `sender`.
    pub fn new(
        board: Arc<MessageBoard>,
        team_id: impl Into<String>,
        sender: impl Into<String>,
    ) -> Self {
        Self {
            board,
            team_id: team_id.into(),
            sender: sender.into(),
        }
    }
}

#[async_trait]
impl Tool for BoardPostTool {
    fn name(&self) -> &str {
        BOARD_POST_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Post a message to the shared team MessageBoard so peer agents running concurrently can read it. \
         Use the optional `topic` to group related notes; the sender is tagged automatically."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "topic": {
                    "type": "string",
                    "description": "Optional topic channel to group related messages."
                },
                "content": {
                    "type": "string",
                    "description": "Message body to share with peer agents."
                }
            },
            "required": ["topic", "content"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|content| !content.is_empty())
            .ok_or_else(|| {
                ZfError::Tool("board_post requires a non-empty `content`".to_string())
            })?;
        let topic = args
            .get("topic")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|topic| !topic.is_empty())
            .map(str::to_string);
        let message = self.board.post_with_topic(
            &self.team_id,
            &self.sender,
            None,
            MessageKind::Knowledge,
            content,
            topic,
        );
        Ok(format!(
            "posted message #{} from {} to board",
            message.id, message.from
        ))
    }
}

/// Built-in `board_read` tool: reads recent peer messages from the shared
/// [`MessageBoard`], optionally filtered to one `topic`.
///
/// When constructed with [`BoardReadTool::new_with_reader`] the tool tracks a
/// per-instance cursor and serves delta reads: by default each call returns
/// only messages posted since the previous read, advancing the cursor to the
/// highest id returned.
#[derive(Debug, Clone)]
pub struct BoardReadTool {
    board: Arc<MessageBoard>,
    team_id: String,
    /// Identity of the reader whose delta cursor is tracked. `None` disables
    /// implicit delta reads (the backwards-compatible `new` constructor).
    reader_id: Option<String>,
    /// Highest message id already returned to this reader.
    last_seen_id: Arc<Mutex<u64>>,
}

impl BoardReadTool {
    /// Binds the tool to `board`, reading only messages for `team_id`.
    ///
    /// Every call returns the most recent `limit` messages and does not track
    /// a per-reader cursor, preserving the original behaviour.
    pub fn new(board: Arc<MessageBoard>, team_id: impl Into<String>) -> Self {
        Self {
            board,
            team_id: team_id.into(),
            reader_id: None,
            last_seen_id: Arc::new(Mutex::new(0)),
        }
    }

    /// Like [`BoardReadTool::new`] but tracks a per-reader delta cursor keyed
    /// by `reader_id`.
    ///
    /// With a reader set, calls default to delta mode: only messages with an
    /// id greater than the last id previously returned are emitted, and the
    /// cursor advances to the highest id returned. Passing `delta: false` or an
    /// explicit `after_id` overrides this per call.
    pub fn new_with_reader(
        board: Arc<MessageBoard>,
        team_id: impl Into<String>,
        reader_id: impl Into<String>,
    ) -> Self {
        Self {
            board,
            team_id: team_id.into(),
            reader_id: Some(reader_id.into()),
            last_seen_id: Arc::new(Mutex::new(0)),
        }
    }

    /// The reader identity this tool tracks, if any.
    pub fn reader_id(&self) -> Option<&str> {
        self.reader_id.as_deref()
    }

    /// The highest message id this reader has seen so far.
    pub fn last_seen_id(&self) -> u64 {
        *self
            .last_seen_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Tool for BoardReadTool {
    fn name(&self) -> &str {
        BOARD_READ_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Read recent messages posted by peer agents on the shared team MessageBoard. \
         Pass `topic` to filter to one channel and `limit` to cap the number of returned entries. \
         When a reader cursor is active, only messages posted since the last read are returned; \
         pass `delta: false` or an explicit `after_id` to override."
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "topic": {
                    "type": "string",
                    "description": "Optional topic channel filter."
                },
                "limit": {
                    "type": "number",
                    "description": "Maximum number of recent messages to return (default 20, max 200)."
                },
                "after_id": {
                    "type": "number",
                    "description": "Only return messages with id greater than this value. Overrides the tracked cursor."
                },
                "delta": {
                    "type": "boolean",
                    "description": "When false, ignore the tracked cursor and return the recent window like a full read."
                }
            }
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let topic = args
            .get("topic")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|topic| !topic.is_empty());
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|limit| usize::try_from(limit).unwrap_or(BOARD_READ_MAX_LIMIT))
            .unwrap_or(BOARD_READ_DEFAULT_LIMIT)
            .clamp(1, BOARD_READ_MAX_LIMIT);
        let after_id = args.get("after_id").and_then(Value::as_u64);
        let delta = args.get("delta").and_then(Value::as_bool);

        // Delta mode is active when the tool has a reader id and the caller did
        // not explicitly disable it. An explicit `after_id` overrides the
        // tracked cursor for this call.
        let delta_active = self.reader_id.is_some() && delta != Some(false);
        let messages = if delta_active {
            let cursor = after_id.unwrap_or_else(|| self.last_seen_id());
            let mut messages = self.board.list(&self.team_id, cursor);
            if let Some(topic) = topic {
                messages.retain(|message| message.topic.as_deref() == Some(topic));
            }
            messages
        } else {
            self.board
                .recent(&self.team_id, topic, limit)
                .into_iter()
                .filter(|message| after_id.is_none_or(|after| message.id > after))
                .collect()
        };

        if delta_active
            && let Some(max_id) = messages.iter().map(|message| message.id).max()
        {
            let mut cursor = self
                .last_seen_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if max_id > *cursor {
                *cursor = max_id;
            }
        }

        let summary: Vec<Value> = messages
            .iter()
            .map(|message| {
                json!({
                    "id": message.id,
                    "from": message.from,
                    "topic": message.topic,
                    "body": message.body,
                    "created_at": message.created_at,
                })
            })
            .collect();
        serde_json::to_string(&summary)
            .map_err(|error| ZfError::Tool(format!("failed to serialize board messages: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_assigns_monotonic_ids_and_cursors_are_exclusive() {
        let board = MessageBoard::new();
        let first = board.post("team-a", "lead", None, MessageKind::Directive, "start");
        let second = board.post(
            "team-a",
            "coder",
            Some("lead".to_string()),
            MessageKind::Result,
            "done",
        );
        let other = board.post("team-b", "lead", None, MessageKind::Status, "elsewhere");

        assert_eq!(first.id, 1);
        assert_eq!(second.id, 2);
        assert_eq!(other.id, 3);

        let all = board.list("team-a", 0);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].body, "start");
        assert_eq!(all[1].body, "done");

        let tail = board.list("team-a", first.id);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].id, second.id);
    }

    #[test]
    fn for_recipient_returns_broadcasts_and_direct_messages_only() {
        let board = MessageBoard::new();
        board.post("team", "lead", None, MessageKind::Directive, "all hands");
        board.post(
            "team",
            "lead",
            Some("coder".to_string()),
            MessageKind::Directive,
            "only coder",
        );
        board.post(
            "team",
            "lead",
            Some("reviewer".to_string()),
            MessageKind::Question,
            "only reviewer",
        );
        board.post("other", "lead", None, MessageKind::Status, "other team");

        let for_coder = board.for_recipient("team", "coder", 0);
        let bodies: Vec<&str> = for_coder.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["all hands", "only coder"]);

        let for_reviewer = board.for_recipient("team", "reviewer", 0);
        let bodies: Vec<&str> = for_reviewer.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["all hands", "only reviewer"]);

        let after_first = board.for_recipient("team", "coder", 1);
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].body, "only coder");
    }

    #[test]
    fn board_is_shareable_across_threads() {
        use std::sync::Arc;

        let board = Arc::new(MessageBoard::new());
        let mut handles = Vec::new();
        for index in 0..8 {
            let board = Arc::clone(&board);
            handles.push(std::thread::spawn(move || {
                board.post(
                    "team",
                    format!("worker-{index}"),
                    None,
                    MessageKind::Status,
                    format!("update {index}"),
                );
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let all = board.list("team", 0);
        assert_eq!(all.len(), 8);
        let mut ids: Vec<u64> = all.iter().map(|m| m.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, (1..=8).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn two_tasks_exchange_messages_live_via_board_tools() {
        let board = Arc::new(MessageBoard::new());
        let poster = BoardPostTool::new(Arc::clone(&board), "team", "researcher");
        let reader = BoardReadTool::new(Arc::clone(&board), "team");

        // Task A (researcher) publishes a live note tagged with its sender.
        let post_output = poster
            .call(json!({
                "topic": "findings",
                "content": "auth middleware lives in crates/zf-server/src/auth.rs"
            }))
            .await
            .unwrap();
        assert!(post_output.contains("posted message #1"), "{post_output}");
        assert!(post_output.contains("researcher"), "{post_output}");

        // Task B (a concurrent peer) reads the same shared board.
        let read_output = reader
            .call(json!({ "topic": "findings", "limit": 10 }))
            .await
            .unwrap();
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&read_output).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0]["from"], "researcher");
        assert_eq!(parsed[0]["topic"], "findings");
        assert!(
            parsed[0]["body"]
                .as_str()
                .unwrap()
                .contains("auth middleware")
        );

        // A topic that has no messages returns an empty list, not an error.
        let empty = reader.call(json!({ "topic": "missing" })).await.unwrap();
        assert_eq!(empty, "[]");

        // Unfiltered reads see every message regardless of topic.
        let all = reader.call(json!({})).await.unwrap();
        let all: Vec<serde_json::Value> = serde_json::from_str(&all).unwrap();
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn board_post_rejects_empty_content() {
        let board = Arc::new(MessageBoard::new());
        let poster = BoardPostTool::new(board, "team", "coder");
        let error = poster
            .call(json!({ "topic": "t", "content": "   " }))
            .await
            .unwrap_err();
        assert!(matches!(error, ZfError::Tool(_)), "{error:?}");
    }

    #[tokio::test]
    async fn board_tools_are_scoped_to_their_team() {
        let board = Arc::new(MessageBoard::new());
        let poster = BoardPostTool::new(Arc::clone(&board), "team-a", "coder");
        let reader_b = BoardReadTool::new(Arc::clone(&board), "team-b");

        poster
            .call(json!({ "topic": "t", "content": "secret" }))
            .await
            .unwrap();
        let seen = reader_b.call(json!({})).await.unwrap();
        assert_eq!(seen, "[]", "team-b must not see team-a's messages");
    }

    #[tokio::test]
    async fn reader_cursor_returns_only_newly_posted_messages() {
        let board = Arc::new(MessageBoard::new());
        let reader = BoardReadTool::new_with_reader(Arc::clone(&board), "team", "worker-1");

        board.post("team", "lead", None, MessageKind::Directive, "first");
        board.post("team", "lead", None, MessageKind::Directive, "second");

        let first_read = reader.call(json!({})).await.unwrap();
        let first: Vec<Value> = serde_json::from_str(&first_read).unwrap();
        assert_eq!(first.len(), 2, "first read sees both current messages");
        assert_eq!(reader.last_seen_id(), 2);

        // Nothing new -> empty delta.
        let empty_read = reader.call(json!({})).await.unwrap();
        assert_eq!(empty_read, "[]");

        // A new message arrives -> only that one is returned.
        board.post("team", "coder", None, MessageKind::Result, "third");
        board.post("team", "coder", None, MessageKind::Result, "fourth");
        let delta_read = reader.call(json!({})).await.unwrap();
        let delta: Vec<Value> = serde_json::from_str(&delta_read).unwrap();
        assert_eq!(delta.len(), 2, "only newly posted messages: {delta:?}");
        assert_eq!(delta[0]["body"], "third");
        assert_eq!(delta[1]["body"], "fourth");
        assert_eq!(reader.last_seen_id(), 4);

        // `delta: false` ignores the cursor and returns the recent window.
        let full_read = reader.call(json!({ "delta": false })).await.unwrap();
        let full: Vec<Value> = serde_json::from_str(&full_read).unwrap();
        assert_eq!(full.len(), 4, "delta:false reads the whole recent window");

        // Explicit `after_id` overrides the tracked cursor.
        let after_read = reader.call(json!({ "after_id": 0 })).await.unwrap();
        let after: Vec<Value> = serde_json::from_str(&after_read).unwrap();
        assert_eq!(after.len(), 4);
        assert_eq!(reader.last_seen_id(), 4, "cursor does not regress");
    }
}
