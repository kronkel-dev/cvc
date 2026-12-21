//! Antigravity's subagents: each is a conversation of its own, and the
//! parent's `.system_generated/subagents/<child>.json` names it, with the
//! step of the parent's transcript that started it (`spawnStepIndex`).
//!
//! A child is related to its parent only on two pieces of the parent's own
//! record that agree: that file, and the `invoke_subagent` result at that
//! step of the parent's transcript, which names the same child
//! ([`super::planner::spawns`]). Neither alone relates anything, and the
//! hook payload, which names only the root, never does.
//!
//! The file is read bounded (at most 64 KiB, a regular file not reached
//! through a link), and of it only the child's id, its type and role, the
//! spawning step and its workspaces. A child in `branch` mode works in a
//! worktree Antigravity creates under `<data>/worktrees/<root id>/<branch>`
//! on a new branch of the person's repository: the branch's name goes into
//! the child's title, so that what the subagent worked on can be found.
use super::home::{path_of_uri, TrustedTranscript, LOGS_DIR};
use crate::privacy::is_safe_identifier;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The most of a subagent file read.
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// The most subagent files one conversation's directory is read for.
const MAX_FILES: usize = 1_000;
/// Where Antigravity puts a `branch`-mode subagent's worktree, below its
/// data directory.
const WORKTREES_DIR: &str = "worktrees";

/// A subagent as its parent's subagent file describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub child: String,
    /// The step of the parent's transcript whose result names the child.
    pub spawn_step: u64,
    pub type_name: Option<String>,
    pub role: Option<String>,
    pub workspaces: Vec<PathBuf>,
}

impl Described {
    /// The branch of the worktree Antigravity created for the child, when
    /// it works in one (`branch` mode).
    pub fn branch(&self, data_dir: &Path) -> Option<String> {
        let worktrees = data_dir.join(WORKTREES_DIR);
        self.workspaces.iter().find_map(|workspace| {
            let rest = workspace.strip_prefix(&worktrees).ok()?;
            let mut parts = rest.components();
            let _root = parts.next()?;
            let branch = parts.next()?.as_os_str().to_str()?;
            (parts.next().is_none() && is_plain(branch)).then(|| branch.to_owned())
        })
    }

    /// The title the child's conversation starts from: its role and type,
    /// and the branch of its worktree.
    pub fn title_seed(&self, data_dir: &Path) -> Option<String> {
        let mut title = match (&self.role, &self.type_name) {
            (Some(role), Some(kind)) => format!("{role} ({kind} subagent)"),
            (Some(role), None) => format!("{role} (subagent)"),
            (None, Some(kind)) => format!("{kind} subagent"),
            (None, None) => return None,
        };
        if let Some(branch) = self.branch(data_dir) {
            title.push_str(&format!(" on branch {branch}"));
        }
        Some(super::redact::text(&title).into_owned())
    }
}

/// A name of 1 to 200 bytes of `[A-Za-z0-9._/-]`.
fn is_plain(text: &str) -> bool {
    (1..=200).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

/// The subagents directory of the conversation whose transcript is
/// `transcript`.
fn directory(transcript: &TrustedTranscript) -> PathBuf {
    transcript
        .data_dir
        .join(super::home::BRAIN_DIR)
        .join(&transcript.conversation)
        .join(LOGS_DIR[0])
        .join("subagents")
}

/// The subagents the parent's subagent files describe, by the child's id.
pub fn described(transcript: &TrustedTranscript) -> Vec<Described> {
    let dir = directory(transcript);
    // The directory must be a real one inside the conversation's.
    if !fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_dir()) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut found: Vec<Described> = entries
        .flatten()
        .take(MAX_FILES)
        .filter_map(|entry| {
            let name = entry.file_name();
            let child = name.to_str()?.strip_suffix(".json")?.to_owned();
            if !is_safe_identifier(&child) {
                return None;
            }
            let described = read(&entry.path())?;
            (described.child == child).then_some(described)
        })
        .collect();
    found.sort_by(|a, b| (a.spawn_step, &a.child).cmp(&(b.spawn_step, &b.child)));
    found
}

fn read(path: &Path) -> Option<Described> {
    let file = crate::codex::reader::open_regular(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    let Value::Object(fields) = serde_json::from_slice::<Value>(&bytes).ok()? else {
        return None;
    };
    let child = fields.get("conversationId")?.as_str()?.to_owned();
    let spawn_step = fields.get("spawnStepIndex")?.as_u64()?;
    let descriptor = fields.get("subagentDescriptor");
    let text = |key: &str| {
        descriptor
            .and_then(|descriptor| descriptor.get(key))
            .and_then(Value::as_str)
            .filter(|text| is_plain_label(text))
            .map(str::to_owned)
    };
    let workspaces = fields
        .get("workspaceUris")
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(Value::as_str)
                .filter_map(path_of_uri)
                .collect()
        })
        .unwrap_or_default();
    Some(Described {
        child,
        spawn_step,
        type_name: text("typeName"),
        role: text("role"),
        workspaces,
    })
}

/// A label for a title: 1 to 80 characters, none of them a control.
fn is_plain_label(text: &str) -> bool {
    (1..=80).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antigravity::home::AntigravityHome;

    #[test]
    fn a_subagent_file_is_read_for_its_ids_and_labels_only() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = AntigravityHome::at(temp.path().join(".gemini"));
        let data = temp.path().join(".gemini/antigravity-cli");
        let logs = data.join("brain/p-1/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), "").unwrap();
        let data = fs::canonicalize(&data).unwrap();
        let transcript = home.find("p-1").unwrap();
        let dir = directory(&transcript);
        fs::create_dir_all(&dir).unwrap();
        let worktree = data.join("worktrees/p-1/subagent-Helper-self-0000abcd");
        fs::write(
            dir.join("c-1.json"),
            serde_json::json!({
                "conversationId": "c-1",
                "subagentDescriptor": {"typeName": "self", "role": "Helper"},
                "state": "SUBAGENT_STATE_ALIVE",
                "spawnStepIndex": 2,
                "workspaceUris": [url::Url::from_file_path(&worktree).unwrap().to_string()],
            })
            .to_string(),
        )
        .unwrap();
        // A file whose name and content disagree, and one that is not JSON.
        fs::write(
            dir.join("c-2.json"),
            r#"{"conversationId":"c-3","spawnStepIndex":1}"#,
        )
        .unwrap();
        fs::write(dir.join("c-4.json"), "not json").unwrap();
        let found = described(&transcript);
        assert_eq!(found.len(), 1);
        // A label that holds a credential value loses it.
        let value = ["0f1e2d3c", "-4b5a-", "6978-8796-", "a5b4c3d2e1f0"].concat();
        let labelled = Described {
            role: Some(format!("EXAMPLE_TOKEN={value}")),
            ..found[0].clone()
        };
        let title = labelled.title_seed(&data).unwrap();
        assert!(!title.contains(&value), "{title}");
        assert_eq!(found[0].spawn_step, 2);
        assert_eq!(
            found[0].title_seed(&data).as_deref(),
            Some("Helper (self subagent) on branch subagent-Helper-self-0000abcd")
        );
    }
}
