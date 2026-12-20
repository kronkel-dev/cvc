//! Reading another application's SQLite database, read-only.
//!
//! An adapter whose agent keeps an index in SQLite (Codex's `state_5.sqlite`)
//! reads it through [`open_read_only`] and nothing else:
//!
//! * the file must be a regular file, not a link;
//! * it is opened with `SQLITE_OPEN_READ_ONLY` through a `mode=ro` URI, with
//!   `query_only` on, so no statement can write;
//! * a database in WAL mode is read with its write-ahead log only when the
//!   log and its shared-memory index already exist beside it. Otherwise it is
//!   opened `immutable=1`, so that SQLite never creates either file in the
//!   other application's directory. (A reader of a WAL database takes its
//!   read lock in the existing shared-memory index, as every SQLite reader
//!   does; that is the one thing a read touches.)
//!
//! A database that cannot be opened this way is reported as absent
//! (`Ok(None)`), never repaired, created or migrated.
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a read waits for the other application's writer.
const BUSY_WAIT: Duration = Duration::from_millis(250);

/// `path` opened read-only (see the module docs), or `None` when it is not a
/// regular file or SQLite cannot open it so.
pub fn open_read_only(path: &Path) -> Option<Connection> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let sibling = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let present = |path: PathBuf| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    let with_log = present(sibling("-wal")) && present(sibling("-shm"));
    let mut uri = url::Url::from_file_path(path).ok()?;
    uri.set_query(Some(if with_log { "mode=ro" } else { "immutable=1" }));
    let connection = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.busy_timeout(BUSY_WAIT).ok()?;
    connection.pragma_update(None, "query_only", "ON").ok()?;
    Some(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_is_read_and_never_written() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("state.sqlite");
        {
            let writer = Connection::open(&path).unwrap();
            writer
                .execute_batch("CREATE TABLE t(x TEXT); INSERT INTO t VALUES ('a');")
                .unwrap();
        }
        let before: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let reader = open_read_only(&path).unwrap();
        let x: String = reader
            .query_row("SELECT x FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(x, "a");
        assert!(reader.execute("INSERT INTO t VALUES ('b')", []).is_err());
        drop(reader);
        let after: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(before, after, "no file was created beside the database");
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
