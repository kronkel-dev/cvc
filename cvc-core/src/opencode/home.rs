//! Where OpenCode keeps its database.
//!
//! OpenCode's data directory is `$XDG_DATA_HOME/opencode`, by default
//! `~/.local/share/opencode` on every operating system
//! (`%USERPROFILE%\.local\share\opencode` on Windows), and every OpenCode
//! surface (the TUI, `opencode run`, the server, the desktop app, the editor
//! extensions) keeps every session of every project in one database there,
//! `opencode.db`, or the file `OPENCODE_DB` names.
//!
//! The locator reads only that database ([`OpenCodeHome::database`]), and
//! only when it is a regular file, not a link, inside a data directory that
//! is not a link itself: a database or data directory that resolves anywhere
//! else is refused. Nothing else in the data directory (`auth.json`, logs,
//! snapshots, tool output) is opened by this module, and nothing is written
//! there: the database is opened read-only, its write-ahead log and
//! shared-memory index read-only too while OpenCode has them, and through a
//! SQLite file layer that never creates or deletes a file
//! ([`crate::harness::foreign_sqlite::open_live_allowing`]).
use crate::harness::adapter::HookEnv;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// The directory under `$XDG_DATA_HOME`.
pub const DATA_DIR: &str = "opencode";
/// The database of OpenCode's stable channel.
pub const DATABASE: &str = "opencode.db";
/// OpenCode's own variable for another database file.
pub const DATABASE_ENV: &str = "OPENCODE_DB";

/// OpenCode's data directory, as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeHome {
    root: PathBuf,
    /// `OPENCODE_DB`, when set.
    database: Option<PathBuf>,
}

/// Why OpenCode's database cannot be read. The messages name no path a
/// record supplied, only the configured ones.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HomeError {
    #[error("cannot tell where OpenCode keeps its data: set XDG_DATA_HOME or HOME")]
    Unknown,
    #[error("OpenCode keeps no database at {0}")]
    Missing(PathBuf),
    #[error("refusing to read {0}: OpenCode's data directory is a link")]
    LinkedHome(PathBuf),
    #[error("refusing to read {0}: it is a link, or not a regular file inside OpenCode's data directory")]
    Outside(PathBuf),
    #[error("OPENCODE_DB names an in-memory database, which cvc cannot read")]
    InMemory,
}

/// A database the locator accepted: its canonical path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDatabase {
    pub path: PathBuf,
}

impl OpenCodeHome {
    /// The data directory at `root`, with the stable channel's database.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            database: None,
        }
    }

    /// The same, with `OPENCODE_DB` set to `database`.
    pub fn with_database(self, database: impl Into<PathBuf>) -> Self {
        Self {
            database: Some(database.into()),
            ..self
        }
    }

    /// The data directory `env` names: `$XDG_DATA_HOME/opencode` when
    /// `XDG_DATA_HOME` is an absolute path, else `.local/share/opencode` in
    /// the user's home (`HOME`, or `USERPROFILE` on Windows), with
    /// `OPENCODE_DB` when it is set.
    pub fn from_env(env: &dyn HookEnv) -> Option<Self> {
        let non_empty = |name: &str| env.var_os(name).filter(|value| !value.is_empty());
        let root = match non_empty("XDG_DATA_HOME").map(PathBuf::from) {
            Some(data) if data.is_absolute() => data.join(DATA_DIR),
            _ => {
                let home = if cfg!(windows) {
                    non_empty("USERPROFILE").or_else(|| non_empty("HOME"))
                } else {
                    non_empty("HOME")
                };
                let home = PathBuf::from(home?);
                if !home.is_absolute() {
                    return None;
                }
                home.join(".local").join("share").join(DATA_DIR)
            }
        };
        let home = Self::at(root);
        Some(match non_empty(DATABASE_ENV) {
            Some(database) => home.with_database(database),
            None => home,
        })
    }

    /// The data directory this process's environment names.
    pub fn from_process_env() -> Option<Self> {
        Self::from_env(&crate::harness::adapter::ProcessEnv)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The database file as configured: `OPENCODE_DB` (absolute, or relative
    /// to the data directory), else `opencode.db`.
    pub fn database_path(&self) -> Result<PathBuf, HomeError> {
        match &self.database {
            Some(database) if database.as_os_str() == ":memory:" => Err(HomeError::InMemory),
            Some(database) if database.is_absolute() => Ok(database.clone()),
            Some(database) => Ok(self.root.join(database)),
            None => Ok(self.root.join(DATABASE)),
        }
    }

    /// The database, once it is known to be OpenCode's own: a regular file,
    /// not a link, inside a data directory that is not a link.
    pub fn database(&self) -> Result<TrustedDatabase, HomeError> {
        let path = self.database_path()?;
        let home = match fs::symlink_metadata(&self.root) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(HomeError::LinkedHome(path))
            }
            Ok(metadata) if metadata.is_dir() => {
                fs::canonicalize(&self.root).map_err(|_| HomeError::Missing(path.clone()))?
            }
            _ => return Err(HomeError::Missing(path)),
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => return Err(HomeError::Missing(path)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(HomeError::Outside(path));
        }
        let resolved = fs::canonicalize(&path).map_err(|_| HomeError::Missing(path.clone()))?;
        if resolved.parent() != Some(home.as_path()) {
            return Err(HomeError::Outside(path));
        }
        Ok(TrustedDatabase { path: resolved })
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
    fn the_data_directory_follows_xdg_then_the_users_home() {
        let (data, user) = if cfg!(windows) {
            (r"C:\d", r"C:\u")
        } else {
            ("/d", "/u")
        };
        let user_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        assert_eq!(
            OpenCodeHome::from_env(&env(&[("XDG_DATA_HOME", data), (user_key, user)])),
            Some(OpenCodeHome::at(Path::new(data).join("opencode")))
        );
        assert_eq!(
            OpenCodeHome::from_env(&env(&[("XDG_DATA_HOME", "relative"), (user_key, user)])),
            Some(OpenCodeHome::at(
                Path::new(user).join(".local/share/opencode")
            ))
        );
        assert_eq!(OpenCodeHome::from_env(&env(&[])), None);
        let with_db =
            OpenCodeHome::from_env(&env(&[(user_key, user), (DATABASE_ENV, "beta.db")])).unwrap();
        assert_eq!(
            with_db.database_path().unwrap(),
            Path::new(user).join(".local/share/opencode/beta.db")
        );
        assert_eq!(
            OpenCodeHome::at(data)
                .with_database(":memory:")
                .database_path(),
            Err(HomeError::InMemory)
        );
    }

    #[test]
    fn only_a_regular_file_inside_the_data_directory_is_read() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("opencode");
        fs::create_dir_all(&root).unwrap();
        let home = OpenCodeHome::at(&root);
        assert!(matches!(home.database(), Err(HomeError::Missing(_))));
        fs::write(root.join(DATABASE), "").unwrap();
        assert_eq!(
            home.database().unwrap().path,
            fs::canonicalize(root.join(DATABASE)).unwrap()
        );
        // A database elsewhere, named by OPENCODE_DB, is refused.
        let elsewhere = temp.path().join("other.db");
        fs::write(&elsewhere, "").unwrap();
        assert!(matches!(
            home.clone().with_database(&elsewhere).database(),
            Err(HomeError::Outside(_))
        ));
        assert!(matches!(
            home.clone().with_database("../other.db").database(),
            Err(HomeError::Outside(_))
        ));
        fs::create_dir_all(root.join("sub")).unwrap();
        assert!(matches!(
            home.clone().with_database("sub").database(),
            Err(HomeError::Outside(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_database_or_data_directory_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let real = temp.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join(DATABASE), "").unwrap();
        let linked = temp.path().join("opencode");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        assert!(matches!(
            OpenCodeHome::at(&linked).database(),
            Err(HomeError::LinkedHome(_))
        ));
        let root = temp.path().join("data/opencode");
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(real.join(DATABASE), root.join(DATABASE)).unwrap();
        assert!(matches!(
            OpenCodeHome::at(&root).database(),
            Err(HomeError::Outside(_))
        ));
    }
}
