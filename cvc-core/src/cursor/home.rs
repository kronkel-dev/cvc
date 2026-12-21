//! Where Cursor and the `grok` CLI keep their agent transcripts and hooks,
//! and the locator's rule that only those transcripts are read.
//!
//! * The `grok` CLI keeps its data in `$GROK_HOME`, else `~/.grok`, and a
//!   conversation's transcript at `agent-host/projects/<slug>/
//!   agent-transcripts/<id>/<id>.jsonl`, with each subagent's copies below
//!   it at `subagents/<child>/<child>.jsonl` and `subagents/<child>.jsonl`.
//!   Its user-scope hooks are `hooks/*.json` there.
//! * Cursor's desktop app keeps the same layout under `~/.cursor/projects`
//!   (unverified: from Cursor's documentation), and its user-scope hooks in
//!   `~/.cursor/hooks.json`.
//!
//! The locator accepts a path only when, resolved, it is one of those
//! transcripts, directly in that layout under one of the two `projects`
//! directories, and a regular file: a path that resolves anywhere else
//! (through a link, or a `projects` that is itself a link) is refused.
//! Nothing else in these directories is opened by the adapter, and nothing
//! is ever written in them except CVC's own hooks file by an install. The
//! CLI's `auth.json`, `trusted_folders.toml`, `config.toml`, its `sessions`
//! directory, and Cursor's `state.vscdb` and `ai-tracking` databases are
//! never opened.
use crate::harness::adapter::HookEnv;
use crate::privacy::is_safe_identifier;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The CLI's transcripts, below its home.
pub const GROK_PROJECTS: [&str; 2] = ["agent-host", "projects"];
/// The desktop app's, below `~/.cursor`.
pub const CURSOR_PROJECTS: &str = "projects";
/// A project's transcripts directory.
pub const TRANSCRIPTS_DIR: &str = "agent-transcripts";
/// A conversation's subagents, below its transcript directory.
pub const SUBAGENTS_DIR: &str = "subagents";
/// The most project directories a search visits, per home.
const MAX_PROJECTS: usize = 10_000;

/// Where the two products keep their data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorHome {
    /// `$GROK_HOME`, else `~/.grok`.
    pub grok: Option<PathBuf>,
    /// `~/.cursor`.
    pub cursor: Option<PathBuf>,
}

/// What a trusted transcript is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// A conversation's own transcript.
    Conversation,
    /// A subagent's copy, below its parent's directory: the directory form
    /// (`subagents/<child>/<child>.jsonl`, with call ids) or the flat one
    /// (`subagents/<child>.jsonl`, without).
    Subagent { parent: String, flat: bool },
}

/// A transcript the locator accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedTranscript {
    /// Resolved.
    pub path: PathBuf,
    /// The conversation it is of, as its file names it.
    pub conversation: String,
    pub owner: Owner,
}

/// Why a path is not one of Cursor's transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotATranscript;

fn absolute(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let path = PathBuf::from(value.filter(|value| !value.is_empty())?);
    path.is_absolute().then_some(path)
}

impl CursorHome {
    /// The homes `env` names: `GROK_HOME`, else `HOME` (`USERPROFILE` on
    /// Windows) for both. A value that is not an absolute path names none.
    pub fn from_env(env: &dyn HookEnv) -> Self {
        let home = if cfg!(windows) {
            absolute(env.var_os("USERPROFILE")).or_else(|| absolute(env.var_os("HOME")))
        } else {
            absolute(env.var_os("HOME"))
        };
        let grok = absolute(env.var_os("GROK_HOME"))
            .or_else(|| home.as_ref().map(|home| home.join(".grok")));
        Self {
            grok,
            cursor: home.map(|home| home.join(".cursor")),
        }
    }

    pub fn from_process_env() -> Self {
        Self::from_env(&crate::harness::adapter::ProcessEnv)
    }

    /// The `projects` directories that exist, resolved, and are real
    /// directories.
    pub fn projects_dirs(&self) -> Vec<PathBuf> {
        let grok = self
            .grok
            .as_ref()
            .map(|grok| grok.join(GROK_PROJECTS[0]).join(GROK_PROJECTS[1]));
        let cursor = self
            .cursor
            .as_ref()
            .map(|cursor| cursor.join(CURSOR_PROJECTS));
        [grok, cursor]
            .into_iter()
            .flatten()
            .filter(|dir| fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()))
            .filter_map(|dir| fs::canonicalize(dir).ok())
            .collect()
    }

    /// `path`, when it resolves to one of the transcripts of the layout
    /// above, below one of [`Self::projects_dirs`], and is a regular file.
    pub fn trusted(&self, path: &Path) -> Result<TrustedTranscript, NotATranscript> {
        if !path.is_absolute() {
            return Err(NotATranscript);
        }
        let resolved = fs::canonicalize(path).map_err(|_| NotATranscript)?;
        for projects in self.projects_dirs() {
            let Ok(rest) = resolved.strip_prefix(&projects) else {
                continue;
            };
            let parts: Vec<&str> = rest
                .components()
                .map(|component| match component {
                    Component::Normal(part) => part.to_str().unwrap_or(""),
                    _ => "",
                })
                .collect();
            let (conversation, owner): (String, Owner) = match parts.as_slice() {
                [_, TRANSCRIPTS_DIR, id, file] if *file == format!("{id}.jsonl") => {
                    ((*id).to_owned(), Owner::Conversation)
                }
                [_, TRANSCRIPTS_DIR, parent, SUBAGENTS_DIR, child, file]
                    if *file == format!("{child}.jsonl") =>
                {
                    (
                        (*child).to_owned(),
                        Owner::Subagent {
                            parent: (*parent).to_owned(),
                            flat: false,
                        },
                    )
                }
                [_, TRANSCRIPTS_DIR, parent, SUBAGENTS_DIR, file] => {
                    let Some(child) = file.strip_suffix(".jsonl") else {
                        return Err(NotATranscript);
                    };
                    (
                        child.to_owned(),
                        Owner::Subagent {
                            parent: (*parent).to_owned(),
                            flat: true,
                        },
                    )
                }
                _ => return Err(NotATranscript),
            };
            let safe = parts.iter().all(|part| !part.is_empty())
                && is_safe_identifier(&conversation)
                && match &owner {
                    Owner::Subagent { parent, .. } => is_safe_identifier(parent),
                    Owner::Conversation => true,
                };
            if !safe {
                return Err(NotATranscript);
            }
            let metadata = fs::symlink_metadata(&resolved).map_err(|_| NotATranscript)?;
            if !metadata.is_file() {
                return Err(NotATranscript);
            }
            return Ok(TrustedTranscript {
                path: resolved.clone(),
                conversation,
                owner,
            });
        }
        Err(NotATranscript)
    }

    /// The transcript of `conversation`, a root's, in any project of either
    /// home: the most recently written when there are several.
    pub fn find(&self, conversation: &str) -> Option<TrustedTranscript> {
        if !is_safe_identifier(conversation) {
            return None;
        }
        let file = format!("{conversation}.jsonl");
        let mut found: Vec<TrustedTranscript> = Vec::new();
        for projects in self.projects_dirs() {
            let Ok(entries) = fs::read_dir(&projects) else {
                continue;
            };
            for entry in entries.flatten().take(MAX_PROJECTS) {
                let candidate = entry
                    .path()
                    .join(TRANSCRIPTS_DIR)
                    .join(conversation)
                    .join(&file);
                if let Ok(trusted) = self.trusted(&candidate) {
                    if trusted.conversation == conversation && trusted.owner == Owner::Conversation
                    {
                        found.push(trusted);
                    }
                }
            }
        }
        found.into_iter().max_by_key(|found| modified(&found.path))
    }

    /// The directory-form transcript of the subagent `child` of `parent`,
    /// beside `parent`'s own.
    pub fn subagent(&self, parent: &TrustedTranscript, child: &str) -> Option<TrustedTranscript> {
        if !is_safe_identifier(child) || parent.owner != Owner::Conversation {
            return None;
        }
        let path = parent
            .path
            .parent()?
            .join(SUBAGENTS_DIR)
            .join(child)
            .join(format!("{child}.jsonl"));
        self.trusted(&path).ok().filter(|found| {
            found.conversation == child
                && matches!(&found.owner, Owner::Subagent { parent: named, flat: false } if *named == parent.conversation)
        })
    }

    /// Whether the transcript directory of `parent` keeps a copy of the
    /// subagent `child`, in either form (`subagents/<child>/<child>.jsonl`
    /// or `subagents/<child>.jsonl`): the parent's own record of it.
    pub fn keeps_subagent(&self, parent: &TrustedTranscript, child: &str) -> bool {
        if self.subagent(parent, child).is_some() {
            return true;
        }
        let Some(dir) = parent.path.parent() else {
            return false;
        };
        is_safe_identifier(child)
            && self
                .trusted(&dir.join(SUBAGENTS_DIR).join(format!("{child}.jsonl")))
                .is_ok_and(|found| {
                    found.conversation == child
                        && matches!(&found.owner, Owner::Subagent { parent: named, .. } if *named == parent.conversation)
                })
    }

    /// The CLI's user-scope hooks directory.
    pub fn grok_hooks_dir(&self) -> Option<PathBuf> {
        self.grok.as_ref().map(|grok| grok.join("hooks"))
    }
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(temp: &Path) -> CursorHome {
        CursorHome {
            grok: Some(temp.join(".grok")),
            cursor: Some(temp.join(".cursor")),
        }
    }

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    }

    #[test]
    fn only_the_transcript_layout_is_trusted() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = home(temp.path());
        let root = temp
            .path()
            .join(".grok/agent-host/projects/p/agent-transcripts");
        let own = root.join("c1/c1.jsonl");
        let child = root.join("c1/subagents/k1/k1.jsonl");
        let flat = root.join("c1/subagents/k1.jsonl");
        let other = root.join("c1/notes.jsonl");
        let desktop = temp
            .path()
            .join(".cursor/projects/q/agent-transcripts/d1/d1.jsonl");
        let credentials = temp.path().join(".grok/auth.json");
        for path in [&own, &child, &flat, &other, &desktop, &credentials] {
            write(path);
        }
        assert_eq!(home.trusted(&own).unwrap().owner, Owner::Conversation);
        assert_eq!(
            home.trusted(&child).unwrap().owner,
            Owner::Subagent {
                parent: "c1".to_owned(),
                flat: false
            }
        );
        assert_eq!(
            home.trusted(&flat).unwrap().owner,
            Owner::Subagent {
                parent: "c1".to_owned(),
                flat: true
            }
        );
        assert_eq!(home.trusted(&desktop).unwrap().conversation, "d1");
        assert!(home.trusted(&other).is_err());
        assert!(home.trusted(&credentials).is_err());
        assert!(home.trusted(Path::new("relative/c1.jsonl")).is_err());
        let found = home.find("c1").unwrap();
        assert_eq!(found.path, fs::canonicalize(&own).unwrap());
        assert_eq!(home.subagent(&found, "k1").unwrap().conversation, "k1");
        assert!(home.keeps_subagent(&found, "k1"));
        assert!(!home.keeps_subagent(&found, "k2"));
        assert!(home.find("missing").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_layout_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = home(temp.path());
        let elsewhere = temp.path().join("elsewhere/c2.jsonl");
        write(&elsewhere);
        let link = temp
            .path()
            .join(".grok/agent-host/projects/p/agent-transcripts/c2/c2.jsonl");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert!(home.trusted(&link).is_err());
    }
}
