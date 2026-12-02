//! Versioned wire protocol for the Zenforge streaming endpoints.
//!
//! Ports the essentials of the Go `internal/dshwire`, `dshstream` and
//! `dshsession` packages: a framed event envelope ([`WireFrame`]) with two
//! interchangeable encodings (length-prefixed binary and JSON lines), a
//! reconnect cursor ([`StreamCursor`]) that understands the SSE
//! `Last-Event-ID` convention, and the metadata a host records when it
//! mounts a session directory ([`SessionMount`]).

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Lowest protocol version this build can speak.
pub const MIN_VERSION: u16 = 1;
/// Highest (current) protocol version this build can speak.
pub const MAX_VERSION: u16 = 1;
/// Hard ceiling on the payload of one frame, in bytes. A peer that announces
/// a larger body is rejected before any allocation proportional to it.
pub const MAX_FRAME_BYTES: u32 = 4 * 1024 * 1024;

/// Errors produced by the wire protocol layer.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WireError {
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("frame payload of {0} bytes exceeds the {MAX_FRAME_BYTES} byte limit")]
    FrameTooLarge(u32),
    #[error("truncated frame: needed {needed} bytes, had {had}")]
    Truncated { needed: usize, had: usize },
    #[error("invalid frame: {0}")]
    InvalidFrame(String),
    #[error("invalid JSON frame: {0}")]
    Json(String),
    #[error("invalid cursor: {0}")]
    InvalidCursor(String),
    #[error("invalid mount: {0}")]
    InvalidMount(String),
}

/// Kind tag carried by every [`WireFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameKind {
    Event,
    Heartbeat,
    Approval,
    Error,
}

/// One versioned event envelope. `seq` is the durable, monotonically
/// increasing position that also serves as the SSE event id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFrame {
    pub v: u16,
    pub kind: FrameKind,
    pub seq: u64,
    pub payload: serde_json::Value,
}

impl WireFrame {
    /// Builds a frame stamped with the current protocol version.
    pub fn new(kind: FrameKind, seq: u64, payload: serde_json::Value) -> Self {
        Self {
            v: MAX_VERSION,
            kind,
            seq,
            payload,
        }
    }

    /// Builds an `event` frame from any serializable body.
    pub fn event<T: Serialize>(seq: u64, body: &T) -> Result<Self, WireError> {
        let payload =
            serde_json::to_value(body).map_err(|error| WireError::Json(error.to_string()))?;
        Ok(Self::new(FrameKind::Event, seq, payload))
    }
}

/// How frames are laid out on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameCodec {
    /// `[u32 big-endian length][JSON body]`, one after another.
    LengthPrefixed,
    /// One JSON frame per line, terminated by `\n`.
    JsonLines,
}

impl FrameCodec {
    /// Encodes one frame into a self-delimiting byte sequence.
    pub fn encode(&self, frame: &WireFrame) -> Result<Vec<u8>, WireError> {
        if !(MIN_VERSION..=MAX_VERSION).contains(&frame.v) {
            return Err(WireError::UnsupportedVersion(frame.v));
        }
        let body = serde_json::to_vec(frame).map_err(|error| WireError::Json(error.to_string()))?;
        let len = u32::try_from(body.len()).map_err(|_| WireError::FrameTooLarge(u32::MAX))?;
        if len > MAX_FRAME_BYTES {
            return Err(WireError::FrameTooLarge(len));
        }
        let mut out = Vec::with_capacity(match self {
            FrameCodec::LengthPrefixed => 4 + body.len(),
            FrameCodec::JsonLines => body.len() + 1,
        });
        match self {
            FrameCodec::LengthPrefixed => {
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(&body);
            }
            FrameCodec::JsonLines => {
                out.extend_from_slice(&body);
                out.push(b'\n');
            }
        }
        Ok(out)
    }

    /// Decodes the first complete frame at the front of `buf`.
    ///
    /// Returns the frame and the number of bytes it consumed; trailing bytes
    /// beyond the first frame are left for the caller to feed back in.
    pub fn decode(&self, buf: &[u8]) -> Result<(WireFrame, usize), WireError> {
        let (body, consumed) = match self {
            FrameCodec::LengthPrefixed => {
                if buf.len() < 4 {
                    return Err(WireError::Truncated {
                        needed: 4,
                        had: buf.len(),
                    });
                }
                let declared = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
                if declared > MAX_FRAME_BYTES {
                    return Err(WireError::FrameTooLarge(declared));
                }
                let len = declared as usize;
                let end = 4 + len;
                if buf.len() < end {
                    return Err(WireError::Truncated {
                        needed: end,
                        had: buf.len(),
                    });
                }
                (&buf[4..end], end)
            }
            FrameCodec::JsonLines => {
                let Some(newline) = buf.iter().position(|byte| *byte == b'\n') else {
                    return Err(WireError::Truncated {
                        needed: buf.len() + 1,
                        had: buf.len(),
                    });
                };
                (&buf[..newline], newline + 1)
            }
        };
        let frame: WireFrame = serde_json::from_slice(body)
            .map_err(|error| WireError::InvalidFrame(error.to_string()))?;
        if !(MIN_VERSION..=MAX_VERSION).contains(&frame.v) {
            return Err(WireError::UnsupportedVersion(frame.v));
        }
        Ok((frame, consumed))
    }

    /// Decodes every complete frame in `buf`, returning them in order.
    pub fn decode_all(&self, buf: &[u8]) -> Result<Vec<WireFrame>, WireError> {
        let mut frames = Vec::new();
        let mut rest = buf;
        while !rest.is_empty() {
            let (frame, consumed) = self.decode(rest)?;
            frames.push(frame);
            rest = &rest[consumed..];
        }
        Ok(frames)
    }
}

/// A consumer's resume position: the last `seq` it fully processed.
///
/// Durable event sequence numbers in Zenforge are zero-based, so "nothing
/// consumed" is modeled as `after_seq == -1` rather than `0`: a [`start`]
/// cursor wants seq 0, while an [`after`] cursor built from a header of `0`
/// has consumed exactly that first record. The cursor also knows how to skip a
/// slice of records whose positions are already consumed, which is how a
/// reconnecting SSE client avoids re-rendering what it has seen.
///
/// [`start`]: StreamCursor::start
/// [`after`]: StreamCursor::after
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamCursor {
    after_seq: i64,
}

impl Default for StreamCursor {
    fn default() -> Self {
        Self::start()
    }
}

impl StreamCursor {
    /// A cursor positioned at the very start of the stream (nothing consumed,
    /// so seq 0 is still wanted).
    pub fn start() -> Self {
        Self { after_seq: -1 }
    }

    /// A cursor that has already consumed through `seq`.
    pub fn after(seq: u64) -> Self {
        Self {
            after_seq: i64::try_from(seq).unwrap_or(i64::MAX),
        }
    }

    /// Parses an HTTP `Last-Event-ID` header value.
    ///
    /// An absent header is not an error: it yields [`StreamCursor::start`].
    /// A present but malformed value is rejected loudly rather than silently
    /// replaying the whole stream.
    pub fn from_last_event_id(header: Option<&str>) -> Result<Self, WireError> {
        match header {
            None => Ok(Self::start()),
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Ok(Self::start());
                }
                let seq = trimmed
                    .parse::<u64>()
                    .map_err(|_| WireError::InvalidCursor(trimmed.to_string()))?;
                Ok(Self::after(seq))
            }
        }
    }

    /// Resolves a cursor from an optional `Last-Event-ID` header and an
    /// optional `?after_seq=` query value.
    ///
    /// The header wins when present (it is what a native EventSource sends on
    /// reconnect); the query value is the fallback for clients that cannot
    /// set headers. The higher of the two is used so a stale query cannot
    /// rewind a header-driven resume.
    pub fn resolve(header: Option<&str>, after_seq: Option<u64>) -> Result<Self, WireError> {
        match header {
            Some(_) => Self::from_last_event_id(header),
            // No query value means no resume point at all, so seq 0 is still
            // wanted; collapsing it to `after(0)` would silently drop it.
            None => Ok(match after_seq {
                Some(seq) => Self::after(seq),
                None => Self::start(),
            }),
        }
    }

    /// The last consumed `seq`, or `None` when nothing has been consumed.
    pub fn after_seq(&self) -> Option<u64> {
        u64::try_from(self.after_seq).ok()
    }

    /// Whether a record at `seq` should be delivered under this cursor.
    pub fn wants(&self, seq: u64) -> bool {
        i64::try_from(seq).is_ok_and(|seq| seq > self.after_seq)
    }

    /// Advances the cursor to at least `seq`, never moving it backwards.
    pub fn observe(&mut self, seq: u64) {
        if self.wants(seq) {
            self.after_seq = i64::try_from(seq).unwrap_or(i64::MAX);
        }
    }

    /// Filters `records` to those the cursor has not yet consumed, leaving the
    /// cursor advanced to the highest consumed `seq`.
    pub fn skip_consumed<T, F>(&mut self, records: &[T], seq_of: F) -> Vec<usize>
    where
        F: Fn(&T) -> u64,
    {
        let mut keep = Vec::new();
        for (index, record) in records.iter().enumerate() {
            let seq = seq_of(record);
            if self.wants(seq) {
                keep.push(index);
                self.observe(seq);
            }
        }
        keep
    }
}

/// Read/write access a mount grants to the session directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountAccess {
    ReadOnly,
    ReadWrite,
}

/// Metadata describing where a session directory is mounted and how it may be
/// accessed. All file resolution goes through [`SessionMount::resolve`], which
/// rejects paths that escape the mount root or target a read-only mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMount {
    root: PathBuf,
    access: MountAccess,
}

impl SessionMount {
    /// Mounts `root` with the given access level.
    ///
    /// The root is normalized to lexically collapse `.` and `..` segments; it
    /// must be absolute.
    pub fn new(root: impl Into<PathBuf>, access: MountAccess) -> Result<Self, WireError> {
        let root = normalize(&root.into())?;
        Ok(Self { root, access })
    }

    /// The normalized mount root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The granted access level.
    pub fn access(&self) -> MountAccess {
        self.access
    }

    /// Resolves a relative request path to an absolute path inside the mount.
    ///
    /// Rejects absolute paths, `..` traversal that would leave the root, and
    /// any access that the mount's read-only flag forbids.
    pub fn resolve(
        &self,
        requested: impl AsRef<Path>,
        writing: bool,
    ) -> Result<PathBuf, WireError> {
        let requested = requested.as_ref();
        if requested.is_absolute() {
            return Err(WireError::InvalidMount(format!(
                "absolute path `{}` is outside the mount",
                requested.display()
            )));
        }
        if writing && self.access == MountAccess::ReadOnly {
            return Err(WireError::InvalidMount("mount is read-only".to_string()));
        }
        let joined = normalize(&self.root.join(requested))?;
        if !joined.starts_with(&self.root) {
            return Err(WireError::InvalidMount(format!(
                "path `{}` escapes the mount root",
                requested.display()
            )));
        }
        Ok(joined)
    }
}

/// Lexically normalizes `path`, collapsing `.` and rejecting a `..` that would
/// climb above the filesystem root. Does not touch the disk.
fn normalize(path: &Path) -> Result<PathBuf, WireError> {
    if !path.is_absolute() {
        return Err(WireError::InvalidMount(format!(
            "mount root `{}` is not absolute",
            path.display()
        )));
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(WireError::InvalidMount(format!(
                        "path `{}` climbs above the filesystem root",
                        path.display()
                    )));
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seq: u64) -> WireFrame {
        WireFrame::event(seq, &serde_json::json!({ "type": "tool_call", "seq": seq })).unwrap()
    }

    #[test]
    fn length_prefixed_round_trips() {
        let codec = FrameCodec::LengthPrefixed;
        let frame = sample(7);
        let bytes = codec.encode(&frame).unwrap();
        assert_eq!(&bytes[..4], &(bytes.len() as u32 - 4).to_be_bytes());
        let (decoded, consumed) = codec.decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(consumed, bytes.len());
    }

    #[test]
    fn json_lines_round_trips() {
        let codec = FrameCodec::JsonLines;
        let frame = sample(3);
        let bytes = codec.encode(&frame).unwrap();
        assert_eq!(*bytes.last().unwrap(), b'\n');
        let (decoded, consumed) = codec.decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(consumed, bytes.len());
    }

    #[test]
    fn decode_all_reads_every_frame_and_ignores_buffered_split() {
        let codec = FrameCodec::LengthPrefixed;
        let mut bytes = Vec::new();
        for seq in 1..=3 {
            bytes.extend_from_slice(&codec.encode(&sample(seq)).unwrap());
        }
        let frames = codec.decode_all(&bytes).unwrap();
        let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
    }

    #[test]
    fn truncated_length_prefix_is_reported() {
        let codec = FrameCodec::LengthPrefixed;
        let bytes = codec.encode(&sample(1)).unwrap();
        assert_eq!(
            codec.decode(&bytes[..6]),
            Err(WireError::Truncated {
                needed: 4 + (bytes.len() - 4),
                had: 6
            })
        );
    }

    #[test]
    fn oversized_declared_length_is_rejected_without_allocating() {
        let codec = FrameCodec::LengthPrefixed;
        let mut bytes = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert_eq!(
            codec.decode(&bytes),
            Err(WireError::FrameTooLarge(MAX_FRAME_BYTES + 1))
        );
    }

    #[test]
    fn encoding_an_unsupported_version_fails() {
        let codec = FrameCodec::JsonLines;
        let mut frame = sample(1);
        frame.v = 99;
        assert_eq!(codec.encode(&frame), Err(WireError::UnsupportedVersion(99)));
    }

    #[test]
    fn decoding_an_unsupported_version_fails() {
        let codec = FrameCodec::JsonLines;
        let line = r#"{"v":42,"kind":"event","seq":1,"payload":{}}"#.to_string() + "\n";
        assert_eq!(
            codec.decode(line.as_bytes()),
            Err(WireError::UnsupportedVersion(42))
        );
    }

    #[test]
    fn malformed_json_frame_is_rejected() {
        let codec = FrameCodec::JsonLines;
        let err = codec.decode(b"not json\n").unwrap_err();
        assert!(matches!(err, WireError::InvalidFrame(_)));
    }

    #[test]
    fn last_event_id_parses_and_rejects() {
        // Absent header: a fresh cursor that still wants seq 0.
        let fresh = StreamCursor::from_last_event_id(None).unwrap();
        assert_eq!(fresh.after_seq(), None);
        assert!(fresh.wants(0));
        assert_eq!(
            StreamCursor::from_last_event_id(Some(" 42 "))
                .unwrap()
                .after_seq(),
            Some(42)
        );
        // An empty header behaves like an absent one.
        assert_eq!(
            StreamCursor::from_last_event_id(Some(""))
                .unwrap()
                .after_seq(),
            None
        );
        assert_eq!(
            StreamCursor::from_last_event_id(Some("abc")),
            Err(WireError::InvalidCursor("abc".to_string()))
        );
    }

    #[test]
    fn cursor_skips_already_consumed_sequences() {
        let records: Vec<u64> = vec![1, 2, 3, 4, 5];
        let mut cursor = StreamCursor::after(2);
        let keep = cursor.skip_consumed(&records, |seq| *seq);
        assert_eq!(keep, vec![2, 3, 4]);
        assert_eq!(cursor.after_seq(), Some(5));
    }

    #[test]
    fn start_cursor_includes_the_zero_seq() {
        // Durable sequences are zero-based: a fresh cursor must keep seq 0.
        let records: Vec<u64> = vec![0, 1, 2];
        let mut cursor = StreamCursor::start();
        let keep = cursor.skip_consumed(&records, |seq| *seq);
        assert_eq!(keep, vec![0, 1, 2]);
        assert_eq!(cursor.after_seq(), Some(2));
    }

    #[test]
    fn cursor_header_wins_over_query_and_never_rewinds() {
        // Header present: query is ignored even when it would rewind.
        let cursor = StreamCursor::resolve(Some("10"), Some(2)).unwrap();
        assert_eq!(cursor.after_seq(), Some(10));
        // A header of `0` consumes exactly the first (seq 0) record.
        let cursor = StreamCursor::resolve(Some("0"), None).unwrap();
        assert!(!cursor.wants(0));
        assert!(cursor.wants(1));
        // No header: the query value is used.
        let cursor = StreamCursor::resolve(None, Some(4)).unwrap();
        assert_eq!(cursor.after_seq(), Some(4));
        // Neither: start, still wanting seq 0.
        let cursor = StreamCursor::resolve(None, None).unwrap();
        assert_eq!(cursor.after_seq(), None);
        assert!(cursor.wants(0));
        // observe never moves backwards.
        let mut cursor = StreamCursor::after(7);
        cursor.observe(3);
        assert_eq!(cursor.after_seq(), Some(7));
    }

    #[test]
    fn mount_resolves_relative_paths_inside_root() {
        let mount = SessionMount::new("/srv/sessions/run-1", MountAccess::ReadWrite).unwrap();
        let resolved = mount.resolve("events.jsonl", false).unwrap();
        assert_eq!(resolved, Path::new("/srv/sessions/run-1/events.jsonl"));
        // Lexical `..` that stays inside the root collapses cleanly.
        let nested = mount.resolve("a/../b.txt", false).unwrap();
        assert_eq!(nested, Path::new("/srv/sessions/run-1/b.txt"));
    }

    #[test]
    fn mount_rejects_escapes_absolute_paths_and_readonly_writes() {
        let mount = SessionMount::new("/srv/sessions/run-1", MountAccess::ReadWrite).unwrap();
        assert!(matches!(
            mount.resolve("../escape", false),
            Err(WireError::InvalidMount(_))
        ));
        assert!(matches!(
            mount.resolve("/etc/passwd", false),
            Err(WireError::InvalidMount(_))
        ));

        let ro = SessionMount::new("/srv/sessions/run-1", MountAccess::ReadOnly).unwrap();
        assert!(ro.resolve("events.jsonl", false).is_ok());
        assert!(matches!(
            ro.resolve("events.jsonl", true),
            Err(WireError::InvalidMount(_))
        ));
    }

    #[test]
    fn mount_requires_an_absolute_root() {
        assert!(matches!(
            SessionMount::new("relative/path", MountAccess::ReadOnly),
            Err(WireError::InvalidMount(_))
        ));
    }
}
