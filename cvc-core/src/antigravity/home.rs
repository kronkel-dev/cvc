//! Where Antigravity keeps its conversations, and the locator's rule that
//! only their transcripts are read.
//!
//! Antigravity's surfaces each keep a data directory under `~/.gemini`
//! (`%USERPROFILE%\.gemini` on Windows): `antigravity-cli` (the CLI),
//! `antigravity` (the App) and `antigravity-ide` (the IDE). A conversation's
//! transcript is `<data>/brain/<conversationId>/.system_generated/logs/`
//! `transcript_full.jsonl`, with `transcript.jsonl` beside it. The shared
//! configuration, where the user-scope hooks file is, is `~/.gemini/config`.
//!
//! The locator accepts a path only when, resolved, it is one of those two
//! files of a conversation directly under one of the three `brain`
//! directories: a path that resolves anywhere else (through a link, or a
//! `brain` that is itself a link) is refused. Besides the transcripts, only
//! `conversation_summaries.db` is opened, read-only and through an
//! allow-list ([`super::summaries`]), to tell where a conversation started
//! when a scan looks for this repository's. Nothing is ever written in
//! these directories, and no other file in them (credentials, settings,
//! logs, the conversation databases) is opened.
use super::transcript::Encoding;
use crate::harness::adapter::HookEnv;
use crate::privacy::is_safe_identifier;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The data directories, below `~/.gemini`, in the order they are searched.
pub const DATA_DIRS: [&str; 3] = ["antigravity-cli", "antigravity", "antigravity-ide"];
/// The conversations below a data directory.
pub const BRAIN_DIR: &str = "brain";
/// The shared configuration directory below `~/.gemini`.
pub const CONFIG_DIR: &str = "config";
/// The hooks file in it, and in a project's `.agents`.
pub const HOOKS_FILE: &str = "hooks.json";
/// A transcript, from the conversation's directory.
pub const LOGS_DIR: [&str; 2] = [".system_generated", "logs"];
pub const FULL_TRANSCRIPT: &str = "transcript_full.jsonl";
pub const SHORT_TRANSCRIPT: &str = "transcript.jsonl";
/// The most conversation directories a listing visits, per data directory.
const MAX_CONVERSATIONS: usize = 100_000;

/// `~/.gemini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityHome {
    root: PathBuf,
}

/// A transcript the locator accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedTranscript {
    /// Resolved.
    pub path: PathBuf,
    /// The conversation, as its directory names it.
    pub conversation: String,
    /// The data directory it is in, resolved.
    pub data_dir: PathBuf,
    pub encoding: Encoding,
}

/// Why a path is not one of Antigravity's transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotATranscript;

impl AntigravityHome {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `~/.gemini` for the user `env` names (`HOME`, or `USERPROFILE` on
    /// Windows), when it is an absolute path.
    pub fn from_env(env: &dyn HookEnv) -> Option<Self> {
        let home = if cfg!(windows) {
            env.var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .or_else(|| env.var_os("HOME").filter(|value| !value.is_empty()))
        } else {
            env.var_os("HOME").filter(|value| !value.is_empty())
        };
        let home = PathBuf::from(home?);
        home.is_absolute().then(|| Self::at(home.join(".gemini")))
    }

    pub fn from_process_env() -> Option<Self> {
        Self::from_env(&crate::harness::adapter::ProcessEnv)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The user-scope hooks directory and file.
    pub fn config_dir(&self) -> PathBuf {
        self.root.join(CONFIG_DIR)
    }

    /// Each data directory that exists, resolved, with its `brain`
    /// directory when that is a real directory inside it.
    pub fn data_dirs(&self) -> Vec<(PathBuf, Option<PathBuf>)> {
        DATA_DIRS
            .iter()
            .filter_map(|name| {
                let dir = fs::canonicalize(self.root.join(name)).ok()?;
                if !dir.is_dir() {
                    return None;
                }
                let brain = dir.join(BRAIN_DIR);
                let brain = fs::symlink_metadata(&brain)
                    .ok()
                    .filter(|metadata| metadata.is_dir())
                    .map(|_| brain);
                Some((dir, brain))
            })
            .collect()
    }

    /// Whether `path` resolves inside one of Antigravity's data
    /// directories (where it keeps, among others, the worktrees of
    /// branch-mode subagents).
    pub fn holds(&self, path: &Path) -> bool {
        let Ok(path) = fs::canonicalize(path) else {
            return false;
        };
        self.data_dirs()
            .iter()
            .any(|(data_dir, _)| path.starts_with(data_dir))
    }

    /// `path` as one of Antigravity's transcripts, when it is one.
    pub fn trusted(&self, path: &Path) -> Result<TrustedTranscript, NotATranscript> {
        if !path.is_absolute() {
            return Err(NotATranscript);
        }
        let resolved = fs::canonicalize(path).map_err(|_| NotATranscript)?;
        for (data_dir, brain) in self.data_dirs() {
            let Some(brain) = brain else {
                continue;
            };
            let Ok(rest) = resolved.strip_prefix(&brain) else {
                continue;
            };
            let parts: Vec<&str> = rest
                .components()
                .map(|component| match component {
                    Component::Normal(part) => part.to_str().unwrap_or(""),
                    _ => "",
                })
                .collect();
            let [conversation, generated, logs, file] = parts.as_slice() else {
                return Err(NotATranscript);
            };
            let encoding = match *file {
                FULL_TRANSCRIPT => Encoding::Full,
                SHORT_TRANSCRIPT => Encoding::ArgumentsAsStrings,
                _ => return Err(NotATranscript),
            };
            if [*generated, *logs] != LOGS_DIR || !is_safe_identifier(conversation) {
                return Err(NotATranscript);
            }
            let metadata = fs::symlink_metadata(&resolved).map_err(|_| NotATranscript)?;
            if !metadata.is_file() {
                return Err(NotATranscript);
            }
            return Ok(TrustedTranscript {
                conversation: (*conversation).to_owned(),
                path: resolved,
                data_dir,
                encoding,
            });
        }
        Err(NotATranscript)
    }

    /// The transcript of `conversation` in `data_dir`: the full one, else the
    /// other, when either is there.
    pub fn transcript_in(&self, data_dir: &Path, conversation: &str) -> Option<TrustedTranscript> {
        if !is_safe_identifier(conversation) {
            return None;
        }
        let logs = data_dir
            .join(BRAIN_DIR)
            .join(conversation)
            .join(LOGS_DIR[0])
            .join(LOGS_DIR[1]);
        [FULL_TRANSCRIPT, SHORT_TRANSCRIPT]
            .iter()
            .find_map(|file| self.trusted(&logs.join(file)).ok())
            .filter(|found| found.conversation == conversation)
    }

    /// The transcript of `conversation`, in whichever data directory holds
    /// it. The same conversation can be in more than one (copies from when
    /// the surfaces split): the one written last is taken.
    pub fn find(&self, conversation: &str) -> Option<TrustedTranscript> {
        self.data_dirs()
            .into_iter()
            .filter_map(|(data_dir, _)| self.transcript_in(&data_dir, conversation))
            .max_by_key(|found| modified(&found.path))
    }

    /// The conversations each data directory's `brain` holds, by name,
    /// bounded.
    pub fn conversations(&self) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        for (data_dir, brain) in self.data_dirs() {
            let Some(brain) = brain else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&brain) else {
                continue;
            };
            for entry in entries.flatten().take(MAX_CONVERSATIONS) {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if is_safe_identifier(&name) {
                    found.push((data_dir.clone(), name));
                }
            }
        }
        found
    }
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// The path a `file://` URI names, when it names an absolute local path.
pub fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file:///path`: an empty authority. Any other host is not local.
    let rest = rest.strip_prefix('/').map(|path| format!("/{path}"))?;
    let decoded = percent_decode(&rest)?;
    // `file:///C:/x` on Windows.
    let decoded = match decoded.as_bytes() {
        [b'/', drive, b':', ..] if cfg!(windows) && drive.is_ascii_alphabetic() => {
            decoded[1..].to_owned()
        }
        _ => decoded,
    };
    let path = PathBuf::from(decoded);
    path.is_absolute().then_some(path)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.contains('\0')).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(temp: &Path) -> (AntigravityHome, PathBuf) {
        let home = AntigravityHome::at(temp.join(".gemini"));
        let logs = temp.join(".gemini/antigravity-cli/brain/c-1/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join(FULL_TRANSCRIPT), "{}\n").unwrap();
        (home, logs)
    }

    #[test]
    fn only_a_conversations_transcript_is_trusted() {
        let temp = tempfile::TempDir::new().unwrap();
        let (home, logs) = layout(temp.path());
        let found = home.trusted(&logs.join(FULL_TRANSCRIPT)).unwrap();
        assert_eq!(found.conversation, "c-1");
        assert_eq!(found.encoding, Encoding::Full);
        assert_eq!(home.find("c-1").unwrap().path, found.path);
        fs::write(logs.join("other.jsonl"), "{}\n").unwrap();
        fs::write(temp.path().join(".gemini/antigravity-cli/oauth.json"), "{}").unwrap();
        for refused in [
            logs.join("other.jsonl"),
            temp.path().join(".gemini/antigravity-cli/oauth.json"),
            logs.join("missing.jsonl"),
            PathBuf::from("relative/transcript_full.jsonl"),
        ] {
            assert_eq!(home.trusted(&refused), Err(NotATranscript), "{refused:?}");
        }
        assert_eq!(
            home.conversations(),
            [(
                fs::canonicalize(temp.path().join(".gemini/antigravity-cli")).unwrap(),
                "c-1".to_owned()
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_transcript_linked_from_elsewhere_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let (home, logs) = layout(temp.path());
        let outside = temp.path().join("outside.jsonl");
        fs::write(&outside, "{}\n").unwrap();
        fs::remove_file(logs.join(FULL_TRANSCRIPT)).unwrap();
        std::os::unix::fs::symlink(&outside, logs.join(FULL_TRANSCRIPT)).unwrap();
        assert_eq!(
            home.trusted(&logs.join(FULL_TRANSCRIPT)),
            Err(NotATranscript)
        );
        // A `brain` that is a link to another place is not read.
        let other = temp
            .path()
            .join("elsewhere/brain/c-2/.system_generated/logs");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join(FULL_TRANSCRIPT), "{}\n").unwrap();
        let ide = temp.path().join(".gemini/antigravity-ide");
        fs::create_dir_all(&ide).unwrap();
        std::os::unix::fs::symlink(temp.path().join("elsewhere/brain"), ide.join("brain")).unwrap();
        assert_eq!(
            home.trusted(
                &ide.join("brain/c-2/.system_generated/logs")
                    .join(FULL_TRANSCRIPT)
            ),
            Err(NotATranscript)
        );
        assert!(home.find("c-2").is_none());
    }

    #[test]
    fn file_uris_name_local_paths_only() {
        if cfg!(not(windows)) {
            assert_eq!(
                path_of_uri("file:///repo/with%20space"),
                Some(PathBuf::from("/repo/with space"))
            );
        }
        assert_eq!(path_of_uri("file://host/share/x"), None);
        assert_eq!(path_of_uri("https://example.invalid/x"), None);
        assert_eq!(path_of_uri("file:///a%00b"), None);
        assert_eq!(path_of_uri("file:///a%zz"), None);
    }
}
