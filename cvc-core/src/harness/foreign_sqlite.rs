//! Reading another application's SQLite database, read-only.
//!
//! An adapter whose agent keeps an index in SQLite (Codex's `state_5.sqlite`)
//! reads it through [`open_read_only`] and nothing else:
//!
//! * the file must be a regular file, not a link;
//! * it is opened `immutable=1` with `SQLITE_OPEN_READ_ONLY` and `query_only`
//!   on: SQLite then takes no lock, reads no write-ahead log or shared-memory
//!   index, runs no recovery and creates no file beside the database, and no
//!   statement can write.
//!
//! The price is staleness: what the other application has not yet
//! checkpointed from its write-ahead log into the database file is not seen,
//! and a read that races its checkpoint can fail. Callers treat the database
//! as a hint that may be out of date, and any SQLite error as "absent".
//!
//! # Allow-lists
//!
//! A database that holds more than session records (OpenCode's `opencode.db`
//! keeps accounts and credentials beside every session) is opened through
//! [`open_allowing`] with the adapter's [`AllowList`]: the tables and columns
//! it may read and the SQL functions it may call. SQLite asks the connection's
//! authorizer about every table and column a statement would read while it
//! prepares the statement, so a statement that names anything else is refused
//! before it reads a page, and nothing outside the list (a credential table,
//! a column added later) can be selected by any query the adapter writes,
//! `SELECT *` included. Statements other than reads (writes, `ATTACH`,
//! pragmas, schema changes) are refused the same way.
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::Path;

/// What a connection opened with [`open_allowing`] may read. Names are
/// compared exactly, as SQLite reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllowList {
    /// Each table with the columns that may be read from it.
    pub tables: &'static [(&'static str, &'static [&'static str])],
    /// The SQL functions statements may call, in lower case.
    pub functions: &'static [&'static str],
}

impl AllowList {
    /// Whether `column` of `table` may be read. An empty column name is
    /// SQLite's for a read of the table as a whole (`count(*)`).
    pub fn allows_column(&self, table: &str, column: &str) -> bool {
        self.tables.iter().any(|(name, columns)| {
            *name == table && (column.is_empty() || columns.contains(&column))
        })
    }

    /// Whether `function` may be called.
    pub fn allows_function(&self, function: &str) -> bool {
        self.functions
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(function))
    }

    /// What the authorizer answers for `action`: reads of the listed
    /// columns, calls of the listed functions, the `SELECT` itself and read
    /// transactions; nothing else.
    fn authorize(&self, action: &AuthAction<'_>) -> Authorization {
        let allowed = match action {
            AuthAction::Select | AuthAction::Recursive | AuthAction::Transaction { .. } => true,
            AuthAction::Read {
                table_name,
                column_name,
            } => self.allows_column(table_name, column_name),
            AuthAction::Function { function_name } => self.allows_function(function_name),
            _ => false,
        };
        if allowed {
            Authorization::Allow
        } else {
            Authorization::Deny
        }
    }
}

/// `path` opened read-only (see the module docs), or `None` when it is not a
/// regular file or SQLite cannot open it so.
pub fn open_read_only(path: &Path) -> Option<Connection> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let mut uri = url::Url::from_file_path(path).ok()?;
    uri.set_query(Some("immutable=1"));
    let connection = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.pragma_update(None, "query_only", "ON").ok()?;
    Some(connection)
}

/// `path` opened as [`open_read_only`] does, and allowed to read only what
/// `allow` lists (see [Allow-lists](self#allow-lists)).
pub fn open_allowing(path: &Path, allow: &'static AllowList) -> Option<Connection> {
    let connection = open_read_only(path)?;
    connection.authorizer(Some(move |context: AuthContext<'_>| {
        // Only the main database: an attached one is never read.
        if context
            .database_name
            .is_some_and(|database| database != "main")
        {
            return Authorization::Deny;
        }
        allow.authorize(&context.action)
    }));
    Some(connection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;

    /// Every entry of `dir` with the digest of its content.
    fn state(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let digest = fs::read(&path)
                    .map(|bytes| hex::encode(Sha256::digest(bytes)))
                    .unwrap_or_default();
                (path, digest)
            })
            .collect();
        entries.sort();
        entries
    }

    fn count(path: &Path) -> Option<i64> {
        let reader = open_read_only(path)?;
        reader
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .ok()
    }

    /// A database whose second row is only in its write-ahead log.
    fn with_logged_row(dir: &Path) -> (PathBuf, Connection) {
        let path = dir.join("state.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE t(x TEXT); INSERT INTO t VALUES ('a');
                 PRAGMA wal_checkpoint(TRUNCATE); INSERT INTO t VALUES ('b');",
            )
            .unwrap();
        assert!(dir.join("state.sqlite-wal").exists());
        assert!(dir.join("state.sqlite-shm").exists());
        (path, writer)
    }

    #[test]
    fn rollout_path_checks_hold_for_the_index() {
        // With the writer open: the database file alone is read.
        let temp = tempfile::TempDir::new().unwrap();
        let (path, writer) = with_logged_row(temp.path());
        let before = state(temp.path());
        assert_eq!(count(&path), Some(1));
        let reader = open_read_only(&path).unwrap();
        assert!(reader.execute("INSERT INTO t VALUES ('c')", []).is_err());
        drop(reader);
        assert_eq!(state(temp.path()), before, "with the writer open");

        // Left behind by a writer that stopped without a checkpoint, and no
        // writer open: the same.
        let crashed = tempfile::TempDir::new().unwrap();
        for name in ["state.sqlite", "state.sqlite-wal", "state.sqlite-shm"] {
            fs::copy(temp.path().join(name), crashed.path().join(name)).unwrap();
        }
        drop(writer);
        let path = crashed.path().join("state.sqlite");
        let before = state(crashed.path());
        assert_eq!(count(&path), Some(1));
        assert_eq!(state(crashed.path()), before, "after a crash");

        // With the writer closed, its log checkpointed and gone.
        let before = state(temp.path());
        assert_eq!(count(&temp.path().join("state.sqlite")), Some(2));
        assert_eq!(state(temp.path()), before, "with the writer closed");
        assert!(open_read_only(&temp.path().join("absent.sqlite")).is_none());
    }

    static ALLOWED: AllowList = AllowList {
        tables: &[
            ("session", &["id", "title"]),
            ("sqlite_master", &["type", "name"]),
        ],
        functions: &["octet_length", "count"],
    };

    /// A database with a session table and a credential table beside it.
    fn with_credentials(dir: &Path) -> PathBuf {
        let path = dir.join("app.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE session(id TEXT PRIMARY KEY, title TEXT, secret TEXT);
                 CREATE TABLE credential(id TEXT, value TEXT);
                 INSERT INTO session VALUES ('s1', 'one', 'hidden');
                 INSERT INTO credential VALUES ('c1', 'hidden');",
            )
            .unwrap();
        path
    }

    /// A statement that names a table or column outside the allow-list is
    /// refused while it is prepared, before it reads anything; only the
    /// listed columns and functions can be read.
    #[test]
    fn a_query_outside_the_allow_list_is_refused_before_it_reads() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = with_credentials(temp.path());
        let reader = open_allowing(&path, &ALLOWED).unwrap();
        let title: String = reader
            .query_row("SELECT title FROM session WHERE id = 's1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(title, "one");
        let length: i64 = reader
            .query_row("SELECT octet_length(title) FROM session", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(length, 3);
        let count: i64 = reader
            .query_row("SELECT COUNT(*) FROM session", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        for refused in [
            "SELECT value FROM credential",
            "SELECT COUNT(*) FROM credential",
            "SELECT secret FROM session",
            "SELECT * FROM session",
            "SELECT sql FROM sqlite_master",
            "SELECT upper(title) FROM session",
            "SELECT id FROM session WHERE secret = 'hidden'",
            "INSERT INTO session(id) VALUES ('s2')",
            "PRAGMA query_only = OFF",
            "ATTACH DATABASE ':memory:' AS other",
        ] {
            let error = reader.prepare(refused).map(|_| ()).unwrap_err();
            let text = error.to_string();
            assert!(
                text.contains("not authorized") || text.contains("prohibited"),
                "{refused}: {error}"
            );
        }
        // Nothing beside the database was created or changed.
        assert_eq!(
            fs::read_dir(temp.path()).unwrap().count(),
            1,
            "only the database itself"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_opened() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("state.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t(x);")
            .unwrap();
        let link = temp.path().join("link.sqlite");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_read_only(&link).is_none());
    }
}
