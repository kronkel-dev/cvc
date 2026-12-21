use anyhow::{Context, Result};
use git2::ErrorCode;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// What happened to a single hook file during `install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookAction {
    Created,
    Appended,
    /// An older version of the managed block was replaced in place by the
    /// current one (everything around it untouched).
    Updated,
    AlreadyPresent,
    /// The hook file already exists and is not a shell script (a Python or Perl
    /// hook, a compiled program), so appending shell text to it would break it
    /// and, with it, the Git command that ran it. The file was not touched.
    SkippedNotShell,
    /// The hook file holds a CVC block newer than this build writes (or one
    /// whose version it cannot read), so this build leaves the file exactly
    /// as it is rather than replace a newer block with an older one.
    SkippedNewer,
}

/// Outcome of installing a single hook, for callers to report as they see fit.
///
/// `install` must not print or log directly: it is shared by cvc-cli (where
/// stdout is a normal terminal), cvc-lsp, and cvc-mcp (both stdio JSON-RPC
/// servers where writing anything but framed protocol messages to stdout
/// corrupts the stream for any client). Callers decide how/whether to surface
/// this.
#[derive(Debug, Clone)]
pub struct HookInstallOutcome {
    pub hook_name: &'static str,
    pub hook_path: PathBuf,
    pub action: HookAction,
}

/// The managed `post-checkout` hook, appended to (or written as) the hook file.
///
/// It exists to propagate the harnesses whose hooks live in each checkout
/// (Claude Code, Codex's, Antigravity's and Cursor's project hooks and
/// OpenCode's project plugin) into a new worktree, so it
/// stays out of the way of every other checkout: Git runs `post-checkout` as
/// `<previous HEAD> <new HEAD> <branch flag>`, and only a checkout that starts
/// from the null ref with the flag set to 1 (`git worktree add`, `git clone`)
/// is relevant. The `case` filters on exactly that without starting `cvc`, so
/// file checkouts, and `git checkout`/`git switch` in a checkout without a
/// `.codex/hooks.json`, `.opencode/plugins/cvc-capture.js`,
/// `.agents/hooks.json`, `.cursor/hooks.json` or `.grok/hooks/cvc.json`, pay
/// for a shell pattern match and five file tests, and nothing else. The
/// binary it runs narrows this further: it acts only inside a linked
/// worktree.
///
/// The one other case is a branch switch (a real previous ref, flag 1) in a
/// checkout that has a `.codex/hooks.json`, an `.agents/hooks.json`, a
/// `.cursor/hooks.json`, a `.grok/hooks/cvc.json` or an OpenCode plugin: the
/// branch
/// now checked out may have a `.gitignore` that un-ignores it, and CVC's
/// entries in it, or CVC's plugin, hold the machine-specific path of `cvc`.
/// The block then runs only the binary of the record of each harness whose
/// file is there, which removes CVC's entries or plugin if Git no longer
/// ignores the file ([`crate::codex::hooks::recheck_after_checkout`],
/// [`crate::opencode::plugin::recheck_after_checkout`],
/// [`crate::antigravity::hooks::recheck_after_checkout`],
/// [`crate::cursor::hooks::recheck_after_checkout`]); a record or binary
/// it cannot use there is reported on one line.
///
/// It runs the binary named in the repository's harness record
/// (`<common dir>/cvc/harness/claude-code.path`, see
/// [`crate::claude_code::harness_record`]), in `codex.path`, in
/// `opencode.path`, in `antigravity.path` and in `cursor.path`, each record
/// on its own, so
/// that a record naming an older cvc, which knows none of those agents, does
/// not keep the others
/// from running; a binary several name runs once. Each
/// binary installs every harness it knows whose record is there, and
/// creates only what is not there yet. Nothing else runs:
/// no `PATH` lookup,
/// which can find a stale `cvc` or a launcher that downloads on every run, and
/// no `$HOME`, which a GUI-started Git may not have. A record that exists but
/// cannot be used (a symlink or a symlinked directory, unreadable, empty, not
/// an absolute path), and a binary that is missing or not an executable file,
/// are each reported on exactly one line, with echoed paths cut to 200
/// bytes (a path holding a control character is not echoed at all); only
/// the absence of a record is silent. A usable record is exactly one line,
/// an absolute path (a drive-letter path only in Windows builds, as the Rust
/// half reads it), and the messages hold no backtick, which a heredoc left
/// open above the block would expand (#165). It uses only shell
/// builtins besides `git` itself, works under `set -u`, and ends by restoring
/// the status the script had when it started, because the hook's exit status
/// becomes the exit status of `git checkout`, `git switch` and
/// `git worktree add`: it must not turn a user hook's success into failure,
/// nor hide its failure.
///
/// # What the shell block does not check
///
/// It cannot check the record's owner or mode portably, and does not try. The
/// ownership and permission checks live in the Rust half
/// ([`crate::claude_code::harness_record::read_record`]) and govern what is
/// *written into settings*, not which program this block starts: it starts the
/// recorded binary first. The trust boundary is write access to the common Git
/// directory, which also lets anyone edit `hooks/post-checkout` directly.
///
/// # Markers and versions
///
/// The block is wrapped in a begin line that carries its version and an end
/// line. Installing is idempotent on the markers, and an installed block with a
/// different version is replaced in place (never appended a second time), so a
/// later change to the block upgrades it where it stands, with the user's
/// content above and below untouched. A block newer than this build's is left
/// alone ([`HookAction::SkippedNewer`]). Bump the version (and
/// `POST_CHECKOUT_VERSION`) when the block changes.
macro_rules! post_checkout_block {
    ($absolute:literal) => {
        concat!(
            r#"
# CVC Hook: post-checkout begin (v6)
cvc_status=$?
cvc_mode=
case "${3:-}:${1:-}" in
1:*[!0]*)
    if [ -f .codex/hooks.json ] || [ -f .opencode/plugins/cvc-capture.js ] ||
        [ -f .agents/hooks.json ] || [ -f .cursor/hooks.json ] ||
        [ -f .grok/hooks/cvc.json ]; then
        cvc_mode=switch
    fi
    ;;
1:) ;;
1:*) cvc_mode=new ;;
esac
if [ -n "$cvc_mode" ]; then
    cvc_common=$(git rev-parse --git-common-dir 2>/dev/null) || cvc_common=
    cvc_dir="$cvc_common/cvc/harness"
    cvc_stop=
    cvc_ran=
    for cvc_harness in claude-code codex opencode antigravity cursor; do
        [ -z "$cvc_stop" ] || break
        case "$cvc_harness" in
        claude-code)
            cvc_agent='Claude Code'
            cvc_what='Claude Code hooks'
            cvc_file=
            cvc_file2=
            ;;
        codex)
            cvc_agent=Codex
            cvc_what='Codex hooks'
            cvc_file=.codex/hooks.json
            cvc_file2=
            ;;
        opencode)
            cvc_agent=OpenCode
            cvc_what='OpenCode plugin'
            cvc_file=.opencode/plugins/cvc-capture.js
            cvc_file2=
            ;;
        antigravity)
            cvc_agent=Antigravity
            cvc_what='Antigravity hook'
            cvc_file=.agents/hooks.json
            cvc_file2=
            ;;
        *)
            cvc_agent=Cursor
            cvc_what='Cursor hooks'
            cvc_file=.grok/hooks/cvc.json
            cvc_file2=.cursor/hooks.json
            ;;
        esac
        # After a branch switch only the files that hold the path of cvc
        # are checked, each by its own record's binary.
        if [ "$cvc_mode" = switch ]; then
            { [ -n "$cvc_file" ] && [ -f "$cvc_file" ]; } ||
                { [ -n "$cvc_file2" ] && [ -f "$cvc_file2" ]; } || continue
            [ -f "$cvc_file" ] || cvc_file=$cvc_file2
        fi
        cvc_record="$cvc_dir/$cvc_harness.path"
        cvc_bin=
        cvc_more=
        cvc_state=none
        if [ -n "$cvc_common" ]; then
            # A directory of records that cannot be used is reported once,
            # for the first harness, and ends the search.
            if [ -L "$cvc_dir" ] || { [ -e "$cvc_dir" ] && [ ! -d "$cvc_dir" ]; }; then
                cvc_state=bad
                cvc_stop=1
            elif [ -L "$cvc_record" ]; then
                cvc_state=bad
            elif [ -e "$cvc_record" ]; then
                cvc_state=bad
                # Exactly one line, as the Rust half reads the record.
                if [ -f "$cvc_record" ] && [ -r "$cvc_record" ] && {
                    { IFS= read -r cvc_bin || [ -n "$cvc_bin" ]; } &&
                        ! { IFS= read -r cvc_more || [ -n "$cvc_more" ]; }
                } 2>/dev/null < "$cvc_record"; then
                    case "$cvc_bin" in
                    "#,
            $absolute,
            r#") cvc_state=run ;;
                    esac
                fi
            fi
        fi
        cvc_problem=
        case "$cvc_state" in
        bad) cvc_problem=record ;;
        run)
            if [ ! -e "$cvc_bin" ]; then
                cvc_problem=missing
            elif [ "$cvc_bin" = "$cvc_ran" ]; then
                :
            elif [ -f "$cvc_bin" ] && [ -x "$cvc_bin" ]; then
                "$cvc_bin" hook post-checkout "$@" || :
                cvc_ran=$cvc_bin
            else
                cvc_problem=executable
            fi
            ;;
        esac
        cvc_show_record=$cvc_record
        case "$cvc_show_record" in
        *[[:cntrl:]]*) cvc_show_record='(a path with control characters)' ;;
        esac
        cvc_show_bin=$cvc_bin
        case "$cvc_show_bin" in
        *[[:cntrl:]]*) cvc_show_bin='(a path with control characters)' ;;
        esac
        if [ -n "$cvc_problem" ] && [ "$cvc_mode" = switch ]; then
            printf 'CVC: %s was not checked against this branch: the %s harness record or the cvc it names is unusable; see "cvc harness status %s"\n' "$cvc_file" "$cvc_agent" "$cvc_harness" >&2 || :
        else
            case "$cvc_problem" in
            record)
                printf 'CVC: %s not installed in this worktree: the harness record %.200s is unusable; run "cvc harness install %s" here\n' "$cvc_what" "$cvc_show_record" "$cvc_harness" >&2 || :
                ;;
            missing)
                printf 'CVC: %s not installed in this worktree: %.200s does not exist; run "cvc harness install %s" here\n' "$cvc_what" "$cvc_show_bin" "$cvc_harness" >&2 || :
                ;;
            executable)
                printf 'CVC: %s not installed in this worktree: %.200s is not an executable file; run "cvc harness install %s" here\n' "$cvc_what" "$cvc_show_bin" "$cvc_harness" >&2 || :
                ;;
            esac
        fi
    done
fi
(exit "$cvc_status")
# CVC Hook: post-checkout end
"#
        )
    };
}

/// The version of the managed `post-checkout` block this build writes, which
/// [`POST_CHECKOUT_HOOK`]'s begin line says (tied by a test).
pub const POST_CHECKOUT_VERSION: u32 = 6;

#[cfg(windows)]
pub const POST_CHECKOUT_HOOK: &str = post_checkout_block!(r"/*|[A-Za-z]:/*|[A-Za-z]:\\*");
#[cfg(not(windows))]
pub const POST_CHECKOUT_HOOK: &str = post_checkout_block!("/*");

/// The version of the managed blocks in `post-commit`, `pre-push`,
/// `post-merge` and `post-rewrite` this build writes, and the newest it can
/// run: a block passes its version to the binary it starts in
/// [`HOOK_BLOCK_ENV`], and `cvc hook` declines a block newer than this (see
/// [`newer_block_refusal`]). Bump it when the block changes in a way an older
/// binary must not run.
pub const CORE_BLOCK_VERSION: u32 = 1;

/// The environment variable a managed core block sets for the binary it
/// starts, holding the block's version.
pub const HOOK_BLOCK_ENV: &str = "CVC_HOOK_BLOCK";

/// The file, below `<common git dir>/cvc/harness/`, that names the `cvc`
/// binary the managed core blocks run: `git-hooks.path`, the same one-line
/// format and checks as the harness records ([`crate::harness::record`]).
pub const BINARY_RECORD_NAME: &str = "git-hooks";

/// The one-line blocks every release before the marked blocks installed, by
/// hook. They are what an older cvc looks for, so each marked block carries
/// its own one inside a branch that never runs (see [`core_block`]).
const LEGACY_POST_COMMIT: &str = "# CVC Hook\ncvc hook post-commit || :";
const LEGACY_PRE_PUSH: &str = "# CVC Hook\ncvc hook pre-push \"$@\" || :";
const LEGACY_POST_MERGE: &str = "# CVC Hook\ncvc hook post-merge \"$@\" || :";
const LEGACY_POST_REWRITE: &str = "# CVC Hook\ncvc hook post-rewrite \"$@\" || :";

/// The hooks CVC has always managed: they observe commits, pushes, merges and
/// rewrites, with the arguments each passes on and its legacy one-line block.
/// Each is reported like any other (`post-rewrite` too, #209).
const CORE_HOOKS: [(&str, &str, &str); 4] = [
    ("post-commit", "", LEGACY_POST_COMMIT),
    ("pre-push", " \"$@\"", LEGACY_PRE_PUSH),
    ("post-merge", " \"$@\"", LEGACY_POST_MERGE),
    ("post-rewrite", " \"$@\"", LEGACY_POST_REWRITE),
];

/// The shell patterns that the record's path must match before the block
/// starts it. A drive-letter path is absolute only on Windows; on Unix it
/// would be started relative to the hook's working directory.
#[cfg(windows)]
const ABSOLUTE_PATTERN: &str = r"/*|[A-Za-z]:/*|[A-Za-z]:\\*";
#[cfg(not(windows))]
const ABSOLUTE_PATTERN: &str = "/*";

/// The managed block of one core hook. `@NAME@` is the hook, `@ARGS@` what it
/// passes on, `@LEGACY@` its legacy one-line block, `@ABSOLUTE@` the
/// absolute-path patterns, `@VERSION@` [`CORE_BLOCK_VERSION`], `@GUARD@`
/// the line that marks a failed hook before the block (see [`core_block`]).
const CORE_BLOCK_TEMPLATE: &str = r#"
# CVC Hook: @NAME@ begin (v@VERSION@)
cvc_status=$?
if false; then
@LEGACY@
fi
cvc_common=$(git rev-parse --git-common-dir 2>/dev/null) || cvc_common=
if [ -n "$cvc_common" ] && [ -d "$cvc_common/cvc" ]; then
    cvc_record="$cvc_common/cvc/harness/git-hooks.path"
    cvc_bin=
    cvc_more=
    cvc_state=bad
@GUARD@
    if [ "$cvc_state" = failed ]; then
        :
    elif [ -L "$cvc_common/cvc/harness" ] || [ -L "$cvc_record" ]; then
        :
    elif [ ! -e "$cvc_record" ]; then
        cvc_state=none
    elif [ -f "$cvc_record" ] && [ -r "$cvc_record" ] && {
        { IFS= read -r cvc_bin || [ -n "$cvc_bin" ]; } &&
            ! { IFS= read -r cvc_more || [ -n "$cvc_more" ]; }
    } 2>/dev/null < "$cvc_record"; then
        case "$cvc_bin" in
        @ABSOLUTE@) cvc_state=run ;;
        esac
    fi
    cvc_show_record=$cvc_record
    case "$cvc_show_record" in
    *[[:cntrl:]]*) cvc_show_record='(a path with control characters)' ;;
    esac
    cvc_show_bin=$cvc_bin
    case "$cvc_show_bin" in
    *[[:cntrl:]]*) cvc_show_bin='(a path with control characters)' ;;
    esac
    case "$cvc_state" in
    failed)
        printf 'CVC: @NAME@ hook skipped: the hook it is appended to exited with status %.20s\n' "$cvc_status" >&2 || :
        ;;
    none)
        printf 'CVC: @NAME@ hook skipped: no cvc binary is recorded for this repository; run "cvc init" here\n' >&2 || :
        ;;
    bad)
        printf 'CVC: @NAME@ hook skipped: the binary record %.200s is unusable; run "cvc init" here\n' "$cvc_show_record" >&2 || :
        ;;
    *)
        if [ ! -e "$cvc_bin" ]; then
            printf 'CVC: @NAME@ hook skipped: the recorded cvc %.200s does not exist; run "cvc init" here\n' "$cvc_show_bin" >&2 || :
        elif [ -f "$cvc_bin" ] && [ -x "$cvc_bin" ]; then
            CVC_HOOK_BLOCK=@VERSION@ "$cvc_bin" hook @NAME@@ARGS@ || :
        else
            printf 'CVC: @NAME@ hook skipped: the recorded cvc %.200s is not an executable file; run "cvc init" here\n' "$cvc_show_bin" >&2 || :
        fi
        ;;
    esac
fi
(exit "$cvc_status")
# CVC Hook: @NAME@ end
"#;

/// The managed block of one core hook, appended to (or written as) its hook
/// file.
///
/// It runs the `cvc` binary named in the repository's binary record,
/// `<common dir>/cvc/harness/git-hooks.path` ([`write_binary_record`]), and
/// never a `cvc` found on `PATH`, which can be an older release whose linker
/// would link what the current one refuses. The record is in the common
/// directory, so every linked worktree runs the same binary. Like the
/// `post-checkout` block it uses only shell builtins besides `git`, works
/// under `set -u`, and keeps the exit status of the hook it is appended to.
/// In `pre-push`, when that status is not zero, it starts nothing and says so
/// on one line.
///
/// Outside a CVC-initialized repository (no `<common dir>/cvc`, as when a
/// global `core.hooksPath` runs it everywhere) it does nothing and says
/// nothing. Inside one, a missing or unusable record and a recorded binary
/// that is missing or not an executable file are each reported on exactly one
/// line with echoed paths cut to 200 bytes (a path holding a control
/// character is not echoed at all), and nothing runs. The record
/// must be one absolute path on one line (a drive-letter path only on
/// Windows), and a symlinked record or record directory is refused; the
/// owner and mode checks are the Rust half's, as for `post-checkout`. The
/// messages hold no backticks, which a heredoc left open above the block
/// would expand.
///
/// The binary is started with [`HOOK_BLOCK_ENV`] set to the block's version,
/// so a binary older than the block declines it ([`newer_block_refusal`]).
///
/// # Older releases
///
/// A release before the marked blocks recognises its own block by the text
/// `# CVC Hook\ncvc hook <name> ...` and appends that block, which runs bare
/// `cvc`, to any hook file without it. Every marked block carries that text
/// in an `if false` branch that never runs, so an older cvc (an older
/// `cvc-lsp` or `cvc-mcp` starting up, or a stale `cvc init` on `PATH`)
/// finds its block "already present" and adds nothing.
fn core_block(name: &str, args: &str, legacy: &str) -> String {
    // Git does not push when `pre-push` fails, so CVC's own pre-push work
    // (range observation, automatic push) has nothing to do then. The other
    // hooks run after their Git operation is done, whatever they return.
    let guard = if name == "pre-push" {
        "    [ \"$cvc_status\" = 0 ] || cvc_state=failed\n"
    } else {
        ""
    };
    CORE_BLOCK_TEMPLATE
        .replace("@GUARD@\n", guard)
        .replace("@LEGACY@", legacy)
        .replace("@ABSOLUTE@", ABSOLUTE_PATTERN)
        .replace("@ARGS@", args)
        .replace("@NAME@", name)
        .replace("@VERSION@", &CORE_BLOCK_VERSION.to_string())
}

/// The note `cvc hook` prints, instead of running, when the block that
/// started it is newer than this build understands: `value` is
/// [`HOOK_BLOCK_ENV`] as the process got it. `None` means run: the variable
/// is absent (a hand-written call or a legacy block), or names a version this
/// build can run. A value that is not a version is declined too.
pub fn newer_block_refusal(value: Option<&std::ffi::OsStr>, own_version: &str) -> Option<String> {
    let value = value?;
    let version = value.to_str().and_then(|text| text.parse::<u32>().ok());
    match version {
        Some(version) if version <= CORE_BLOCK_VERSION => None,
        _ => Some(format!(
            "CVC: hook skipped: this Git hook was installed by a newer cvc than the recorded {own_version}; run \"cvc init\" here with the cvc you use"
        )),
    }
}

/// The line a hand-written, non-shell hook has to call for a managed hook, and
/// what that call enables; for callers that report [`HookAction::SkippedNotShell`].
pub fn manual_invocation(hook_name: &str) -> Option<(&'static str, &'static str)> {
    match hook_name {
        "post-commit" => Some(("cvc hook post-commit", "linking recent thoughts to commits")),
        "pre-push" => Some((
            "cvc hook pre-push \"$@\"",
            "push-range observation and automatic push",
        )),
        "post-merge" => Some((
            "cvc hook post-merge \"$@\"",
            "the post-merge pull and squash scan",
        )),
        "post-rewrite" => Some((
            "cvc hook post-rewrite \"$@\"",
            "relinking after amend and rebase",
        )),
        "post-checkout" => Some((
            "cvc hook post-checkout \"$@\"",
            "Claude Code capture hooks in new worktrees",
        )),
        _ => None,
    }
}

/// Where the binary record lives for this repository (it may not exist).
pub fn binary_record_path(layout: &crate::repository::RepositoryLayout) -> PathBuf {
    crate::harness::record::named_record_path(layout, BINARY_RECORD_NAME)
}

/// Records `binary` as the `cvc` the managed core blocks run, atomically and
/// with the harness records' checks (see [`crate::harness::record`]). The CVC
/// directory must already exist.
pub fn write_binary_record(
    layout: &crate::repository::RepositoryLayout,
    binary: &Path,
) -> Result<()> {
    crate::harness::record::write_named_record(layout, BINARY_RECORD_NAME, binary)
}

/// Reads the binary record: `Ok(None)` when there is none, an error when it
/// is there but unusable (see [`crate::harness::record::read_record`]).
pub fn read_binary_record(layout: &crate::repository::RepositoryLayout) -> Result<Option<PathBuf>> {
    crate::harness::record::read_named_record(layout, BINARY_RECORD_NAME)
}

/// Whether an install may create and append hook blocks, or only bring the
/// blocks already there up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Install,
    UpgradeOnly,
}

/// Installs the four long-standing hooks (`post-commit`, `pre-push`,
/// `post-merge`, `post-rewrite`). `post-checkout` is deliberately not among
/// them; see [`install_post_checkout`].
pub fn install(repo_root: &Path) -> Result<Vec<HookInstallOutcome>> {
    // Discovery gives us both common storage and the actual active worktree.
    // The latter matters because Git resolves a relative hooksPath from it.
    let layout = crate::repository::RepositoryLayout::discover(repo_root)
        .context("Failed to discover git repository")?;
    install_layout(&layout)
}

/// Installs the four long-standing hooks for an already validated layout
/// without rediscovering a caller-controlled pathname. This is what the MCP
/// and LSP servers call on startup, so it must keep doing exactly this:
/// `post-checkout` changes what happens when a worktree is created and is
/// installed only by the commands that mean it ([`install_all`],
/// [`install_post_checkout`]). It never writes the binary record: a server's
/// own executable is not a `cvc`.
pub fn install_layout(
    layout: &crate::repository::RepositoryLayout,
) -> Result<Vec<HookInstallOutcome>> {
    install_core(&hooks_dir(layout)?, Mode::Install)
}

/// Brings the core blocks already installed up to date, in place, and
/// creates or appends nothing: for `cvc harness install`, which must not
/// re-create a hook the user removed. Only hooks that changed, or that hold a
/// block newer than this build, are reported.
pub fn upgrade_core(
    layout: &crate::repository::RepositoryLayout,
) -> Result<Vec<HookInstallOutcome>> {
    install_core(&hooks_dir(layout)?, Mode::UpgradeOnly)
}

fn install_core(hooks_dir: &Path, mode: Mode) -> Result<Vec<HookInstallOutcome>> {
    CORE_HOOKS
        .iter()
        .filter_map(|(name, args, legacy)| {
            install_hook(
                hooks_dir,
                name,
                &core_block(name, args, legacy),
                CORE_BLOCK_VERSION,
                Some(legacy),
                mode,
            )
            .transpose()
        })
        .collect()
}

/// What `cvc init` installs: the four long-standing hooks and `post-checkout`.
pub fn install_all(
    layout: &crate::repository::RepositoryLayout,
) -> Result<Vec<HookInstallOutcome>> {
    let hooks_dir = hooks_dir(layout)?;
    let mut outcomes = install_core(&hooks_dir, Mode::Install)?;
    outcomes.push(install_post_checkout_in(&hooks_dir)?);
    Ok(outcomes)
}

/// Installs only the managed `post-checkout` hook, which `cvc harness install`
/// needs and which must not re-create any other hook the user removed.
pub fn install_post_checkout(
    layout: &crate::repository::RepositoryLayout,
) -> Result<HookInstallOutcome> {
    install_post_checkout_in(&hooks_dir(layout)?)
}

fn install_post_checkout_in(hooks_dir: &Path) -> Result<HookInstallOutcome> {
    Ok(install_hook(
        hooks_dir,
        "post-checkout",
        POST_CHECKOUT_HOOK,
        POST_CHECKOUT_VERSION,
        None,
        Mode::Install,
    )?
    .expect("post-checkout is always reported"))
}

/// Git's effective hooks directory for this layout, created when missing.
fn hooks_dir(layout: &crate::repository::RepositoryLayout) -> Result<PathBuf> {
    let worktree_root = layout.worktree_root()?;
    let repo = layout.repository();
    let mut hooks_dir = layout.common_git_dir().join("hooks");
    let config = repo.config().context("Failed to read Git configuration")?;
    match config.get_path("core.hooksPath") {
        Ok(path) => {
            // libgit2's pathname accessor performs Git's supported `~` and
            // `%(prefix)` expansion. Keep the resulting path byte-safe until
            // this explicit validation, then resolve relative paths from the
            // discovered worktree as Git does.
            if path.to_str().is_none() {
                anyhow::bail!("core.hooksPath is not valid UTF-8");
            }
            hooks_dir = if path.is_absolute() {
                path
            } else {
                worktree_root.join(path)
            };
        }
        Err(error) if error.code() == ErrorCode::NotFound => {}
        Err(error) => return Err(error).context("Failed to read core.hooksPath"),
    }

    if !hooks_dir.exists() {
        fs::create_dir_all(&hooks_dir).context(format!(
            "Failed to create hooks directory at {:?}",
            hooks_dir
        ))?;
    }
    Ok(hooks_dir)
}

/// Whether text appended to this hook file will be run by a POSIX-family
/// shell: it has no `#!` line (Git then runs it with `sh`), or its interpreter
/// is `sh`, `bash`, `dash`, `zsh`, `ksh`, `ash` or `mksh`, directly or through
/// `env`. Anything else (`python`, `perl`, `node`, `fish`, ...) would choke on
/// shell text, and Git returns the hook's status from `git checkout` and
/// `git worktree add`.
fn runs_under_a_posix_shell(content: &str) -> bool {
    let first = content.lines().next().unwrap_or("");
    let first = first.trim_start_matches('\u{feff}').trim_end_matches('\r');
    let Some(rest) = first.strip_prefix("#!") else {
        return true;
    };
    fn base(program: &str) -> &str {
        program.rsplit(['/', '\\']).next().unwrap_or(program)
    }
    let mut words = rest.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let mut interpreter = base(program);
    if interpreter == "env" {
        // `env [-S] [NAME=value ...] interpreter [args]`
        match words.find(|word| !word.starts_with('-') && !word.contains('=')) {
            Some(word) => interpreter = base(word),
            None => return false,
        }
    }
    matches!(
        interpreter,
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" | "mksh"
    )
}

/// A line without its line ending.
fn bare(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// What a line says about a marked block of `hook`: not a begin marker
/// (`None`), or one with the version it carries (`Some(None)` when it carries
/// none that can be read, which is treated like a newer one).
fn begin_marker_version(line: &str, hook: &str) -> Option<Option<u32>> {
    let rest = bare(line).strip_prefix(&format!("# CVC Hook: {hook} begin"))?;
    let digits: String = rest
        .strip_prefix(" (v")
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some(digits.parse().ok())
}

/// Whether `line` is the command line of a legacy one-line block of `hook`
/// (every form released: with and without `"$@"` and `|| :`, pre-push's
/// oldest `cvc push` and post-merge's oldest `cvc pull`).
fn is_legacy_command(line: &str, hook: &str) -> bool {
    let line = bare(line).trim();
    if hook == "pre-push" && (line == "cvc push" || line.starts_with("cvc push ")) {
        return true;
    }
    // v0.2.0 to v0.3.8 pulled from post-merge directly.
    if hook == "post-merge" && line == "cvc pull" {
        return true;
    }
    let Some(rest) = line.strip_prefix(&format!("cvc hook {hook}")) else {
        return false;
    };
    matches!(rest, "" | " || :" | " \"$@\"" | " \"$@\" || :")
}

/// What to do with one hook file, decided from its text alone.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The current block is there and nothing else of ours: leave it.
    Unchanged,
    /// Write this text: an older block (marked, or legacy one-line) was
    /// brought up to date in place, everything around it kept.
    Update(String),
    /// Nothing of ours is there: append the block.
    Append,
    /// A block newer than this build (or of no readable version) is there:
    /// leave the file exactly as it is.
    Newer,
    /// The file is not a shell script: leave it.
    NotShell,
}

/// Decides what installing `block` (version `version`) into a hook file with
/// `content` does. `legacy` is the hook's legacy one-line block, when it had
/// one; a legacy block counts as older than any marked one.
///
/// The first block of ours (marked or legacy) is replaced in place by the
/// current one and any further ones are dropped; everything else is kept byte
/// for byte. A begin marker without its end marker is an error rather than a
/// guess about how much of the file is ours.
fn plan_hook(
    content: &str,
    hook: &str,
    block: &str,
    version: u32,
    legacy: Option<&str>,
) -> Result<Plan> {
    let wanted = block.trim();
    let legacy_marker = legacy.and_then(|text| text.lines().next());
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let mut replaced = String::with_capacity(content.len() + block.len());
    let mut placed = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if let Some(found) = begin_marker_version(line, hook) {
            match found {
                Some(found) if found <= version => {}
                _ => return Ok(Plan::Newer),
            }
            let end = format!("# CVC Hook: {hook} end");
            let Some(offset) = lines[index + 1..]
                .iter()
                .position(|inner| bare(inner) == end)
            else {
                anyhow::bail!(
                    "the {hook} hook has a CVC begin marker without its end marker; repair or remove that block by hand"
                );
            };
            index += offset + 2;
        } else if legacy_marker.is_some_and(|marker| bare(line) == marker)
            && lines
                .get(index + 1)
                .is_some_and(|next| is_legacy_command(next, hook))
        {
            index += 2;
        } else {
            replaced.push_str(line);
            index += 1;
            continue;
        }
        if !placed {
            replaced.push_str(wanted);
            replaced.push('\n');
            placed = true;
        }
    }
    if placed {
        return Ok(if replaced == content {
            Plan::Unchanged
        } else {
            Plan::Update(replaced)
        });
    }
    if !runs_under_a_posix_shell(content) {
        return Ok(Plan::NotShell);
    }
    Ok(Plan::Append)
}

/// Replaces `path` with `content` through a temporary file in the same
/// directory, so a Git command running the hook at that moment sees the old
/// file or the new one, never a torn one. The mode is kept.
fn replace_file(path: &Path, content: &str) -> Result<()> {
    let dir = path.parent().context("hook file has no directory")?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("hook file name is not UTF-8")?;
    let temporary = dir.join(format!(".{name}.cvc-{}.tmp", uuid::Uuid::new_v4()));
    let permissions = fs::metadata(path)?.permissions();
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&temporary, permissions)?;
        fs::rename(&temporary, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("failed to update {}", path.display()));
    }
    Ok(())
}

/// Installs one managed hook into `hooks_dir`. `None` means the hook is not
/// reported: in [`Mode::UpgradeOnly`], anything that was not brought up to
/// date.
fn install_hook(
    hooks_dir: &Path,
    hook_name: &'static str,
    block: &str,
    version: u32,
    legacy: Option<&str>,
    mode: Mode,
) -> Result<Option<HookInstallOutcome>> {
    let hook_path = hooks_dir.join(hook_name);

    if fs::symlink_metadata(&hook_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        anyhow::bail!("refusing to modify symlinked hook {:?}", hook_path);
    }

    let outcome = |hook_path: PathBuf, action| HookInstallOutcome {
        hook_name,
        hook_path,
        action,
    };
    let upgrade_only = mode == Mode::UpgradeOnly;

    let action = if hook_path.exists() {
        // A hook that is not text at all (a compiled program) is not a shell
        // script either.
        let Ok(content) = String::from_utf8(fs::read(&hook_path)?) else {
            if upgrade_only {
                return Ok(None);
            }
            return Ok(Some(outcome(hook_path, HookAction::SkippedNotShell)));
        };
        match plan_hook(&content, hook_name, block, version, legacy)? {
            // Leave it exactly as it is, mode included.
            Plan::Newer => return Ok(Some(outcome(hook_path, HookAction::SkippedNewer))),
            Plan::NotShell | Plan::Append | Plan::Unchanged if upgrade_only => return Ok(None),
            Plan::NotShell => return Ok(Some(outcome(hook_path, HookAction::SkippedNotShell))),
            Plan::Unchanged => HookAction::AlreadyPresent,
            Plan::Update(replaced) => {
                replace_file(&hook_path, &replaced)?;
                HookAction::Updated
            }
            Plan::Append => {
                let mut file = fs::OpenOptions::new().append(true).open(&hook_path)?;
                file.write_all(block.as_bytes())?;
                HookAction::Appended
            }
        }
    } else {
        if upgrade_only {
            return Ok(None);
        }
        let mut file = fs::File::create(&hook_path)?;
        file.write_all(b"#!/bin/sh\n")?;
        file.write_all(block.as_bytes())?;
        HookAction::Created
    };

    // Only a file CVC created gets a mode: an existing hook keeps its own
    // (one disabled with `chmod -x` stays disabled).
    #[cfg(unix)]
    if action == HookAction::Created {
        let mut perms = fs::metadata(&hook_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_path, perms)?;
    }

    Ok(Some(outcome(hook_path, action)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(name: &str) -> String {
        let (_, args, legacy) = CORE_HOOKS.iter().find(|(hook, ..)| *hook == name).unwrap();
        core_block(name, args, legacy)
    }

    fn plan(content: &str, name: &str) -> Plan {
        let (_, _, legacy) = CORE_HOOKS.iter().find(|(hook, ..)| *hook == name).unwrap();
        plan_hook(
            content,
            name,
            &block(name),
            CORE_BLOCK_VERSION,
            Some(legacy),
        )
        .unwrap()
    }

    #[test]
    fn every_released_one_line_block_is_migrated_in_place() {
        for (name, old) in [
            ("post-commit", "# CVC Hook\ncvc hook post-commit || :\n"),
            ("post-commit", "# CVC Hook\ncvc hook post-commit\n"),
            ("pre-push", "# CVC Hook\ncvc hook pre-push \"$@\" || :\n"),
            ("pre-push", "# CVC Hook\ncvc hook pre-push \"$@\"\n"),
            ("pre-push", "# CVC Hook\ncvc push\n"),
            ("post-merge", "# CVC Hook\ncvc pull\n"),
            (
                "post-merge",
                "# CVC Hook\ncvc hook post-merge \"$@\" || :\n",
            ),
            ("post-merge", "# CVC Hook\ncvc hook post-merge || :\n"),
            (
                "post-rewrite",
                "# CVC Hook\ncvc hook post-rewrite \"$@\" || :\n",
            ),
        ] {
            let content = format!("#!/bin/sh\necho mine\n\n{old}echo after\n");
            let expected = format!(
                "#!/bin/sh\necho mine\n\n{}\necho after\n",
                block(name).trim()
            );
            assert_eq!(
                plan(&content, name),
                Plan::Update(expected.clone()),
                "{old}"
            );
            // Once migrated, nothing changes, and no bare `cvc` runs.
            assert_eq!(plan(&expected, name), Plan::Unchanged, "{old}");
        }
    }

    #[test]
    fn a_second_copy_is_dropped_and_a_newer_block_is_left_alone() {
        let current = block("post-commit");
        let legacy = "# CVC Hook\ncvc hook post-commit || :\n";
        assert_eq!(
            plan(
                &format!("#!/bin/sh\n{legacy}x\n{}", current.trim_start()),
                "post-commit"
            ),
            Plan::Update(format!("#!/bin/sh\n{}\nx\n", current.trim()))
        );
        for marker in ["(v2)", "(v99-preview)", "(next)", ""] {
            let newer = format!(
                "#!/bin/sh\n# CVC Hook: post-commit begin {marker}\nnew\n# CVC Hook: post-commit end\n"
            );
            assert_eq!(plan(&newer, "post-commit"), Plan::Newer, "{marker}");
        }
        // Another hook's markers are not ours.
        let other = "#!/bin/sh\n# CVC Hook: pre-push begin (v9)\n# CVC Hook: pre-push end\n";
        assert_eq!(plan(other, "post-commit"), Plan::Append);
    }

    #[test]
    fn an_older_release_finds_its_own_block_in_the_marked_one() {
        // What every release before the marked blocks tests before appending
        // its own bare-`cvc` block (`content.contains(wanted)`), and the lines
        // it would rewrite (`existing == line`): the first must hold, the
        // second must not.
        for (name, _, legacy) in CORE_HOOKS {
            let installed = format!("#!/bin/sh\n{}", block(name));
            assert!(installed.contains(legacy), "{name}");
            for line in [
                "cvc hook post-commit",
                "cvc hook pre-push \"$@\"",
                "cvc hook post-merge",
                "cvc hook post-rewrite \"$@\"",
            ] {
                assert!(
                    !installed.lines().any(|existing| existing == line),
                    "{name}"
                );
            }
            assert!(!installed.contains("# CVC Hook\ncvc push"), "{name}");
            assert!(!installed.contains('`'), "{name}");
        }
    }

    /// Security review of #92, M3: the version a block's begin line says
    /// is the version this build writes, so a fresh install of the current
    /// block is never taken for a newer one.
    #[test]
    fn every_block_says_the_version_this_build_writes() {
        assert_eq!(
            POST_CHECKOUT_HOOK
                .matches(&format!(
                    "# CVC Hook: post-checkout begin (v{POST_CHECKOUT_VERSION})\n"
                ))
                .count(),
            1
        );
        let installed = format!("#!/bin/sh\n{POST_CHECKOUT_HOOK}");
        assert_eq!(
            plan_hook(
                &installed,
                "post-checkout",
                POST_CHECKOUT_HOOK,
                POST_CHECKOUT_VERSION,
                None
            )
            .unwrap(),
            Plan::Unchanged
        );
        for (name, ..) in CORE_HOOKS {
            let current = block(name);
            assert!(
                current.contains(&format!(
                    "# CVC Hook: {name} begin (v{CORE_BLOCK_VERSION})\n"
                )),
                "{name}"
            );
            assert!(current.contains(&format!("{HOOK_BLOCK_ENV}={CORE_BLOCK_VERSION} ")));
            assert_eq!(
                plan(&format!("#!/bin/sh\n{current}"), name),
                Plan::Unchanged,
                "{name}"
            );
        }
    }

    #[test]
    fn a_newer_block_version_is_declined_at_run_time() {
        use std::ffi::OsStr;
        assert_eq!(newer_block_refusal(None, "0.8.0"), None);
        assert_eq!(newer_block_refusal(Some(OsStr::new("1")), "0.8.0"), None);
        for value in ["2", "", "v1", "-1", "1.0"] {
            let note = newer_block_refusal(Some(OsStr::new(value)), "0.8.0").unwrap();
            assert!(note.starts_with("CVC: hook skipped"), "{value}");
            assert!(note.contains("0.8.0") && !note.contains('\n'), "{value}");
        }
    }

    /// Security review M3: the version the begin line says is the one this
    /// build writes, so its own block is never taken for another version.
    #[test]
    fn the_post_checkout_block_has_one_begin_line_and_its_platforms_paths() {
        assert_eq!(
            POST_CHECKOUT_HOOK
                .matches(&format!(
                    "# CVC Hook: post-checkout begin (v{POST_CHECKOUT_VERSION})\n"
                ))
                .count(),
            1
        );
        assert_eq!(
            POST_CHECKOUT_HOOK
                .matches("# CVC Hook: post-checkout begin")
                .count(),
            1
        );
        // #165: drive letters only on Windows.
        assert_eq!(POST_CHECKOUT_HOOK.contains("[A-Za-z]:"), cfg!(windows));
    }
}
