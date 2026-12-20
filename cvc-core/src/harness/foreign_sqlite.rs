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
//! A reader that must see what the other application has only just written
//! (OpenCode's database) uses [`open_live_allowing`] instead, which reads its
//! write-ahead log while it has one, still creating and writing nothing.
//!
//! The price of [`open_read_only`] is staleness: what the other application has not yet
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
    restrict(&connection, allow);
    Some(connection)
}

/// Gives `connection` the authorizer of `allow`.
fn restrict(connection: &Connection, allow: &'static AllowList) {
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
}

/// How [`open_live_allowing`] opened a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// With the other application's write-ahead log, read-only: what it has
    /// committed is read, checkpointed or not.
    Live,
    /// The database file alone ([`open_read_only`]).
    Snapshot,
}

/// How long a live read waits for the other application's lock.
const LIVE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

#[cfg(test)]
thread_local! {
    /// Runs between the check for the sidecar files and the live open, so
    /// that a test can remove them there.
    pub(crate) static BEFORE_LIVE_OPEN: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether `path` is a regular file, not a link.
fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// `path` opened read-only with `allow`'s authorizer, reading what the other
/// application has committed to its write-ahead log too, where it can do so
/// without creating or writing any file:
///
/// * when the database's `-wal` and `-shm` files both exist (the application
///   has it open, or left them), it is opened `mode=ro` with
///   `readonly_shm=1`, through a VFS that never creates a file
///   ([`no_create`]). SQLite reads the log and the shared-memory index
///   read-only: it takes shared locks, as any reader does, and writes
///   nothing, not even read marks. A sidecar that disappears before SQLite
///   opens it is not created again: the open fails, and the snapshot is
///   read instead;
/// * otherwise, and whenever the live open fails, it is read as a snapshot
///   ([`open_read_only`], `immutable=1`).
pub fn open_live_allowing(
    path: &Path,
    allow: &'static AllowList,
) -> Option<(Connection, ReadMode)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let sidecar = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    if regular_file(&sidecar("-wal"))
        && regular_file(&sidecar("-shm"))
        && locks_without_files(path)
        && no_create::register()
    {
        #[cfg(test)]
        BEFORE_LIVE_OPEN.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
        if let Some(connection) = open_live(path, allow) {
            return Some((connection, ReadMode::Live));
        }
    }
    let connection = open_allowing(path, allow)?;
    Some((connection, ReadMode::Snapshot))
}

/// Whether SQLite locks a database at `path` with the operating system's
/// locks alone. On macOS SQLite chooses how to lock by file system: on
/// FAT, exFAT and some network file systems it locks with a `.lock` file or
/// directory beside the database, which a live read would create there, so
/// those are read as a snapshot, which takes no lock.
#[cfg(target_os = "macos")]
fn locks_without_files(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `statfs` fills the zeroed struct for the NUL-terminated path,
    // and `f_fstypename` is NUL-terminated within it.
    let fstype = unsafe {
        let mut stat: libc::statfs = std::mem::zeroed();
        if libc::statfs(name.as_ptr(), &mut stat) != 0 {
            return false;
        }
        std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr())
            .to_string_lossy()
            .into_owned()
    };
    plain_locking(&fstype)
}

/// Elsewhere SQLite locks with the operating system's locks alone.
#[cfg(not(target_os = "macos"))]
fn locks_without_files(_path: &Path) -> bool {
    true
}

/// The macOS file systems on which SQLite locks with POSIX locks alone.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plain_locking(fstype: &str) -> bool {
    matches!(fstype, "apfs" | "hfs" | "ufs")
}

/// The live open: `None` when SQLite cannot read the database so, as when
/// a sidecar is gone.
fn open_live(path: &Path, allow: &'static AllowList) -> Option<Connection> {
    let mut uri = url::Url::from_file_path(path).ok()?;
    uri.set_query(Some(&format!(
        "mode=ro&readonly_shm=1&vfs={}",
        no_create::NAME.to_str().ok()?
    )));
    let connection = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.pragma_update(None, "query_only", "ON").ok()?;
    connection.busy_timeout(LIVE_BUSY_TIMEOUT).ok()?;
    restrict(&connection, allow);
    // The log and the shared-memory index are opened by the first read.
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .ok()?;
    Some(connection)
}

/// A SQLite VFS that opens the files of a database (the database itself,
/// its journal and its write-ahead log) read-only and never creates one, and
/// deletes nothing. Every other call goes to the platform's own VFS.
mod no_create {
    use rusqlite::ffi;
    use std::ffi::{c_char, c_int, CStr};
    use std::sync::OnceLock;

    pub(super) const NAME: &CStr = c"cvc-read-only";

    const DATABASE_FILES: c_int = ffi::SQLITE_OPEN_MAIN_DB
        | ffi::SQLITE_OPEN_MAIN_JOURNAL
        | ffi::SQLITE_OPEN_WAL
        | ffi::SQLITE_OPEN_SUPER_JOURNAL;

    unsafe extern "C" fn open(
        vfs: *mut ffi::sqlite3_vfs,
        name: *const c_char,
        file: *mut ffi::sqlite3_file,
        flags: c_int,
        out_flags: *mut c_int,
    ) -> c_int {
        // SAFETY: SQLite calls this with the VFS registered below, whose
        // `pAppData` is the platform's VFS, valid for the process.
        let real = unsafe { (*vfs).pAppData as *mut ffi::sqlite3_vfs };
        let flags = if flags & DATABASE_FILES != 0 {
            (flags & !(ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE))
                | ffi::SQLITE_OPEN_READONLY
        } else {
            flags
        };
        // SAFETY: as above; `file` was sized for the platform's VFS
        // (`szOsFile` is copied from it).
        match unsafe { (*real).xOpen } {
            Some(open) => unsafe { open(real, name, file, flags, out_flags) },
            None => ffi::SQLITE_CANTOPEN,
        }
    }

    unsafe extern "C" fn delete(
        _vfs: *mut ffi::sqlite3_vfs,
        _name: *const c_char,
        _sync_dir: c_int,
    ) -> c_int {
        ffi::SQLITE_IOERR_DELETE
    }

    /// Registers the VFS, once per process; whether it is registered.
    pub(super) fn register() -> bool {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        *REGISTERED.get_or_init(|| {
            // SAFETY: `sqlite3_vfs_find` initialises SQLite and returns the
            // default VFS, which lives for the process; the copy registered
            // here is leaked, so it does too.
            unsafe {
                let real = ffi::sqlite3_vfs_find(std::ptr::null());
                if real.is_null() {
                    return false;
                }
                let mut shim: ffi::sqlite3_vfs = std::ptr::read(real);
                shim.pNext = std::ptr::null_mut();
                shim.zName = NAME.as_ptr();
                shim.pAppData = real.cast();
                shim.xOpen = Some(open);
                shim.xDelete = Some(delete);
                let shim: &'static mut ffi::sqlite3_vfs = Box::leak(Box::new(shim));
                ffi::sqlite3_vfs_register(shim, 0) == ffi::SQLITE_OK
            }
        })
    }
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

    static LIVE: AllowList = AllowList {
        tables: &[("t", &["x"]), ("sqlite_master", &["type", "name"])],
        functions: &["count"],
    };

    fn live_count(path: &Path) -> Option<(i64, ReadMode)> {
        let (reader, mode) = open_live_allowing(path, &LIVE)?;
        let count = reader
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .ok()?;
        Some((count, mode))
    }

    /// The writer the live-read tests run in a process of their own, as
    /// OpenCode is: in one process SQLite shares one shared-memory mapping
    /// between connections, so a reader there would read through the
    /// writer's. Not a test by itself: it does nothing unless a test starts
    /// it. It writes a database whose second row is only in its log, says
    /// `ready`, and waits for its standard input to close; with
    /// `CVC_TEST_WRITER_CRASH` set it then stops without closing the
    /// database, as a crash would.
    #[test]
    #[ignore = "started by the live-read tests in a process of its own"]
    fn writer_process() {
        let Some(dir) = std::env::var_os("CVC_TEST_WRITER_DIR") else {
            return;
        };
        let (_path, writer) = with_logged_row(Path::new(&dir));
        // On a line of its own: libtest has printed the test's name before.
        println!("\ncvc-test-writer-ready");
        use std::io::{BufRead, Write};
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        if std::env::var_os("CVC_TEST_WRITER_CRASH").is_some() {
            std::mem::forget(writer);
            std::process::exit(0);
        }
        drop(writer);
    }

    /// A writer in a process of its own over `dir`, ready.
    #[cfg(unix)]
    struct Writer(std::process::Child);

    #[cfg(unix)]
    impl Writer {
        fn start(dir: &Path, crash: bool) -> Self {
            use std::io::BufRead;
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "harness::foreign_sqlite::tests::writer_process",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("CVC_TEST_WRITER_DIR", dir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            if crash {
                command.env("CVC_TEST_WRITER_CRASH", "1");
            }
            let mut child = command.spawn().unwrap();
            let stdout = child.stdout.take().unwrap();
            let ready = std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .any(|line| line == "cvc-test-writer-ready");
            assert!(ready, "the writer did not start");
            Writer(child)
        }

        /// Closes the writer's input and waits for it to stop.
        fn stop(mut self) {
            drop(self.0.stdin.take());
            self.0.wait().unwrap();
        }
    }

    /// While another process has the database open, a row it has committed
    /// only to its write-ahead log is read, and no file appears or changes,
    /// the shared-memory index included: the reader writes no read marks.
    #[cfg(unix)]
    #[test]
    fn a_live_read_sees_the_log_and_creates_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let writer = Writer::start(temp.path(), false);
        let path = temp.path().join("state.sqlite");
        let before = state(temp.path());
        assert_eq!(before.len(), 3, "the database, its log and its index");
        assert_eq!(live_count(&path), Some((2, ReadMode::Live)));
        assert_eq!(state(temp.path()), before, "byte for byte");
        // The allow-list holds on the live path too.
        let (reader, _) = open_live_allowing(&path, &LIVE).unwrap();
        assert!(reader.prepare("INSERT INTO t VALUES ('c')").is_err());
        drop(reader);
        assert_eq!(state(temp.path()), before);
        writer.stop();
    }

    /// The log and index a crashed writer left, with no writer running, are
    /// read without changing them or creating anything.
    #[cfg(unix)]
    #[test]
    fn a_crashed_writers_log_is_read_and_nothing_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        Writer::start(temp.path(), true).stop();
        let path = temp.path().join("state.sqlite");
        let before = state(temp.path());
        assert_eq!(before.len(), 3, "the crash left the log and the index");
        assert_eq!(live_count(&path), Some((2, ReadMode::Live)));
        assert_eq!(state(temp.path()), before, "byte for byte");
    }

    /// With only one of the log and the index left, the database file alone
    /// is read, and neither file is created or changed.
    #[cfg(unix)]
    #[test]
    fn with_one_sidecar_the_snapshot_is_read_and_nothing_changes() {
        for removed in ["state.sqlite-wal", "state.sqlite-shm"] {
            let temp = tempfile::TempDir::new().unwrap();
            Writer::start(temp.path(), true).stop();
            fs::remove_file(temp.path().join(removed)).unwrap();
            let path = temp.path().join("state.sqlite");
            let before = state(temp.path());
            assert_eq!(before.len(), 2, "{removed}");
            assert_eq!(
                live_count(&path),
                Some((1, ReadMode::Snapshot)),
                "{removed}"
            );
            assert_eq!(state(temp.path()), before, "{removed}");
        }
    }

    /// With no write-ahead log or shared-memory file beside it, the database
    /// is read as a snapshot, and nothing is created.
    #[test]
    fn without_both_sidecars_the_snapshot_is_read_and_nothing_is_created() {
        let temp = tempfile::TempDir::new().unwrap();
        let (path, writer) = with_logged_row(temp.path());
        drop(writer);
        let before = state(temp.path());
        assert_eq!(before.len(), 1, "the closed writer left no sidecar");
        assert_eq!(live_count(&path), Some((2, ReadMode::Snapshot)));
        assert_eq!(state(temp.path()), before);
    }

    /// Sidecars that disappear between the check and the open are never
    /// created again: the read falls back to the snapshot.
    #[cfg(unix)]
    #[test]
    fn sidecars_removed_before_the_open_are_never_created() {
        let temp = tempfile::TempDir::new().unwrap();
        let (path, writer) = with_logged_row(temp.path());
        let wal = temp.path().join("state.sqlite-wal");
        let shm = temp.path().join("state.sqlite-shm");
        let (wal_hook, shm_hook) = (wal.clone(), shm.clone());
        BEFORE_LIVE_OPEN.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(&wal_hook).unwrap();
                fs::remove_file(&shm_hook).unwrap();
            }))
        });
        let read = live_count(&path);
        BEFORE_LIVE_OPEN.with(|hook| *hook.borrow_mut() = None);
        assert!(!wal.exists() && !shm.exists(), "no sidecar was created");
        assert!(
            matches!(read, None | Some((_, ReadMode::Snapshot))),
            "{read:?}"
        );
        drop(writer);
    }

    /// On macOS, only file systems where SQLite locks without a lock file
    /// are read live.
    #[test]
    fn live_reads_only_where_locking_creates_no_file() {
        for fstype in ["apfs", "hfs", "ufs"] {
            assert!(plain_locking(fstype), "{fstype}");
        }
        for fstype in ["msdos", "exfat", "smbfs", "afpfs", "webdav", "nfs", ""] {
            assert!(!plain_locking(fstype), "{fstype}");
        }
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
