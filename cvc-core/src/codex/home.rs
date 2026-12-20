//! Where Codex keeps its session records.
//!
//! Codex writes every thread's rollout under `$CODEX_HOME` (default
//! `~/.codex`, `%USERPROFILE%\.codex` on Windows): `sessions/YYYY/MM/DD/` while
//! it is live, `archived_sessions/` once it is archived. The locator reads
//! only Codex's own session records ([`CodexHome::trusted`]). Nothing else
//! under `$CODEX_HOME` is opened by this module, and nothing is written there.
use crate::harness::adapter::HookEnv;
use crate::privacy::is_safe_identifier;
use std::fs;
use std::path::{Path, PathBuf};

/// Codex's own variable for its home directory.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";
/// The live rollouts, by date.
pub const SESSIONS_DIR: &str = "sessions";
/// Archived rollouts.
pub const ARCHIVED_DIR: &str = "archived_sessions";
/// Codex's thread index.
pub const STATE_DB: &str = "state_5.sqlite";
/// The user-scope hooks file.
pub const HOOKS_FILE: &str = "hooks.json";

/// The most directory entries a search for a rollout visits.
const MAX_WALK_ENTRIES: usize = 200_000;

/// `$CODEX_HOME`, as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHome {
    root: PathBuf,
}

/// A rollout the locator accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedRollout {
    pub path: PathBuf,
    /// A `.jsonl.zst` file, which is read through a zstd decoder.
    pub compressed: bool,
}

/// Why a path is not one of Codex's own session records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotASessionRecord;

impl CodexHome {
    /// The home at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The home `env` names: `CODEX_HOME` when it is set to an absolute
    /// path, else `.codex` in the user's home directory (`HOME`, or
    /// `USERPROFILE` on Windows). `None` when neither can be told.
    pub fn from_env(env: &dyn HookEnv) -> Option<Self> {
        if let Some(home) = env.var_os(CODEX_HOME_ENV).filter(|value| !value.is_empty()) {
            let home = PathBuf::from(home);
            return home.is_absolute().then(|| Self::at(home));
        }
        let user_home = if cfg!(windows) {
            env.var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .or_else(|| env.var_os("HOME").filter(|value| !value.is_empty()))
        } else {
            env.var_os("HOME").filter(|value| !value.is_empty())
        };
        let user_home = PathBuf::from(user_home?);
        user_home
            .is_absolute()
            .then(|| Self::at(user_home.join(".codex")))
    }

    /// The home this process's environment names.
    pub fn from_process_env() -> Option<Self> {
        Self::from_env(&crate::harness::adapter::ProcessEnv)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn state_db(&self) -> PathBuf {
        self.root.join(STATE_DB)
    }

    pub fn hooks_file(&self) -> PathBuf {
        self.root.join(HOOKS_FILE)
    }

    /// The directories session records live in, where they exist as Codex's
    /// own: real directories of the resolved home, never links.
    fn record_dirs(&self) -> Vec<PathBuf> {
        let Ok(home) = fs::canonicalize(&self.root) else {
            return Vec::new();
        };
        [SESSIONS_DIR, ARCHIVED_DIR]
            .into_iter()
            .filter_map(|dir| {
                let path = home.join(dir);
                let metadata = fs::symlink_metadata(&path).ok()?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return None;
                }
                let resolved = fs::canonicalize(&path).ok()?;
                resolved.starts_with(&home).then_some(resolved)
            })
            .collect()
    }

    /// `path` as one of Codex's own session records, when it is one.
    pub fn trusted(&self, path: &Path) -> Result<TrustedRollout, NotASessionRecord> {
        if !path.is_absolute() {
            return Err(NotASessionRecord);
        }
        let resolved = fs::canonicalize(path).map_err(|_| NotASessionRecord)?;
        let inside = self
            .record_dirs()
            .iter()
            .any(|dir| resolved != *dir && resolved.starts_with(dir));
        if !inside {
            return Err(NotASessionRecord);
        }
        let compressed = rollout_name(&resolved).ok_or(NotASessionRecord)?;
        let metadata = fs::symlink_metadata(&resolved).map_err(|_| NotASessionRecord)?;
        if !metadata.is_file() {
            return Err(NotASessionRecord);
        }
        Ok(TrustedRollout {
            path: resolved,
            compressed,
        })
    }

    /// The rollout of `thread`, found by its file name
    /// (`rollout-<time>-<thread>.jsonl`, or `.jsonl.zst`), for when Codex's index does not say. A plain file is
    /// preferred to its compressed copy; anything else that is ambiguous (the
    /// thread in two places) gives `None`.
    pub fn find_rollout(&self, thread: &str) -> Option<TrustedRollout> {
        if !is_safe_identifier(thread) {
            return None;
        }
        // Each candidate with whether it is a revert file
        // (`…-<thread>_<rollout id>.jsonl`).
        let mut found: Vec<(PathBuf, bool)> = Vec::new();
        self.walk(&mut |path| {
            if let Some((named, revert)) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(named_thread)
            {
                if named == thread {
                    found.push((path.to_path_buf(), revert.is_some()));
                }
            }
        });
        // A revert file holds the thread's current history: the newest one
        // is the thread's rollout. Without one, the base file.
        let reverts: Vec<&PathBuf> = found
            .iter()
            .filter(|(_, revert)| *revert)
            .map(|(path, _)| path)
            .collect();
        if !reverts.is_empty() {
            let newest = reverts
                .into_iter()
                .max_by_key(|path| (modified(path), is_plain(path), (*path).clone()))?;
            return self.trusted(newest).ok();
        }
        let plain_files: Vec<&PathBuf> = found
            .iter()
            .map(|(path, _)| path)
            .filter(|path| is_plain(path))
            .collect();
        let chosen = match (plain_files.as_slice(), found.as_slice()) {
            ([one], _) => (*one).clone(),
            ([], [(one, _)]) => one.clone(),
            _ => return None,
        };
        self.trusted(&chosen).ok()
    }

    /// Every rollout Codex keeps, for a scan when Codex's index cannot be
    /// read.
    pub fn list_rollouts(&self) -> Vec<TrustedRollout> {
        let mut found = Vec::new();
        self.walk(&mut |path| {
            if let Ok(rollout) = self.trusted(path) {
                found.push(rollout);
            }
        });
        found.sort_by(|a, b| a.path.cmp(&b.path));
        found.dedup();
        found
    }

    /// Calls `visit` with every regular file up to four levels down
    /// (`sessions/YYYY/MM/DD/<file>`), visiting at most [`MAX_WALK_ENTRIES`]
    /// entries.
    fn walk(&self, visit: &mut dyn FnMut(&Path)) {
        let mut budget = MAX_WALK_ENTRIES;
        for dir in self.record_dirs() {
            walk_dir(&dir, 4, &mut budget, visit);
        }
    }
}

fn walk_dir(dir: &Path, depth: usize, budget: &mut usize, visit: &mut dyn FnMut(&Path)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 1 {
            walk_dir(&path, depth - 1, budget, visit);
        } else if kind.is_file() {
            visit(&path);
        }
    }
}

/// The thread a rollout's file name names, and the rollout id of a revert
/// file: `rollout-<local time>-<thread>` or
/// `rollout-<local time>-<thread>_<rollout id>`, with `.jsonl` or
/// `.jsonl.zst`, the time being `YYYY-MM-DDTHH-MM-SS`. Thread ids hold no
/// `_`.
fn named_thread(name: &str) -> Option<(&str, Option<&str>)> {
    let rest = name.strip_prefix("rollout-")?;
    let stem = rest
        .strip_suffix(".jsonl.zst")
        .or_else(|| rest.strip_suffix(".jsonl"))?;
    let time = stem.get(..19)?;
    let looks_like_time = time.bytes().enumerate().all(|(at, byte)| match at {
        4 | 7 | 13 | 16 => byte == b'-',
        10 => byte == b'T',
        _ => byte.is_ascii_digit(),
    });
    let named = stem.get(19..)?.strip_prefix('-')?;
    let (thread, rollout) = match named.split_once('_') {
        Some((thread, rollout)) => (thread, Some(rollout)),
        None => (named, None),
    };
    (looks_like_time && !thread.is_empty() && rollout.is_none_or(|id| !id.is_empty()))
        .then_some((thread, rollout))
}

fn is_plain(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::symlink_metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether `path` is named as a rollout: `Some(compressed)`, or `None`.
fn rollout_name(path: &Path) -> Option<bool> {
    let name = path.file_name()?.to_str()?;
    if !name.starts_with("rollout-") {
        return None;
    }
    if name.ends_with(".jsonl.zst") {
        Some(true)
    } else if name.ends_with(".jsonl") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::OsString;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), OsString::from(value)))
            .collect()
    }

    #[test]
    fn the_home_follows_codex_home_then_the_users_home() {
        let absolute = if cfg!(windows) { r"C:\c" } else { "/c" };
        let user = if cfg!(windows) { r"C:\u" } else { "/u" };
        let user_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        assert_eq!(
            CodexHome::from_env(&env(&[(CODEX_HOME_ENV, absolute), (user_key, user)])),
            Some(CodexHome::at(absolute))
        );
        assert_eq!(
            CodexHome::from_env(&env(&[(user_key, user)])),
            Some(CodexHome::at(Path::new(user).join(".codex")))
        );
        assert_eq!(
            CodexHome::from_env(&env(&[(CODEX_HOME_ENV, "relative"), (user_key, user)])),
            None
        );
        assert_eq!(CodexHome::from_env(&env(&[])), None);
    }

    fn home() -> (tempfile::TempDir, CodexHome) {
        let temp = tempfile::TempDir::new().unwrap();
        let home = CodexHome::at(temp.path().join("codex"));
        fs::create_dir_all(home.root().join("sessions/2026/01/01")).unwrap();
        fs::create_dir_all(home.root().join("archived_sessions")).unwrap();
        (temp, home)
    }

    #[test]
    fn the_locator_reads_only_codexs_own_session_records() {
        let (temp, home) = home();
        let live = home
            .root()
            .join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-t1.jsonl");
        fs::write(&live, "{}\n").unwrap();
        let archived = home
            .root()
            .join("archived_sessions/rollout-2026-01-01T00-00-00-t2.jsonl.zst");
        fs::write(&archived, "").unwrap();
        assert!(!home.trusted(&live).unwrap().compressed);
        assert!(home.trusted(&archived).unwrap().compressed);

        let beside = home.root().join("rollout-2026-01-01T00-00-00-t3.jsonl");
        fs::write(&beside, "{}\n").unwrap();
        let elsewhere = temp.path().join("rollout-2026-01-01T00-00-00-t4.jsonl");
        fs::write(&elsewhere, "{}\n").unwrap();
        let unnamed = home.root().join("sessions/2026/01/01/notes.jsonl");
        fs::write(&unnamed, "{}\n").unwrap();
        for path in [&beside, &elsewhere, &unnamed] {
            assert_eq!(home.trusted(path), Err(NotASessionRecord), "{path:?}");
        }
        let climbing = home
            .root()
            .join("sessions/2026/../../rollout-2026-01-01T00-00-00-t3.jsonl");
        assert_eq!(home.trusted(&climbing), Err(NotASessionRecord));
        assert_eq!(
            home.trusted(Path::new("sessions/rollout-x-t1.jsonl")),
            Err(NotASessionRecord)
        );
        assert_eq!(
            home.trusted(&home.root().join("sessions/2026/01/01/rollout-absent.jsonl")),
            Err(NotASessionRecord)
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_locator_reads_only_codexs_own_session_records_through_links_too() {
        let (temp, home) = home();
        let other = temp.path().join("rollout-2026-01-01T00-00-00-t9.jsonl");
        fs::write(&other, "{}\n").unwrap();
        let link = home
            .root()
            .join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-t9.jsonl");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert_eq!(home.trusted(&link), Err(NotASessionRecord));
        let other_dir = temp.path().join("elsewhere");
        fs::create_dir_all(&other_dir).unwrap();
        fs::write(
            other_dir.join("rollout-2026-01-01T00-00-00-t8.jsonl"),
            "{}\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&other_dir, home.root().join("sessions/2026/02")).unwrap();
        assert_eq!(
            home.trusted(
                &home
                    .root()
                    .join("sessions/2026/02/rollout-2026-01-01T00-00-00-t8.jsonl")
            ),
            Err(NotASessionRecord)
        );
        let inner = home
            .root()
            .join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-t7.jsonl");
        fs::write(&inner, "{}\n").unwrap();
        let alias = home
            .root()
            .join("archived_sessions/rollout-2026-01-01T00-00-00-t7.jsonl");
        std::os::unix::fs::symlink(&inner, &alias).unwrap();
        assert_eq!(
            home.trusted(&alias).unwrap().path,
            fs::canonicalize(&inner).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rollout_path_checks_hold_for_the_session_directories() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = CodexHome::at(temp.path().join("codex"));
        fs::create_dir_all(home.root()).unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("2026/01/01")).unwrap();
        let rollout = elsewhere.join("2026/01/01/rollout-2026-01-01T00-00-00-t1.jsonl");
        fs::write(&rollout, "{}\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.root().join("sessions")).unwrap();
        let named = home
            .root()
            .join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-t1.jsonl");
        assert_eq!(home.trusted(&named), Err(NotASessionRecord));
        assert_eq!(home.trusted(&rollout), Err(NotASessionRecord));
        assert_eq!(home.find_rollout("t1"), None);
        assert!(home.list_rollouts().is_empty());
    }

    #[test]
    fn a_rollout_is_found_by_its_thread_and_a_plain_file_wins() {
        let (_temp, home) = home();
        let day = home.root().join("sessions/2026/01/01");
        fs::write(day.join("rollout-2026-01-01T00-00-00-t1.jsonl.zst"), "").unwrap();
        assert!(home.find_rollout("t1").unwrap().compressed);
        fs::write(day.join("rollout-2026-01-01T00-00-00-t1.jsonl"), "{}\n").unwrap();
        assert!(!home.find_rollout("t1").unwrap().compressed);
        // In two places: not guessed.
        fs::write(
            home.root()
                .join("archived_sessions/rollout-2026-01-01T00-00-00-t1.jsonl"),
            "{}\n",
        )
        .unwrap();
        assert_eq!(home.find_rollout("t1"), None);
        // A thread id is matched whole, and must be an identifier.
        assert_eq!(home.find_rollout("1"), None);
        assert_eq!(
            named_thread("rollout-2026-01-01T00-00-00-a-b.jsonl"),
            Some(("a-b", None))
        );
        assert_eq!(
            named_thread("rollout-2026-01-01T00-00-00-a-b_r1.jsonl.zst"),
            Some(("a-b", Some("r1")))
        );
        assert_eq!(named_thread("rollout-2026-01-01T00-00-00-a_.jsonl"), None);
        assert_eq!(named_thread("rollout-2026-01-01T00-00-00-.jsonl"), None);
        assert_eq!(named_thread("rollout-2026-01-01-00-00-00-a.jsonl"), None);
        assert_eq!(home.find_rollout("../t1"), None);
        assert_eq!(home.list_rollouts().len(), 3);
    }
}
