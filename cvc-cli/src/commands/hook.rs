use anyhow::{Context, Result};
use cvc_core::claude_code::{harness_record, settings};
use cvc_core::db::CvcStore;
use cvc_core::harness::HarnessId;
use cvc_core::linker;
use cvc_core::privacy::{self, CaptureAcknowledgement};
use cvc_core::repository::{RepositoryLayout, RepositoryLayoutError};
use git2::Repository;
use std::env;
use std::fs;
use std::io::Read;
use std::path::Path;

/// What the `post-checkout` hook did for a new worktree.
#[derive(Debug, PartialEq, Eq)]
enum Propagation {
    /// Nothing to do: not a new worktree, not CVC-initialized, or the harness
    /// is not wanted for this repository.
    Nothing,
    /// The hook entries were written (or refreshed) in this worktree.
    Installed,
    /// The harness is wanted but cannot be installed here, with the reason.
    Declined(String),
}

/// The warning for a managed hook that was left alone because the file already
/// there is not a shell script: appending shell text to it would break it, and
/// Git returns a hook's status from `git checkout` and `git worktree add`.
///
/// `binary` is the absolute path of the `cvc` the caller is installing for, when
/// there is one (`harness install`). The `post-checkout` advice then names that
/// binary, quoted, instead of a bare `cvc` that depends on `PATH` and may be a
/// stale release; without one (`cvc init`) it keeps the generic line and
/// points at the README for how to call it.
pub(crate) fn not_shell_warning(
    outcome: &cvc_core::hooks::HookInstallOutcome,
    binary: Option<&Path>,
) -> String {
    let (line, purpose) = cvc_core::hooks::manual_invocation(outcome.hook_name)
        .unwrap_or(("cvc hook <name>", "CVC's hook"));
    let path = outcome.hook_path.display();
    if outcome.hook_name == "post-checkout" {
        return match binary.and_then(Path::to_str) {
            Some(binary) => format!(
                "warning: {path} is not a shell script; CVC did not modify it. Call `{} hook post-checkout \"$@\"` from it yourself (ignore its exit status) to enable {purpose}.",
                settings::shell_quote(binary)
            ),
            None => format!(
                "warning: {path} is not a shell script; CVC did not modify it. Call `{line}` from it yourself to enable {purpose} (see \"Hooks in new worktrees\" in cvc-cli/README.md for how to call it)."
            ),
        };
    }
    format!(
        "warning: {path} is not a shell script; CVC did not modify it. Call `{line}` from it yourself to enable {purpose}."
    )
}

/// What a hook warning says of an error or a reason. That text can be a
/// remote's (the error text of a server, or a URL libgit2 quotes from the
/// configuration, user information included), or quote captured text and
/// repository paths, and Git shows a hook's output as it is, so it is printed
/// as `cvc` prints any error: control and format characters replaced, a line
/// feed excepted, and every URL without its user information (see
/// [`crate::terminal_text::sanitize_error_for_terminal`]).
fn warning_text(error: &dyn std::fmt::Display) -> String {
    crate::terminal_text::sanitize_error_for_terminal(&error.to_string()).into_owned()
}

/// Git's null object id: all zeros, 40 digits (SHA-1) or 64 (SHA-256).
fn is_null_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte == b'0')
}

/// Git runs `post-checkout` as `<previous HEAD> <new HEAD> <flag>`. A new
/// worktree (`git worktree add`, Claude Code's worktree option) or a clone
/// starts from the null ref with the flag set to 1; every other checkout is
/// none of this hook's business. The installed Git hook already filters on this
/// so ordinary checkouts never start `cvc`; the check is repeated here so a
/// hand-written call behaves the same. Only a linked worktree is ever acted
/// on (see [`propagate_claude_code_harness`]): a clone, and the main worktree
/// leaving an unborn orphan branch, send the same arguments but are not new.
///
/// Advisory like every hook: this always succeeds, whatever happens.
pub async fn post_checkout(previous: &str, _new: &str, flag: &str) -> Result<()> {
    if flag != "1" {
        return Ok(());
    }
    // A worktree Antigravity made for a branch-mode subagent lies inside
    // its data directory, and one Cursor or the grok CLI made for a parallel
    // agent inside theirs: CVC writes nothing there.
    if env::current_dir().is_ok_and(|cwd| {
        cvc_core::antigravity::home::AntigravityHome::from_process_env()
            .is_some_and(|home| home.holds(&cwd))
            || cvc_core::cursor::adapter::in_agent_dirs(&cwd)
    }) {
        return Ok(());
    }
    if !is_null_oid(previous) {
        // A branch switch: the branch now checked out may un-ignore the
        // Codex or Antigravity project hooks file or the OpenCode plugin,
        // which hold the path of `cvc`.
        recheck_machine_specific_files();
        return Ok(());
    }
    let outcome = env::current_dir()
        .context("Failed to get current directory")
        .and_then(|cwd| propagate_claude_code_harness(&cwd));
    match outcome {
        Ok(Propagation::Nothing) => {}
        Ok(Propagation::Installed) => println!(
            "CVC: installed the Claude Code capture hooks in this worktree ({})",
            settings::SETTINGS_RELATIVE_PATH
        ),
        Ok(Propagation::Declined(reason)) => eprintln!(
            "CVC: Claude Code hooks not installed in this worktree: {}",
            warning_text(&reason)
        ),
        Err(error) => eprintln!(
            "CVC: post-checkout: {}",
            warning_text(&format!("{error:#}"))
        ),
    }
    let outcome = env::current_dir()
        .context("Failed to get current directory")
        .and_then(|cwd| propagate_codex_harness(&cwd));
    match outcome {
        Ok(Propagation::Nothing) => {}
        Ok(Propagation::Installed) => println!(
            "CVC: installed the Codex capture hooks in this worktree ({}); Codex may ask you to approve them in /hooks",
            cvc_core::codex::hooks::PROJECT_HOOKS_RELATIVE_PATH
        ),
        Ok(Propagation::Declined(reason)) => eprintln!(
            "CVC: Codex hooks not installed in this worktree: {}",
            warning_text(&reason)
        ),
        Err(error) => eprintln!(
            "CVC: post-checkout: {}",
            warning_text(&format!("{error:#}"))
        ),
    }
    let outcome = env::current_dir()
        .context("Failed to get current directory")
        .and_then(|cwd| propagate_opencode_harness(&cwd));
    match outcome {
        Ok(Propagation::Nothing) => {}
        Ok(Propagation::Installed) => println!(
            "CVC: installed the OpenCode capture plugin in this worktree ({})",
            cvc_core::opencode::plugin::PROJECT_RELATIVE_PATH
        ),
        Ok(Propagation::Declined(reason)) => eprintln!(
            "CVC: OpenCode plugin not installed in this worktree: {}",
            warning_text(&reason)
        ),
        Err(error) => eprintln!(
            "CVC: post-checkout: {}",
            warning_text(&format!("{error:#}"))
        ),
    }
    let outcome = env::current_dir()
        .context("Failed to get current directory")
        .and_then(|cwd| propagate_antigravity_harness(&cwd));
    match outcome {
        Ok(Propagation::Nothing) => {}
        Ok(Propagation::Installed) => println!(
            "CVC: installed the Antigravity capture hook in this worktree ({}); Antigravity runs it once you trust this folder",
            cvc_core::antigravity::hooks::PROJECT_HOOKS_RELATIVE_PATH
        ),
        Ok(Propagation::Declined(reason)) => eprintln!(
            "CVC: Antigravity hook not installed in this worktree: {}",
            warning_text(&reason)
        ),
        Err(error) => eprintln!(
            "CVC: post-checkout: {}",
            warning_text(&format!("{error:#}"))
        ),
    }
    let outcome = env::current_dir()
        .context("Failed to get current directory")
        .and_then(|cwd| propagate_cursor_harness(&cwd));
    match outcome {
        Ok(Propagation::Nothing) => {}
        Ok(Propagation::Installed) => println!(
            "CVC: installed the Cursor capture hooks in this worktree ({} and {}); Cursor and the grok CLI run them once you trust this folder",
            cvc_core::cursor::hooks::Kind::Desktop.relative_path(),
            cvc_core::cursor::hooks::Kind::Cli.relative_path()
        ),
        Ok(Propagation::Declined(reason)) => eprintln!(
            "CVC: Cursor hooks not installed in this worktree: {}",
            warning_text(&reason)
        ),
        Err(error) => eprintln!(
            "CVC: post-checkout: {}",
            warning_text(&format!("{error:#}"))
        ),
    }
    // Leaving an unborn branch looks the same to Git as a new worktree, and
    // the branch now checked out may un-ignore those files too.
    recheck_machine_specific_files();
    Ok(())
}

/// Checks the Codex and Antigravity project hooks files and the OpenCode
/// plugin of the checkout this runs in against the branch now checked out,
/// and prints one line for what each check did or could not do.
fn recheck_machine_specific_files() {
    /// One file's check: the line to print, if any.
    type Check = fn(&Path) -> Result<Option<String>>;
    let checks: [Check; 5] = [
        recheck_codex_hooks_file,
        recheck_opencode_plugin,
        recheck_antigravity_hooks_file,
        |cwd| recheck_cursor_hooks_file(cwd, cvc_core::cursor::hooks::Kind::Desktop),
        |cwd| recheck_cursor_hooks_file(cwd, cvc_core::cursor::hooks::Kind::Cli),
    ];
    for check in checks {
        let outcome = env::current_dir()
            .context("Failed to get current directory")
            .and_then(|cwd| check(&cwd));
        match outcome {
            Ok(Some(line)) => eprintln!("{line}"),
            Ok(None) => {}
            Err(error) => eprintln!(
                "CVC: post-checkout: {}",
                warning_text(&format!("{error:#}"))
            ),
        }
    }
}

/// After a branch switch in the checkout at `cwd`: the one line to print
/// when CVC's OpenCode plugin had to go because Git does not ignore it on
/// this branch, or when Git tracks it (see
/// [`cvc_core::opencode::plugin::recheck_after_checkout`]). Outside a
/// CVC-initialized checkout it does nothing.
fn recheck_opencode_plugin(cwd: &Path) -> Result<Option<String>> {
    use cvc_core::opencode::plugin::{recheck_after_checkout, Recheck, PROJECT_RELATIVE_PATH};
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Ok(root) = layout.worktree_root() else {
        return Ok(None);
    };
    if !layout.cvc_dir().is_dir() {
        return Ok(None);
    }
    Ok(match recheck_after_checkout(root)? {
        Recheck::Nothing => None,
        Recheck::Tracked => Some(format!(
            "CVC: warning: Git tracks {PROJECT_RELATIVE_PATH} on this branch and it is CVC's OpenCode plugin with a machine-specific path; CVC left it as it is"
        )),
        Recheck::Removed { ignore_unknown } => Some(format!(
            "CVC: removed the plugin file {PROJECT_RELATIVE_PATH} from this worktree: {}, and it is CVC's OpenCode plugin with a machine-specific path (run \"cvc harness install opencode\" on a branch that ignores it to restore it)",
            if ignore_unknown {
                "Git could not say whether it ignores the file on this branch"
            } else {
                "Git does not ignore the file on this branch"
            }
        )),
    })
}

/// Installs CVC's OpenCode plugin into the new linked worktree at `cwd`
/// when the repository's OpenCode record asks for it (a project install):
/// OpenCode loads only the plugin of the checkout it runs in. The same
/// rules as for Codex: the record's checks, the acknowledgement covering
/// OpenCode, and create-only, where Git is known to ignore the file.
fn propagate_opencode_harness(cwd: &Path) -> Result<Propagation> {
    use cvc_core::opencode::plugin;
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(Propagation::Nothing),
        Err(error) => return Err(error.into()),
    };
    if matches!(
        layout.worktree_root(),
        Err(RepositoryLayoutError::BareRepository)
    ) || !layout.cvc_dir().is_dir()
        || !layout.is_linked_worktree()
    {
        return Ok(Propagation::Nothing);
    }
    let binary = match cvc_core::harness::record::read_record(&layout, HarnessId::OpenCode) {
        Ok(Some(binary)) => binary,
        Ok(None) => return Ok(Propagation::Nothing),
        Err(error) => return Ok(Propagation::Declined(format!("{error:#}"))),
    };
    if let Err(error) = plugin::render(&binary) {
        return Ok(Propagation::Declined(format!(
            "{error:#}; run `cvc harness install opencode` here"
        )));
    }
    if !privacy::capture_covers(layout.repository(), HarnessId::OpenCode.channel())? {
        return Ok(Propagation::Declined(
            "local capture is not acknowledged for OpenCode in this repository".into(),
        ));
    }
    // Another recorded binary may have written it first.
    if let Ok(root) = layout.worktree_root() {
        if plugin::installed(&plugin::checkout_file(root)).is_some() {
            return Ok(Propagation::Nothing);
        }
    }
    match plugin::create_in_worktree(&layout, &binary) {
        Ok(()) => Ok(Propagation::Installed),
        Err(error) if error.is::<plugin::CreateRefused>() => {
            Ok(Propagation::Declined(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// After a branch switch in the checkout at `cwd`: the one line to print
/// when CVC's entries had to leave its `.codex/hooks.json` because Git does
/// not ignore the file on this branch, or when Git tracks it with CVC's
/// entries in it (see [`cvc_core::codex::hooks::recheck_after_checkout`]).
/// Outside a CVC-initialized checkout it does nothing.
fn recheck_codex_hooks_file(cwd: &Path) -> Result<Option<String>> {
    use cvc_core::codex::hooks::{recheck_after_checkout, PROJECT_HOOKS_RELATIVE_PATH};
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Ok(root) = layout.worktree_root() else {
        return Ok(None);
    };
    if !layout.cvc_dir().is_dir() {
        return Ok(None);
    }
    Ok(recheck_line(
        recheck_after_checkout(root)?,
        PROJECT_HOOKS_RELATIVE_PATH,
    ))
}

/// The line for what [`recheck_codex_hooks_file`] found.
fn recheck_line(recheck: cvc_core::codex::hooks::Recheck, file: &str) -> Option<String> {
    use cvc_core::codex::hooks::Recheck;
    let why = |unknown: bool| {
        if unknown {
            "Git could not say whether it ignores the file on this branch"
        } else {
            "Git does not ignore the file on this branch"
        }
    };
    match recheck {
        Recheck::Nothing => None,
        Recheck::Tracked => Some(format!(
            "CVC: warning: Git tracks {file} on this branch and it holds CVC's machine-specific Codex hook path; CVC left it as it is"
        )),
        Recheck::RemovedFile { ignore_unknown } => Some(format!(
            "CVC: removed {file} from this worktree: {}, and it held only CVC's Codex hooks with a machine-specific path (run \"cvc harness install codex\" on a branch that ignores it to restore them)",
            why(ignore_unknown)
        )),
        Recheck::Unreadable {
            reason,
            ignore_unknown,
        } => Some(format!(
            "CVC: warning: could not check {file} in this worktree for CVC's machine-specific Codex hook path ({}), and {}; check it before you commit",
            warning_text(&reason).replace('\n', " "),
            why(ignore_unknown)
        )),
        Recheck::RemovedEntries {
            removed,
            ignore_unknown,
        } => Some(format!(
            "CVC: removed CVC's {removed} Codex hook entr{} from {file} in this worktree: {}; your own entries in it stay",
            if removed == 1 { "y" } else { "ies" },
            why(ignore_unknown)
        )),
    }
}

/// Installs CVC's Codex project hooks into the new linked worktree at
/// `cwd` when the repository's Codex record asks for them (a project
/// install): Codex reads a worktree's own `.codex/hooks.json`. The same
/// rules as for Claude Code: the record's checks, the acknowledgement
/// covering Codex, and create-only, where Git is known to ignore the file.
fn propagate_codex_harness(cwd: &Path) -> Result<Propagation> {
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(Propagation::Nothing),
        Err(error) => return Err(error.into()),
    };
    if matches!(
        layout.worktree_root(),
        Err(RepositoryLayoutError::BareRepository)
    ) || !layout.cvc_dir().is_dir()
        || !layout.is_linked_worktree()
    {
        return Ok(Propagation::Nothing);
    }
    let binary = match cvc_core::harness::record::read_record(&layout, HarnessId::Codex) {
        Ok(Some(binary)) => binary,
        Ok(None) => return Ok(Propagation::Nothing),
        Err(error) => return Ok(Propagation::Declined(format!("{error:#}"))),
    };
    let command = match cvc_core::codex::hooks::hook_command(&binary) {
        Ok(command) => command,
        Err(error) => {
            return Ok(Propagation::Declined(format!(
                "{error:#}; run `cvc harness install codex` here"
            )))
        }
    };
    if !privacy::capture_covers(layout.repository(), HarnessId::Codex.channel())? {
        return Ok(Propagation::Declined(
            "local capture is not acknowledged for Codex in this repository".into(),
        ));
    }
    // Another recorded binary may have written them first.
    if let Ok(root) = layout.worktree_root() {
        if cvc_core::codex::hooks::installed(&cvc_core::codex::hooks::checkout_file(root)) {
            return Ok(Propagation::Nothing);
        }
    }
    match cvc_core::codex::hooks::create_in_worktree(&layout, &command) {
        Ok(()) => Ok(Propagation::Installed),
        Err(error) if error.is::<cvc_core::codex::hooks::CreateRefused>() => {
            Ok(Propagation::Declined(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// [`recheck_codex_hooks_file`] for Antigravity's `.agents/hooks.json`
/// ([`cvc_core::antigravity::hooks::recheck_after_checkout`]).
fn recheck_antigravity_hooks_file(cwd: &Path) -> Result<Option<String>> {
    use cvc_core::antigravity::hooks::{
        recheck_after_checkout, Recheck, PROJECT_HOOKS_RELATIVE_PATH as FILE,
    };
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Ok(root) = layout.worktree_root() else {
        return Ok(None);
    };
    if !layout.cvc_dir().is_dir() {
        return Ok(None);
    }
    let why = |unknown: bool| {
        if unknown {
            "Git could not say whether it ignores the file on this branch"
        } else {
            "Git does not ignore the file on this branch"
        }
    };
    let known = cvc_core::antigravity::adapter::known_commands(Some(&layout), None);
    Ok(match recheck_after_checkout(root, &known)? {
        Recheck::Nothing => None,
        Recheck::Tracked => Some(format!(
            "CVC: warning: Git tracks {FILE} on this branch and it holds CVC's machine-specific Antigravity hook path; CVC left it as it is"
        )),
        Recheck::RemovedFile { ignore_unknown } => Some(format!(
            "CVC: removed {FILE} from this worktree: {}, and it held only CVC's Antigravity hook with a machine-specific path (run \"cvc harness install antigravity\" on a branch that ignores it to restore it)",
            why(ignore_unknown)
        )),
        Recheck::RemovedHook { ignore_unknown } => Some(format!(
            "CVC: removed CVC's Antigravity hook from {FILE} in this worktree: {}; your own hooks in it stay",
            why(ignore_unknown)
        )),
        Recheck::Unreadable {
            reason,
            ignore_unknown,
        } => Some(format!(
            "CVC: warning: could not check {FILE} in this worktree for CVC's machine-specific Antigravity hook path ({}), and {}; check it before you commit",
            warning_text(&reason).replace('\n', " "),
            why(ignore_unknown)
        )),
    })
}

/// [`recheck_codex_hooks_file`] for Cursor's two project files
/// ([`cvc_core::cursor::hooks::recheck_after_checkout`]).
fn recheck_cursor_hooks_file(
    cwd: &Path,
    kind: cvc_core::cursor::hooks::Kind,
) -> Result<Option<String>> {
    use cvc_core::cursor::hooks::{recheck_after_checkout, Recheck};
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Ok(root) = layout.worktree_root() else {
        return Ok(None);
    };
    if !layout.cvc_dir().is_dir() {
        return Ok(None);
    }
    let file = kind.relative_path();
    let why = |unknown: bool| {
        if unknown {
            "Git could not say whether it ignores the file on this branch"
        } else {
            "Git does not ignore the file on this branch"
        }
    };
    let known = cvc_core::cursor::adapter::known_commands(Some(&layout), None);
    Ok(match recheck_after_checkout(root, kind, &known)? {
        Recheck::Nothing => None,
        Recheck::Tracked => Some(format!(
            "CVC: warning: Git tracks {file} on this branch and it holds CVC's machine-specific Cursor hook path; CVC left it as it is"
        )),
        Recheck::RemovedFile { ignore_unknown } => Some(format!(
            "CVC: removed {file} from this worktree: {}, and it held only CVC's Cursor hooks with a machine-specific path (run \"cvc harness install cursor\" on a branch that ignores it to restore it)",
            why(ignore_unknown)
        )),
        Recheck::RemovedHooks { ignore_unknown } => Some(format!(
            "CVC: removed CVC's Cursor hooks from {file} in this worktree: {}; your own hooks in it stay",
            why(ignore_unknown)
        )),
        Recheck::Unreadable {
            reason,
            ignore_unknown,
        } => Some(format!(
            "CVC: warning: could not check {file} in this worktree for CVC's machine-specific Cursor hook path ({}), and {}; check it before you commit",
            warning_text(&reason).replace('\n', " "),
            why(ignore_unknown)
        )),
    })
}

/// Installs CVC's Cursor project hooks (both files) into the new linked
/// worktree at `cwd` when the repository's Cursor record asks for them: the
/// desktop app and the grok CLI load a worktree's own files only. The same
/// rules as for Antigravity: the record's checks, the acknowledgement
/// covering Cursor, and create-only, where Git is known to ignore each file.
fn propagate_cursor_harness(cwd: &Path) -> Result<Propagation> {
    use cvc_core::cursor::hooks::{self, CreateRefused, Kind};
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(Propagation::Nothing),
        Err(error) => return Err(error.into()),
    };
    if matches!(
        layout.worktree_root(),
        Err(RepositoryLayoutError::BareRepository)
    ) || !layout.cvc_dir().is_dir()
        || !layout.is_linked_worktree()
    {
        return Ok(Propagation::Nothing);
    }
    let binary = match cvc_core::harness::record::read_record(&layout, HarnessId::Cursor) {
        Ok(Some(binary)) => binary,
        Ok(None) => return Ok(Propagation::Nothing),
        Err(error) => return Ok(Propagation::Declined(format!("{error:#}"))),
    };
    let command = match hooks::hook_command(&binary) {
        Ok(command) => command,
        Err(error) => {
            return Ok(Propagation::Declined(format!(
                "{error:#}; run `cvc harness install cursor` here"
            )))
        }
    };
    if !privacy::capture_covers(layout.repository(), HarnessId::Cursor.channel())? {
        return Ok(Propagation::Declined(
            "local capture is not acknowledged for Cursor in this repository".into(),
        ));
    }
    let known = cvc_core::cursor::adapter::known_commands(Some(&layout), None);
    let mut installed = false;
    let mut declined = Vec::new();
    for kind in Kind::ALL {
        if let Ok(root) = layout.worktree_root() {
            if hooks::installed(&hooks::checkout_file(root, kind), &known) {
                continue;
            }
        }
        match hooks::create_in_worktree(&layout, kind, &command) {
            Ok(()) => installed = true,
            Err(error) if error.is::<CreateRefused>() => declined.push(error.to_string()),
            Err(error) => return Err(error),
        }
    }
    Ok(match (installed, declined.is_empty()) {
        (_, false) => Propagation::Declined(declined.join("; ")),
        (true, true) => Propagation::Installed,
        (false, true) => Propagation::Nothing,
    })
}

/// Installs CVC's Antigravity project hook into the new linked worktree at
/// `cwd` when the repository's Antigravity record asks for it (a project
/// install): Antigravity loads a worktree's own `.agents/hooks.json` only.
/// The same rules as for Codex: the record's checks, the acknowledgement
/// covering Antigravity, and create-only, where Git is known to ignore the
/// file.
fn propagate_antigravity_harness(cwd: &Path) -> Result<Propagation> {
    use cvc_core::antigravity::hooks;
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(Propagation::Nothing),
        Err(error) => return Err(error.into()),
    };
    if matches!(
        layout.worktree_root(),
        Err(RepositoryLayoutError::BareRepository)
    ) || !layout.cvc_dir().is_dir()
        || !layout.is_linked_worktree()
    {
        return Ok(Propagation::Nothing);
    }
    let binary = match cvc_core::harness::record::read_record(&layout, HarnessId::Antigravity) {
        Ok(Some(binary)) => binary,
        Ok(None) => return Ok(Propagation::Nothing),
        Err(error) => return Ok(Propagation::Declined(format!("{error:#}"))),
    };
    let command = match hooks::hook_command(&binary) {
        Ok(command) => command,
        Err(error) => {
            return Ok(Propagation::Declined(format!(
                "{error:#}; run `cvc harness install antigravity` here"
            )))
        }
    };
    if !privacy::capture_covers(layout.repository(), HarnessId::Antigravity.channel())? {
        return Ok(Propagation::Declined(
            "local capture is not acknowledged for Antigravity in this repository".into(),
        ));
    }
    if let Ok(root) = layout.worktree_root() {
        if hooks::installed(
            &hooks::checkout_file(root),
            &cvc_core::antigravity::adapter::known_commands(Some(&layout), None),
        ) {
            return Ok(Propagation::Nothing);
        }
    }
    match hooks::create_in_worktree(&layout, &command) {
        Ok(()) => Ok(Propagation::Installed),
        Err(error) if error.is::<hooks::CreateRefused>() => {
            Ok(Propagation::Declined(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// Installs the Claude Code hook entries into the worktree at `cwd` when the
/// repository's harness record asks for them. Reads one small file and the
/// repository's consent state; it opens no database and, except that asking
/// Git in a partial clone may fetch an ignore file the sparse checkout left
/// out (as `git status` would), uses no network, because it runs inside
/// `git worktree add`.
fn propagate_claude_code_harness(cwd: &Path) -> Result<Propagation> {
    let layout = match RepositoryLayout::discover(cwd) {
        Ok(layout) => layout,
        Err(RepositoryLayoutError::NotRepository) => return Ok(Propagation::Nothing),
        Err(error) => return Err(error.into()),
    };
    // A bare repository has no worktree to install into.
    if matches!(
        layout.worktree_root(),
        Err(RepositoryLayoutError::BareRepository)
    ) || !layout.cvc_dir().is_dir()
    {
        return Ok(Propagation::Nothing);
    }
    // Only a linked worktree can be new. The main worktree is where the user
    // runs `harness install`, and a fresh clone has no CVC state; a null
    // previous ref there (leaving an unborn orphan branch, say) is not a new
    // worktree, so it is never acted on and never reported.
    if !layout.is_linked_worktree() {
        return Ok(Propagation::Nothing);
    }
    // The Git hook script has read the same file and run the binary it names;
    // read it again here with the full checks (ownership, permissions, shape),
    // since this is what decides what gets written.
    let binary = match harness_record::read_record(&layout) {
        Ok(Some(binary)) => binary,
        Ok(None) => return Ok(Propagation::Nothing),
        Err(error) => return Ok(Propagation::Declined(format!("{error:#}"))),
    };
    if let Some(problem) = settings::binary_problem(&binary) {
        return Ok(Propagation::Declined(format!(
            "{problem}; run `cvc harness install claude-code` here"
        )));
    }
    // Hook-driven ingestion needs the repository-local acknowledgement, and
    // installing hooks that would only report `consent-required` is no use.
    match privacy::capture_acknowledgement(layout.repository())? {
        CaptureAcknowledgement::Acknowledged => {}
        CaptureAcknowledgement::NotAcknowledged => {
            return Ok(Propagation::Declined(
                "local capture is not acknowledged for this repository".into(),
            ))
        }
        CaptureAcknowledgement::OtherCheckoutOrUser => {
            return Ok(Propagation::Declined(
                super::harness::ACKNOWLEDGED_ELSEWHERE.into(),
            ))
        }
    }
    // Create-only: this runs unattended inside Git, so it never merges into a
    // settings file that is already there.
    match settings::create(&layout, &binary) {
        Ok(outcome) => Ok(match outcome.action {
            settings::InstallAction::Created | settings::InstallAction::Updated => {
                Propagation::Installed
            }
            settings::InstallAction::AlreadyPresent => Propagation::Nothing,
        }),
        // A settings file the checkout itself carries, tracked or not, is the
        // user's (or the branch's), not ours. Nor is one created that Git is
        // not known to ignore, since a commit could carry it: Git said it does
        // not ignore it, or could not be asked.
        Err(error)
            if error.is::<settings::TrackedSettings>()
                || error.is::<settings::SettingsExist>()
                || error.is::<settings::SettingsNotIgnored>()
                || error.is::<settings::SettingsIgnoreUnknown>() =>
        {
            Ok(Propagation::Declined(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

pub async fn post_commit() -> Result<()> {
    let result = (|| -> Result<()> {
        let current_dir = env::current_dir().context("Failed to get current directory")?;
        run_post_commit_logic(&current_dir)
    })();
    if let Err(e) = result {
        eprintln!(
            "CVC Hook Warning: Failed to link artifacts: {}",
            warning_text(&e)
        );
    }

    Ok(()) // Explicitly return Ok to ensure we don't fail the hook script
}

/// Pre-push is intentionally advisory: CVC failure must never block a code push.
pub async fn pre_push(remote_name: &str, remote_url: &str) -> Result<()> {
    let input = (|| -> Result<(std::path::PathBuf, Vec<u8>)> {
        let cwd = env::current_dir()?;
        let mut raw = Vec::new();
        std::io::stdin()
            .take(1024 * 1024 + 1)
            .read_to_end(&mut raw)?;
        Ok((cwd, raw))
    })();
    let (cwd, raw) = match input {
        Ok(value) => value,
        Err(error) => {
            eprintln!("CVC: pre-push input skipped ({})", warning_text(&error));
            return Ok(());
        }
    };
    if let Err(error) = observe_pre_push(&cwd, remote_name, remote_url, &raw) {
        eprintln!("CVC: range observation skipped ({})", warning_text(&error));
    }
    if let Err(error) = crate::commands::sync::auto_push_remote(&cwd, Some(remote_name)).await {
        eprintln!("CVC: sync skipped ({})", warning_text(&error));
    }
    Ok(())
}

fn observe_pre_push(
    cwd: &std::path::Path,
    remote: &str,
    remote_url: &str,
    raw: &[u8],
) -> Result<()> {
    if raw.len() > 1024 * 1024 {
        return Ok(());
    }
    if remote.is_empty() || remote_url.is_empty() {
        return Ok(());
    }
    let layout = RepositoryLayout::discover(cwd)?;
    let repo = layout.repository();
    let cvc = layout.cvc_dir();
    if !cvc.exists() {
        return Ok(());
    }
    let store = CvcStore::open_initialized(cvc.join("index.db"))?;
    let text = std::str::from_utf8(raw)?;
    if text.lines().count() > 128 {
        return Ok(());
    }
    let mut tips = Vec::new();
    for line in text.lines().take(129) {
        let cols = line.split(' ').collect::<Vec<_>>();
        if cols.len() != 4
            || !cols[0].starts_with("refs/")
            || !cols[2].starts_with("refs/")
            || ![cols[1], cols[3]].iter().all(|oid| {
                oid.len() == 40
                    && oid
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
        {
            return Ok(());
        }
        if cols[0].starts_with("refs/heads/")
            && cols[1].len() == 40
            && !cols[1].bytes().all(|b| b == b'0')
        {
            tips.push((cols[0], git2::Oid::from_str(cols[1])?));
        }
    }
    if tips.len() != 1 {
        return Ok(());
    }
    let config = repo.config()?;
    let configured = match config.get_string("cvc.targetBranch") {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    let resolved = match repo.resolve_reference_from_short_name(configured.trim()) {
        Ok(reference) => reference,
        Err(_) => return Ok(()),
    };
    let target = match resolved.name() {
        Some(name) if name.starts_with("refs/heads/") => name.to_owned(),
        _ => return Ok(()),
    };
    let target_oid = match repo
        .find_reference(&target)
        .and_then(|r| r.peel_to_commit())
    {
        Ok(c) => c.id(),
        Err(_) => return Ok(()),
    };
    let bases = repo.merge_bases(target_oid, tips[0].1)?;
    if bases.len() != 1 {
        return Ok(());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let _ = cvc_core::squash::observe_pre_push_range_with_abort(
        repo,
        &store,
        bases[0],
        tips[0].1,
        Some(tips[0].0),
        Some(remote),
        None,
        || std::time::Instant::now() >= deadline,
    )?;
    Ok(())
}

pub async fn post_merge(_squash: Option<&str>) -> Result<()> {
    if current_store_is_read_only() {
        eprintln!("CVC: the CVC store is read-only here; nothing was pulled or relinked after this merge.");
        return Ok(());
    }
    if let Err(e) = crate::commands::sync::pull().await {
        eprintln!("CVC: post-merge pull skipped ({})", warning_text(&e));
    }
    let result = (|| -> Result<()> {
        let cwd = env::current_dir()?;
        let layout = RepositoryLayout::discover(&cwd)?;
        let repo = layout.repository();
        let path = layout.db_path();
        let mut store = CvcStore::open_initialized(path)?;
        cvc_core::squash::scan_for(repo, &mut store, false, std::time::Duration::from_secs(30))?;
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("CVC: squash scan skipped ({})", warning_text(&e));
    }
    Ok(())
}

fn replay_inbox(repo: &Repository, store: &mut CvcStore, inbox: &std::path::Path) -> Result<()> {
    if inbox.exists() {
        let mut entries = fs::read_dir(inbox)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) == Some("json") {
                if let Err(error) = cvc_core::rewrite::apply_inbox(repo, store, &path) {
                    if error.is_permanent() {
                        eprintln!(
                            "CVC Hook Warning: quarantining invalid rewrite inbox entry: {}",
                            warning_text(&error)
                        );
                        cvc_core::rewrite::quarantine_inbox(&path)?;
                    } else {
                        eprintln!(
                            "CVC Hook Warning: rewrite inbox retry deferred: {}",
                            warning_text(&error)
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// Always succeeds: Git must never be blocked by CVC provenance capture.
pub async fn post_rewrite(mode: &str) -> Result<()> {
    if current_store_is_read_only() {
        // Git's input is read off the pipe all the same.
        let _ = std::io::copy(
            &mut std::io::stdin().take((cvc_core::rewrite::MAX_REWRITE_BYTES + 1) as u64),
            &mut std::io::sink(),
        );
        eprintln!("CVC: the CVC store is read-only here; this rewrite was not recorded.");
        return Ok(());
    }
    let result = (|| -> Result<()> {
        let cwd = env::current_dir()?;
        let mut raw = Vec::new();
        std::io::stdin()
            .take((cvc_core::rewrite::MAX_REWRITE_BYTES + 1) as u64)
            .read_to_end(&mut raw)?;
        let layout = RepositoryLayout::discover(&cwd)?;
        let repo = layout.repository();
        let dir = layout.cvc_dir();
        if !dir.exists() {
            return Ok(());
        }
        let inbox = dir.join("rewrite-inbox");
        // Validate and durably enqueue current input before touching SQLite.
        cvc_core::rewrite::validate_initial_delivery(repo, mode, &raw)?;
        cvc_core::rewrite::persist_inbox(&inbox, mode, &raw)?;
        let mut store = CvcStore::open_initialized(dir.join("index.db"))?;
        replay_inbox(repo, &mut store, &inbox)?;
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!(
            "CVC Hook Warning: post-rewrite skipped: {}",
            warning_text(&e)
        );
    }
    Ok(())
}

fn run_post_commit_logic(current_dir: &std::path::Path) -> Result<()> {
    let layout =
        RepositoryLayout::discover(current_dir).context("Failed to discover Git repository")?;
    let repo = layout.repository();
    let cvc_dir = layout.cvc_dir();
    if !cvc_dir.exists() {
        // Not initialized, do nothing
        return Ok(());
    }

    let db_path = cvc_dir.join("index.db");
    // Name the commit, so the line this hook leaves in an agent's tool output
    // is exact evidence even when the agent committed quietly (`-q` prints no
    // summary): harness ingestion links the committing response from it.
    // Printed whenever something was linked, and on every commit that an
    // agent session may be capturing, where that evidence is needed: in a
    // checkout whose own Claude Code harness is installed, or, for user-scoped
    // installs, which leave no trace in the checkout, on a commit made from an
    // agent's session (its marker in the environment, see
    // `HarnessId::commit_marker`) in a repository where capture is
    // acknowledged. The line does not name the agent: ingest links only a
    // commit it finds in its own session's tool output, so the line links
    // nothing by itself. Both are decided by reading alone.
    let evidence_wanted = evidence_wanted(
        &HarnessId::commit_markers_in(|name| env::var_os(name)),
        |harness| privacy::capture_covers(repo, harness.channel()).unwrap_or(false),
        || cvc_core::claude_code::settings::installed(&layout),
    );

    // An agent's sandbox (Codex's `workspace-write` keeps `.git` read-only)
    // can leave the store unwritable to a commit that still happened. The
    // hook then writes nothing and warns of nothing, and still names the
    // commit where that evidence is wanted: the session's own ingest, which
    // runs outside the sandbox, links it from the agent's record later.
    if store_is_read_only(&cvc_dir, &db_path) {
        if evidence_wanted {
            match head_short_sha(repo) {
                Some(short) => println!(
                    "CVC: the CVC store is read-only here; nothing linked yet to commit {short}."
                ),
                None => println!(
                    "CVC: the CVC store is read-only here; nothing linked yet to this commit."
                ),
            }
        } else {
            eprintln!("CVC: the CVC store is read-only here; this commit was not linked.");
        }
        return Ok(());
    }

    let mut store = CvcStore::open_initialized(&db_path)?; // Hook caller still swallows all errors.

    let count = linker::link_current_commit_to_floating_nodes(repo, &store)?;

    // An agent session's thoughts are ingested after its commit, so the
    // linker here usually finds none of them: the line then says that the
    // session's next ingest links them. It still ends `to commit <sha>.`,
    // the evidence that ingest reads.
    match (count, head_short_sha(repo)) {
        (0, _) if !evidence_wanted => {}
        (0, Some(short)) => println!(
            "CVC: nothing linked here yet; an agent session's next ingest links its thoughts to commit {short}."
        ),
        (0, None) => println!(
            "CVC: nothing linked here yet; an agent session's next ingest links its thoughts to this commit."
        ),
        (count, Some(short)) => println!("CVC: Linked {count} thought(s) to commit {short}."),
        (count, None) => println!("CVC: Linked {count} thought(s) to this commit."),
    }
    let exact =
        cvc_core::squash::scan_for(repo, &mut store, true, std::time::Duration::from_secs(5))?;
    if exact > 0 {
        println!("CVC: Exactly relinked {exact} squashed thought(s).");
    }
    drop(store);
    start_opencode_sweep(repo, current_dir);

    Ok(())
}

/// Whether the post-commit hook names the commit for an agent session's
/// ingest: only for a commit made from an agent's session, recognised by the
/// marker each agent sets for the commands it runs (Claude Code
/// `CLAUDECODE=1`, Codex `CODEX_THREAD_ID`, OpenCode `OPENCODE_SESSION_ID`,
/// Cursor `CURSOR_AGENT=1`, Antigravity `ANTIGRAVITY_AGENT=1`), which Git's
/// hooks inherit (`markers`), and then
/// only where that agent may be recorded here: the capture acknowledgement
/// covers its channel (`covers`; coverage that cannot be read counts as
/// none), or, for Claude Code, this checkout's own harness is installed
/// (`claude_code_installed`). A person's commit, with no marker, gets no line.
fn evidence_wanted(
    markers: &[HarnessId],
    covers: impl Fn(HarnessId) -> bool,
    claude_code_installed: impl Fn() -> bool,
) -> bool {
    markers.iter().any(|harness| {
        covers(*harness) || (*harness == HarnessId::ClaudeCode && claude_code_installed())
    })
}

/// The payload of the OpenCode ingest a commit made from an OpenCode
/// session starts: the session OpenCode names in `OPENCODE_SESSION_ID`, read
/// through `var`, when it is one of OpenCode's session ids, and the
/// directory the commit ran in. `None` for anything else.
fn opencode_sweep_payload(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    directory: &Path,
) -> Option<String> {
    let session = var("OPENCODE_SESSION_ID")?.into_string().ok()?;
    let valid = session.len() <= 200
        && session.starts_with("ses_")
        && session.bytes().skip(4).all(|b| b.is_ascii_alphanumeric())
        && session.len() > 4;
    if !valid {
        return None;
    }
    let cwd = directory.to_str()?;
    Some(
        serde_json::json!({"session_id": session, "hook_event_name": "post-commit", "cwd": cwd})
            .to_string(),
    )
}

/// Starts, in the background and without waiting for it, the OpenCode ingest
/// of the session that made this commit (#194): the fallback for when CVC's
/// OpenCode plugin is not installed, so that what led to the commit is
/// recorded without the person running `cvc ingest opencode`. Only where the
/// acknowledgement covers OpenCode here. The ingest is the hook mode every
/// harness uses, which records only a session that started in this
/// repository; anything that goes wrong here is silent, as the commit
/// already happened.
fn start_opencode_sweep(repo: &Repository, directory: &Path) {
    let Some(payload) = opencode_sweep_payload(|name| env::var_os(name), directory) else {
        return;
    };
    if !privacy::capture_covers(repo, HarnessId::OpenCode.channel()).unwrap_or(false) {
        return;
    }
    let Ok(binary) = env::current_exe() else {
        return;
    };
    let mut command = std::process::Command::new(binary);
    command
        .args(["ingest", "opencode", "--hook"])
        .current_dir(directory)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Its own process group, so that it outlives the commit's.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let Ok(mut child) = command.spawn() else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(payload.as_bytes());
    }
}

/// Whether the CVC store of the repository the hook runs in is read-only
/// ([`store_is_read_only`]); `false` when that cannot be told, so that the
/// hook goes on and reports what it finds.
fn current_store_is_read_only() -> bool {
    let Ok(cwd) = env::current_dir() else {
        return false;
    };
    let Ok(layout) = RepositoryLayout::discover(&cwd) else {
        return false;
    };
    let dir = layout.cvc_dir();
    store_is_read_only(&dir, &dir.join("index.db"))
}

/// Whether the store at `db_path` exists and this process cannot write it or
/// its directory `cvc_dir` (where SQLite keeps its journal and CVC its
/// locks): a read-only file system, a sandbox that denies the write, or
/// permissions. Asked by opening the file for appending and, on Unix, by
/// `access(W_OK)` on the directory, neither of which changes anything; a
/// store that does not exist is not read-only (opening it reports what is
/// wrong).
fn store_is_read_only(cvc_dir: &Path, db_path: &Path) -> bool {
    if !db_path.is_file() {
        return false;
    }
    if let Err(error) = fs::OpenOptions::new().append(true).open(db_path) {
        return is_read_only_error(&error);
    }
    directory_is_read_only(cvc_dir)
}

#[cfg(unix)]
fn directory_is_read_only(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the call's duration.
    if unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0 {
        return false;
    }
    is_read_only_error(&std::io::Error::last_os_error())
}

#[cfg(not(unix))]
fn directory_is_read_only(_dir: &Path) -> bool {
    false
}

/// Whether `error` says a write was refused, rather than anything else.
fn is_read_only_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    ) {
        return true;
    }
    #[cfg(unix)]
    if matches!(
        error.raw_os_error(),
        Some(libc::EROFS) | Some(libc::EACCES) | Some(libc::EPERM)
    ) {
        return true;
    }
    false
}

/// The first twelve hex digits of HEAD's commit id: unambiguous in practice,
/// and within the 7 to 40 characters transcript ingestion accepts.
fn head_short_sha(repo: &Repository) -> Option<String> {
    let id = repo.head().ok()?.peel_to_commit().ok()?.id().to_string();
    Some(id[..12].to_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        evidence_wanted, is_null_oid, observe_pre_push, opencode_sweep_payload, recheck_line,
        warning_text,
    };
    use cvc_core::codex::hooks::Recheck;
    use cvc_core::harness::HarnessId;

    /// Public issue 260: a person's commit, with no agent marker, never gets
    /// the line, whatever is installed or covered; an agent's commit gets it
    /// where that agent may be recorded.
    #[test]
    fn only_a_commit_with_an_agent_marker_is_named_for_ingest() {
        let all = |_| true;
        assert!(!evidence_wanted(&[], all, || true));
        assert!(evidence_wanted(&[HarnessId::Codex], all, || false));
        assert!(!evidence_wanted(&[HarnessId::Codex], |_| false, || true));
        assert!(evidence_wanted(
            &[HarnessId::ClaudeCode],
            |_| false,
            || true
        ));
        assert!(!evidence_wanted(
            &[HarnessId::ClaudeCode],
            |_| false,
            || false
        ));
        assert!(evidence_wanted(
            &[HarnessId::Cursor, HarnessId::Codex],
            |harness| harness == HarnessId::Codex,
            || false
        ));
    }

    #[test]
    fn a_branch_switch_that_removed_cvcs_entries_says_so_in_one_line() {
        let file = ".codex/hooks.json";
        assert_eq!(recheck_line(Recheck::Nothing, file), None);
        for recheck in [
            Recheck::Tracked,
            Recheck::RemovedFile {
                ignore_unknown: false,
            },
            Recheck::RemovedFile {
                ignore_unknown: true,
            },
            Recheck::RemovedEntries {
                removed: 4,
                ignore_unknown: false,
            },
            Recheck::Unreadable {
                reason: "refusing to modify x: not valid JSON (\u{1b}[2J\nline)".into(),
                ignore_unknown: true,
            },
        ] {
            let line = recheck_line(recheck, file).unwrap();
            assert!(line.starts_with("CVC: ") && line.contains(file), "{line}");
            assert!(!line.contains('\n') && !line.contains('`'), "{line}");
            assert!(!line.contains('\u{1b}'), "{line}");
        }
        assert!(recheck_line(
            Recheck::RemovedEntries {
                removed: 4,
                ignore_unknown: false
            },
            file
        )
        .unwrap()
        .contains("your own entries in it stay"));
    }
    use git2::{Repository, Signature};
    use tempfile::TempDir;
    fn commit(
        repo: &Repository,
        reference: &str,
        parent: Option<git2::Oid>,
        body: &[u8],
    ) -> anyhow::Result<git2::Oid> {
        let mut b = repo.treebuilder(None)?;
        b.insert("a", repo.blob(body)?, git2::FileMode::Blob.into())?;
        let tree = repo.find_tree(b.write()?)?;
        let sig = Signature::now("test", "test@example.test")?;
        let parent = parent.map(|oid| repo.find_commit(oid)).transpose()?;
        let parents: Vec<_> = parent.iter().collect();
        Ok(repo.commit(Some(reference), &sig, &sig, "test", &tree, &parents)?)
    }
    fn setup() -> anyhow::Result<(TempDir, Repository, git2::Oid, git2::Oid)> {
        let temp = TempDir::new()?;
        let repo = Repository::init(temp.path())?;
        std::fs::create_dir_all(repo.path().join("cvc"))?;
        let base = commit(&repo, "refs/heads/main", None, b"base")?;
        let tip = commit(&repo, "refs/heads/feature", Some(base), b"feature")?;
        Ok((temp, repo, base, tip))
    }
    #[test]
    fn explicit_local_target_is_trusted_but_remote_head_and_malformed_are_not() -> anyhow::Result<()>
    {
        for configured in [true, false] {
            let (temp, repo, base, tip) = setup()?;
            if configured {
                repo.config()?
                    .set_str("cvc.targetBranch", "refs/heads/main")?;
            } else {
                repo.reference("refs/remotes/origin/main", base, true, "test")?;
                repo.reference_symbolic(
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/main",
                    true,
                    "test",
                )?;
            }
            let raw = format!(
                "refs/heads/feature {tip} refs/heads/feature {}\n",
                "0".repeat(40)
            );
            observe_pre_push(
                temp.path(),
                "origin",
                "https://example.test/repo.git",
                raw.as_bytes(),
            )?;
            observe_pre_push(
                temp.path(),
                "origin",
                "https://example.test/repo.git",
                b"malformed\n",
            )?;
            let db = rusqlite::Connection::open(repo.path().join("cvc/index.db"))?;
            let trusted: i64 = db.query_row(
                "SELECT COUNT(*) FROM range_observations WHERE trusted_local=1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(trusted, configured as i64);
        }
        Ok(())
    }

    /// The pre-push hook's input for a push of `refs/heads/feature` at `tip`.
    fn pushed_feature(tip: git2::Oid) -> String {
        format!(
            "refs/heads/feature {tip} refs/heads/feature {}\n",
            "0".repeat(40)
        )
    }

    /// The files under the repository's CVC directory (the index, its journal
    /// files, the locks) whose bytes contain `needle`.
    fn cvc_files_containing(repo: &Repository, needle: &[u8]) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        let mut directories = vec![repo.path().join("cvc")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                } else if std::fs::read(&path)
                    .unwrap()
                    .windows(needle.len())
                    .any(|window| window == needle)
                {
                    found.push(path);
                }
            }
        }
        found
    }

    #[test]
    fn a_push_to_a_url_is_observed_without_its_user_information() -> anyhow::Result<()> {
        let (temp, repo, _, tip) = setup()?;
        repo.config()?
            .set_str("cvc.targetBranch", "refs/heads/main")?;
        let raw = pushed_feature(tip);
        // A push to a URL that names no remote: Git passes the URL as both the
        // remote and its location.
        let url = "https://user:s3cret@host/o/r.git";
        observe_pre_push(temp.path(), url, url, raw.as_bytes())?;
        // A remote's name and an scp-like address are kept as they are.
        observe_pre_push(temp.path(), "origin", url, raw.as_bytes())?;
        observe_pre_push(
            temp.path(),
            "git@host:o/r.git",
            "git@host:o/r.git",
            raw.as_bytes(),
        )?;

        assert_eq!(
            cvc_files_containing(&repo, b"s3cret"),
            Vec::<std::path::PathBuf>::new()
        );
        let db = rusqlite::Connection::open(repo.path().join("cvc/index.db"))?;
        let observations = db
            .prepare(
                "SELECT source_key, source_remote, origin, trusted_local FROM range_observations ORDER BY source_key",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let observed = |remote: &str| {
            (
                format!("pre-push:{remote}:refs/heads/feature"),
                Some(remote.to_owned()),
                "pre_push".to_owned(),
                1,
            )
        };
        assert_eq!(
            observations,
            [
                observed("git@host:o/r.git"),
                observed("https://host/o/r.git"),
                observed("origin"),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_push_to_a_url_whose_host_cannot_be_located_is_not_observed() -> anyhow::Result<()> {
        for url in [
            "https://user:s3cret@/o/r.git",
            "https://user:s3cret@:443/o/r.git",
            "://user:s3cret@host/o/r.git",
        ] {
            let (temp, repo, _, tip) = setup()?;
            repo.config()?
                .set_str("cvc.targetBranch", "refs/heads/main")?;
            let error = observe_pre_push(temp.path(), url, url, pushed_feature(tip).as_bytes())
                .expect_err(url);
            // What the hook's warning says names no part of the URL.
            assert_eq!(
                error.to_string(),
                "invalid range: pre-push remote URL has no host that can be located"
            );
            let db = rusqlite::Connection::open(repo.path().join("cvc/index.db"))?;
            for table in [
                "range_observations",
                "range_evidence",
                "range_source_snapshots",
            ] {
                let rows: i64 =
                    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })?;
                assert_eq!(rows, 0, "{url}: {table}");
            }
            drop(db);
            assert_eq!(
                cvc_files_containing(&repo, b"s3cret"),
                Vec::<std::path::PathBuf>::new(),
                "{url}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_warning_cannot_act_on_the_terminal_and_names_no_user_information() {
        // A transport error that quotes a URL as libgit2 does, with an erase,
        // an OSC 52 clipboard write, a right-to-left override and a line
        // separator in it.
        let error = anyhow::anyhow!(
            "Git error: failed to resolve path 'file://user:s3cret@localhost/x\u{1b}[2J\u{1b}]52;c;SGVsbG8=\u{7}\u{202e}\u{2028}.git'"
        );
        assert_eq!(
            warning_text(&error),
            "Git error: failed to resolve path 'file://localhost/x?[2J?]52;c;SGVsbG8=???.git'"
        );
        // The causes, when a warning prints them, are one line each as before.
        let chained = anyhow::anyhow!("inner\u{1b}[1A").context("outer");
        assert_eq!(warning_text(&format!("{chained:#}")), "outer: inner?[1A");
        // Text with nothing to change is printed as it is.
        assert_eq!(
            warning_text(&"remote is not configured"),
            "remote is not configured"
        );
    }

    #[test]
    fn an_opencode_commit_starts_an_ingest_of_its_own_session_only() {
        let env = |value: &'static str| {
            move |name: &str| (name == "OPENCODE_SESSION_ID").then(|| value.into())
        };
        let directory = std::env::temp_dir();
        let payload: serde_json::Value = serde_json::from_str(
            &opencode_sweep_payload(env("ses_0000000000000000000000000a"), &directory).unwrap(),
        )
        .unwrap();
        assert_eq!(payload["session_id"], "ses_0000000000000000000000000a");
        assert_eq!(payload["hook_event_name"], "post-commit");
        assert_eq!(payload["cwd"], directory.to_str().unwrap());
        for value in ["", "ses_", "ses_a b", "ses_../x", "abc", "ses_x;rm"] {
            assert_eq!(
                opencode_sweep_payload(env(value), &directory),
                None,
                "{value}"
            );
        }
        assert_eq!(opencode_sweep_payload(|_| None, &directory), None);
    }

    #[test]
    fn only_the_all_zero_object_id_is_the_null_ref() {
        assert!(is_null_oid(&"0".repeat(40)));
        assert!(is_null_oid(&"0".repeat(64)));
        for other in [
            String::new(),
            "0".repeat(39),
            "0".repeat(41),
            "0".repeat(63),
            "0".repeat(65),
            format!("{}1", "0".repeat(39)),
            format!("{}x", "0".repeat(39)),
            "1".repeat(40),
        ] {
            assert!(!is_null_oid(&other), "{other:?}");
        }
    }
}
