//! Installing CVC's Codex hooks, the way Codex documents them: entries in a
//! `hooks.json` file, for the project (`.codex/hooks.json` in every checkout
//! of the repository) or for the user (`$CODEX_HOME/hooks.json`). Which file
//! Codex 0.177.4 reads in a linked worktree was seen to differ between live
//! runs: in one it loaded no project hooks there at all, in another it used
//! the main checkout's file and asked for no approval. Writing every
//! checkout's own file covers both.
//!
//! Only `hooks.json` is ever written. Codex runs a hook only once the person
//! has reviewed and approved it in Codex (`/hooks`), and records that
//! approval in its own `config.toml`, which CVC never opens: CVC never
//! approves its own hooks, and never changes Codex's sandbox, approval or
//! trust settings. A project's hooks also load only once the person trusts
//! the project in Codex.
//!
//! The entries observe and never steer: `Stop`, `SubagentStop`,
//! `PostToolUse` for `Bash` and `SessionEnd`, each running
//! `<absolute cvc> ingest codex --hook`, which prints nothing and never exits
//! with status 2.
use super::home::CodexHome;
use super::ordered_json::{self, Json};
use crate::claude_code::settings::{
    binary_problem, ensure_exclude_entry, read_settings, shell_quote,
};
use crate::repository::RepositoryLayout;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// What identifies CVC's entries in a hooks file.
pub const HOOK_SIGNATURE: &str = "ingest codex --hook";
/// The project hooks file, from the main checkout's root.
pub const PROJECT_HOOKS_RELATIVE_PATH: &str = ".codex/hooks.json";
const EXCLUDE_LINE: &str = "/.codex/hooks.json";
/// How long Codex gives each hook, in seconds, above the adapter's budget.
pub const HOOK_TIMEOUT_SECS: u64 = 30;
/// Codex gives `SessionEnd` at most three seconds.
pub const SESSION_END_TIMEOUT_SECS: u64 = 3;
/// The events CVC's hooks run on: `(event, matcher, timeout)`.
pub const HOOK_EVENTS: [(&str, Option<&str>, u64); 4] = [
    // Near-real-time, so that a commit the session's command made is linked
    // from the session's record soon after it is made.
    ("PostToolUse", Some("Bash"), HOOK_TIMEOUT_SECS),
    ("Stop", None, HOOK_TIMEOUT_SECS),
    ("SubagentStop", None, HOOK_TIMEOUT_SECS),
    ("SessionEnd", None, SESSION_END_TIMEOUT_SECS),
];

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

/// The shell command an entry runs.
pub fn hook_command(binary: &Path) -> Result<String> {
    if let Some(problem) = binary_problem(binary) {
        bail!("hook binary {problem}");
    }
    let text = binary
        .to_str()
        .ok_or_else(|| anyhow!("hook binary path is not valid UTF-8"))?;
    Ok(format!("{} {HOOK_SIGNATURE}", shell_quote(text)))
}

/// Whether `command` is exactly an entry of CVC's: one shell-quoted
/// absolute path (single quotes on Unix, double quotes on Windows, as
/// [`hook_command`] writes it), a space and `ingest codex --hook`. An entry
/// that merely mentions the command is the person's, and is left alone.
pub fn is_cvc_command(command: &str) -> bool {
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
                // Inside the quotes, a quote is only ever written as `'\''`.
                let unquoted = inner.replace("'\\''", "\u{0}");
                (!unquoted.contains('\'')).then(|| unquoted.replace('\u{0}', "'"))
            })
    };
    path.is_some_and(|path| Path::new(&path).is_absolute())
}

/// The main checkout's root.
pub fn main_checkout_root(layout: &RepositoryLayout) -> Result<PathBuf> {
    let repository = git2::Repository::open(layout.common_git_dir())
        .context("failed to open the repository's main checkout")?;
    let root = repository.workdir().ok_or_else(|| {
        anyhow!("the repository has no main checkout to install project hooks in")
    })?;
    Ok(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

/// The project hooks file of the main checkout of `layout`'s repository.
pub fn project_file(layout: &RepositoryLayout) -> Result<HooksFile> {
    Ok(checkout_file(&main_checkout_root(layout)?))
}

/// The project hooks file of the checkout at `root`.
pub fn checkout_file(root: &Path) -> HooksFile {
    HooksFile {
        dir: root.join(".codex"),
        path: root.join(PROJECT_HOOKS_RELATIVE_PATH),
    }
}

/// The root of every checkout of `layout`'s repository that exists: the main
/// checkout first, then the linked worktrees by path. Codex reads each one's
/// own project hooks file. A worktree whose directory is gone (not yet
/// pruned) is left out.
pub fn checkout_roots(layout: &RepositoryLayout) -> Result<Vec<PathBuf>> {
    let mut roots = vec![main_checkout_root(layout)?];
    let repository =
        git2::Repository::open(layout.common_git_dir()).context("failed to open the repository")?;
    let mut linked: Vec<PathBuf> = Vec::new();
    for name in repository.worktrees()?.iter().flatten() {
        let Ok(worktree) = repository.find_worktree(name) else {
            continue;
        };
        if let Ok(root) = fs::canonicalize(worktree.path()) {
            if root.is_dir() && !linked.contains(&root) && !roots.contains(&root) {
                linked.push(root);
            }
        }
    }
    linked.sort();
    roots.extend(linked);
    Ok(roots)
}

/// The project hooks file of every checkout ([`checkout_roots`]).
pub fn project_files(layout: &RepositoryLayout) -> Result<Vec<HooksFile>> {
    Ok(checkout_roots(layout)?
        .iter()
        .map(|root| checkout_file(root))
        .collect())
}

/// The user's hooks file.
pub fn user_file(home: &CodexHome) -> HooksFile {
    HooksFile {
        dir: home.root().to_path_buf(),
        path: home.hooks_file(),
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

/// Whether Git tracks the hooks file in the checkout at `root`, whose own
/// index is read.
fn tracked_in(root: &Path) -> Result<bool> {
    let repository = git2::Repository::open(root)
        .with_context(|| format!("failed to open the checkout at {}", root.display()))?;
    let index = repository.index().context("failed to read the Git index")?;
    Ok(index
        .get_path(Path::new(PROJECT_HOOKS_RELATIVE_PATH), 0)
        .is_some())
}

/// Prepares the project scope for the checkouts at `roots`: refuses a hooks
/// file Git tracks in any of them, adds it to the shared `info/exclude`, and
/// returns, for each root, why it must be skipped, if it must: Git, asked
/// with `git check-ignore` in that checkout once the entry is in, does not
/// say it ignores the file (a `.gitignore` rule there overrides the entry,
/// or Git gives no answer). The file holds the absolute path of `cvc`, so it
/// is never written where a commit could carry it, as for a new worktree
/// ([`create_in_worktree`]).
pub fn prepare_project(
    layout: &RepositoryLayout,
    roots: &[PathBuf],
) -> Result<Vec<Option<CreateRefused>>> {
    for root in roots {
        if tracked_in(root)? {
            bail!(
                "refusing to install: Git tracks {PROJECT_HOOKS_RELATIVE_PATH} in {}, and CVC's hooks hold a machine-specific path that must not be committed; use `--scope user`",
                root.display()
            );
        }
    }
    ensure_exclude_entry(
        layout,
        EXCLUDE_LINE,
        "# CVC: machine-specific Codex hook path, never committed",
    )?;
    Ok(roots
        .iter()
        .map(|root| {
            match crate::claude_code::settings::git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
                Some(true) => None,
                Some(false) => Some(CreateRefused::NotIgnored),
                None => Some(CreateRefused::IgnoreUnknown),
            }
        })
        .collect())
}

/// Why [`create_in_worktree`] wrote nothing.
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

/// Writes CVC's entries into the project hooks file of the new worktree
/// `layout` is in, for Git's `post-checkout` hook. It only ever creates the
/// file: one that is there already, whatever it is, is the branch's or the
/// person's ([`CreateRefused::Exists`]). It runs unattended, so it also
/// creates nothing unless Git, asked once after the `info/exclude` entry is
/// in, says it ignores the file; a tracked file, or a `.codex` that is not a
/// real directory, is refused too.
pub fn create_in_worktree(layout: &RepositoryLayout, command: &str) -> Result<()> {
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
    ensure_exclude_entry(
        layout,
        EXCLUDE_LINE,
        "# CVC: machine-specific Codex hook path, never committed",
    )?;
    match crate::claude_code::settings::git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
        Some(true) => {}
        Some(false) => return Err(CreateRefused::NotIgnored.into()),
        None => return Err(CreateRefused::IgnoreUnknown.into()),
    }
    create(&file, command)
}

/// What [`recheck_after_checkout`] did to a checkout's project hooks file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    /// Nothing to do: no file, no entry of CVC's in it, or Git ignores it.
    Nothing,
    /// Git tracks the file on the branch now checked out, and it holds an
    /// entry of CVC's: it is the branch's, and was left as it is.
    Tracked,
    /// The file held only CVC's entries and Git would not ignore it: removed
    /// (its directory stays). `ignore_unknown` is set when Git gave no
    /// answer rather than "no".
    RemovedFile { ignore_unknown: bool },
    /// The file held the person's entries too: only CVC's were removed, and
    /// everything else kept its place.
    RemovedEntries {
        removed: usize,
        ignore_unknown: bool,
    },
    /// Git would not ignore the file, and it could not be read to look for
    /// CVC's entries (not JSON, too large, a link): left as it is, `reason`
    /// says why.
    Unreadable {
        reason: String,
        ignore_unknown: bool,
    },
}

/// After a checkout in the checkout at `root` (a branch switch, or leaving
/// an unborn branch): when its project hooks file holds CVC's entries (the
/// machine-specific path of `cvc`) and Git, asked with `git check-ignore`,
/// does not say it ignores the file on the branch now checked out (that
/// branch's `.gitignore` un-ignores it, or Git gives no answer), the file
/// could be committed. CVC's entries are then removed: the whole file when it
/// holds nothing else, else only CVC's entries, keeping the order of the
/// rest. The `.codex` directory always stays. A file Git tracks is the
/// branch's and is left alone, and a file that cannot be read is reported,
/// not guessed at. Fail closed: the path goes rather than stay where a
/// commit could carry it.
pub fn recheck_after_checkout(root: &Path) -> Result<Recheck> {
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
    let settings = read_hooks(&file.path);
    if matches!(&settings, Ok(settings) if !holds_cvc_entry(settings)) {
        return Ok(Recheck::Nothing);
    }
    if tracked_in(root)? {
        return Ok(if settings.is_ok() {
            Recheck::Tracked
        } else {
            Recheck::Nothing
        });
    }
    let ignore_unknown =
        match crate::claude_code::settings::git_ignores(root, PROJECT_HOOKS_RELATIVE_PATH) {
            Some(true) => return Ok(Recheck::Nothing),
            Some(false) => false,
            None => true,
        };
    let mut settings = match settings {
        Ok(settings) => settings,
        Err(error) => {
            return Ok(Recheck::Unreadable {
                reason: format!("{error:#}"),
                ignore_unknown,
            })
        }
    };
    let removed = strip_cvc_entries(&mut settings);
    if settings == Json::Object(Vec::new()) {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok(Recheck::RemovedFile { ignore_unknown });
    }
    write_hooks(&file, &settings)?;
    Ok(Recheck::RemovedEntries {
        removed,
        ignore_unknown,
    })
}

/// Whether `settings` holds an entry of CVC's.
fn holds_cvc_entry(settings: &Json) -> bool {
    let Some(Json::Object(hooks)) = settings.get("hooks") else {
        return false;
    };
    hooks.iter().any(|(_, groups)| match groups {
        Json::Array(groups) => groups.iter().any(|group| match group.get("hooks") {
            Some(Json::Array(handlers)) => handlers.iter().any(|handler| {
                handler
                    .get("command")
                    .and_then(Json::as_str)
                    .is_some_and(is_cvc_command)
            }),
            _ => false,
        }),
        _ => false,
    })
}

/// Writes CVC's entries into `file`, keeping everything else in it. An
/// entry of CVC's already there is brought up to date. Idempotent.
pub fn install(file: &HooksFile, command: &str) -> Result<Action> {
    install_with(file, command, false)
}

/// [`install`], creating the file only: anything already at its path stays
/// as it is and the call fails, even what appeared after it was checked for
/// ([`crate::claude_code::settings::create_settings`]).
fn create(file: &HooksFile, command: &str) -> Result<()> {
    install_with(file, command, true).map(|_| ())
}

fn install_with(file: &HooksFile, command: &str, create_only: bool) -> Result<Action> {
    let dir_exists = check_dir(&file.dir)?;
    let mut settings = if create_only {
        Json::Object(Vec::new())
    } else {
        read_hooks(&file.path)?
    };
    let refuse = |what: &str| anyhow!("refusing to modify {}: {what}", file.path.display());
    let root = settings
        .as_object_mut()
        .ok_or_else(|| refuse("top level is not a JSON object"))?;
    let hooks = ordered_json::entry(root, "hooks", || Json::Object(Vec::new()))
        .as_object_mut()
        .ok_or_else(|| refuse("\"hooks\" is not an object"))?;
    let mut existed = false;
    let mut changed = false;
    for (event, matcher, timeout) in HOOK_EVENTS {
        let groups = ordered_json::entry(hooks, event, || Json::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| refuse(&format!("hooks.{event} is not an array")))?;
        let mut found = false;
        for group in groups.iter_mut() {
            let Some(handlers) = group.get_mut("hooks").and_then(Json::as_array_mut) else {
                continue;
            };
            for handler in handlers.iter_mut() {
                let Some(existing) = handler.get("command").and_then(Json::as_str) else {
                    continue;
                };
                if !is_cvc_command(existing) {
                    continue;
                }
                let stale = existing != command;
                let late = handler.get("timeout").and_then(Json::as_u64) != Some(timeout);
                found = true;
                existed = true;
                let Some(fields) = handler.as_object_mut() else {
                    continue;
                };
                if stale {
                    ordered_json::set(fields, "command", Json::String(command.to_owned()));
                    changed = true;
                }
                if late {
                    ordered_json::set(fields, "timeout", Json::Number(timeout.into()));
                    changed = true;
                }
            }
        }
        if !found {
            let handler = Json::Object(vec![
                ("type".to_owned(), Json::String("command".to_owned())),
                ("command".to_owned(), Json::String(command.to_owned())),
                ("timeout".to_owned(), Json::Number(timeout.into())),
            ]);
            let mut group = Vec::new();
            if let Some(matcher) = matcher {
                group.push(("matcher".to_owned(), Json::String(matcher.to_owned())));
            }
            group.push(("hooks".to_owned(), Json::Array(vec![handler])));
            groups.push(Json::Object(group));
            changed = true;
        }
    }
    if changed {
        if !dir_exists {
            fs::create_dir_all(&file.dir)
                .with_context(|| format!("failed to create {}", file.dir.display()))?;
            check_dir(&file.dir)?;
        }
        if create_only {
            let Value::Object(map) = serde_json::to_value(&settings)? else {
                bail!("CVC's hooks did not render as a JSON object");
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
            write_hooks(file, &settings)?;
        }
    }
    Ok(if !existed {
        Action::Created
    } else if changed {
        Action::Updated
    } else {
        Action::AlreadyPresent
    })
}

/// The hooks file at `path`, keys in the order they are written (an empty
/// object when it is missing or blank), with the settings reader's checks.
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

/// Writes `settings` to `file` atomically, keys in their order.
fn write_hooks(file: &HooksFile, settings: &Json) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(settings)?;
    rendered.push('\n');
    crate::claude_code::settings::write_settings_rendered(&file.dir, &file.path, &rendered)
}

/// Removes every entry of CVC's from `settings`, and a group, an event and
/// `hooks` that it leaves empty; returns how many entries went. Everything
/// else keeps its place.
fn strip_cvc_entries(settings: &mut Json) -> usize {
    let Some(root) = settings.as_object_mut() else {
        return 0;
    };
    let Some(at) = root.iter().position(|(key, _)| key == "hooks") else {
        return 0;
    };
    let Some(hooks) = root[at].1.as_object_mut() else {
        return 0;
    };
    let mut removed = 0;
    let mut emptied = Vec::new();
    for (event, groups) in hooks.iter_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        let before = removed;
        groups.retain_mut(|group| {
            let Some(handlers) = group.get_mut("hooks").and_then(Json::as_array_mut) else {
                return true;
            };
            let count = handlers.len();
            handlers.retain(|handler| {
                !handler
                    .get("command")
                    .and_then(Json::as_str)
                    .is_some_and(is_cvc_command)
            });
            removed += count - handlers.len();
            !(handlers.is_empty() && count > 0)
        });
        if removed > before && groups.is_empty() {
            emptied.push(event.clone());
        }
    }
    hooks.retain(|(event, _)| !emptied.contains(event));
    if removed > 0 && hooks.is_empty() {
        root.remove(at);
    }
    removed
}

/// Removes every entry of CVC's from `file` and nothing else: a group left
/// without entries, an event left without groups and a file left empty go
/// with it. Returns how many entries were removed and whether the file was
/// deleted.
pub fn uninstall(file: &HooksFile) -> Result<(usize, bool)> {
    if !check_dir(&file.dir)? {
        return Ok((0, false));
    }
    let mut settings = read_hooks(&file.path)?;
    let removed = strip_cvc_entries(&mut settings);
    if removed == 0 {
        return Ok((0, false));
    }
    if settings == Json::Object(Vec::new()) {
        fs::remove_file(&file.path)
            .with_context(|| format!("failed to remove {}", file.path.display()))?;
        return Ok((removed, true));
    }
    write_hooks(file, &settings)?;
    Ok((removed, false))
}

/// Whether `file` holds an entry of CVC's.
pub fn installed(file: &HooksFile) -> bool {
    let Ok(settings) = read_settings(&file.path) else {
        return false;
    };
    settings
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|hooks| hooks.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|group| group.get("hooks").and_then(Value::as_array))
        .flatten()
        .filter_map(|handler| handler.get("command").and_then(Value::as_str))
        .any(is_cvc_command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};

    fn file(temp: &tempfile::TempDir) -> HooksFile {
        HooksFile {
            dir: temp.path().join(".codex"),
            path: temp.path().join(".codex/hooks.json"),
        }
    }

    #[test]
    fn install_merges_and_uninstall_leaves_only_what_was_there() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        assert_eq!(
            install(&file, "'/bin/cvc' ingest codex --hook").unwrap(),
            Action::Created
        );
        let written: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(
            written["hooks"]["PostToolUse"],
            json!([{"matcher": "Bash", "hooks": [{"type": "command", "command": "'/bin/cvc' ingest codex --hook", "timeout": 30}]}])
        );
        assert_eq!(written["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"], 3);
        assert!(installed(&file));
        assert_eq!(
            install(&file, "'/bin/cvc' ingest codex --hook").unwrap(),
            Action::AlreadyPresent
        );
        assert_eq!(
            install(&file, "'/opt/cvc' ingest codex --hook").unwrap(),
            Action::Updated
        );
        assert_eq!(uninstall(&file).unwrap(), (4, true));
        assert!(!file.path.exists());
        assert!(!installed(&file));
        assert_eq!(uninstall(&file).unwrap(), (0, false));

        // The person's own hooks stay exactly as they were.
        let own = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify-send done"}]}]}, "other": 1});
        fs::write(&file.path, serde_json::to_vec_pretty(&own).unwrap()).unwrap();
        install(&file, "'/bin/cvc' ingest codex --hook").unwrap();
        let merged: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(merged["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(uninstall(&file).unwrap(), (4, false));
        let left: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(left, own);
    }

    /// Only an entry of exactly CVC's shape is CVC's: one that merely
    /// mentions the command is the person's.
    #[test]
    fn only_entries_of_cvcs_exact_shape_are_cvcs() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        let own = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "echo ingest codex --hook >> /tmp/log"},
            {"type": "command", "command": "cvc ingest codex --hook"},
            {"type": "command", "command": "'relative/cvc' ingest codex --hook"},
        ]}]}});
        fs::write(&file.path, own.to_string()).unwrap();
        assert!(!installed(&file));
        assert_eq!(uninstall(&file).unwrap(), (0, false));
        assert_eq!(install(&file, &command()).unwrap(), Action::Created);
        assert!(installed(&file));
        assert_eq!(uninstall(&file).unwrap(), (4, false));
        let left: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(left, own);
        assert!(is_cvc_command(&command()));
        #[cfg(unix)]
        assert!(is_cvc_command("'/opt/it'\\''s/cvc' ingest codex --hook"));
        assert!(!is_cvc_command(&format!("{}; rm -rf /", command())));
        assert!(!is_cvc_command(&format!("x {}", command())));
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
    fn a_file_that_is_not_a_hooks_object_is_left_alone() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        for text in ["[]", "{\"hooks\": []}", "not json"] {
            fs::write(&file.path, text).unwrap();
            assert!(
                install(&file, "'/bin/cvc' ingest codex --hook").is_err(),
                "{text}"
            );
            assert_eq!(fs::read_to_string(&file.path).unwrap(), text);
        }
    }

    /// Creating never replaces: whatever appeared at the path first, even
    /// between the check and the write, stays as it was.
    #[test]
    fn creating_the_file_never_replaces_one_that_is_there() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        fs::write(&file.path, "the branch's own\n").unwrap();
        let settings = Map::from_iter([("hooks".to_owned(), json!({}))]);
        let error = crate::claude_code::settings::create_settings(&file.dir, &file.path, &settings)
            .unwrap_err();
        assert!(
            error.is::<std::io::Error>() || format!("{error:#}").contains("exists"),
            "{error:#}"
        );
        assert_eq!(
            fs::read_to_string(&file.path).unwrap(),
            "the branch's own\n"
        );
        fs::remove_file(&file.path).unwrap();
        crate::claude_code::settings::create_settings(&file.dir, &file.path, &settings).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(written, json!({"hooks": {}}));
        // No temporary file is left beside it.
        assert_eq!(fs::read_dir(&file.dir).unwrap().count(), 1);
    }

    /// Public issue 260: after a branch switch, a file of CVC's that Git
    /// would no longer ignore goes (only CVC's entries, when the person's
    /// are in it too); one Git ignores or tracks stays as it is.
    #[test]
    fn a_hooks_file_git_no_longer_ignores_loses_cvcs_entries_and_only_them() {
        let temp = tempfile::TempDir::new().unwrap();
        let repository = git2::Repository::init(temp.path()).unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let file = checkout_file(&root);
        assert_eq!(recheck_after_checkout(&root).unwrap(), Recheck::Nothing);

        fs::write(root.join(".git/info/exclude"), "/.codex/hooks.json\n").unwrap();
        install(&file, &command()).unwrap();
        assert_eq!(recheck_after_checkout(&root).unwrap(), Recheck::Nothing);
        assert!(installed(&file));

        // The branch's .gitignore un-ignores it: the CVC-only file goes.
        fs::write(root.join(".gitignore"), "!/.codex/hooks.json\n").unwrap();
        assert_eq!(
            recheck_after_checkout(&root).unwrap(),
            Recheck::RemovedFile {
                ignore_unknown: false
            }
        );
        assert!(!file.path.exists());
        // The directory stays: it may be the person's (security review F7).
        assert!(file.dir.is_dir());

        // The person's own entries stay, and only they.
        let own = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify-send done"}]}]}});
        fs::write(&file.path, own.to_string()).unwrap();
        install(&file, &command()).unwrap();
        assert_eq!(
            recheck_after_checkout(&root).unwrap(),
            Recheck::RemovedEntries {
                removed: 4,
                ignore_unknown: false
            }
        );
        let left: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        assert_eq!(left, own);
        // Nothing of CVC's is left to remove.
        assert_eq!(recheck_after_checkout(&root).unwrap(), Recheck::Nothing);

        // A file the branch tracks is the branch's.
        install(&file, &command()).unwrap();
        let mut index = repository.index().unwrap();
        index
            .add_path(Path::new(PROJECT_HOOKS_RELATIVE_PATH))
            .unwrap();
        index.write().unwrap();
        let before = fs::read(&file.path).unwrap();
        assert_eq!(recheck_after_checkout(&root).unwrap(), Recheck::Tracked);
        assert_eq!(fs::read(&file.path).unwrap(), before);
    }

    /// Security review F7: a file that cannot be read is reported where Git
    /// would not ignore it, never passed over in silence; and one Git ignores
    /// stays quiet.
    #[test]
    fn an_unreadable_hooks_file_git_does_not_ignore_is_reported() {
        let temp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(temp.path()).unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let file = checkout_file(&root);
        fs::create_dir_all(&file.dir).unwrap();
        fs::write(&file.path, "{ not json").unwrap();
        fs::write(root.join(".git/info/exclude"), "/.codex/hooks.json\n").unwrap();
        assert_eq!(recheck_after_checkout(&root).unwrap(), Recheck::Nothing);
        fs::write(root.join(".gitignore"), "!/.codex/hooks.json\n").unwrap();
        for content in [
            "{ not json".to_owned(),
            format!("{{\"x\": \"{}\"}}", "a".repeat(5 * 1024 * 1024)),
        ] {
            fs::write(&file.path, &content).unwrap();
            match recheck_after_checkout(&root).unwrap() {
                Recheck::Unreadable {
                    reason,
                    ignore_unknown: false,
                } => assert!(reason.contains("hooks.json"), "{reason}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(fs::read_to_string(&file.path).unwrap(), content);
        }
    }

    /// Security review F7: installing and stripping CVC's entries keep the
    /// order of everything else in the person's file.
    #[test]
    fn the_persons_keys_keep_their_order() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = file(&temp);
        fs::create_dir_all(&file.dir).unwrap();
        let own = "{\n  \"zeta\": 1,\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"notify-send done\"\n          }\n        ]\n      }\n    ]\n  },\n  \"alpha\": 2\n}\n";
        fs::write(&file.path, own).unwrap();
        install(&file, &command()).unwrap();
        let installed = fs::read_to_string(&file.path).unwrap();
        let zeta = installed.find("\"zeta\"").unwrap();
        let hooks = installed.find("\"hooks\"").unwrap();
        let alpha = installed.find("\"alpha\"").unwrap();
        assert!(zeta < hooks && hooks < alpha, "{installed}");
        assert_eq!(uninstall(&file).unwrap(), (4, false));
        assert_eq!(fs::read_to_string(&file.path).unwrap(), own);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_or_file_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, temp.path().join(".codex")).unwrap();
        assert!(install(&file(&temp), "'/bin/cvc' ingest codex --hook").is_err());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
