use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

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
        let mut messages = self.messages.lock().expect("board mutex poisoned");
        let id = messages.last().map_or(1, |last| last.id + 1);
        let message = BoardMessage {
            id,
            team_id: team_id.into(),
            from: from.into(),
            to,
            kind,
            body: body.into(),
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
}
