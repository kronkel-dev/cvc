//! Installing CVC's Cursor (Grok Build) hooks: two files, one per product.
//!
//! * **The desktop app** runs the entries of a `hooks.json`: the project's
//!   `.cursor/hooks.json` (in a workspace it trusts) or the user's
//!   `~/.cursor/hooks.json`. The file is `{"version": 1, "hooks": {"<event>":
//!   [entry, ...]}}`. CVC adds one entry per event it observes,
//!   `{"command": "<absolute cvc> ingest cursor --hook", "timeout": 30}`,
//!   and an entry is CVC's only while it has exactly that shape and runs a
//!   `cvc` this install knows. Cursor refuses a file that mixes its own
//!   entries with Claude Code's matcher groups, so CVC never adds entries to
//!   a file that holds a matcher group.
//! * **The `grok` CLI** runs Cursor's own entries only behind a feature flag
//!   that is off by default, and runs its own hook files always:
//!   `.grok/hooks/*.json` in the project (once the folder is trusted) and
//!   `~/.grok/hooks/*.json`. CVC's is the whole file `cvc.json`, in Claude
//!   Code's matcher-group format, and it is CVC's only while it is exactly
//!   what CVC writes. With the flag on, the CLI runs one of two hooks with
//!   the same command once, and ingest merges the rest by id.
//!
//! Every hook observes only: no permission or before-tool hook, no
//! `failClosed`, and it prints `{}` and never exits 2. CVC never writes the
//! products' trust, permission or sandbox settings (Grok's
//! `trusted_folders.toml`, Cursor's workspace trust).
use crate::claude_code::settings::{
    binary_problem, ensure_exclude_entry, git_ignores, read_settings_text, shell_quote,
    write_settings_rendered,
};
use crate::codex::ordered_json::{self, Json};
use crate::repository::RepositoryLayout;
use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// What identifies CVC's command.
pub const HOOK_SIGNATURE: &str = "ingest cursor --hook";
/// How long each product gives the hook, in seconds. The hook keeps the
/// event and returns; the ingest runs detached.
pub const HOOK_TIMEOUT_SECS: u64 = 30;
/// The desktop app's events CVC observes.
pub const DESKTOP_EVENTS: [&str; 12] = [
    "beforeSubmitPrompt",
    "afterAgentThought",
    "afterAgentResponse",
    "postToolUse",
    "postToolUseFailure",
    "afterShellExecution",
    "afterFileEdit",
    "subagentStart",
    "subagentStop",
    "preCompact",
    "stop",
    "sessionEnd",
];
/// The CLI's events CVC observes.
pub const CLI_EVENTS: [&str; 10] = [
    "UserPromptSubmit",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
    "StopFailure",
    "StopCancelled",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "SessionEnd",
];

/// Which product's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The desktop app's `hooks.json`.
    Desktop,
    /// The `grok` CLI's `cvc.json`.
    Cli,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Desktop, Kind::Cli];

    /// The project file, from a checkout's root.
    pub const fn relative_path(self) -> &'static str {
        match self {
            Kind::Desktop => ".cursor/hooks.json",
            Kind::Cli => ".grok/hooks/cvc.json",
        }
    }

    const fn exclude_line(self) -> &'static str {
        match self {
            Kind::Desktop => "/.cursor/hooks.json",
            Kind::Cli => "/.grok/hooks/cvc.json",
        }
    }

    const fn exclude_comment(self) -> &'static str {
        match self {
            Kind::Desktop => "# CVC: machine-specific Cursor hook path, never committed",
            Kind::Cli => "# CVC: machine-specific grok hook path, never committed",
        }
    }

    /// The product, for people.
    pub const fn product(self) -> &'static str {
        match self {
            Kind::Desktop => "Cursor's desktop app",
            Kind::Cli => "the grok CLI",
        }
    }

    /// The directories CVC creates for the file, from the root: removed
    /// again, when empty, by an uninstall.
    fn dirs(self) -> &'static [&'static str] {
        match self {
            Kind::Desktop => &[".cursor"],
            Kind::Cli => &[".grok", ".grok/hooks"],
        }
    }
}

/// One hooks file and the directory it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksFile {
    pub kind: Kind,
    pub dir: PathBuf,
    pub path: PathBuf,
    /// Every directory on the way to the file that cvc may create, outermost
    /// first (`.grok`, then `.grok/hooks`): each must be a real directory,
    /// never a link, or nothing yet.
    pub components: Vec<PathBuf>,
}

/// The project file of `kind` in the checkout at `root`.
pub fn checkout_file(root: &Path, kind: Kind) -> HooksFile {
    let path = root.join(kind.relative_path());
    HooksFile {
        kind,
        dir: path
            .parent()
            .expect("a relative path with a parent")
            .to_path_buf(),
        path,
        components: kind.dirs().iter().map(|dir| root.join(dir)).collect(),
    }
}

/// The user's file of `kind`: `~/.cursor/hooks.json`, or `cvc.json` in the
/// CLI's hooks directory `grok_hooks`.
pub fn user_file(kind: Kind, cursor_dir: &Path, grok_hooks: &Path) -> HooksFile {
    match kind {
        Kind::Desktop => HooksFile {
            kind,
            dir: cursor_dir.to_path_buf(),
            path: cursor_dir.join("hooks.json"),
            components: vec![cursor_dir.to_path_buf()],
        },
        Kind::Cli => HooksFile {
            kind,
            dir: grok_hooks.to_path_buf(),
            path: grok_hooks.join("cvc.json"),
            components: vec![grok_hooks.to_path_buf()],
        },
    }
}

/// What an install did to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    AlreadyPresent,
}

/// The shell command CVC's hooks run.
pub fn hook_command(binary: &Path) -> Result<String> {
    if let Some(problem) = binary_problem(binary) {
        bail!("hook binary {problem}");
    }
    let text = binary
        .to_str()
        .ok_or_else(|| anyhow!("hook binary path is not valid UTF-8"))?;
    Ok(format!("{} {HOOK_SIGNATURE}", shell_quote(text)))
}

/// The commands of the `cvc` binaries `binaries` names: the only commands
/// an install, an uninstall or a check takes for CVC's.
pub fn known_commands(binaries: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
    let mut known: Vec<String> = Vec::new();
    for binary in binaries {
        if let Ok(command) = hook_command(&binary) {
            if !known.contains(&command) {
                known.push(command);
            }
        }
    }
    known
}

fn is_known(value: &Json, known: &[String]) -> bool {
    value
        .as_str()
        .is_some_and(|command| known.iter().any(|known| known == command))
}

/// Whether `entry` is one of CVC's desktop entries: exactly a known command
/// and a positive timeout.
fn is_cvc_entry(entry: &Json, known: &[String]) -> bool {
    let Json::Object(fields) = entry else {
        return false;
    };
    fields.iter().any(|(key, _)| key == "command")
        && fields.iter().all(|(key, value)| match key.as_str() {
            "command" => is_known(value, known),
            "timeout" => value.as_u64().is_some_and(|timeout| timeout > 0),
            _ => false,
        })
}

fn desktop_entry(command: &str) -> Json {
    Json::Object(vec![
        ("command".to_owned(), Json::String(command.to_owned())),
        ("timeout".to_owned(), Json::Number(HOOK_TIMEOUT_SECS.into())),
    ])
}

/// CVC's whole CLI file.
fn cli_file(command: &str) -> Json {
    let group = Json::Array(vec![Json::Object(vec![(
        "hooks".to_owned(),
        Json::Array(vec![Json::Object(vec![
            ("type".to_owned(), Json::String("command".to_owned())),
            ("command".to_owned(), Json::String(command.to_owned())),
            ("timeout".to_owned(), Json::Number(HOOK_TIMEOUT_SECS.into())),
        ])]),
    )])]);
    Json::Object(vec![(
        "hooks".to_owned(),
        Json::Object(
            CLI_EVENTS
                .iter()
                .map(|event| ((*event).to_owned(), group.clone()))
                .collect(),
        ),
    )])
}

/// Whether `file` is CVC's whole CLI file, for one of the `known` commands.
fn is_cvc_cli_file(file: &Json, known: &[String]) -> bool {
    known.iter().any(|command| *file == cli_file(command))
}

/// Whether `hooks` holds a hook of CVC's.
fn holds_cvc(kind: Kind, hooks: &Json, known: &[String]) -> bool {
    match kind {
        Kind::Cli => is_cvc_cli_file(hooks, known),
        Kind::Desktop => match hooks.get("hooks") {
            Some(Json::Object(events)) => events.iter().any(|(_, entries)| match entries {
                Json::Array(entries) => entries.iter().any(|entry| is_cvc_entry(entry, known)),
                _ => false,
            }),
            _ => false,
        },
    }
}

/// Removes CVC's hooks from `hooks`; returns whether any was there and
/// whether nothing of the person's is left.
fn strip_cvc(kind: Kind, hooks: &mut Json, known: &[String]) -> (bool, bool) {
    match kind {
        Kind::Cli => {
            if is_cvc_cli_file(hooks, known) {
                *hooks = Json::Object(Vec::new());
                (true, true)
            } else {
                (false, false)
            }
        }
        Kind::Desktop => {
            let mut removed = false;
            if let Some(Json::Object(events)) = hooks.get_mut("hooks") {
                for (_, entries) in events.iter_mut() {
                    if let Json::Array(entries) = entries {
                        let before = entries.len();
                        entries.retain(|entry| !is_cvc_entry(entry, known));
                        removed |= entries.len() < before;
                    }
                }
                // An event CVC alone had is dropped with CVC's entry.
                if removed {
                    events.retain(|(_, entries)| entries != &Json::Array(Vec::new()));
                }
            }
            let empty = match hooks {
                Json::Object(fields) => fields.iter().all(|(key, value)| match key.as_str() {
                    "version" => true,
                    "hooks" => value == &Json::Object(Vec::new()),
                    _ => false,
                }),
                _ => false,
            };
            (removed, removed && empty)
        }
    }
}

/// Adds CVC's hooks to `hooks`, keeping everything else.
fn add_cvc(
    kind: Kind,
    hooks: &mut Json,
    command: &str,
    known: &[String],
    path: &Path,
) -> Result<Action> {
    let refuse = |what: &str| anyhow!("refusing to modify {}: {what}", path.display());
    match kind {
        Kind::Cli => {
            let wanted = cli_file(command);
            if *hooks == wanted {
                return Ok(Action::AlreadyPresent);
            }
            if *hooks == Json::Object(Vec::new()) {
                *hooks = wanted;
                return Ok(Action::Created);
            }
            if !is_cvc_cli_file(hooks, known) {
                return Err(refuse(
                    "it is not the hook file cvc writes; rename or remove it, or use the other scope",
                ));
            }
            *hooks = wanted;
            Ok(Action::Updated)
        }
        Kind::Desktop => {
            let fields = hooks
                .as_object_mut()
                .ok_or_else(|| refuse("top level is not a JSON object"))?;
            let version = fields
                .iter()
                .find(|(key, _)| key == "version")
                .map(|(_, version)| version.as_u64());
            match version {
                None => fields.insert(0, ("version".to_owned(), Json::Number(1.into()))),
                Some(Some(1)) => {}
                Some(_) => return Err(refuse("its \"version\" is not 1")),
            }
            let events = ordered_json::entry(fields, "hooks", || Json::Object(Vec::new()))
                .as_object_mut()
                .ok_or_else(|| refuse("\"hooks\" is not a JSON object"))?;
            for (_, entries) in events.iter() {
                let Json::Array(entries) = entries else {
                    return Err(refuse("an event's hooks are not a JSON array"));
                };
                if entries.iter().any(|entry| entry.get("hooks").is_some()) {
                    return Err(refuse(
                        "it holds a Claude Code matcher group, and Cursor refuses a file that mixes those with its own entries",
                    ));
                }
            }
            let wanted = desktop_entry(command);
            let mut created = false;
            let mut changed = false;
            for event in DESKTOP_EVENTS {
                let entries = ordered_json::entry(events, event, || {
                    created = true;
                    Json::Array(Vec::new())
                })
                .as_array_mut()
                .expect("checked above");
                let ours: Vec<&Json> = entries
                    .iter()
                    .filter(|entry| is_cvc_entry(entry, known) || **entry == wanted)
                    .collect();
                if ours.len() == 1 && *ours[0] == wanted {
                    continue;
                }
                if ours.is_empty() {
                    created = true;
                } else {
                    changed = true;
                }
                entries.retain(|entry| !(is_cvc_entry(entry, known) || *entry == wanted));
                entries.push(wanted.clone());
            }
            Ok(if changed {
                Action::Updated
            } else if created {
                Action::Created
            } else {
                Action::AlreadyPresent
            })
        }
    }
}

/// Whether `file`'s directory exists, checking every directory component
/// on the way to it for links: each must be a real directory, or nothing
/// yet (and then neither is anything below it). A link or anything else
/// there is refused, so that nothing cvc reads, writes or removes there
/// lies outside the checkout.
fn check_dirs(file: &HooksFile) -> Result<bool> {
    for dir in &file.components {
        match fs::symlink_metadata(dir) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("refusing to use symlinked {}", dir.display())
            }
            Ok(metadata) if !metadata.is_dir() => bail!("{} is not a directory", dir.display()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to inspect {}", dir.display()))
            }
        }
    }
    Ok(true)
}

fn read_hooks(path: &Path) -> Result<Json> {
    let Some(text) = read_settings_text(path)? else {
        return Ok(Json::Object(Vec::new()));
    };
    if text.trim().is_empty() {
        return Ok(Json::Object(Vec::new()));
    }
    match serde_json::from_str::<Json>(&text) {
        Ok(value @ Json::Object(_)) => Ok(value),
        Ok(_) => bail!(
            "refusing to modify {}: top level is not a JSON object",
            path.display()
        ),
        Err(error) => bail!(
            "refusing to modify {}: not valid JSON ({error})",
            path.display()
        ),
    }
}

fn write_hooks(file: &HooksFile, hooks: &Json) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(hooks)?;
    rendered.push('\n');
    write_settings_rendered(&file.dir, &file.path, &rendered)
}

/// Writes CVC's hooks into `file`, keeping everything else. Idempotent.
pub fn install(file: &HooksFile, command: &str, known: &[String]) -> Result<Action> {
    let mut known = known.to_vec();
    if !known.iter().any(|k| k == command) {
        known.push(command.to_owned());
    }
    let dir_exists = check_dirs(file)?;
    let mut hooks = read_hooks(&file.path)?;
    let action = add_cvc(file.kind, &mut hooks, command, &known, &file.path)?;
    if action != Action::AlreadyPresent {
        if !dir_exists {
            fs::create_dir_all(&file.dir)
                .with_context(|| format!("failed to create {}", file.dir.display()))?;
            check_dirs(file)?;
        }
        write_hooks(file, &hooks)?;
    }
    Ok(action)
}

/// Removes CVC's hooks from `file` and nothing else; a file left with none
/// of the person's hooks is deleted. Returns whether CVC's hooks were there
/// and whether the file was deleted.
pub fn uninstall(file: &HooksFile, known: &[String]) -> Result<(bool, bool)> {
    if !check_dirs(file)? {
        return Ok((false, false));
    }
    let mut hooks = read_hooks(&file.path)?;
    let (removed, empty) = strip_cvc(file.kind, &mut hooks, known);
    if !removed {
        return Ok((false, false));
    }
    if empty {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok((true, true));
    }
    write_hooks(file, &hooks)?;
    Ok((true, false))
}

/// Removes, from the checkout at `root`, the directories CVC creates for
/// `kind`'s file that are left empty.
pub fn remove_empty_dirs(root: &Path, kind: Kind) {
    // Only through real directories, checking every component for links.
    let dirs: Vec<PathBuf> = kind.dirs().iter().map(|dir| root.join(dir)).collect();
    let real = dirs
        .iter()
        .take_while(|dir| {
            fs::symlink_metadata(dir)
                .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        })
        .count();
    for dir in dirs[..real].iter().rev() {
        let _ = fs::remove_dir(dir);
    }
}

/// Whether `file` holds CVC's hooks.
pub fn installed(file: &HooksFile, known: &[String]) -> bool {
    check_dirs(file).unwrap_or(false)
        && read_hooks(&file.path).is_ok_and(|hooks| holds_cvc(file.kind, &hooks, known))
}

/// Whether Git tracks `kind`'s project file in the checkout at `root`.
fn tracked_in(root: &Path, kind: Kind) -> Result<bool> {
    let repository = git2::Repository::open(root)
        .with_context(|| format!("failed to open the checkout at {}", root.display()))?;
    let index = repository.index().context("failed to read the Git index")?;
    Ok(index.get_path(Path::new(kind.relative_path()), 0).is_some())
}

/// Why a checkout gets no project file of a kind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CreateRefused {
    #[error("Git tracks {0} in this worktree")]
    Tracked(&'static str),
    #[error("{0} already exists in this worktree")]
    Exists(&'static str),
    #[error("Git does not ignore {0} in this worktree (a .gitignore rule overrides CVC's info/exclude entry)")]
    NotIgnored(&'static str),
    #[error("Git could not say whether it ignores {0} in this worktree")]
    IgnoreUnknown(&'static str),
}

/// Prepares the project scope for the checkouts at `roots`: adds each file
/// to the shared `info/exclude`, and says for each root and kind why it must
/// be skipped, if it must (Git tracks the file there, or does not say it
/// ignores it). The files hold the absolute path of `cvc`, so they are never
/// written where a commit could carry them.
pub fn prepare_project(
    layout: &RepositoryLayout,
    roots: &[PathBuf],
) -> Result<Vec<[Option<CreateRefused>; 2]>> {
    for kind in Kind::ALL {
        ensure_exclude_entry(layout, kind.exclude_line(), kind.exclude_comment())?;
    }
    roots
        .iter()
        .map(|root| {
            let mut skips: [Option<CreateRefused>; 2] = [None, None];
            for (at, kind) in Kind::ALL.into_iter().enumerate() {
                let path = kind.relative_path();
                skips[at] = if tracked_in(root, kind)? {
                    Some(CreateRefused::Tracked(path))
                } else {
                    match git_ignores(root, path) {
                        Some(true) => None,
                        Some(false) => Some(CreateRefused::NotIgnored(path)),
                        None => Some(CreateRefused::IgnoreUnknown(path)),
                    }
                };
            }
            Ok(skips)
        })
        .collect()
}

/// Writes CVC's hooks of `kind` into the new worktree `layout` is in, for
/// Git's `post-checkout` hook: create-only, and only where Git says it
/// ignores the file.
pub fn create_in_worktree(layout: &RepositoryLayout, kind: Kind, command: &str) -> Result<()> {
    let root = layout.worktree_root()?;
    let file = checkout_file(root, kind);
    let path = kind.relative_path();
    check_dirs(&file)?;
    match fs::symlink_metadata(&file.path) {
        Ok(_) => return Err(CreateRefused::Exists(path).into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", file.path.display()))
        }
    }
    if tracked_in(root, kind)? {
        return Err(CreateRefused::Tracked(path).into());
    }
    ensure_exclude_entry(layout, kind.exclude_line(), kind.exclude_comment())?;
    match git_ignores(root, path) {
        Some(true) => {}
        Some(false) => return Err(CreateRefused::NotIgnored(path).into()),
        None => return Err(CreateRefused::IgnoreUnknown(path).into()),
    }
    let mut hooks = Json::Object(Vec::new());
    add_cvc(kind, &mut hooks, command, &[command.to_owned()], &file.path)?;
    fs::create_dir_all(&file.dir)
        .with_context(|| format!("failed to create {}", file.dir.display()))?;
    check_dirs(&file)?;
    let mut rendered = serde_json::to_string_pretty(&hooks)?;
    rendered.push('\n');
    crate::claude_code::settings::create_file(&file.dir, &file.path, rendered.as_bytes()).map_err(
        |error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
            {
                CreateRefused::Exists(path).into()
            } else {
                error
            }
        },
    )
}

/// What [`recheck_after_checkout`] did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    Nothing,
    /// Git tracks the file, which holds CVC's hooks: left as it is.
    Tracked,
    /// The file held only CVC's hooks and Git would not ignore it: removed.
    RemovedFile {
        ignore_unknown: bool,
    },
    /// CVC's hooks were removed and the person's stay.
    RemovedHooks {
        ignore_unknown: bool,
    },
    /// Git would not ignore the file and it could not be read.
    Unreadable {
        reason: String,
        ignore_unknown: bool,
    },
}

/// After a branch switch in the checkout at `root`: when `kind`'s project
/// file holds CVC's hooks and Git does not say it ignores the file on the
/// branch now checked out, CVC's hooks leave it (the whole file when it
/// holds nothing else), so that the machine-specific path never stays where
/// a commit could carry it. A file Git tracks is the branch's.
pub fn recheck_after_checkout(root: &Path, kind: Kind, known: &[String]) -> Result<Recheck> {
    let file = checkout_file(root, kind);
    if !check_dirs(&file)? {
        return Ok(Recheck::Nothing);
    }
    match fs::symlink_metadata(&file.path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Recheck::Nothing),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", file.path.display()))
        }
    }
    let hooks = read_hooks(&file.path);
    if matches!(&hooks, Ok(hooks) if !holds_cvc(kind, hooks, known)) {
        return Ok(Recheck::Nothing);
    }
    if tracked_in(root, kind)? {
        return Ok(if hooks.is_ok() {
            Recheck::Tracked
        } else {
            Recheck::Nothing
        });
    }
    let ignore_unknown = match git_ignores(root, kind.relative_path()) {
        Some(true) => return Ok(Recheck::Nothing),
        Some(false) => false,
        None => true,
    };
    let mut hooks = match hooks {
        Ok(hooks) => hooks,
        Err(error) => {
            return Ok(Recheck::Unreadable {
                reason: format!("{error:#}"),
                ignore_unknown,
            })
        }
    };
    let (_, empty) = strip_cvc(kind, &mut hooks, known);
    if empty {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok(Recheck::RemovedFile { ignore_unknown });
    }
    write_hooks(&file, &hooks)?;
    Ok(Recheck::RemovedHooks { ignore_unknown })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn command_of(binary: &str) -> String {
        format!("{} {HOOK_SIGNATURE}", shell_quote(binary))
    }

    fn command() -> String {
        command_of(if cfg!(windows) {
            r"C:\cvc\cvc.exe"
        } else {
            "/bin/cvc"
        })
    }

    fn old_command() -> String {
        command_of(if cfg!(windows) {
            r"C:\old\cvc.exe"
        } else {
            "/old/cvc"
        })
    }

    fn known() -> Vec<String> {
        vec![command(), old_command()]
    }

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn the_desktop_file_gets_one_entry_per_event_and_loses_exactly_those() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = checkout_file(temp.path(), Kind::Desktop);
        let own = json!({"version": 1, "hooks": {"stop": [{"command": "notify-send done"}]}});
        fs::create_dir_all(&file.dir).unwrap();
        fs::write(&file.path, own.to_string()).unwrap();
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            Action::Created
        );
        let written = read(&file.path);
        assert_eq!(written["hooks"]["stop"][0], own["hooks"]["stop"][0]);
        assert_eq!(
            written["hooks"]["stop"][1],
            json!({"command": command(), "timeout": 30})
        );
        assert_eq!(written["hooks"].as_object().unwrap().len(), 12);
        assert!(installed(&file, &known()));
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            Action::AlreadyPresent
        );
        assert_eq!(uninstall(&file, &known()).unwrap(), (true, false));
        assert_eq!(read(&file.path), own);
        assert_eq!(uninstall(&file, &known()).unwrap(), (false, false));
        fs::remove_file(&file.path).unwrap();
        install(&file, &command(), &known()).unwrap();
        assert_eq!(uninstall(&file, &known()).unwrap(), (true, true));
        assert!(!file.path.exists());
    }

    #[test]
    fn an_older_cvc_is_replaced_and_another_entry_is_the_persons() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = checkout_file(temp.path(), Kind::Desktop);
        fs::create_dir_all(&file.dir).unwrap();
        let other = command_of(if cfg!(windows) {
            r"C:\other\cvc.exe"
        } else {
            "/other/cvc"
        });
        let before = json!({"version": 1, "hooks": {
            "stop": [{"command": old_command(), "timeout": 30}],
            "sessionEnd": [{"command": other, "timeout": 30}],
            "postToolUse": [{"command": command(), "timeout": 30, "failClosed": true}],
        }});
        fs::write(&file.path, before.to_string()).unwrap();
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            Action::Updated
        );
        let written = read(&file.path);
        assert_eq!(
            written["hooks"]["stop"],
            json!([{"command": command(), "timeout": 30}])
        );
        // Not CVC's: another binary, and an entry of another shape.
        assert_eq!(written["hooks"]["sessionEnd"][0]["command"], other);
        assert_eq!(written["hooks"]["postToolUse"][0]["failClosed"], true);
        uninstall(&file, &known()).unwrap();
        let left = read(&file.path);
        assert_eq!(left["hooks"]["sessionEnd"][0]["command"], other);
        assert!(left["hooks"].get("stop").is_none());
    }

    #[test]
    fn a_desktop_file_with_a_matcher_group_or_another_version_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = checkout_file(temp.path(), Kind::Desktop);
        fs::create_dir_all(&file.dir).unwrap();
        for own in [
            json!({"version": 1, "hooks": {"stop": [{"hooks": [{"type": "command", "command": "x"}]}]}}),
            json!({"version": 2, "hooks": {}}),
            json!({"version": 1, "hooks": []}),
            json!([]),
        ] {
            fs::write(&file.path, own.to_string()).unwrap();
            assert!(install(&file, &command(), &known()).is_err(), "{own}");
            assert_eq!(read(&file.path), own);
        }
    }

    #[test]
    fn the_cli_file_is_cvcs_only_while_it_is_exactly_what_cvc_writes() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = checkout_file(temp.path(), Kind::Cli);
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            Action::Created
        );
        let written = read(&file.path);
        assert_eq!(written["hooks"].as_object().unwrap().len(), 10);
        assert_eq!(
            written["hooks"]["Stop"],
            json!([{"hooks": [{"type": "command", "command": command(), "timeout": 30}]}])
        );
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            Action::AlreadyPresent
        );
        assert_eq!(uninstall(&file, &known()).unwrap(), (true, true));
        remove_empty_dirs(temp.path(), Kind::Cli);
        assert!(!temp.path().join(".grok").exists());

        fs::create_dir_all(&file.dir).unwrap();
        let mut edited = cli_file(&command());
        ordered_json::set(edited.as_object_mut().unwrap(), "extra", Json::Bool(true));
        let text = serde_json::to_string(&edited).unwrap();
        fs::write(&file.path, &text).unwrap();
        assert!(!installed(&file, &known()));
        assert!(install(&file, &command(), &known()).is_err());
        assert_eq!(uninstall(&file, &known()).unwrap(), (false, false));
        assert_eq!(fs::read_to_string(&file.path).unwrap(), text);
    }

    #[test]
    fn a_file_git_no_longer_ignores_loses_cvcs_hooks() {
        let temp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(temp.path()).unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::write(
            root.join(".git/info/exclude"),
            "/.cursor/hooks.json\n/.grok/hooks/cvc.json\n",
        )
        .unwrap();
        for kind in Kind::ALL {
            install(&checkout_file(&root, kind), &command(), &known()).unwrap();
            assert_eq!(
                recheck_after_checkout(&root, kind, &known()).unwrap(),
                Recheck::Nothing
            );
        }
        fs::write(
            root.join(".gitignore"),
            "!/.cursor/hooks.json\n!/.grok/hooks/cvc.json\n",
        )
        .unwrap();
        for kind in Kind::ALL {
            assert_eq!(
                recheck_after_checkout(&root, kind, &known()).unwrap(),
                Recheck::RemovedFile {
                    ignore_unknown: false
                }
            );
            assert!(!checkout_file(&root, kind).path.exists());
        }
    }

    /// A committed `.grok` (or `.cursor`) that is a link, here to a directory
    /// holding CVC's exact file (the user's own `~/.grok`, say): every
    /// directory component is checked for links, so neither the branch-switch
    /// recheck nor an uninstall touches what lies behind it.
    #[cfg(unix)]
    #[test]
    fn a_linked_component_on_the_way_is_never_followed() {
        let temp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(temp.path().join("repo")).unwrap();
        let root = fs::canonicalize(temp.path().join("repo")).unwrap();
        let elsewhere = temp.path().join("user-grok");
        fs::create_dir_all(elsewhere.join("hooks")).unwrap();
        let theirs = serde_json::to_string_pretty(&cli_file(&command())).unwrap();
        fs::write(elsewhere.join("hooks/cvc.json"), &theirs).unwrap();
        let cursor_elsewhere = temp.path().join("user-cursor");
        fs::create_dir_all(&cursor_elsewhere).unwrap();
        let desktop =
            json!({"version": 1, "hooks": {"stop": [{"command": command(), "timeout": 30}]}})
                .to_string();
        fs::write(cursor_elsewhere.join("hooks.json"), &desktop).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(".grok")).unwrap();
        std::os::unix::fs::symlink(&cursor_elsewhere, root.join(".cursor")).unwrap();
        // Git would not ignore the files: the recheck would act on them.
        for kind in Kind::ALL {
            let file = checkout_file(&root, kind);
            assert!(recheck_after_checkout(&root, kind, &known()).is_err());
            assert!(uninstall(&file, &known()).is_err());
            assert!(install(&file, &command(), &known()).is_err());
            assert!(!installed(&file, &known()));
            remove_empty_dirs(&root, kind);
        }
        assert_eq!(
            fs::read_to_string(elsewhere.join("hooks/cvc.json")).unwrap(),
            theirs
        );
        assert_eq!(
            fs::read_to_string(cursor_elsewhere.join("hooks.json")).unwrap(),
            desktop
        );
        assert!(root.join(".grok").is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, temp.path().join(".cursor")).unwrap();
        assert!(install(
            &checkout_file(temp.path(), Kind::Desktop),
            &command(),
            &known()
        )
        .is_err());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
