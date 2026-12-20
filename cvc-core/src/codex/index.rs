//! Codex's thread index, `$CODEX_HOME/state_5.sqlite`, read-only.
//!
//! The index is where Codex says a thread's rollout is now (an archived
//! thread's file moves) and which thread spawned which
//! (`thread_spawn_edges`). Only these columns are read: `threads.id`,
//! `threads.rollout_path` and `threads.cwd`, and
//! `thread_spawn_edges.parent_thread_id` and `child_thread_id`. Every other
//! table and column (titles, first messages, account fields, sandbox and
//! approval settings) is never selected.
//!
//! The index is optional and may be stale: it is read as Codex last
//! checkpointed it (see [`crate::harness::foreign_sqlite`]), so a thread Codex
//! has only just written may be missing from it. An index that is missing,
//! of another shape or unreadable, or a query that fails for any reason,
//! answers nothing, and the adapter falls back on the session directories
//! and the rollouts themselves.
use super::home::CodexHome;
use crate::harness::foreign_sqlite;
use crate::privacy::is_safe_identifier;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::PathBuf;

/// The most threads one scan lists.
const MAX_THREADS: usize = 100_000;
/// The most children one parent is listed with.
const MAX_CHILDREN: usize = 1_000;

/// An open, read-only index.
pub struct Index {
    connection: Connection,
}

/// A thread as the index lists it for a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedThread {
    pub id: String,
    pub rollout_path: PathBuf,
    pub cwd: PathBuf,
}

impl Index {
    /// The index of `home`, when it can be read.
    pub fn open(home: &CodexHome) -> Option<Self> {
        foreign_sqlite::open_read_only(&home.state_db()).map(|connection| Self { connection })
    }

    /// Where the index says `thread`'s rollout is.
    pub fn rollout_path(&self, thread: &str) -> Option<PathBuf> {
        self.connection
            .query_row(
                "SELECT rollout_path FROM threads WHERE id = ?1",
                params![thread],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// The thread that spawned `child`, as `thread_spawn_edges` records it.
    pub fn spawn_parent(&self, child: &str) -> Option<String> {
        self.connection
            .query_row(
                "SELECT parent_thread_id FROM thread_spawn_edges WHERE child_thread_id = ?1",
                params![child],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .filter(|parent| is_safe_identifier(parent))
    }

    /// The threads `parent` spawned, as `thread_spawn_edges` records them.
    pub fn spawn_children(&self, parent: &str) -> Vec<String> {
        let Ok(mut statement) = self.connection.prepare(
            "SELECT child_thread_id FROM thread_spawn_edges WHERE parent_thread_id = ?1 ORDER BY child_thread_id",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = statement.query_map(params![parent], |row| row.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok)
            .filter(|child| is_safe_identifier(child))
            .take(MAX_CHILDREN)
            .collect()
    }

    /// Every thread the index lists, with its rollout and its start
    /// directory.
    pub fn threads(&self) -> Vec<IndexedThread> {
        let Ok(mut statement) = self
            .connection
            .prepare("SELECT id, rollout_path, cwd FROM threads ORDER BY id")
        else {
            return Vec::new();
        };
        let Ok(rows) = statement.query_map([], |row| {
            Ok(IndexedThread {
                id: row.get(0)?,
                rollout_path: PathBuf::from(row.get::<_, String>(1)?),
                cwd: PathBuf::from(row.get::<_, String>(2)?),
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok)
            .filter(|thread| is_safe_identifier(&thread.id))
            .take(MAX_THREADS)
            .collect()
    }
}

/// Writes a synthetic index of Codex's shape, for tests: the `threads` and
/// `thread_spawn_edges` columns this module reads, and nothing of anyone's.
#[cfg(test)]
pub fn write_test_index(
    home: &CodexHome,
    threads: &[(&str, &std::path::Path, &std::path::Path)],
    edges: &[(&str, &str)],
) {
    let connection = Connection::open(home.state_db()).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, cwd TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL);",
        )
        .unwrap();
    for (id, rollout, cwd) in threads {
        connection
            .execute(
                "INSERT OR REPLACE INTO threads(id, rollout_path, cwd) VALUES (?1, ?2, ?3)",
                params![id, rollout.to_string_lossy(), cwd.to_string_lossy()],
            )
            .unwrap();
    }
    for (parent, child) in edges {
        connection
            .execute(
                "INSERT OR REPLACE INTO thread_spawn_edges VALUES (?1, ?2, 'completed')",
                params![parent, child],
            )
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_index_answers_where_and_who() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = CodexHome::at(temp.path());
        assert!(Index::open(&home).is_none());
        write_test_index(
            &home,
            &[("t1", Path::new("/r/one.jsonl"), Path::new("/w"))],
            &[("t1", "c1"), ("t1", "c2"), ("c1", "g1")],
        );
        let index = Index::open(&home).unwrap();
        assert_eq!(
            index.rollout_path("t1"),
            Some(PathBuf::from("/r/one.jsonl"))
        );
        assert_eq!(index.rollout_path("t2"), None);
        assert_eq!(index.spawn_parent("g1").as_deref(), Some("c1"));
        assert_eq!(index.spawn_parent("t1"), None);
        assert_eq!(index.spawn_children("t1"), ["c1", "c2"]);
        assert_eq!(index.threads().len(), 1);
    }

    #[test]
    fn an_index_of_another_shape_answers_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = CodexHome::at(temp.path());
        Connection::open(home.state_db())
            .unwrap()
            .execute_batch("CREATE TABLE other(x);")
            .unwrap();
        let index = Index::open(&home).unwrap();
        assert_eq!(index.rollout_path("t1"), None);
        assert_eq!(index.spawn_parent("t1"), None);
        assert!(index.spawn_children("t1").is_empty());
        assert!(index.threads().is_empty());
    }
}
