//! Installing CVC's Antigravity hook, the way Antigravity documents hooks:
//! a named hook in a `hooks.json` file, for the project
//! (`<root>/.agents/hooks.json` in every checkout of the repository) or for
//! the user (`~/.gemini/config/hooks.json`).
//!
//! Antigravity loads a session's project hooks from its own workspace root
//! only: a session started in a linked worktree does not load the main
//! checkout's file. So a project install writes every checkout's own file,
//! and Git's `post-checkout` hook gives a worktree created later the same
//! file.
//!
//! The file maps a hook's name to events. CVC's hook is the one named
//! `cvc`, and it is CVC's only while it is exactly what CVC writes: one
//! `Stop` handler running `<absolute cvc> ingest antigravity --hook`, with an
//! optional `enabled` flag the person may have set. A `cvc` hook of any
//! other shape is the person's: an install refuses to replace it and an
//! uninstall leaves it.
//!
//! Only `hooks.json` is ever written. Antigravity runs a project's hooks
//! only in a workspace the person trusts, and records that trust in its own
//! settings, which CVC never opens: CVC never marks a workspace trusted and
//! never changes Antigravity's sandbox, permission or trust settings.
use crate::claude_code::settings::{
    binary_problem, ensure_exclude_entry, git_ignores, shell_quote,
};
use crate::codex::ordered_json::{self, Json};
use crate::repository::RepositoryLayout;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// What identifies CVC's command.
pub const HOOK_SIGNATURE: &str = "ingest antigravity --hook";
/// CVC's hook's name in the file.
pub const HOOK_NAME: &str = "cvc";
/// The project hooks file, from a checkout's root.
pub const PROJECT_HOOKS_RELATIVE_PATH: &str = ".agents/hooks.json";
const EXCLUDE_LINE: &str = "/.agents/hooks.json";
const EXCLUDE_COMMENT: &str = "# CVC: machine-specific Antigravity hook path, never committed";
/// The event CVC's hook runs on.
pub const HOOK_EVENT: &str = "Stop";
/// How long Antigravity gives the hook, in seconds. The hook only starts
/// the ingest and returns; Antigravity waits for it, so the bound is short.
pub const HOOK_TIMEOUT_SECS: u64 = 10;

/// A hooks file and the directory it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksFile {
    pub dir: PathBuf,
    pub path: PathBuf,
}

/// What an install did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    AlreadyPresent,
}

/// The shell command CVC's hook runs.
pub fn hook_command(binary: &Path) -> Result<String> {
    if let Some(problem) = binary_problem(binary) {
        bail!("hook binary {problem}");
    }
    let text = binary
        .to_str()
        .ok_or_else(|| anyhow!("hook binary path is not valid UTF-8"))?;
    Ok(format!("{} {HOOK_SIGNATURE}", shell_quote(text)))
}

/// The commands of the `cvc` binaries `binaries` names, as CVC's hook
/// runs them: the only commands an install, an uninstall or a check takes
/// for CVC's.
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

/// Whether `command` is CVC's: one of the `known` commands
/// ([`known_commands`]), each one shell-quoted absolute path of a `cvc`, a
/// space and `ingest antigravity --hook`. Any other command, another
/// binary's included, is the person's.
pub fn is_cvc_command(command: &str, known: &[String]) -> bool {
    is_command_shape(command) && known.iter().any(|known| known == command)
}

fn is_command_shape(command: &str) -> bool {
    let Some(word) = command.strip_suffix(&format!(" {HOOK_SIGNATURE}")) else {
        return false;
    };
    let path = if cfg!(windows) {
        word.strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .filter(|path| !path.contains('"'))
            .map(str::to_owned)
    } else {
        word.strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .and_then(|inner| {
                let unquoted = inner.replace("'\\''", "\u{0}");
                (!unquoted.contains('\'')).then(|| unquoted.replace('\u{0}', "'"))
            })
    };
    path.is_some_and(|path| Path::new(&path).is_absolute())
}

/// The project hooks file of the checkout at `root`.
pub fn checkout_file(root: &Path) -> HooksFile {
    HooksFile {
        dir: root.join(".agents"),
        path: root.join(PROJECT_HOOKS_RELATIVE_PATH),
    }
}

/// The user's hooks file, in `config_dir` (`~/.gemini/config`).
pub fn user_file(config_dir: &Path) -> HooksFile {
    HooksFile {
        dir: config_dir.to_path_buf(),
        path: config_dir.join(super::home::HOOKS_FILE),
    }
}

/// Whether `dir` may hold the hooks file: a real directory, or nothing yet.
fn check_dir(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing to write through symlinked {}", dir.display())
        }
        Ok(metadata) if !metadata.is_dir() => bail!("{} is not a directory", dir.display()),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("failed to inspect {}", dir.display())),
    }
}

/// Whether Git tracks the project hooks file in the checkout at `root`.
fn tracked_in(root: &Path) -> Result<bool> {
    let repository = git2::Repository::open(root)
        .with_context(|| format!("failed to open the checkout at {}", root.display()))?;
    let index = repository.index().context("failed to read the Git index")?;
    Ok(index
        .get_path(Path::new(PROJECT_HOOKS_RELATIVE_PATH), 0)
        .is_some())
}

/// Why a checkout gets no project hooks file.
#[derive(Debug, thiserror::Error)]
pub enum CreateRefused {
    #[error("Git tracks {PROJECT_HOOKS_RELATIVE_PATH} in this worktree")]
    Tracked,
    #[error("{PROJECT_HOOKS_RELATIVE_PATH} already exists in this worktree")]
    Exists,
    #[error("Git does not ignore {PROJECT_HOOKS_RELATIVE_PATH} in this worktree (a .gitignore rule overrides CVC's info/exclude entry)")]
    NotIgnored,
    #[error("Git could not say whether it ignores {PROJECT_HOOKS_RELATIVE_PATH} in this worktree")]
    IgnoreUnknown,
}

/// Prepares the project scope for the checkouts at `roots`: refuses a hooks
/// file Git tracks in any of them, adds it to the shared `info/exclude`, and
/// says for each root why it must be skipped, if it must (Git does not say
/// it ignores the file there). The file holds the absolute path of `cvc`, so
/// it is never written where a commit could carry it.
pub fn prepare_project(
    layout: &RepositoryLayout,
    roots: &[PathBuf],
) -> Result<Vec<Option<CreateRefused>>> {
    for root in roots {
        if tracked_in(root)? {
            bail!(
                "refusing to install: Git tracks {PROJECT_HOOKS_RELATIVE_PATH} in {}, and CVC's hook holds a machine-specific path that must not be committed; use `--scope user`",
                root.display()
            );
        }
    }
    ensure_exclude_entry(layout, EXCLUDE_LINE, EXCLUDE_COMMENT)?;
    Ok(roots
        .iter()
        .map(
            |root| match git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
                Some(true) => None,
                Some(false) => Some(CreateRefused::NotIgnored),
                None => Some(CreateRefused::IgnoreUnknown),
            },
        )
        .collect())
}

/// Writes CVC's hook into the project hooks file of the new worktree
/// `layout` is in, for Git's `post-checkout` hook: create-only, and only
/// where Git says it ignores the file.
pub fn create_in_worktree(layout: &RepositoryLayout, command: &str) -> Result<()> {
    let known = [command.to_owned()];
    let root = layout.worktree_root()?;
    let file = checkout_file(root);
    check_dir(&file.dir)?;
    match fs::symlink_metadata(&file.path) {
        Ok(_) => return Err(CreateRefused::Exists.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", file.path.display()))
        }
    }
    if tracked_in(root)? {
        return Err(CreateRefused::Tracked.into());
    }
    ensure_exclude_entry(layout, EXCLUDE_LINE, EXCLUDE_COMMENT)?;
    match git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
        Some(true) => {}
        Some(false) => return Err(CreateRefused::NotIgnored.into()),
        None => return Err(CreateRefused::IgnoreUnknown.into()),
    }
    install_with(&file, command, &known, true).map(|_| ())
}

/// What [`recheck_after_checkout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    Nothing,
    /// Git tracks the file, which holds CVC's hook: left as it is.
    Tracked,
    /// The file held only CVC's hook and Git would not ignore it: removed.
    RemovedFile {
        ignore_unknown: bool,
    },
    /// CVC's hook was removed and the person's stay.
    RemovedHook {
        ignore_unknown: bool,
    },
    /// Git would not ignore the file and it could not be read.
    Unreadable {
        reason: String,
        ignore_unknown: bool,
    },
}

/// After a branch switch in the checkout at `root`: when its project hooks
/// file holds CVC's hook and Git does not say it ignores the file on the
/// branch now checked out, CVC's hook leaves it (the whole file when it
/// holds nothing else), so that the machine-specific path never stays where
/// a commit could carry it. A file Git tracks is the branch's.
pub fn recheck_after_checkout(root: &Path, known: &[String]) -> Result<Recheck> {
    let file = checkout_file(root);
    if !check_dir(&file.dir)? {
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
    if matches!(&hooks, Ok(hooks) if !holds_cvc_hook(hooks, known)) {
        return Ok(Recheck::Nothing);
    }
    if tracked_in(root)? {
        return Ok(if hooks.is_ok() {
            Recheck::Tracked
        } else {
            Recheck::Nothing
        });
    }
    let ignore_unknown = match git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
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
    strip_cvc_hook(&mut hooks, known);
    if hooks == Json::Object(Vec::new()) {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok(Recheck::RemovedFile { ignore_unknown });
    }
    write_hooks(&file, &hooks)?;
    Ok(Recheck::RemovedHook { ignore_unknown })
}

/// Whether `hook` (the value of a hook's name) is CVC's: an object with
/// exactly one `Stop` handler of CVC's command, and no other key than an
/// `enabled` flag.
fn is_cvc_hook(hook: &Json, known: &[String]) -> bool {
    let Json::Object(fields) = hook else {
        return false;
    };
    let mut stop = None;
    for (key, value) in fields {
        match (key.as_str(), value) {
            ("enabled", Json::Bool(_)) => {}
            (HOOK_EVENT, Json::Array(handlers)) => stop = Some(handlers),
            _ => return false,
        }
    }
    let Some([handler]) = stop.map(Vec::as_slice) else {
        return false;
    };
    let Json::Object(handler) = handler else {
        return false;
    };
    handler.iter().all(|(key, value)| match key.as_str() {
        "type" => value.as_str() == Some("command"),
        "command" => value
            .as_str()
            .is_some_and(|command| is_cvc_command(command, known)),
        "timeout" => value.as_u64().is_some(),
        _ => false,
    }) && handler.iter().any(|(key, _)| key == "command")
}

fn holds_cvc_hook(hooks: &Json, known: &[String]) -> bool {
    hooks
        .get(HOOK_NAME)
        .is_some_and(|hook| is_cvc_hook(hook, known))
}

/// Removes CVC's hook; returns whether it was there.
fn strip_cvc_hook(hooks: &mut Json, known: &[String]) -> bool {
    let Some(fields) = hooks.as_object_mut() else {
        return false;
    };
    let before = fields.len();
    fields.retain(|(key, value)| !(key == HOOK_NAME && is_cvc_hook(value, known)));
    fields.len() < before
}

/// CVC's hook, with `enabled` as the person left it.
fn cvc_hook(command: &str, enabled: Option<bool>) -> Json {
    let mut fields = Vec::new();
    if let Some(enabled) = enabled {
        fields.push(("enabled".to_owned(), Json::Bool(enabled)));
    }
    fields.push((
        HOOK_EVENT.to_owned(),
        Json::Array(vec![Json::Object(vec![
            ("type".to_owned(), Json::String("command".to_owned())),
            ("command".to_owned(), Json::String(command.to_owned())),
            ("timeout".to_owned(), Json::Number(HOOK_TIMEOUT_SECS.into())),
        ])]),
    ));
    Json::Object(fields)
}

/// Writes CVC's hook into `file`, keeping everything else in it. Idempotent.
/// Returns what it did, and whether the hook is turned off (`enabled:
/// false`, which is kept).
pub fn install(file: &HooksFile, command: &str, known: &[String]) -> Result<(Action, bool)> {
    let mut known = known.to_vec();
    if !known.iter().any(|k| k == command) {
        known.push(command.to_owned());
    }
    install_with(file, command, &known, false)
}

fn install_with(
    file: &HooksFile,
    command: &str,
    known: &[String],
    create_only: bool,
) -> Result<(Action, bool)> {
    let dir_exists = check_dir(&file.dir)?;
    let mut hooks = if create_only {
        Json::Object(Vec::new())
    } else {
        read_hooks(&file.path)?
    };
    let refuse = |what: &str| anyhow!("refusing to modify {}: {what}", file.path.display());
    let fields = hooks
        .as_object_mut()
        .ok_or_else(|| refuse("top level is not a JSON object"))?;
    let (action, disabled) = match fields.iter_mut().find(|(key, _)| key == HOOK_NAME) {
        Some((_, existing)) => {
            if !is_cvc_hook(existing, known) {
                return Err(refuse(
                    "it already has a hook named \"cvc\" that cvc did not write; rename or remove it, or use the other scope",
                ));
            }
            let enabled = match existing.get("enabled") {
                Some(Json::Bool(enabled)) => Some(*enabled),
                _ => None,
            };
            let wanted = cvc_hook(command, enabled);
            if *existing == wanted {
                (Action::AlreadyPresent, enabled == Some(false))
            } else {
                *existing = wanted;
                (Action::Updated, enabled == Some(false))
            }
        }
        None => {
            ordered_json::set(fields, HOOK_NAME, cvc_hook(command, None));
            (Action::Created, false)
        }
    };
    if action != Action::AlreadyPresent {
        if !dir_exists {
            fs::create_dir_all(&file.dir)
                .with_context(|| format!("failed to create {}", file.dir.display()))?;
            check_dir(&file.dir)?;
        }
        if create_only {
            let Value::Object(map) = serde_json::to_value(&hooks)? else {
                bail!("CVC's hook did not render as a JSON object");
            };
            crate::claude_code::settings::create_settings(&file.dir, &file.path, &map).map_err(
                |error| {
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
                    {
                        CreateRefused::Exists.into()
                    } else {
                        error
                    }
                },
            )?;
        } else {
            write_hooks(file, &hooks)?;
        }
    }
    Ok((action, disabled))
}

fn read_hooks(path: &Path) -> Result<Json> {
    let Some(text) = crate::claude_code::settings::read_settings_text(path)? else {
        return Ok(Json::Object(Vec::new()));
    };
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
    crate::claude_code::settings::write_settings_rendered(&file.dir, &file.path, &rendered)
}

/// Removes CVC's hook from `file` and nothing else; a file left empty is
/// deleted. Returns whether the hook was removed and whether the file was
/// deleted.
pub fn uninstall(file: &HooksFile, known: &[String]) -> Result<(bool, bool)> {
    if !check_dir(&file.dir)? {
        return Ok((false, false));
    }
    let mut hooks = read_hooks(&file.path)?;
    if !strip_cvc_hook(&mut hooks, known) {
        return Ok((false, false));
    }
    if hooks == Json::Object(Vec::new()) {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok((true, true));
    }
    write_hooks(file, &hooks)?;
    Ok((true, false))
}

/// Whether `file` holds CVC's hook.
pub fn installed(file: &HooksFile, known: &[String]) -> bool {
    read_hooks(&file.path).is_ok_and(|hooks| holds_cvc_hook(&hooks, known))
}

/// Whether `file` holds CVC's hook turned off (`enabled: false`).
pub fn disabled(file: &HooksFile, known: &[String]) -> bool {
    read_hooks(&file.path).is_ok_and(|hooks| {
        hooks
            .get(HOOK_NAME)
            .filter(|hook| is_cvc_hook(hook, known))
            .and_then(|hook| hook.get("enabled"))
            == Some(&Json::Bool(false))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(temp: &tempfile::TempDir) -> HooksFile {
        checkout_file(temp.path())
    }

    fn known() -> Vec<String> {
        vec![command(), old_command()]
    }

    fn old_command() -> String {
        let binary = if cfg!(windows) {
            r"C:\old\cvc.exe"
        } else {
            "/old/cvc"
        };
        format!("{} {HOOK_SIGNATURE}", shell_quote(binary))
    }

    fn command() -> String {
        let binary = if cfg!(windows) {
            r"C:\cvc\cvc.exe"
        } else {
            "/bin/cvc"
        };
        format!("{} {HOOK_SIGNATURE}", shell_quote(binary))
    }

    #[test]
    fn install_merges_and_uninstall_leaves_only_what_was_there() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            (Action::Created, false)
        );
        let written: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"cvc": {"Stop": [{"type": "command", "command": command(), "timeout": 10}]}})
        );
        assert!(installed(&file, &known()));
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            (Action::AlreadyPresent, false)
        );
        assert_eq!(uninstall(&file, &known()).unwrap(), (true, true));
        assert!(!file.path.exists());
        assert_eq!(uninstall(&file, &known()).unwrap(), (false, false));

        let own = json!({"notify": {"Stop": [{"type": "command", "command": "notify-send done"}]}});
        fs::write(&file.path, own.to_string()).unwrap();
        install(&file, &command(), &known()).unwrap();
        let merged: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(merged["notify"], own["notify"]);
        assert_eq!(uninstall(&file, &known()).unwrap(), (true, false));
        let left: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(left, own);
    }

    /// A `cvc` hook of any other shape is the person's.
    #[test]
    fn only_cvcs_exact_hook_is_cvcs() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        for own in [
            json!({"cvc": {"Stop": [{"command": "cvc ingest antigravity --hook"}]}}),
            json!({"cvc": {"Stop": [{"command": format!("{}; rm -rf /", command())}]}}),
            json!({"cvc": {"Stop": [{"command": command()}], "PostToolUse": []}}),
            json!({"cvc": {"Stop": [{"command": command()}, {"command": command()}]}}),
            json!({"cvc": "not a hook"}),
            // Another cvc binary than the ones this install knows.
            json!({"cvc": {"Stop": [{"type": "command", "command": format!("{} {HOOK_SIGNATURE}", shell_quote(if cfg!(windows) { r"C:\other\cvc.exe" } else { "/other/cvc" }))}]}}),
        ] {
            fs::write(&file.path, own.to_string()).unwrap();
            assert!(!installed(&file, &known()), "{own}");
            assert_eq!(uninstall(&file, &known()).unwrap(), (false, false), "{own}");
            assert!(install(&file, &command(), &known()).is_err(), "{own}");
            let left: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
            assert_eq!(left, own);
        }
    }

    /// The person's `enabled: false` stays, and is reported.
    #[test]
    fn a_hook_the_person_turned_off_stays_off() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        let off = json!({"cvc": {"enabled": false, "Stop": [{"type": "command", "command": old_command(), "timeout": 30}]}});
        fs::write(&file.path, off.to_string()).unwrap();
        assert!(installed(&file, &known()));
        assert!(disabled(&file, &known()));
        assert_eq!(
            install(&file, &command(), &known()).unwrap(),
            (Action::Updated, true)
        );
        let written: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(written["cvc"]["enabled"], false);
        assert_eq!(written["cvc"]["Stop"][0]["command"], command());
    }

    #[test]
    fn a_hooks_file_git_no_longer_ignores_loses_cvcs_hook() {
        let temp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(temp.path()).unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let file = checkout_file(&root);
        fs::write(root.join(".git/info/exclude"), "/.agents/hooks.json\n").unwrap();
        install(&file, &command(), &known()).unwrap();
        assert_eq!(
            recheck_after_checkout(&root, &known()).unwrap(),
            Recheck::Nothing
        );
        fs::write(root.join(".gitignore"), "!/.agents/hooks.json\n").unwrap();
        assert_eq!(
            recheck_after_checkout(&root, &known()).unwrap(),
            Recheck::RemovedFile {
                ignore_unknown: false
            }
        );
        assert!(!file.path.exists());
        assert!(file.dir.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, temp.path().join(".agents")).unwrap();
        assert!(install(&file(&temp), &command(), &known()).is_err());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
