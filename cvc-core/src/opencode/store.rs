//! OpenCode's database, read-only, for both of its layouts.
//!
//! OpenCode 1.x keeps sessions in `session`, `message` and `part`; 2.x in
//! `session_v2`, `session_message` and (from 2.2) `session_part`, in the same
//! file. A database upgraded to 2.x keeps its 1.x tables, and OpenCode copies
//! each 1.x session into the 2.x tables once, in one transaction, under the
//! same session id and with its messages' ids and creation times. So each
//! session is read from exactly one layout, the one whose session row was
//! updated last (the 2.x copy on a tie), never both, and a session recorded
//! under 1.x is not recorded again once OpenCode has copied it.
//!
//! # What is read
//!
//! Only the tables and columns in [`ALLOW`], enforced by SQLite's authorizer
//! ([`crate::harness::foreign_sqlite::open_allowing`]): the session tables'
//! id, parent, fork source and boundary, directory, title, version, agent,
//! revert point and times; the message and part tables' ids, order, times
//! and JSON; and `sqlite_master`'s table names. Accounts, credentials,
//! shares (which hold a share secret), permissions, projects, key-value
//! state, blobs and every other table and column are never read. Columns a
//! database from an early 1.x lacks (`agent`, `revert`) are read as absent.
//!
//! # Bounds
//!
//! Every read is bounded: at most [`MAX_MESSAGES`] messages and
//! [`MAX_PARTS`] parts per message, rows of at most [`MAX_ROW_BYTES`] (a
//! larger one is counted, never read: SQLite gives a row's size without
//! reading its content), and a window ends at the caller's byte limit. A
//! message's size and its parts' are taken before any of its content is
//! read, so a window reads no content past its limit.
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
//! hidden is not read, and a cursor never passes it. A revert point at or
//! before the cursor gives an empty window, so the cursor stays where it is.
//!
//! # Fresh reads
//!
//! While OpenCode has the database open, it is read with OpenCode's
//! write-ahead log, read-only and without writing any file
//! ([`foreign_sqlite::open_live_allowing`]); each window is read in one read
//! transaction ([`Store::in_one_read`]), so that a window and its parts come
//! from one state of the database.
//!
//! Errors name tables, layouts and limits, never a value from a row.
use super::cursor::MessageCursor;
use super::home::TrustedDatabase;
use super::model::{self, Body, Layout, Message, Session};
use crate::harness::foreign_sqlite::{self, AllowList, ReadMode};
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
                "parent_id",
                "fork_session_id",
                "fork_boundary",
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
    ],
    functions: &["octet_length", "count", "sum", "coalesce", "min"],
};

/// The largest row the reader reads.
pub const MAX_ROW_BYTES: u64 = 8 * 1024 * 1024;
/// The most messages one read takes.
pub const MAX_MESSAGES: usize = 5_000;
/// The most parts one message is read with.
pub const MAX_PARTS: usize = 10_000;
/// The most sessions one listing returns.
pub const MAX_SESSIONS: usize = 100_000;
/// The most children of one session that are read (a family's members are
/// capped the same, [`super::family::MAX_MEMBERS`]).
pub const MAX_CHILDREN: usize = super::family::MAX_MEMBERS;

/// Why OpenCode's database could not be read. Never quotes a row.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("OpenCode's database could not be opened read-only")]
    Open,
    #[error("OpenCode's database has neither the 1.x tables (session, message, part) nor the 2.x tables (session_v2, session_message); this cvc does not read its layout")]
    UnknownLayout,
    #[error("the OpenCode session was written by an OpenCode of a major version this cvc does not read (it reads 0.x, 1.x and 2.x); nothing of it was recorded")]
    UnsupportedVersion,
    #[error("OpenCode's database could not be read in one transaction")]
    Transaction,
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

/// The optional columns of a session table that this database has.
#[derive(Debug, Clone, Copy, Default)]
struct Columns {
    agent: bool,
    revert: bool,
    fork: bool,
}

/// What a family check reads of a session row: its id, parent, creation
/// time and directory, and nothing else of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub id: String,
    pub parent_id: Option<String>,
    pub time_created: i64,
    pub directory: String,
}

impl Link {
    /// The same fields of a row already read whole.
    pub fn of(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            parent_id: session.parent_id.clone(),
            time_created: session.time_created,
            directory: session.directory.clone(),
        }
    }
}

/// An open database.
pub struct Store {
    connection: Connection,
    mode: ReadMode,
    /// A read transaction is open ([`Store::in_one_read`]).
    reading: std::cell::Cell<bool>,
    tables: BTreeSet<String>,
    v1: Columns,
    v2: Columns,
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

/// A message row's id, order and size: no content.
struct Row {
    id: String,
    kind: Option<String>,
    seq: Option<u64>,
    time_created: i64,
    size: u64,
}

fn size(value: Option<i64>) -> u64 {
    value.unwrap_or(0).max(0) as u64
}

/// The bytes of a row that the reader reads: none for one too large.
fn readable(size: u64) -> u64 {
    if size <= MAX_ROW_BYTES {
        size
    } else {
        0
    }
}

impl Store {
    /// Opens `database` read-only, with the reader's allow-list.
    pub fn open(database: &TrustedDatabase) -> Result<Self, StoreError> {
        let (connection, mode) =
            foreign_sqlite::open_live_allowing(&database.path, &ALLOW).ok_or(StoreError::Open)?;
        Self::from_connection(connection, mode)
    }

    /// How the database was opened: with OpenCode's write-ahead log while
    /// OpenCode has it open, else as the database file alone.
    pub fn read_mode(&self) -> ReadMode {
        self.mode
    }

    /// Runs `read` inside one read transaction, so that all it reads comes
    /// from one state of the database even while OpenCode writes. Nested
    /// calls share the outer transaction.
    pub fn in_one_read<T, E: From<StoreError>>(
        &self,
        read: impl FnOnce(&Store) -> Result<T, E>,
    ) -> Result<T, E> {
        if self.reading.get() {
            return read(self);
        }
        self.connection
            .execute_batch("BEGIN DEFERRED")
            .map_err(|_| StoreError::Transaction)?;
        self.reading.set(true);
        let result = read(self);
        self.reading.set(false);
        match result {
            Ok(value) => match self.connection.execute_batch("COMMIT") {
                Ok(()) => Ok(value),
                Err(_) => {
                    // The transaction ends either way.
                    let _ = self.connection.execute_batch("ROLLBACK");
                    Err(StoreError::Transaction.into())
                }
            },
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    fn from_connection(connection: Connection, mode: ReadMode) -> Result<Self, StoreError> {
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
        // Whether a column exists, asked by preparing a statement that
        // names it and reads no row.
        let has_column = |table: &str, column: &str| {
            tables.contains(table)
                && connection
                    .prepare(&format!("SELECT {column} FROM {table} LIMIT 0"))
                    .is_ok()
        };
        let v1 = Columns {
            agent: has_column("session", "agent"),
            revert: has_column("session", "revert"),
            fork: false,
        };
        let v2 = Columns {
            agent: has_column("session_v2", "agent"),
            revert: has_column("session_v2", "revert"),
            fork: has_column("session_v2", "fork_session_id")
                && has_column("session_v2", "fork_boundary"),
        };
        let store = Self {
            connection,
            mode,
            reading: std::cell::Cell::new(false),
            tables,
            v1,
            v2,
        };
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

    /// `id`'s session, from the layout whose row was updated last (the 2.x
    /// copy on a tie).
    pub fn session(&self, id: &str) -> Result<Option<Session>, StoreError> {
        let v2 = if self.has_v2() {
            self.session_in(Layout::V2, id)?
        } else {
            None
        };
        let v1 = if self.has_v1() {
            self.session_in(Layout::V1, id)?
        } else {
            None
        };
        Ok(match (v2, v1) {
            (Some(v2), Some(v1)) if v1.time_updated > v2.time_updated => Some(v1),
            (Some(v2), _) => Some(v2),
            (None, v1) => v1,
        })
    }

    /// The fields of `id`'s row that a family check needs ([`Link`]), from
    /// the same layout [`Self::session`] reads, and no others.
    pub fn link(&self, id: &str) -> Result<Option<Link>, StoreError> {
        let mut found: Option<(Link, i64)> = None;
        for layout in self.layouts() {
            let sql = match layout {
                Layout::V1 => "SELECT id, parent_id, time_created, directory, time_updated FROM session WHERE id = ?1",
                Layout::V2 => "SELECT id, parent_id, time_created, directory, time_updated FROM session_v2 WHERE id = ?1",
            };
            let row = self
                .connection
                .query_row(sql, params![id], |row| {
                    Ok((
                        Link {
                            id: row.get(0)?,
                            parent_id: row.get(1)?,
                            time_created: row.get(2)?,
                            directory: row.get(3)?,
                        },
                        row.get::<_, i64>(4)?,
                    ))
                })
                .optional()
                .map_err(|error| StoreError::query(layout, error))?;
            // Layouts come newest first: a 1.x row wins only when it was
            // updated later.
            if let Some((link, updated)) = row {
                if found.as_ref().is_none_or(|(_, held)| updated > *held) {
                    found = Some((link, updated));
                }
            }
        }
        Ok(found.map(|(link, _)| link))
    }

    fn session_in(&self, layout: Layout, id: &str) -> Result<Option<Session>, StoreError> {
        let (table, columns) = match layout {
            Layout::V1 => ("session", self.v1),
            Layout::V2 => ("session_v2", self.v2),
        };
        let optional = |present: bool, column: &'static str| if present { column } else { "NULL" };
        let sql = format!(
            "SELECT id, parent_id, {fork}, directory, title, version, {agent}, {revert}, time_created, time_updated, {boundary} FROM {table} WHERE id = ?1",
            fork = optional(columns.fork, "fork_session_id"),
            agent = optional(columns.agent, "agent"),
            revert = optional(columns.revert, "revert"),
            boundary = optional(columns.fork, "fork_boundary"),
        );
        let found = self
            .connection
            .query_row(&sql, params![id], |row| {
                Ok((
                    Session {
                        id: row.get(0)?,
                        layout,
                        parent_id: row.get(1)?,
                        fork_of: row.get(2)?,
                        directory: row.get(3)?,
                        title: row.get(4)?,
                        version: row.get(5)?,
                        agent: row.get(6)?,
                        revert_from: model::revert_from(
                            row.get::<_, Option<String>>(7)?.as_deref(),
                        ),
                        time_created: row.get(8)?,
                        time_updated: row.get(9)?,
                        inherited_through_seq: None,
                    },
                    row.get::<_, Option<String>>(10)?,
                ))
            })
            .optional()
            .map_err(|error| StoreError::query(layout, error))?;
        let Some((mut session, boundary)) = found else {
            return Ok(None);
        };
        if let (Some(source), Some(boundary)) = (&session.fork_of, boundary) {
            session.inherited_through_seq = self.fork_boundary(source, &boundary)?;
        }
        Ok(Some(session))
    }

    /// The last `seq` of a 2.x fork's history that it copied from `source`:
    /// its boundary message's (`through`), or the one before it (`before`).
    fn fork_boundary(&self, source: &str, boundary: &str) -> Result<Option<u64>, StoreError> {
        let Ok(boundary) = serde_json::from_str::<Value>(boundary) else {
            return Ok(None);
        };
        let (Some(kind), Some(message)) = (
            boundary.get("type").and_then(Value::as_str),
            boundary.get("messageID").and_then(Value::as_str),
        ) else {
            return Ok(None);
        };
        let seq: Option<i64> = self
            .connection
            .query_row(
                "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                params![source, message],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::query(Layout::V2, error))?;
        Ok(match (kind, seq) {
            ("through", Some(seq)) if seq >= 0 => Some(seq as u64),
            ("before", Some(seq)) if seq >= 1 => Some(seq as u64 - 1),
            _ => None,
        })
    }

    /// The sessions whose row names `parent` as their parent, oldest first,
    /// from every layout present (a child may not be copied into the 2.x
    /// tables yet when its parent is), each once.
    pub fn children(&self, parent: &str) -> Result<Vec<String>, StoreError> {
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
                .query_map(params![parent, MAX_CHILDREN as i64], |row| {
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
            .take(MAX_CHILDREN)
            .collect())
    }

    /// Every session row's id and start directory, of every layout, least
    /// recently updated first within each layout: what a scan needs to tell
    /// which sessions started where, and nothing else of them.
    pub fn session_directories(&self) -> Result<Vec<(String, String)>, StoreError> {
        let mut found = Vec::new();
        for layout in self.layouts() {
            let sql = match layout {
                Layout::V1 => {
                    "SELECT id, directory FROM session ORDER BY time_updated, id LIMIT ?1"
                }
                Layout::V2 => {
                    "SELECT id, directory FROM session_v2 ORDER BY time_updated, id LIMIT ?1"
                }
            };
            let mut statement = self
                .connection
                .prepare(sql)
                .map_err(|error| StoreError::query(layout, error))?;
            let rows = statement
                .query_map(params![MAX_SESSIONS as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| StoreError::query(layout, error))?;
            for row in rows {
                found.push(row.map_err(|error| StoreError::query(layout, error))?);
            }
        }
        found.truncate(2 * MAX_SESSIONS);
        Ok(found)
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

    /// Where message `id` of `session` is, when it is there.
    fn place_of(&self, session: &Session, id: &str) -> Result<Option<i64>, StoreError> {
        let sql = match session.layout {
            Layout::V1 => "SELECT time_created FROM message WHERE session_id = ?1 AND id = ?2",
            Layout::V2 => {
                "SELECT time_created FROM session_message WHERE session_id = ?1 AND id = ?2"
            }
        };
        self.connection
            .query_row(sql, params![session.id, id], |row| row.get(0))
            .optional()
            .map_err(|error| StoreError::query(session.layout, error))
    }

    /// The messages of `session` from `from`'s message (kept as context) on,
    /// taking whole messages, with their parts, until `limit_bytes` (`None`:
    /// no limit). A first message larger than the limit is not taken: the
    /// window is then empty and limited, and the caller reads again with a
    /// larger limit. No content past the limit is read.
    pub fn read_messages(
        &self,
        session: &Session,
        from: &MessageCursor,
        limit_bytes: Option<u64>,
    ) -> Result<MessageWindow, StoreError> {
        self.in_one_read(|store| store.read_messages_now(session, from, limit_bytes))
    }

    fn read_messages_now(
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
        let mut window = MessageWindow {
            session: session.clone(),
            messages: Vec::new(),
            limited: false,
            bytes: 0,
            reverted: false,
        };
        // A revert point at or before the cursor: nothing after the cursor
        // is the session's for now, and the cursor stays where it is.
        if let (Some(revert), Some((time, id))) = (&session.revert_from, from.place()) {
            if let Some(at) = self.place_of(session, revert)? {
                if (at, revert.as_str()) <= (time, id) {
                    window.reverted = true;
                    return Ok(window);
                }
            }
        }
        let budget = limit_bytes.unwrap_or(u64::MAX);
        let (sql, start) = match layout {
            Layout::V1 => (
                "SELECT id, NULL, NULL, time_created, octet_length(data) FROM message
                 WHERE session_id = ?1 AND (time_created > ?2 OR (time_created = ?2 AND id >= ?3))
                 ORDER BY time_created, id LIMIT ?4",
                None,
            ),
            Layout::V2 => (
                "SELECT id, type, seq, time_created, octet_length(data) FROM session_message
                 WHERE session_id = ?1 AND seq >= ?2
                 ORDER BY seq LIMIT ?3",
                Some(self.start_seq(session, from)?),
            ),
        };
        let (time, id) = from.place().unwrap_or((i64::MIN, ""));
        let mut statement = self
            .connection
            .prepare(sql)
            .map_err(|error| StoreError::query(layout, error))?;
        let limit = (MAX_MESSAGES + 1) as i64;
        let mut rows = match start {
            None => statement.query(params![session.id, time, id, limit]),
            Some(start) => statement.query(params![session.id, start, limit]),
        }
        .map_err(|error| StoreError::query(layout, error))?;
        let mut taken = 0usize;
        // Rows are taken one at a time, sized before their content is read.
        while let Some(row) = rows
            .next()
            .map_err(|error| StoreError::query(layout, error))?
        {
            let row = Row {
                id: row
                    .get(0)
                    .map_err(|error| StoreError::query(layout, error))?,
                kind: row
                    .get(1)
                    .map_err(|error| StoreError::query(layout, error))?,
                seq: row
                    .get::<_, Option<i64>>(2)
                    .map_err(|error| StoreError::query(layout, error))?
                    .map(|seq| seq.max(0) as u64),
                time_created: row
                    .get(3)
                    .map_err(|error| StoreError::query(layout, error))?,
                size: size(
                    row.get(4)
                        .map_err(|error| StoreError::query(layout, error))?,
                ),
            };
            if taken == MAX_MESSAGES {
                window.limited = true;
                break;
            }
            if session.revert_from.as_deref() == Some(row.id.as_str()) {
                window.reverted = true;
                break;
            }
            let wants_parts = match layout {
                Layout::V1 => true,
                Layout::V2 => row.kind.as_deref() == Some("assistant"),
            };
            let part_bytes = if wants_parts {
                self.parts_size(layout, &row.id)?
            } else {
                0
            };
            let bytes = readable(row.size) + part_bytes;
            if window.bytes + bytes > budget {
                window.limited = true;
                break;
            }
            window.bytes += bytes;
            window.messages.push(self.decode(layout, row, wants_parts)?);
            taken += 1;
        }
        Ok(window)
    }

    /// The first `seq` a 2.x read takes: the cursor's message's, or, when
    /// that message is gone, the first after its place.
    fn start_seq(&self, session: &Session, from: &MessageCursor) -> Result<i64, StoreError> {
        let Some((time, id)) = from.place() else {
            return Ok(0);
        };
        let at: Option<i64> = self
            .connection
            .query_row(
                "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                params![session.id, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::query(Layout::V2, error))?;
        Ok(match at {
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
        })
    }

    /// The bytes the reader would read of a message's parts, from their
    /// sizes alone.
    fn parts_size(&self, layout: Layout, message_id: &str) -> Result<u64, StoreError> {
        let sql = match layout {
            Layout::V1 => {
                "SELECT coalesce(sum(CASE WHEN octet_length(data) <= ?2 THEN octet_length(data) ELSE 0 END), 0)
                 FROM (SELECT data FROM part WHERE message_id = ?1 ORDER BY id LIMIT ?3)"
            }
            Layout::V2 => {
                if !self.has("session_part") {
                    return Ok(0);
                }
                "SELECT coalesce(sum(CASE WHEN octet_length(data) <= ?2 THEN octet_length(data) ELSE 0 END), 0)
                 FROM (SELECT data FROM session_part WHERE message_id = ?1 ORDER BY ordinal LIMIT ?3)"
            }
        };
        self.connection
            .query_row(
                sql,
                params![message_id, MAX_ROW_BYTES as i64, MAX_PARTS as i64],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map(size)
            .map_err(|error| StoreError::query(layout, error))
    }

    /// A message's parts, in OpenCode's order: each part's JSON, or
    /// `Value::Null` for one too large to read.
    fn parts(&self, layout: Layout, message_id: &str) -> Result<Vec<Value>, StoreError> {
        let sql = match layout {
            Layout::V1 => {
                "SELECT CASE WHEN octet_length(data) <= ?2 THEN data END
                 FROM part WHERE message_id = ?1 ORDER BY id LIMIT ?3"
            }
            Layout::V2 => {
                if !self.has("session_part") {
                    return Ok(Vec::new());
                }
                "SELECT CASE WHEN octet_length(data) <= ?2 THEN data END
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
                |row| row.get::<_, Option<String>>(0),
            )
            .map_err(|error| StoreError::query(layout, error))?;
        let mut parts = Vec::new();
        for row in rows {
            let data = row.map_err(|error| StoreError::query(layout, error))?;
            parts.push(
                data.and_then(|data| serde_json::from_str::<Value>(&data).ok())
                    .unwrap_or(Value::Null),
            );
        }
        Ok(parts)
    }

    /// A message's content, once it is known to fit.
    fn content(&self, layout: Layout, id: &str) -> Result<Option<String>, StoreError> {
        let sql = match layout {
            Layout::V1 => "SELECT data FROM message WHERE id = ?1",
            Layout::V2 => "SELECT data FROM session_message WHERE id = ?1",
        };
        self.connection
            .query_row(sql, params![id], |row| row.get(0))
            .optional()
            .map_err(|error| StoreError::query(layout, error))
    }

    fn decode(&self, layout: Layout, row: Row, wants_parts: bool) -> Result<Message, StoreError> {
        let body = if row.size > MAX_ROW_BYTES {
            Body::Unreadable("oversize-message")
        } else {
            let data = self
                .content(layout, &row.id)?
                .and_then(|data| serde_json::from_str::<Value>(&data).ok());
            match data {
                Some(Value::Object(data)) => {
                    let parts = if wants_parts {
                        self.parts(layout, &row.id)?
                    } else {
                        Vec::new()
                    };
                    match layout {
                        Layout::V1 => model::message_v1(&data, &parts),
                        Layout::V2 => model::message_v2(
                            row.kind.as_deref().unwrap_or_default(),
                            &data,
                            &parts,
                        ),
                    }
                }
                _ => Body::Unreadable("message"),
            }
        };
        Ok(Message {
            id: row.id,
            time_created: row.time_created,
            seq: row.seq,
            body,
        })
    }
}
