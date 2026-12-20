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

    fn read(path: &Path) -> Option<String> {
        let reader = open_read_only(path)?;
        reader
            .query_row("SELECT x FROM t LIMIT 1", [], |row| row.get(0))
            .ok()
    }

    /// With the other application's writer open (its log and shared-memory
    /// index beside the database) and with it closed, a read changes no byte
    /// and creates no file in its directory, and cannot write.
    #[test]
    fn a_read_changes_nothing_beside_the_database() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("state.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; CREATE TABLE t(x TEXT); INSERT INTO t VALUES ('a');
                 PRAGMA wal_checkpoint(TRUNCATE); INSERT INTO t VALUES ('b');",
            )
            .unwrap();
        assert!(temp.path().join("state.sqlite-wal").exists());
        let before = state(temp.path());
        assert_eq!(read(&path).as_deref(), Some("a"));
        let reader = open_read_only(&path).unwrap();
        assert!(reader.execute("INSERT INTO t VALUES ('c')", []).is_err());
        drop(reader);
        assert_eq!(state(temp.path()), before, "with the writer open");

        drop(writer);
        let before = state(temp.path());
        assert!(read(&path).is_some());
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
