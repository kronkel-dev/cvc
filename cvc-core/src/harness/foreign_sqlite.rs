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
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::Path;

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
