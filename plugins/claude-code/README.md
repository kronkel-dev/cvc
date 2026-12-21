# CVC for Claude Code

A Claude Code plugin that captures your Claude Code sessions into [CVC](https://github.com/meirka8/volute/blob/main/README.md) (Cognitive Version Control). Claude Code's lifecycle hooks call the `cvc` CLI, which reads the transcript Claude Code already writes and records each response as a thought, private by default, in the repository's local cache. Capture does not depend on the model, and the plugin adds hooks only. It is not the VS Code extension in [`cvc-plugin/`](https://github.com/meirka8/volute/tree/main/cvc-plugin).

Claude Code is Anthropic's product. CVC is an independent open-source project: this plugin and the `kronkel` marketplace are not made, reviewed, or endorsed by Anthropic and are not listed in Anthropic's plugin directory.

## Requirements

- The `cvc` CLI, 0.7.1 or later, in an absolute directory on the `PATH` Claude Code sees. The installers and the npm launcher put `cvc` in `~/.cvc/bin`. The desktop app and IDE-launched sessions inherit their environment from how they were started, which can differ from your terminal's. The plugin's hooks look for `cvc` only in absolute directories on that `PATH`. Relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them. Absolute directories on your `PATH` are trusted, including ones your tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`. A quoted entry such as `export PATH="~/.cvc/bin:$PATH"` leaves a literal `~` in `PATH`, which is not absolute and is skipped, so write the entry as `$HOME/.cvc/bin`, which the shell expands to an absolute path. See [Install a release](https://github.com/meirka8/volute/blob/main/README.md#install-a-release).
- If you installed CVC with npm (`@kronkel/cvc`, or `@kronkel/cvc-mcp`), the `cvc` in npm's global bin directory is a Node launcher, not the CVC binary. Each time it runs, it checks `~/.cvc/bin/cvc --version`. If that build is older than the package, it downloads the matching release, verifies it, caches it under `~/.cvc/mcp-cache/` and publishes it to `~/.cvc/bin` (never downgrading). Then it runs the binary. For this plugin, put `~/.cvc/bin` on Claude Code's `PATH` ahead of npm's global bin directory, and run `cvc --version` once after each npm install or upgrade. Otherwise every hook event starts the Node launcher first, which adds latency in every project, and the first event after an install or upgrade may download a release (network access and writes under `~/.cvc`) within the hook's 30 second budget.
- In each repository you want captured: `cvc init` and `cvc privacy acknowledge-capture` (below).

## Install

Inside Claude Code:

```text
/plugin marketplace add meirka8/volute
/plugin install cvc@kronkel
```

Or from a shell: `claude plugin marketplace add meirka8/volute`, then `claude plugin install cvc@kronkel`.

The marketplace used to be named `volute` (`cvc@volute`). That name is deprecated and kept for one release only; to switch, run `/plugin uninstall cvc@volute` and `/plugin marketplace remove volute` first, then the two commands above, and do not keep both installed (the hooks would run twice). If the old name is the only one your setup can reach, `/plugin marketplace add https://raw.githubusercontent.com/meirka8/volute/main/.claude-plugin/legacy-volute/marketplace.json` adds the deprecated catalog.

The default scope is user, so the hooks run in every Claude Code session you start, in every project and worktree: terminal, the desktop app's Code tab and IDE extensions, but, per Claude Code's documentation, not cloud sessions. Whether a session is recorded depends on where it was started (see [What you will see](#what-you-will-see)). Start a new session after installing.

The `kronkel` marketplace pins the plugin to the CVC release tag that its catalog entry names (for example `v0.7.1`), so you receive plugin changes with each CVC release. The plugin's files come only from the release tag. The catalog entry that names that tag is read from `main`, and CI requires it to name this repository, this path and the tag of the current version, with no other fields.

To update, run `/plugin marketplace update kronkel`. Per Claude Code's documentation, Claude Code does not auto-update third-party (non-Anthropic) marketplaces by default, so run that command, or turn on auto-update for the marketplace yourself.

## In each repository

```bash
cvc init
cvc privacy acknowledge-capture
```

The second command is a typed challenge at an interactive terminal. The plugin's hooks never run the acknowledgement, share or publish commands, and installing it changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](https://github.com/meirka8/volute/blob/main/Privacy.md)). Capture stays off in a repository until you grant it there. Then start Claude Code in that repository (or one of its worktrees), work as usual, and run `cvc conversations` to see the captured sessions.

In a repository where capture was already acknowledged (for the VS Code extension or a per-checkout install), the plugin starts recording Claude Code sessions from the next session, with no new prompt. The acknowledgement is per checkout and user: a copied or moved repository asks again, and so does one acknowledged with cvc 0.7.0 or earlier.

## What you will see

A session is recorded in the repository it was started in: the repository that contains Claude Code's project directory (`CLAUDE_PROJECT_DIR`, which Claude Code gives every hook). Any of that repository's worktrees counts, and so does any subdirectory. The session is recorded there in full, including work it does in other directories (`/add-dir` folders, other repositories it moves into) and its end, wherever its working directory is by then. The hook's working directory only decides which of that repository's worktrees a response is attributed to. A session started outside an initialized repository (in a parent folder, or in another project) is not recorded, even when it later works inside one. Another repository that a session visits receives nothing. If Claude Code provides no `CLAUDE_PROJECT_DIR` (older Claude Code versions, or a manual run), the hook's working directory decides; if it is set but empty, nothing is recorded. This is the same scope the per-checkout install has, since Claude Code loads a checkout's settings only for sessions started there. Open Claude Code in the repository, or one of its worktrees, rather than in a folder above it.

| Where the session was started | What happens |
| --- | --- |
| A project outside a CVC-initialized repository (not a Git repository, `cvc init` never run, a bare repository, a directory that no longer exists, or a repository owned by another user, which Git itself refuses) | Nothing. The hook exits 0 and prints nothing. |
| A parent folder or another project, even if the session later works inside an initialized repository | Nothing is recorded, and nothing is printed. The repository the session visits receives nothing. |
| An initialized repository without the capture acknowledgement, which is per checkout and user (a copied or moved repository asks again) | `consent-required: …` in the session, without blocking it. Nothing is recorded. The message ends by saying how to stop the hooks: `/plugin disable cvc@volute` for this plugin, `cvc harness uninstall claude-code` for a checkout's per-checkout hooks. |
| An initialized repository with the acknowledgement | The whole session is recorded there, including work in other directories. Nothing is printed on success. A commit made there from a Claude Code session prints `CVC: Linked N thought(s) to commit <sha>.` (N can be 0), whether or not that session is being recorded there. |
| Another repository that a recorded session works in | Nothing is recorded there. Its content goes to the repository the session was started in. |
| A `.git` entry that Git cannot open (for example a dangling gitfile) | An error that names the path, without blocking the session. |

Where nothing is recorded, each hook event still runs a small `sh` script ([`scripts/run-cvc.sh`](https://github.com/meirka8/volute/blob/main/plugins/claude-code/scripts/run-cvc.sh)) that starts a short `cvc` process. Claude Code passes it the hook's JSON input on stdin; for `PostToolUse` that input includes the tool's arguments and output, which can contain file contents and command output from that project. `cvc` reads up to 1 MiB of it into memory to find the working directory, then checks whether the session was started in a CVC-initialized repository (the one that contains Claude Code's project directory). When it was not, it exits 0 and prints nothing. It reads no transcript, opens no CVC database, writes no file and uses no network, and the input is discarded when it exits. Nothing from those sessions is recorded. The exceptions are the `.git` error in the table, the "command not found" errors when `cvc` is missing from the `PATH` (below), and the npm launcher under Requirements. The [privacy reference](https://github.com/meirka8/volute/blob/main/Privacy.md#claude-code-plugin-hooks) has the detail.

**Which `cvc` runs.** The plugin's hooks look for `cvc` only in absolute directories on the `PATH`. Relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them. Absolute directories on your `PATH` are trusted, including ones your tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`. A `cvc` that is reachable only through a relative entry counts as missing for the plugin (see the session-start check below). The hooks also start the shell by its absolute path, `/bin/sh`, so a project cannot supply the shell either, and the ingest hook turns exit status 2, which Claude Code treats as blocking, into 1, so it cannot block your session. The per-checkout install is unaffected by the `PATH` rule: it records an absolute path.

The silence includes a repository where you forgot `cvc init`. If nothing is captured and nothing was said, see Troubleshooting below.

**Cursor and Antigravity.** Cursor runs Claude Code's hooks by default: its *Include Third-Party Plugins, Skills, and Other Configs* setting, which is on by default, makes it load the hooks in `.claude/settings.local.json`, `.claude/settings.json` and `~/.claude/settings.json`, and possibly this plugin's. The `grok` CLI (Cursor's terminal agent, now Grok Build) runs Claude Code's settings hooks and the hooks of the Claude Code plugins you enabled, this one included. Antigravity's CLI can import installed Claude Code plugins, and converts their `PostToolUse`, `Stop` and startup `SessionStart` hooks. So a Cursor, grok or Antigravity agent session can run this plugin's hooks with that agent's own input. CVC records nothing from those runs and is built to exit 0 silently for them. If a Cursor or Antigravity run still shows a hook error (for example because the plugin's wrapper script cannot be found), nothing was recorded. It recognises those runs by a top-level key in the hook's input that Claude Code does not send (`cursor_version`, or `conversation_id` without a `session_id`, for Cursor; `workspaceRoot`, `sessionId` or `promptId` for grok; `hookEventName`, `toolCall`, `lastUserInput`, `conversationId`, `transcriptPath` or `workspacePaths` for Antigravity), or by grok's hook runner's `GROK_HOOK_EVENT` or `GROK_HOOK_NAME`, before it looks for a repository. Otherwise it reads the transcript up to its first complete line, at most 1 MiB, in memory, discarded on exit, before it opens the CVC database. Only a first line in another agent's format (Cursor's, Antigravity's or Codex's) counts as foreign, and it is passed over in silence only when Cursor's `CURSOR_VERSION` is set or the transcript's file name does not name the session (Claude Code's are `<session_id>.jsonl`); otherwise the hook reports `not a Claude Code transcript`, so that a line put at the top of a session's own transcript cannot silence it. Anything else, a damaged Claude Code transcript included, goes on to the parser, which reports what it finds. Claude Code itself, run in Cursor's integrated terminal or started from a grok agent's shell (which sets `CURSOR_AGENT=1` and `GROK_AGENT=1`; those only silence errors), is recorded as usual. Cursor and grok sessions are not captured by this plugin: `cvc harness install cursor` installs their own hooks.

## The session-start check

At the start of a session (startup and resume) a small check script, [`scripts/check-cvc.sh`](https://github.com/meirka8/volute/blob/main/plugins/claude-code/scripts/check-cvc.sh), can show you one line, in four cases. It is a message to you; per Claude Code's documentation, a `systemMessage` is not added to Claude's context. The script is designed not to block the session (it always exits 0). If `cvc` is not on the `PATH` Claude Code runs hooks with:

```text
CVC: the cvc command is not on the PATH Claude Code runs hooks with, so the cvc plugin cannot capture this session. Install CVC (https://github.com/meirka8/volute#install-a-release) or add its directory (by default ~/.cvc/bin) to that PATH, then start a new session.
```

That one message is not the only sign. While `cvc` is missing from that `PATH`, every `PostToolUse`, `Stop` and `SessionEnd` event also shows a non-blocking hook error, in every project: `cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)`. Fix the `PATH`, or disable the plugin with `/plugin disable cvc@volute`.

If the only `cvc` on the `PATH` is in a relative entry, which the plugin does not use:

```text
CVC: the only cvc on the PATH Claude Code runs hooks with is in a relative PATH entry, which the cvc plugin does not use, so it cannot capture this session. Put cvc in an absolute directory on that PATH (by default ~/.cvc/bin), then start a new session.
```

The hook error above appears here too, until `cvc` is in an absolute directory or the plugin is disabled.

If a `cvc` is found on the `PATH` but cannot be run:

```text
CVC: the cvc found on the PATH Claude Code runs hooks with could not be run (for example an npm-installed cvc whose node is not on that PATH), so the cvc plugin cannot capture this session. Check that cvc --version works with that PATH, then start a new session.
```

If the `cvc` on the `PATH` is older than 0.7.1:

```text
CVC: the cvc on PATH is older than the cvc plugin needs (0.7.1 or later), so its hooks report errors in projects without CVC. Upgrade CVC (https://github.com/meirka8/volute#install-a-release), then start a new session.
```

Otherwise the check shows nothing. It decides by trying the behavior the hooks need: it pipes a payload whose working directory and project directory do not exist into `cvc ingest claude-code --hook`, which 0.7.1 and later accept silently. An older `cvc` rejects the input, which names no session or transcript, so it records nothing either. You see these messages even in a checkout that has the per-checkout hooks, and they are accurate there: those hooks pin an absolute path and still capture, but the plugin cannot.

## What is recorded

Each thought holds what the response reacted to (your prompt or tool results, size-bounded), the thinking Claude Code writes to the transcript, the response text, and tool calls with their arguments. The thinking is recorded as Claude Code exposed it: it can itself be a summary that the model provider made, and CVC does not call it the full reasoning. It is stored locally under `$(git rev-parse --git-common-dir)/cvc`, private by default. Secret scrubbing and `.thoughtignore` are defense in depth, not guarantees; review before sharing. Content the session reads in other directories or repositories is recorded in the repository it was started in, under that repository's `.thoughtignore` and the built-in detectors only; another repository's own `.thoughtignore` is not consulted (see [Privacy.md](https://github.com/meirka8/volute/blob/main/Privacy.md#claude-code-plugin-hooks)).

## Limits

Capture is best effort. A session can go unrecorded without a message you notice (for example `cvc` missing from an IDE-launched session's PATH, a hook timeout, or an abnormal exit). Check `cvc conversations`; `cvc ingest claude-code --transcript <file>` records a finished session afterwards. CVC is not a complete audit record.

A hook run has the hook's 30 second budget. It commits the transcript in batches and stops before the budget runs out (it plans for 20 of the 30 seconds), and the next event continues from where it stopped. A run that stops early exits 0 and prints nothing, and a run that is killed loses nothing it had already committed. A very large transcript, roughly tens of megabytes on first ingestion (for example when you resume an old, long session after installing the plugin), therefore takes several events. If the session ends before they have read it all, `cvc harness status claude-code` lists it (`backlog:`, `backlog_session:` and `backlog_transcript:` lines) with the command that records the rest, `cvc ingest claude-code --transcript <file>`. A single response too large for any hook run to read in its time waits for that command too.

The `cvc` that the plugin runs must be 0.7.1 or later, and from 0.8 on it records through the same hook-mode code as every agent CVC will support. After upgrading `cvc`, the first command you run yourself (`cvc status`) finishes a one-time database upgrade; until then the hook keeps recording Claude Code. The upgrade matters for agents that CVC can capture later, and a hook does not run it on a database that already holds thoughts and that cvc 0.7.x has opened (it does on an empty database, and on one created by cvc 0.6 that no 0.7.x has opened, as 0.7.x itself would).

## The `cvc` skill

The plugin also bundles an Agent Skill, `skills/cvc/SKILL.md`, a copy of [`skills/cvc/SKILL.md`](https://github.com/meirka8/volute/blob/main/skills/cvc/SKILL.md) in the repository (CI requires the two to match). Claude Code lists it as `cvc:cvc` and loads it when a task is about why code exists or about recording a decision. It tells the agent which `cvc` commands and MCP tools exist, how to check status without side effects, and that it must never grant consent, answer a consent challenge, push `refs/cvc/main` or edit `.git/cvc`. It contains no hooks and installing it changes no consent state. See [Agent Skill](https://github.com/meirka8/volute/blob/main/README.md#agent-skill).

## With `cvc harness install claude-code`

Installing both is supported. Per Claude Code's documentation, Claude Code runs a plugin's hooks alongside settings-file hooks without de-duplicating them. In a checkout whose `.claude/settings.local.json` carries CVC's entries, both hooks therefore run for each event, in parallel. CVC serializes ingestion of a session with a per-session lock in the repository's CVC directory. The second run finds nothing new, because thought ids are deterministic and the cursor has advanced. Ingestion is idempotent: thought ids are derived from the session and response, so a second run over the same event adds no duplicate thoughts. The cost is one more short `cvc` process per event.

- Choose the plugin if you use Claude Code across many repositories or worktrees and want one install per machine, with updates through `/plugin`.
- Choose `cvc harness install claude-code` if you want capture confined to specific checkouts, cannot or do not want to put `cvc` in an absolute directory on the `PATH` Claude Code sees (its hooks pin an absolute binary path), or your organization restricts Claude Code plugins and marketplaces.

## Uninstall

```text
/plugin disable cvc@kronkel
/plugin uninstall cvc@kronkel
```

The first stops the hooks and keeps the plugin installed; the second removes it. Neither withdraws the capture acknowledgement or removes what was already captured, and the `cvc privacy` controls still apply to it.

## Troubleshooting

- **Nothing captured, although the repository is initialized and the capture acknowledged.** Was the session started in a parent folder, or in another project? A session is recorded in the repository it was started in, and one started outside an initialized repository is not recorded, even when it later works inside one. Start Claude Code in the repository, or in one of its worktrees.
- **A long or resumed session is missing.** A very large transcript takes several hook events on first ingestion, because each run stops before the hook's 30 second timeout. Run `cvc harness status claude-code`: a session that a hook run left unread to its end is listed with the command that records the rest, `cvc ingest claude-code --transcript <file>`. See Limits.
- **Nothing captured and nothing said.** Run `cvc init` in the repository: without it the hooks stay silent. A repository owned by another user is silent too, because Git refuses it. For a session started from the desktop app or an IDE, check that the environment it inherited has `cvc` on its `PATH`. `cvc conversations` shows what was recorded.
- **`cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)` on every event.** `cvc` is not in an absolute directory on the `PATH` Claude Code runs hooks with. Fix that `PATH`, or run `/plugin disable cvc@volute`.
- **The session-start message says the only `cvc` is in a relative `PATH` entry.** Your `PATH` reaches `cvc` only through an entry such as `.` or `bin`, or through a quoted `~/.cvc/bin`, which leaves a literal `~` in `PATH` (write it as `$HOME/.cvc/bin` instead, which the shell expands to an absolute path). The plugin skips relative entries, so a project cannot supply `cvc` through them. Put `cvc` in an absolute directory on that `PATH` (by default `~/.cvc/bin`), then start a new session.
- **The session-start message says the `cvc` found on the `PATH` could not be run.** The `cvc` the hooks found exists but does not start with the `PATH` Claude Code runs hooks with. A typical case is an npm-installed `cvc`, which is a Node launcher, when `node` is not on that `PATH`. Run `cvc --version` with the same `PATH` Claude Code sees (an IDE or desktop-app session can differ from your terminal), fix what fails, and start a new session. Putting `~/.cvc/bin` ahead of npm's global bin directory on that `PATH` avoids the launcher once the binary has been published there (see Requirements).
- **A `.git` error that names a path.** Git cannot open that `.git` entry, for example a gitfile whose worktree is gone. Fix or remove the entry.
- **Slow hooks in every project, or a download at the first event after an upgrade.** The `cvc` found first on the `PATH` is probably the npm launcher. See Requirements.
- **`consent-required`.** The repository is initialized but has no capture acknowledgement for this checkout and user; a copied or moved repository asks again. Run `cvc privacy acknowledge-capture` there, or stop the hooks as the message says. An acknowledgement recorded by cvc 0.7.1 or 0.7.2 covers Claude Code, so an upgrade needs no new one; `cvc harness status claude-code` prints `capture_covered:` and says why when it is false.

## Windows

Untested for the Claude Code path ([#97](https://github.com/meirka8/volute/issues/97)). The plugin's hooks are all POSIX `sh` scripts, which Claude Code runs through Git Bash on Windows. Without Git Bash (the PowerShell fallback), the hooks report non-blocking errors and nothing is captured.

## More

- [Capture Claude Code sessions](https://github.com/meirka8/volute/blob/main/README.md#capture-claude-code-sessions) in the main README.
- [Claude Code plugin reference](https://github.com/meirka8/volute/blob/main/cvc-cli/README.md#claude-code-plugin) and [ingestion details](https://github.com/meirka8/volute/blob/main/cvc-cli/README.md#ingestion).
- [Privacy reference](https://github.com/meirka8/volute/blob/main/Privacy.md#claude-code-plugin-hooks): what the plugin does in unrelated projects, and consent.

License: [Apache-2.0](https://github.com/meirka8/volute/blob/main/LICENSE).
