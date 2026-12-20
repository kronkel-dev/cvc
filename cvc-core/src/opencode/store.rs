//! OpenCode's database, read-only, for both of its layouts.
//!
//! OpenCode 1.x keeps sessions in `session`, `message` and `part`; 2.x in
//! `session_v2`, `session_message` and (from 2.2) `session_part`, in the same
//! file. A database upgraded to 2.x keeps its 1.x tables, and OpenCode copies
//! each 1.x session into the 2.x tables once, in one transaction, under the
//! same session id and with its messages' ids and creation times. So each
//! session is read from exactly one layout: from its `session_v2` row when
//! there is one, else from its 1.x row, never both, and a session recorded
//! under 1.x is not recorded again once OpenCode has copied it.
//!
//! # What is read
//!
//! Only the tables and columns in [`ALLOW`], enforced by SQLite's authorizer
//! ([`crate::harness::foreign_sqlite::open_allowing`]): the session tables'
//! ids, parent, fork source, directory, title, version, agent, revert point
//! and times; the message and part tables' ids, order, times and JSON; and
//! `kv` for the one key that says whether OpenCode's 1.x-to-2.x copy is done
//! (only that key is ever selected). Accounts, credentials, shares (which
//! hold a share secret), permissions, project settings, blobs and every
//! other table and column are never read.
//!
//! # Bounds
//!
//! Every read is bounded: at most [`MAX_MESSAGES`] messages and
//! [`MAX_PARTS`] parts per message, rows of at most [`MAX_ROW_BYTES`] (a
//! larger one is counted, never read; SQLite gives a row's size without
//! reading its content), and a window ends at the caller's byte limit.
//!
//! # Order
//!
//! Messages are read in session order: `seq` in 2.x, `(time_created, id)`
//! in 1.x, never by id alone (the time prefix of OpenCode's ids wrapped on
//! 2026-08-14). Parts are read by `ordinal` (2.x) or by id (1.x), as
//! OpenCode reads them.
//!
//! # Reverts
//!
//! A pending revert hides a message and everything after it until the
//! person prompts again, when OpenCode deletes them. The reader treats a
//! session with a pending revert as ending before its revert point: what is
//! hidden is not read, and a cursor never passes it.
//!
//! Errors name tables, layouts and limits, never a value from a row.
use super::cursor::MessageCursor;
use super::home::TrustedDatabase;
use super::model::{self, Body, Layout, Message, Session};
use crate::harness::foreign_sqlite::{self, AllowList};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::BTreeSet;
use thiserror::Error;

/// What the reader may read. See the module docs.
pub static ALLOW: AllowList = AllowList {
    tables: &[
        ("sqlite_master", &["type", "name"]),
        (
            "session",
            &[
                "id",
                "project_id",
                "parent_id",
                "directory",
                "title",
                "version",
                "agent",
                "revert",
                "time_created",
                "time_updated",
            ],
        ),
        (
            "session_v2",
            &[
                "id",
                "project_id",
                "parent_id",
                "fork_session_id",
                "directory",
                "title",
                "version",
                "agent",
                "revert",
                "time_created",
                "time_updated",
            ],
        ),
        ("message", &["id", "session_id", "time_created", "data"]),
        ("part", &["id", "message_id", "data"]),
        (
            "session_message",
            &["id", "session_id", "type", "seq", "time_created", "data"],
        ),
        ("session_part", &["message_id", "ordinal", "data"]),
        ("kv", &["key", "value"]),
    ],
    functions: &["octet_length", "count", "max", "min"],
};

/// The largest row the reader reads.
pub const MAX_ROW_BYTES: u64 = 8 * 1024 * 1024;
/// The most messages one read takes.
pub const MAX_MESSAGES: usize = 5_000;
/// The most parts one message is read with.
pub const MAX_PARTS: usize = 10_000;
/// The most sessions one listing returns.
pub const MAX_SESSIONS: usize = 100_000;
/// The `kv` key under which OpenCode 2.x records its copy of 1.x sessions.
const MIGRATION_KEY: &str = "migration.v1-v2";

/// Why OpenCode's database could not be read. Never quotes a row.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("OpenCode's database could not be opened read-only")]
    Open,
    #[error("OpenCode's database has neither the 1.x tables (session, message, part) nor the 2.x tables (session_v2, session_message); this cvc does not read its layout")]
    UnknownLayout,
    #[error("the OpenCode session was written by an OpenCode of a major version this cvc does not read (it reads 0.x, 1.x and 2.x); nothing of it was recorded")]
    UnsupportedVersion,
    #[error("OpenCode's database ({layout} layout) could not be read: {reason}")]
    Query {
        layout: &'static str,
        reason: String,
    },
}

impl StoreError {
    fn query(layout: Layout, error: rusqlite::Error) -> Self {
        // SQLite's own messages name tables and columns, never values; the
        // values a statement was bound to are not in them.
        let reason = match error {
            rusqlite::Error::SqliteFailure(code, _) => format!("{:?}", code.code),
            rusqlite::Error::SqlInputError { msg, .. } => msg,
            rusqlite::Error::InvalidColumnType(index, _, kind) => {
                format!("column {index} is {kind}")
            }
            other => {
                let text = other.to_string();
                text.chars().take(120).collect()
            }
        };
        Self::Query {
            layout: layout.name(),
            reason,
        }
    }
}

/// An open database.
pub struct Store {
    connection: Connection,
    tables: BTreeSet<String>,
}

/// What one read of a session took.
#[derive(Debug, Clone)]
pub struct MessageWindow {
    pub session: Session,
    /// In session order, from the cursor's message (kept as context) on.
    pub messages: Vec<Message>,
    /// The read stopped at its limit with more of the session to read.
    pub limited: bool,
    /// The bytes of the rows read.
    pub bytes: u64,
    /// The session's revert point hid what follows it.
    pub reverted: bool,
}

/// A row's id, order and content, or its size when it is too large to read.
struct Row {
    id: String,
    kind: Option<String>,
    seq: Option<u64>,
    time_created: i64,
    size: u64,
    data: Option<String>,
}

impl Store {
    /// Opens `database` read-only, with the reader's allow-list.
    pub fn open(database: &TrustedDatabase) -> Result<Self, StoreError> {
        let connection =
            foreign_sqlite::open_allowing(&database.path, &ALLOW).ok_or(StoreError::Open)?;
        Self::from_connection(connection)
    }

    fn from_connection(connection: Connection) -> Result<Self, StoreError> {
        let tables = {
            let mut statement = connection
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
                .map_err(|_| StoreError::Open)?;
            let names = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|_| StoreError::Open)?
                .filter_map(Result::ok)
                .collect::<BTreeSet<_>>();
            names
        };
        let store = Self { connection, tables };
        if !store.has_v1() && !store.has_v2() {
            return Err(StoreError::UnknownLayout);
        }
        Ok(store)
    }

    fn has(&self, table: &str) -> bool {
        self.tables.contains(table)
    }

    fn has_v1(&self) -> bool {
        self.has("session") && self.has("message") && self.has("part")
    }

    fn has_v2(&self) -> bool {
        self.has("session_v2") && self.has("session_message")
    }

    /// The layouts present, newest first.
    pub fn layouts(&self) -> Vec<Layout> {
        let mut layouts = Vec::new();
        if self.has_v2() {
            layouts.push(Layout::V2);
        }
        if self.has_v1() {
            layouts.push(Layout::V1);
        }
        layouts
    }

    /// Whether OpenCode 2.x has finished copying the 1.x sessions (`None`:
    /// the database has no 2.x tables, or OpenCode records nothing yet).
    pub fn migration_done(&self) -> Option<bool> {
        if !self.has_v2() {
            return None;
        }
        if !self.has_v1() {
            return Some(true);
        }
        if !self.has("kv") {
            return Some(false);
        }
        let value: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM kv WHERE key = ?1",
                params![MIGRATION_KEY],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let phase = value
            .and_then(|value| serde_json::from_str::<Value>(&value).ok())
            .and_then(|value| {
                value
                    .get("phase")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        Some(phase.as_deref() == Some("completed"))
    }

    /// `id`'s session: its 2.x row when OpenCode has one, else its 1.x row.
    pub fn session(&self, id: &str) -> Result<Option<Session>, StoreError> {
        if self.has_v2() {
            if let Some(session) = self.session_in(Layout::V2, id)? {
                return Ok(Some(session));
            }
        }
        if self.has_v1() {
            return self.session_in(Layout::V1, id);
        }
        Ok(None)
    }

    fn session_in(&self, layout: Layout, id: &str) -> Result<Option<Session>, StoreError> {
        let sql = match layout {
            Layout::V1 => "SELECT id, parent_id, NULL, directory, title, version, agent, revert, time_created, time_updated FROM session WHERE id = ?1",
            Layout::V2 => "SELECT id, parent_id, fork_session_id, directory, title, version, agent, revert, time_created, time_updated FROM session_v2 WHERE id = ?1",
        };
        self.connection
            .query_row(sql, params![id], |row| {
                Ok(Session {
                    id: row.get(0)?,
                    layout,
                    parent_id: row.get(1)?,
                    fork_of: row.get(2)?,
                    directory: row.get(3)?,
                    title: row.get(4)?,
                    version: row.get(5)?,
                    agent: row.get(6)?,
                    revert_from: model::revert_from(row.get::<_, Option<String>>(7)?.as_deref()),
                    time_created: row.get(8)?,
                    time_updated: row.get(9)?,
                })
            })
            .optional()
            .map_err(|error| StoreError::query(layout, error))
    }

    /// The sessions whose row names `parent` as their parent, oldest first,
    /// from every layout present (a child may not be copied into the 2.x
    /// tables yet when its parent is), each once.
    pub fn children(&self, parent: &Session) -> Result<Vec<String>, StoreError> {
        let mut found: std::collections::BTreeMap<String, i64> = Default::default();
        for layout in self.layouts() {
            let sql = match layout {
                Layout::V1 => "SELECT id, time_created FROM session WHERE parent_id = ?1 ORDER BY time_created, id LIMIT ?2",
                Layout::V2 => "SELECT id, time_created FROM session_v2 WHERE parent_id = ?1 ORDER BY time_created, id LIMIT ?2",
            };
            let mut statement = self
                .connection
                .prepare(sql)
                .map_err(|error| StoreError::query(layout, error))?;
            let rows = statement
                .query_map(params![parent.id, MAX_SESSIONS as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|error| StoreError::query(layout, error))?;
            for row in rows {
                let (id, created) = row.map_err(|error| StoreError::query(layout, error))?;
                found.entry(id).or_insert(created);
            }
        }
        let mut children: Vec<(String, i64)> = found.into_iter().collect();
        children.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        Ok(children
            .into_iter()
            .map(|(id, _)| id)
            .take(MAX_SESSIONS)
            .collect())
    }

    /// Every session's id, directory and last update, of both layouts, each
    /// once (its 2.x row when it has one), updated at or after
    /// `updated_since` (milliseconds), most recently updated last.
    pub fn sessions_updated_since(
        &self,
        updated_since: i64,
    ) -> Result<Vec<(String, String, i64)>, StoreError> {
        let mut found: std::collections::BTreeMap<String, (String, i64)> = Default::default();
        for layout in self.layouts() {
            let sql = match layout {
                Layout::V1 => "SELECT id, directory, time_updated FROM session WHERE time_updated >= ?1 ORDER BY time_updated DESC, id LIMIT ?2",
                Layout::V2 => "SELECT id, directory, time_updated FROM session_v2 WHERE time_updated >= ?1 ORDER BY time_updated DESC, id LIMIT ?2",
            };
            let mut statement = self
                .connection
                .prepare(sql)
                .map_err(|error| StoreError::query(layout, error))?;
            let rows = statement
                .query_map(params![updated_since, MAX_SESSIONS as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|error| StoreError::query(layout, error))?;
            for row in rows {
                let (id, directory, updated) =
                    row.map_err(|error| StoreError::query(layout, error))?;
                // The 2.x row comes first and wins.
                found.entry(id).or_insert((directory, updated));
            }
        }
        let mut sessions: Vec<_> = found
            .into_iter()
            .map(|(id, (directory, updated))| (id, directory, updated))
            .collect();
        sessions.sort_by(|a, b| (a.2, &a.0).cmp(&(b.2, &b.0)));
        sessions.truncate(MAX_SESSIONS);
        Ok(sessions)
    }

    /// The ids of `session`'s messages that are still there and not under
    /// a pending revert, at most [`MAX_MESSAGES`] times ten (`None` when
    /// there are more: too many to tell).
    pub fn live_message_ids(
        &self,
        session: &Session,
    ) -> Result<Option<BTreeSet<String>>, StoreError> {
        let limit = MAX_MESSAGES * 10;
        let sql = match session.layout {
            Layout::V1 => {
                "SELECT id FROM message WHERE session_id = ?1 ORDER BY time_created, id LIMIT ?2"
            }
            Layout::V2 => {
                "SELECT id FROM session_message WHERE session_id = ?1 ORDER BY seq LIMIT ?2"
            }
        };
        let mut statement = self
            .connection
            .prepare(sql)
            .map_err(|error| StoreError::query(session.layout, error))?;
        let rows = statement
            .query_map(params![session.id, (limit + 1) as i64], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| StoreError::query(session.layout, error))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.map_err(|error| StoreError::query(session.layout, error))?);
        }
        if ids.len() > limit {
            return Ok(None);
        }
        if let Some(from) = &session.revert_from {
            if let Some(at) = ids.iter().position(|id| id == from) {
                ids.truncate(at);
            }
        }
        Ok(Some(ids.into_iter().collect()))
    }

    /// The messages of `session` from `from`'s message (kept as context) on,
    /// taking whole messages until `limit_bytes` (`None`: no limit). A first
    /// message larger than the limit is not taken: the window is then empty
    /// and limited, and the caller reads again with a larger limit.
    pub fn read_messages(
        &self,
        session: &Session,
        from: &MessageCursor,
        limit_bytes: Option<u64>,
    ) -> Result<MessageWindow, StoreError> {
        // An unknown major shape fails loudly. The version is not quoted.
        if super::DRIFT.pin.check_major(&session.version).is_err() {
            return Err(StoreError::UnsupportedVersion);
        }
        let layout = session.layout;
        let rows = match layout {
            Layout::V1 => self.message_rows_v1(session, from)?,
            Layout::V2 => self.message_rows_v2(session, from)?,
        };
        let more_rows = rows.len() > MAX_MESSAGES;
        let mut window = MessageWindow {
            session: session.clone(),
            messages: Vec::new(),
            limited: false,
            bytes: 0,
            reverted: false,
        };
        for row in rows.into_iter().take(MAX_MESSAGES) {
            if session.revert_from.as_deref() == Some(row.id.as_str()) {
                window.reverted = true;
                break;
            }
            let (message, bytes) = self.decode(layout, row)?;
            if let Some(limit) = limit_bytes {
                if window.bytes + bytes > limit {
                    window.limited = true;
                    break;
                }
            }
            window.bytes += bytes;
            window.messages.push(message);
        }
        if more_rows && !window.reverted {
            window.limited = true;
        }
        Ok(window)
    }

    /// 1.x: from the cursor's place on, by `(time_created, id)`.
    fn message_rows_v1(
        &self,
        session: &Session,
        from: &MessageCursor,
    ) -> Result<Vec<Row>, StoreError> {
        let (time, id) = from.place().unwrap_or((i64::MIN, ""));
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, time_created, octet_length(data),
                        CASE WHEN octet_length(data) <= ?4 THEN data END
                 FROM message
                 WHERE session_id = ?1 AND (time_created > ?2 OR (time_created = ?2 AND id >= ?3))
                 ORDER BY time_created, id LIMIT ?5",
            )
            .map_err(|error| StoreError::query(Layout::V1, error))?;
        let rows = statement
            .query_map(
                params![
                    session.id,
                    time,
                    id,
                    MAX_ROW_BYTES as i64,
                    (MAX_MESSAGES + 1) as i64
                ],
                |row| {
                    Ok(Row {
                        id: row.get(0)?,
                        kind: None,
                        seq: None,
                        time_created: row.get(1)?,
                        size: row.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
                        data: row.get(3)?,
                    })
                },
            )
            .map_err(|error| StoreError::query(Layout::V1, error))?;
        rows.collect::<Result<_, _>>()
            .map_err(|error| StoreError::query(Layout::V1, error))
    }

    /// 2.x: from the cursor's message's `seq` on; when that message is gone,
    /// from the first message after its place.
    fn message_rows_v2(
        &self,
        session: &Session,
        from: &MessageCursor,
    ) -> Result<Vec<Row>, StoreError> {
        let start: i64 = match from.place() {
            None => 0,
            Some((time, id)) => {
                let at: Option<i64> = self
                    .connection
                    .query_row(
                        "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                        params![session.id, id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|error| StoreError::query(Layout::V2, error))?;
                match at {
                    Some(seq) => seq,
                    None => self
                        .connection
                        .query_row(
                            "SELECT min(seq) FROM session_message
                             WHERE session_id = ?1 AND (time_created > ?2 OR (time_created = ?2 AND id > ?3))",
                            params![session.id, time, id],
                            |row| row.get::<_, Option<i64>>(0),
                        )
                        .map_err(|error| StoreError::query(Layout::V2, error))?
                        .unwrap_or(i64::MAX),
                }
            }
        };
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, type, seq, time_created, octet_length(data),
                        CASE WHEN octet_length(data) <= ?3 THEN data END
                 FROM session_message
                 WHERE session_id = ?1 AND seq >= ?2
                 ORDER BY seq LIMIT ?4",
            )
            .map_err(|error| StoreError::query(Layout::V2, error))?;
        let rows = statement
            .query_map(
                params![
                    session.id,
                    start,
                    MAX_ROW_BYTES as i64,
                    (MAX_MESSAGES + 1) as i64
                ],
                |row| {
                    Ok(Row {
                        id: row.get(0)?,
                        kind: Some(row.get(1)?),
                        seq: row.get::<_, Option<i64>>(2)?.map(|seq| seq.max(0) as u64),
                        time_created: row.get(3)?,
                        size: row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64,
                        data: row.get(5)?,
                    })
                },
            )
            .map_err(|error| StoreError::query(Layout::V2, error))?;
        rows.collect::<Result<_, _>>()
            .map_err(|error| StoreError::query(Layout::V2, error))
    }

    /// A message's parts, in OpenCode's order, with their bytes: each part's
    /// JSON, or `Value::Null` for one too large to read.
    fn parts(&self, layout: Layout, message_id: &str) -> Result<(Vec<Value>, u64), StoreError> {
        let sql = match layout {
            Layout::V1 => {
                "SELECT octet_length(data), CASE WHEN octet_length(data) <= ?2 THEN data END
                 FROM part WHERE message_id = ?1 ORDER BY id LIMIT ?3"
            }
            Layout::V2 => {
                if !self.has("session_part") {
                    return Ok((Vec::new(), 0));
                }
                "SELECT octet_length(data), CASE WHEN octet_length(data) <= ?2 THEN data END
                 FROM session_part WHERE message_id = ?1 ORDER BY ordinal LIMIT ?3"
            }
        };
        let mut statement = self
            .connection
            .prepare(sql)
            .map_err(|error| StoreError::query(layout, error))?;
        let rows = statement
            .query_map(
                params![message_id, MAX_ROW_BYTES as i64, MAX_PARTS as i64],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?.unwrap_or(0).max(0) as u64,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .map_err(|error| StoreError::query(layout, error))?;
        let mut parts = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let (size, data) = row.map_err(|error| StoreError::query(layout, error))?;
            bytes += size;
            parts.push(
                data.and_then(|data| serde_json::from_str::<Value>(&data).ok())
                    .unwrap_or(Value::Null),
            );
        }
        Ok((parts, bytes))
    }

    fn decode(&self, layout: Layout, row: Row) -> Result<(Message, u64), StoreError> {
        let data = row
            .data
            .as_deref()
            .and_then(|data| serde_json::from_str::<Value>(data).ok());
        let mut bytes = row.size;
        let body = match data {
            None if row.size > MAX_ROW_BYTES => Body::Unreadable("oversize-message"),
            Some(Value::Object(data)) => {
                let wants_parts = match layout {
                    Layout::V1 => true,
                    Layout::V2 => row.kind.as_deref() == Some("assistant"),
                };
                let (parts, part_bytes) = if wants_parts {
                    self.parts(layout, &row.id)?
                } else {
                    (Vec::new(), 0)
                };
                bytes += part_bytes;
                match layout {
                    Layout::V1 => model::message_v1(&data, &parts),
                    Layout::V2 => {
                        model::message_v2(row.kind.as_deref().unwrap_or_default(), &data, &parts)
                    }
                }
            }
            _ => Body::Unreadable("message"),
        };
        Ok((
            Message {
                id: row.id,
                time_created: row.time_created,
                seq: row.seq,
                body,
            },
            bytes,
        ))
    }
}
