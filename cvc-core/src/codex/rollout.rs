//! A Codex rollout as the planner sees it: the thread's own description (its
//! first line, [`ThreadMeta`]) and a window of complete lines
//! ([`RolloutWindow`]).
//!
//! Everything here is pure: it parses bytes the caller read. The caller (the
//! reader of #190) opens the rollout read-only, decodes a `.jsonl.zst` into
//! the stream the offsets count, and hands over the bytes.
use crate::db::{RelationEvidence, RelationKind};
use crate::harness::candidate::{ParentRef, SourcePosition};
use crate::harness::cursor::{FileId, JsonlCursor};
use crate::harness::{HarnessId, IdError};
use crate::privacy::is_safe_identifier;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use thiserror::Error;

/// The longest line a window keeps. Rollout lines of several MiB occur (a
/// long command output, an inline image); a longer one is skipped and
/// counted, never cut.
pub const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// The key under which the planner keeps, in the cursor's carry, the byte
/// offset of the latest `turn_context` line before the resume point: a
/// position, so that a window starting after it still knows the model.
pub const TURN_CONTEXT_CARRY: &str = "turn_context";

/// Why a rollout cannot be read. No variant carries a value from the record:
/// errors reach the person running the agent, so they name keys, types and
/// versions only.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CodexError {
    #[error("rollout format older than Codex 0.32 is not supported")]
    PreEnvelope,
    #[error("not a Codex rollout: {0}")]
    NotARollout(&'static str),
    #[error("the rollout's first line is not complete yet")]
    Incomplete,
    #[error("the Codex rollout's history mode is not one this cvc reads")]
    UnknownHistoryMode,
    #[error("the Codex rollout's version is not one this cvc reads (a major version other than 0, or none it can parse)")]
    Version,
    #[error("the cursor is past the end of the rollout")]
    CursorPastEnd,
    #[error("the cursor belongs to another rollout")]
    OtherRollout,
}

/// The two envelope generations this parser reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// `{timestamp, type, payload}` lines without `ordinal` (Codex 0.32 to
    /// about 0.144, and later threads that were never paginated).
    Legacy,
    /// `history_mode = "paginated"`: every line has an `ordinal`.
    Paginated,
}

/// What kind of thread a rollout is, from `session_meta.source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadKind {
    /// A thread a person started (`cli`, `vscode`, `exec`, `mcp`, a custom
    /// originator, or a source this version does not know as a subagent).
    Root,
    /// A subagent spawned by another thread (`subagent.thread_spawn`).
    Spawned {
        parent_thread_id: String,
        depth: i64,
    },
    /// The `/review` task (`subagent: "review"`): model work the person
    /// asked for, captured as a child of the thread that started it where the
    /// rollout names that thread.
    Review,
    /// History compaction (`subagent: "compact"`): not captured.
    Compact,
    /// Codex's own housekeeping threads (`internal`, `subagent:
    /// "memory_consolidation"`, a subagent kind this version does not know):
    /// not captured.
    Internal,
}

impl ThreadKind {
    /// Whether CVC records this thread. Fails closed: a subagent kind this
    /// version does not know is not recorded.
    pub fn is_captured(&self) -> bool {
        matches!(
            self,
            ThreadKind::Root | ThreadKind::Spawned { .. } | ThreadKind::Review
        )
    }
}

/// `session_meta.history_base`: the prefix of another rollout a reverted
/// thread continues from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryBase {
    /// The prefix file's rollout id (`thread_id` on the wire).
    pub rollout_id: String,
    /// The first ordinal this rollout's own records have.
    pub end_ordinal_exclusive: u64,
    pub end_byte_offset: u64,
}

/// What a rollout's first line (`session_meta`) says about its thread. Only
/// identifiers, positions and type tags are kept: no instructions, no account
/// fields, no git details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMeta {
    /// The thread's id (`id`).
    pub thread_id: String,
    /// The root thread's id (`session_id`; the thread itself when absent).
    pub session_id: String,
    pub timestamp: Option<DateTime<Utc>>,
    /// Where the thread started.
    pub cwd: Option<PathBuf>,
    pub cli_version: String,
    pub generation: Generation,
    pub kind: ThreadKind,
    /// `parent_thread_id`, where the meta names one.
    pub parent_thread_id: Option<String>,
    pub forked_from_id: Option<String>,
    pub forked_from_ordinal_exclusive: Option<u64>,
    pub history_base: Option<HistoryBase>,
    /// Whether the rollout's file is one Codex's `thread/revert` wrote
    /// (`rollout-<time>-<thread>_<rollout id>.jsonl`), whether or not it
    /// keeps a prefix (`history_base`). Told by the reader from the file
    /// name, never from the first line: `false` until a reader sets it.
    pub revert_file: bool,
    pub subagent_history_start_ordinal: Option<u64>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
    /// The identity of the first line: what the cursor's `file_id` holds.
    pub file_id: FileId,
    /// The byte just after the first line.
    pub first_line_end: u64,
}

fn text(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    value
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|time| time.with_timezone(&Utc))
}

/// The complete first line of `record`, without its newline, and the offset
/// after it.
pub fn first_line(record: &[u8]) -> Option<(&[u8], u64)> {
    let newline = record.iter().position(|b| *b == b'\n')?;
    Some((&record[..newline], newline as u64 + 1))
}

impl ThreadMeta {
    /// Parses a rollout's first line (`line` without its newline).
    pub fn from_first_line(line: &[u8]) -> Result<Self, CodexError> {
        let value: Value = serde_json::from_slice(line)
            .map_err(|_| CodexError::NotARollout("the first line is not JSON"))?;
        let Value::Object(object) = value else {
            return Err(CodexError::NotARollout("the first line is not an object"));
        };
        match object.get("type").and_then(Value::as_str) {
            Some("session_meta") => {}
            Some(_) => {
                return Err(CodexError::NotARollout(
                    "the first line is not `session_meta`",
                ))
            }
            None if object.contains_key("id") && object.contains_key("instructions") => {
                return Err(CodexError::PreEnvelope)
            }
            None => return Err(CodexError::NotARollout("the first line has no `type`")),
        }
        let Some(Value::Object(payload)) = object.get("payload") else {
            return Err(CodexError::NotARollout(
                "`session_meta` has no `payload` object",
            ));
        };
        let thread_id =
            text(payload, "id").ok_or(CodexError::NotARollout("`session_meta` has no `id`"))?;
        let cli_version = text(payload, "cli_version").ok_or(CodexError::NotARollout(
            "`session_meta` has no `cli_version`",
        ))?;
        super::DRIFT
            .pin
            .check_major(&cli_version)
            .map_err(|_| CodexError::Version)?;
        let generation = match payload.get("history_mode") {
            None | Some(Value::Null) => Generation::Legacy,
            Some(Value::String(mode)) if mode == "legacy" => Generation::Legacy,
            Some(Value::String(mode)) if mode == "paginated" => Generation::Paginated,
            Some(Value::String(_)) => return Err(CodexError::UnknownHistoryMode),
            Some(_) => {
                return Err(CodexError::NotARollout(
                    "`session_meta.history_mode` is not a string",
                ))
            }
        };
        let kind = thread_kind(payload.get("source"));
        let history_base = payload
            .get("history_base")
            .and_then(Value::as_object)
            .and_then(|base| {
                Some(HistoryBase {
                    rollout_id: text(base, "thread_id")?,
                    end_ordinal_exclusive: base.get("end_ordinal_exclusive")?.as_u64()?,
                    end_byte_offset: base
                        .get("end_byte_offset")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                })
            });
        let digest = Sha256::digest(line);
        Ok(Self {
            session_id: text(payload, "session_id").unwrap_or_else(|| thread_id.clone()),
            thread_id,
            timestamp: timestamp(payload.get("timestamp")),
            cwd: text(payload, "cwd").map(PathBuf::from),
            cli_version,
            generation,
            kind,
            parent_thread_id: text(payload, "parent_thread_id"),
            forked_from_id: text(payload, "forked_from_id"),
            forked_from_ordinal_exclusive: payload
                .get("forked_from_ordinal_exclusive")
                .and_then(Value::as_u64),
            history_base,
            revert_file: false,
            subagent_history_start_ordinal: payload
                .get("subagent_history_start_ordinal")
                .and_then(Value::as_u64),
            agent_nickname: text(payload, "agent_nickname"),
            agent_role: text(payload, "agent_role").or_else(|| text(payload, "agent_type")),
            file_id: FileId {
                sha256: digest.iter().map(|b| format!("{b:02x}")).collect(),
                len: line.len() as u64,
            },
            first_line_end: line.len() as u64 + 1,
        })
    }

    /// The conversation id of this thread: `codex:<thread id>`.
    pub fn conversation_id(&self) -> Result<String, IdError> {
        HarnessId::Codex.conversation_id(&self.thread_id)
    }

    /// The parent this thread's own record names, from exact evidence only.
    /// A spawned subagent's parent is its `thread_spawn.parent_thread_id`
    /// (its direct parent, not the root); a review's is `parent_thread_id`; a
    /// fork's is `forked_from_id`. When `thread_spawn` and `parent_thread_id`
    /// disagree there is no exact evidence, and no parent.
    pub fn parent(&self) -> Option<ParentRef> {
        let relation = |agent_id: &str, kind| {
            is_safe_identifier(agent_id).then(|| ParentRef {
                agent_id: agent_id.to_owned(),
                kind,
                spawn_call_id: None,
                evidence: RelationEvidence::ChildRecord,
            })
        };
        match &self.kind {
            ThreadKind::Spawned {
                parent_thread_id, ..
            } => match &self.parent_thread_id {
                Some(named) if named != parent_thread_id => None,
                _ => relation(parent_thread_id, RelationKind::Subagent),
            },
            ThreadKind::Review => self
                .parent_thread_id
                .as_deref()
                .and_then(|parent| relation(parent, RelationKind::Subagent)),
            ThreadKind::Root => self
                .forked_from_id
                .as_deref()
                .and_then(|source| relation(source, RelationKind::Fork)),
            ThreadKind::Compact | ThreadKind::Internal => None,
        }
    }

    /// Whether the thread is a subagent of another (it has a parent of kind
    /// subagent): its user text is a delegating agent's task.
    pub fn is_subagent(&self) -> bool {
        self.parent()
            .is_some_and(|parent| parent.kind == RelationKind::Subagent)
    }

    /// Whether the rollout reverted its thread: it names the prefix it keeps
    /// (`history_base`), or it is a revert file that keeps none (Codex
    /// 0.177.4 writes no `history_base` for a revert to before the first
    /// turn).
    pub fn reverts(&self) -> bool {
        self.history_base.is_some() || self.revert_file
    }

    /// Where the thread's own history begins, for a paginated rollout that
    /// starts with records inherited from another thread: the latest of
    /// `subagent_history_start_ordinal`, `forked_from_ordinal_exclusive` and
    /// `history_base.end_ordinal_exclusive`. A legacy rollout says nothing.
    pub fn own_history_start(&self) -> Option<SourcePosition> {
        if self.generation != Generation::Paginated {
            return None;
        }
        [
            self.subagent_history_start_ordinal,
            self.forked_from_ordinal_exclusive,
            self.history_base.as_ref().map(|b| b.end_ordinal_exclusive),
        ]
        .into_iter()
        .flatten()
        .max()
        .map(SourcePosition::Ordinal)
    }

    /// Raw text a subagent's title is derived from: its nickname and role.
    pub fn title_seed(&self) -> Option<String> {
        match (&self.agent_nickname, &self.agent_role) {
            (Some(nickname), Some(role)) => Some(format!("{nickname} ({role})")),
            (Some(name), None) | (None, Some(name)) => Some(name.clone()),
            (None, None) => None,
        }
    }
}

/// `session_meta.source`: a string (`"cli"`), or an object naming a subagent
/// or internal source (`{"subagent": {"thread_spawn": {…}}}`,
/// `{"subagent": "review"}`, `{"internal": "guardian"}`).
fn thread_kind(source: Option<&Value>) -> ThreadKind {
    let Some(Value::Object(source)) = source else {
        return ThreadKind::Root;
    };
    if source.contains_key("internal") {
        return ThreadKind::Internal;
    }
    match source.get("subagent") {
        None => ThreadKind::Root,
        Some(Value::String(kind)) => match kind.as_str() {
            "review" => ThreadKind::Review,
            "compact" => ThreadKind::Compact,
            _ => ThreadKind::Internal,
        },
        Some(Value::Object(kind)) => match kind.get("thread_spawn").and_then(Value::as_object) {
            Some(spawn) => match text(spawn, "parent_thread_id") {
                Some(parent_thread_id) => ThreadKind::Spawned {
                    parent_thread_id,
                    depth: spawn.get("depth").and_then(Value::as_i64).unwrap_or(1),
                },
                None => ThreadKind::Internal,
            },
            None => ThreadKind::Internal,
        },
        Some(_) => ThreadKind::Internal,
    }
}

/// One complete line of a rollout.
#[derive(Debug, Clone, PartialEq)]
pub struct RolloutLine {
    /// Where the line starts in the (decoded) rollout.
    pub offset: u64,
    /// The byte just after its newline.
    pub end: u64,
    pub ordinal: Option<u64>,
    pub timestamp: Option<DateTime<Utc>>,
    /// The line's `type`.
    pub kind: String,
    pub payload: Value,
}

/// The `turn_context` the window starts under, carried by position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnContext {
    pub offset: u64,
    pub model: Option<String>,
    pub cwd: Option<PathBuf>,
}

impl TurnContext {
    /// The context a `turn_context` line sets.
    pub(crate) fn from_line(line: &RolloutLine) -> Option<Self> {
        if line.kind != "turn_context" {
            return None;
        }
        let payload = line.payload.as_object()?;
        Some(Self {
            offset: line.offset,
            model: text(payload, "model"),
            cwd: text(payload, "cwd").map(PathBuf::from),
        })
    }
}

/// A window of a rollout: its thread's description, the `turn_context` it
/// starts under and its complete lines from the cursor on.
#[derive(Debug, Clone)]
pub struct RolloutWindow {
    pub meta: ThreadMeta,
    pub turn_context: Option<TurnContext>,
    pub lines: Vec<RolloutLine>,
    /// The byte after the last complete line the window read: a torn last
    /// line (no newline yet) is left for the next read.
    pub end: u64,
    /// The cursor the window was read from.
    pub from: JsonlCursor,
    /// Complete lines that were not records (not JSON, not an object, no
    /// `type`, a paginated line without `ordinal`) or over
    /// [`MAX_LINE_BYTES`]: skipped and counted.
    pub malformed: usize,
    /// The window stopped at its byte limit before the end of the record.
    pub limited: bool,
}

impl RolloutWindow {
    /// The window of `record` (the whole decoded rollout) that starts at
    /// `from` and takes at most `limit` bytes of complete lines.
    ///
    /// Refuses a record whose first line is not a readable `session_meta`,
    /// a cursor past the end of the record, and a cursor whose `file_id`
    /// names another first line: those are for the reader to resolve (a new
    /// epoch), never to be read as if they continued.
    pub fn from_record(
        record: &[u8],
        from: &JsonlCursor,
        limit: Option<u64>,
    ) -> Result<Self, CodexError> {
        let (first, first_end) = first_line(record).ok_or(CodexError::Incomplete)?;
        let len = record.len() as u64;
        let start = from.byte_offset;
        if start > len {
            // Checked by `from_parts` after the rollout's identity.
            return Self::from_parts(WindowParts {
                first_line: first,
                record_len: len,
                from,
                turn_context: None,
                body: &[],
                limited: false,
            });
        }
        let turn_context = turn_context_offset(from)
            .filter(|offset| *offset >= first_end && *offset < start)
            .and_then(|offset| {
                let tail = &record[offset as usize..];
                let newline = tail.iter().position(|b| *b == b'\n')?;
                Some((offset, &tail[..newline]))
            });
        let limited_stop = limit.map_or(record.len(), |limit| {
            record
                .len()
                .min(usize::try_from(start.saturating_add(limit)).unwrap_or(usize::MAX))
        });
        // A window always reads through at least one complete line, however
        // long, so that a line longer than the limit is read (or skipped and
        // counted, past [`MAX_LINE_BYTES`]) rather than leaving the cursor
        // where it was.
        let first_complete = record[start as usize..]
            .iter()
            .position(|b| *b == b'\n')
            .map(|newline| start as usize + newline + 1);
        let stop = match first_complete {
            Some(first) => limited_stop.max(first),
            None => limited_stop,
        };
        let body = &record[start as usize..stop];
        let end = start as usize
            + body
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |at| at + 1);
        Self::from_parts(WindowParts {
            first_line: first,
            record_len: len,
            from,
            turn_context,
            body,
            limited: stop < record.len() && record[end..].contains(&b'\n'),
        })
    }

    /// The window of a rollout the caller read in parts, so that a reader
    /// need not hold the whole rollout: what [`Self::from_record`] makes of
    /// the whole, given the same parts of it (see [`WindowParts`]).
    pub fn from_parts(parts: WindowParts<'_>) -> Result<Self, CodexError> {
        let WindowParts {
            first_line,
            record_len,
            from,
            turn_context,
            body,
            limited,
        } = parts;
        let meta = ThreadMeta::from_first_line(first_line)?;
        if from
            .file_id
            .as_ref()
            .is_some_and(|known| *known != meta.file_id)
        {
            return Err(CodexError::OtherRollout);
        }
        let start = from.byte_offset;
        if start > record_len {
            return Err(CodexError::CursorPastEnd);
        }
        let turn_context = turn_context
            .filter(|(offset, _)| *offset >= meta.first_line_end && *offset < start)
            .and_then(|(offset, line)| {
                let line = parse_line(line, offset, meta.generation).ok()?;
                TurnContext::from_line(&line)
            });
        let mut window = Self {
            meta,
            turn_context,
            lines: Vec::new(),
            end: start,
            from: from.clone(),
            malformed: 0,
            limited: false,
        };
        let mut offset = 0usize;
        while let Some(newline) = body[offset..].iter().position(|b| *b == b'\n') {
            let bytes = &body[offset..offset + newline];
            let at = start + offset as u64;
            if bytes.len() > MAX_LINE_BYTES {
                window.malformed += 1;
            } else {
                match parse_line(bytes, at, window.meta.generation) {
                    Ok(line) => window.lines.push(line),
                    Err(()) => window.malformed += 1,
                }
            }
            offset += newline + 1;
        }
        window.end = start + offset as u64;
        window.limited = limited;
        Ok(window)
    }
}

/// The parts of a rollout a window is made from ([`RolloutWindow::from_parts`]).
#[derive(Debug, Clone, Copy)]
pub struct WindowParts<'a> {
    /// The rollout's first line, without its newline.
    pub first_line: &'a [u8],
    /// How long the (decoded) rollout is.
    pub record_len: u64,
    /// The cursor the window is read from.
    pub from: &'a JsonlCursor,
    /// The line at the cursor's carried `turn_context` position
    /// ([`turn_context_offset`]), without its newline, with its offset.
    pub turn_context: Option<(u64, &'a [u8])>,
    /// The rollout's bytes from the cursor on, up to where the window stops:
    /// its complete lines are the window's, and whatever follows the last
    /// newline is left for the next read.
    pub body: &'a [u8],
    /// The window stopped at its limit and a complete line follows it.
    pub limited: bool,
}

/// The offset of the `turn_context` line a cursor carries, if it carries one.
pub fn turn_context_offset(cursor: &JsonlCursor) -> Option<u64> {
    cursor
        .carry
        .extra
        .as_ref()
        .and_then(|extra| extra.get(TURN_CONTEXT_CARRY))
        .and_then(Value::as_u64)
}

/// One line, or `Err` when it is not a record of `generation`.
fn parse_line(bytes: &[u8], offset: u64, generation: Generation) -> Result<RolloutLine, ()> {
    let trimmed = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(trimmed) else {
        return Err(());
    };
    let kind = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(())?
        .to_owned();
    let ordinal = object.get("ordinal").and_then(Value::as_u64);
    if generation == Generation::Paginated && ordinal.is_none() {
        return Err(());
    }
    Ok(RolloutLine {
        offset,
        end: offset + bytes.len() as u64 + 1,
        ordinal,
        timestamp: timestamp(object.get("timestamp")),
        kind,
        payload: object.remove("payload").unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(payload: Value) -> Result<ThreadMeta, CodexError> {
        let line = json!({"timestamp": "2026-01-01T00:00:00Z", "type": "session_meta", "payload": payload});
        ThreadMeta::from_first_line(line.to_string().as_bytes())
    }

    fn base() -> Value {
        json!({"id": "t1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/w", "cli_version": "0.160.1", "source": "cli"})
    }

    #[test]
    fn generations_are_told_apart_and_unknown_ones_refused() {
        assert_eq!(meta(base()).unwrap().generation, Generation::Legacy);
        let mut paginated = base();
        paginated["history_mode"] = json!("paginated");
        assert_eq!(meta(paginated).unwrap().generation, Generation::Paginated);
        let mut future = base();
        future["history_mode"] = json!("future");
        assert_eq!(meta(future), Err(CodexError::UnknownHistoryMode));
        // Neither error carries a value from the record.
        let mut odd = base();
        odd["history_mode"] = json!("secret-marker");
        odd["cli_version"] = json!("9.secret-marker");
        assert!(!meta(odd).unwrap_err().to_string().contains("secret-marker"));
        let mut odd = base();
        odd["history_mode"] = json!("secret-marker");
        assert!(!meta(odd).unwrap_err().to_string().contains("secret-marker"));
        let mut major = base();
        major["cli_version"] = json!("1.0.0");
        assert_eq!(meta(major), Err(CodexError::Version));
        let pre = json!({"id": "t", "timestamp": "2025-08-01T00:00:00Z", "instructions": null, "git": null});
        assert_eq!(
            ThreadMeta::from_first_line(pre.to_string().as_bytes()),
            Err(CodexError::PreEnvelope)
        );
        assert!(matches!(
            ThreadMeta::from_first_line(b"{\"type\":\"response_item\"}"),
            Err(CodexError::NotARollout(_))
        ));
    }

    #[test]
    fn thread_kinds_follow_the_source() {
        let kind = |source: Value| {
            let mut payload = base();
            payload["source"] = source;
            meta(payload).unwrap().kind
        };
        assert_eq!(kind(json!("vscode")), ThreadKind::Root);
        assert_eq!(kind(json!("something-new")), ThreadKind::Root);
        assert_eq!(
            kind(json!({"subagent": {"thread_spawn": {"parent_thread_id": "p", "depth": 2}}})),
            ThreadKind::Spawned {
                parent_thread_id: "p".into(),
                depth: 2
            }
        );
        assert_eq!(kind(json!({"subagent": "review"})), ThreadKind::Review);
        assert_eq!(kind(json!({"subagent": "compact"})), ThreadKind::Compact);
        assert_eq!(
            kind(json!({"subagent": "memory_consolidation"})),
            ThreadKind::Internal
        );
        assert_eq!(
            kind(json!({"subagent": {"other": "x"}})),
            ThreadKind::Internal
        );
        assert_eq!(kind(json!({"internal": "guardian"})), ThreadKind::Internal);
        for (source, captured) in [
            (json!("cli"), true),
            (json!({"subagent": "review"}), true),
            (json!({"subagent": "compact"}), false),
            (json!({"internal": "memory_consolidation"}), false),
        ] {
            assert_eq!(kind(source).is_captured(), captured);
        }
    }

    #[test]
    fn conflicting_parent_evidence_names_no_parent() {
        let mut payload = base();
        payload["source"] =
            json!({"subagent": {"thread_spawn": {"parent_thread_id": "p", "depth": 1}}});
        payload["parent_thread_id"] = json!("p");
        assert_eq!(
            meta(payload.clone()).unwrap().parent().unwrap().agent_id,
            "p"
        );
        payload["parent_thread_id"] = json!("q");
        assert_eq!(meta(payload).unwrap().parent(), None);
    }

    #[test]
    fn own_history_starts_at_the_latest_inherited_boundary() {
        let mut payload = base();
        payload["history_mode"] = json!("paginated");
        payload["subagent_history_start_ordinal"] = json!(7);
        payload["history_base"] =
            json!({"thread_id": "t0", "end_ordinal_exclusive": 4, "end_byte_offset": 900});
        assert_eq!(
            meta(payload).unwrap().own_history_start(),
            Some(SourcePosition::Ordinal(7))
        );
        let mut legacy = base();
        legacy["subagent_history_start_ordinal"] = json!(7);
        assert_eq!(meta(legacy).unwrap().own_history_start(), None);
    }

    #[test]
    fn a_window_takes_complete_lines_and_counts_broken_ones() {
        let first =
            json!({"timestamp": "2026-01-01T00:00:00Z", "type": "session_meta", "payload": base()});
        let record = format!(
            "{first}\n{}\nnot json\n[1]\n{}\n{{\"type\":\"torn\"",
            json!({"timestamp": "2026-01-01T00:00:01Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            json!({"timestamp": "2026-01-01T00:00:02Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
        );
        let window =
            RolloutWindow::from_record(record.as_bytes(), &JsonlCursor::start("r"), None).unwrap();
        assert_eq!(window.lines.len(), 3);
        assert_eq!(window.malformed, 2);
        assert_eq!(
            window.end as usize,
            record.len() - "{\"type\":\"torn\"".len()
        );
        assert!(!window.limited);
        // A limit takes whole lines only.
        let limited = RolloutWindow::from_record(
            record.as_bytes(),
            &JsonlCursor::start("r"),
            Some(first.to_string().len() as u64 + 5),
        )
        .unwrap();
        assert_eq!(limited.lines.len(), 1);
        assert!(limited.limited);
        // A line longer than the limit is still read whole: the window
        // always moves past at least one complete line.
        for tiny in [0, 1, 16] {
            let window =
                RolloutWindow::from_record(record.as_bytes(), &JsonlCursor::start("r"), Some(tiny))
                    .unwrap();
            assert_eq!(window.lines.len(), 1, "limit {tiny}");
            assert_eq!(window.end, first.to_string().len() as u64 + 1);
            assert!(window.limited);
            let next = RolloutWindow::from_record(
                record.as_bytes(),
                &JsonlCursor::start("r").at(window.end),
                Some(tiny),
            )
            .unwrap();
            assert!(next.end > window.end, "limit {tiny}");
        }
        // Only a torn line is left where it is.
        let torn_at = (record.len() - "{\"type\":\"torn\"".len()) as u64;
        let torn = RolloutWindow::from_record(
            record.as_bytes(),
            &JsonlCursor::start("r").at(torn_at),
            Some(1),
        )
        .unwrap();
        assert!(torn.lines.is_empty());
        assert_eq!(torn.end, torn_at);
        assert!(!torn.limited);
        // Another rollout's cursor is refused.
        let mut other = JsonlCursor::start("r");
        other.file_id = Some(FileId {
            sha256: "0".repeat(64),
            len: 1,
        });
        assert_eq!(
            RolloutWindow::from_record(record.as_bytes(), &other, None).unwrap_err(),
            CodexError::OtherRollout
        );
        assert_eq!(
            RolloutWindow::from_record(b"{\"type\":", &JsonlCursor::start("r"), None).unwrap_err(),
            CodexError::Incomplete
        );
    }
}
