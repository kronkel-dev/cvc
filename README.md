# CVC

CVC is made by Kronkel (formerly Volute). The product and the `cvc` command keep the name CVC.

CVC (Cognitive Version Control) stores explicit AI-assisted development context alongside Git history. It maintains a repository-local SQLite cache and can project content that a user explicitly authorizes into the Git object database under `refs/cvc/main`.

CVC records only data exposed or supplied by its integrations. It does not retrieve hidden model chain-of-thought, and it does not promise a verbatim record of a black-box model's internal reasoning.

## What is in this repository

- `cvc-core`: synchronous Rust library for local storage, Git integration, policy enforcement, linking, and sync data structures.
- `cvc-cli`: the `cvc` command-line interface.
- `cvc-mcp`: an MCP server for explicitly submitted interaction records and local history access.
- `cvc-lsp`: the language server used by editor integrations.
- `cvc-plugin`: VS Code extension for the supported local VS Code chat-session workflow.
- `.claude-plugin/` and `plugins/claude-code`: the `volute` Claude Code plugin marketplace and its `cvc` Claude Code plugin, which installs the Claude Code capture hooks (a different thing from the VS Code extension above; see [Capture Claude Code sessions](#capture-claude-code-sessions)).
- `skills/cvc`: an [Agent Skill](#agent-skill) that teaches agents which load skills when and how to use CVC.
- `cvc-reviewer`: client-side React reviewer for GitHub-hosted CVC data.
- `npm/cvc-mcp`: npm launcher package for released CVC binaries, published as `@volute_cvc/cvc` and `@volute_cvc/cvc-mcp`.

## Install a release

Install the launcher from npm. On first run it downloads the release for your platform, verifies it, and keeps `cvc`, `cvc-mcp`, and `cvc-lsp` in `~/.cvc/bin`:

```bash
npm install --global @volute_cvc/cvc
cvc --version
```

If you already installed `@volute_cvc/cvc-mcp` globally, run `npm uninstall --global @volute_cvc/cvc-mcp` first: the two packages provide the same commands, so npm reports `EEXIST`. MCP configurations that run `npx @volute_cvc/cvc-mcp` keep working.

Alternatively, download the archive for your platform directly from [GitHub Releases](https://github.com/meirka8/volute/releases/latest):

| Platform | Release asset |
| --- | --- |
| Linux x86-64 | `cvc-x86_64-unknown-linux-gnu.tar.gz` |
| macOS x86-64 | `cvc-x86_64-apple-darwin.tar.gz` |
| macOS ARM64 | `cvc-aarch64-apple-darwin.tar.gz` |
| Windows x86-64 | `cvc-x86_64-pc-windows-msvc.zip` |

Linux ARM64 is not currently released. The repository's `install.sh`, `install.ps1`, and npm launcher support the same platform matrix and reject unsupported platforms before downloading an asset. The `install.sh` and `install.ps1` scripts also copy the `LICENSE` and `THIRD-PARTY-NOTICES.md` that each archive carries into a `share/cvc` directory beside the install directory (`~/.cvc/share/cvc` by default, `%USERPROFILE%\.cvc\share\cvc` on Windows), print where they put them, and still install an older archive that lacks them.

Extract the archive and put `cvc` (or `cvc.exe`) on `PATH`. Each published binary archive contains `cvc`, `cvc-mcp`, and `cvc-lsp`. Verify the archive against the `SHA256SUMS.txt` asset attached to the same release before extracting it. Then initialize CVC from a Git working tree:

```bash
cvc init
cvc status
```

`cvc init` records the absolute path of the `cvc` you ran it with (or `~/.cvc/bin/cvc` when you ran the npm launcher's cached copy and that file is at least as new) in `$(git rev-parse --git-common-dir)/cvc/harness/git-hooks.path`, and the advisory Git hooks run that binary, never whichever `cvc` comes first on Git's `PATH`. Every linked worktree shares the record. After moving or reinstalling `cvc` somewhere else, run `cvc init` again; until then each hook prints one line saying the recorded binary is missing and lets the Git command finish.

To record one command explicitly:

```bash
cvc run -- <command> [args...]
cvc log
```

### Capture Claude Code sessions

CVC can record Claude Code sessions from the transcript Claude Code writes, through its own lifecycle hooks, with no cooperation from the model. This build also captures Codex, the same way ([Capture Codex sessions](#capture-codex-sessions)), OpenCode, through a small plugin ([Capture OpenCode sessions](#capture-opencode-sessions)), Antigravity ([Capture Antigravity sessions](#capture-antigravity-sessions)), and Cursor (Grok Build), its desktop app and its `grok` CLI, from Cursor's own hooks ([Capture Cursor (Grok Build) sessions](#capture-cursor-grok-build-sessions)). Two routes put those hooks in place: a Claude Code plugin, installed once per machine from the `volute` Claude Code plugin marketplace in this repository, or `cvc harness install claude-code`, run in each checkout. Steps 1 and 2 are the same for both. From a Git working tree with `cvc` installed:

1. `cvc init` — create the local cache and the advisory Git hooks.
2. `cvc privacy acknowledge-capture` — the one-time local capture acknowledgement, for this checkout and user (a copied or moved repository asks again). It is an interactive typed challenge, and passive capture stays off until it is granted. Neither route's hooks run it, and installing either route changes no consent state: the command accepts its phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](Privacy.md)). Before the phrase it prints what each passive channel it covers reads and records (VS Code, Claude Code and Codex in this version), and the acknowledgement records exactly that list; `cvc privacy status` shows it afterwards.
3. Install the hooks, by one of:
   - **Claude Code plugin**, once per machine: in Claude Code, run `/plugin marketplace add meirka8/volute`, then `/plugin install cvc@volute`. The shell equivalents are `claude plugin marketplace add meirka8/volute` and `claude plugin install cvc@volute`.
   - **Per checkout**: `cvc harness install claude-code` — write the capture hooks into this checkout's `.claude/settings.local.json`, using the absolute path of the `cvc` you just ran. By default the installer scripts and the npm launcher put `cvc` in `~/.cvc/bin` and replace it in place on upgrade (the launcher on its next run), so hooks that point there follow upgrades.
4. Start a *new* Claude Code session, in the repository or one of its worktrees. A session already running does not pick up the new hooks, and a session is recorded in the repository it was started in.
5. Work as usual, then `cvc conversations` to see the captured sessions (in a terminal it opens an interactive view: `q` quits, and `--plain` prints the plain listing; see [Browse and share interactively](cvc-cli/README.md#browse-and-share-interactively)) and `cvc log` for detail.

**The commands.** Hook-driven capture is one set of commands for every agent CVC supports:

```text
cvc ingest <harness> [--hook | --transcript <path> [--session <id>] | --session <id> | --scan] [--rescan]
cvc harness install|uninstall|status <harness>
```

For Claude Code, `<harness>` is `claude-code`: the hooks run `cvc ingest claude-code --hook`, `--transcript <file>` records a finished session by hand, and `--rescan` (which needs a source, here `--transcript`) reads it again from the start to derive commit links. `--session` alone and `--scan` are not supported for Claude Code and say so. `cvc harness status claude-code` shows whether the hooks are installed in this checkout, whether the capture acknowledgement covers Claude Code (`capture_covered:`), and any sessions that a hook run left unread (see below). The hook commits a long transcript in batches, so a large backlog catches up across a few events; the first run after an upgrade may need `cvc status` once to finish a one-time database upgrade (the hook says so if it does). `cvc conversations` shows which agent recorded each conversation. The flags, the status lines and the limits are in [`cvc-cli/README.md`](cvc-cli/README.md#capturing-agent-sessions).

**Which route.** Choose the plugin if you use Claude Code across many repositories or worktrees (the desktop app's worktree sessions included) and want one install per machine, with updates through `/plugin`. It needs `cvc` 0.7.1 or later in an absolute directory on the `PATH` Claude Code sees; `~/.cvc/bin` is where the installers and the npm launcher put it, and sessions started from the desktop app or an IDE inherit their environment from how that app was started. The plugin's hooks look for `cvc` only in absolute `PATH` directories: relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them, while absolute directories on your `PATH` are trusted, including ones your tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`. Choose `cvc harness install claude-code` if you want capture confined to specific checkouts, cannot or do not want to put `cvc` in an absolute directory on that `PATH` (its hooks pin an absolute binary path), or your organization restricts Claude Code plugins and marketplaces. Installing both is supported: both sets of hooks run for each event, in parallel. CVC serializes ingestion of a session with a per-session lock, and ingestion is idempotent: thought ids are derived from the session and response, so a second run over the same event adds no duplicate thoughts. The cost is one more short `cvc` process per event.

**Requirements, if you installed CVC with npm.** The npm packages `@volute_cvc/cvc` and `@volute_cvc/cvc-mcp` both provide `cvc`, `cvc-mcp` and `cvc-lsp`, and the `cvc` they put on `PATH` is a Node launcher. Each time it runs, it checks `~/.cvc/bin/cvc --version`. If that build is older than the package, it downloads the matching release, verifies it, caches it under `~/.cvc/mcp-cache/` and publishes it to `~/.cvc/bin` (never downgrading). Then it runs the binary. For the plugin, put `~/.cvc/bin` on Claude Code's `PATH` ahead of npm's global bin directory, and run `cvc --version` once after each npm install or upgrade. Otherwise every hook event starts the Node launcher first, which adds latency in every project, and the first event after an install or upgrade may download a release (network access and writes under `~/.cvc`) within the hook's 30 second budget.

**The Claude Code plugin.** At its default user scope the plugin's hooks run in every Claude Code session you start (terminal, the desktop app's Code tab, IDE extensions; per Claude Code's documentation, not cloud sessions), in every project and worktree. A session is recorded in the repository it was started in: the one that contains Claude Code's project directory (any of its worktrees counts, and so does any subdirectory). It is recorded there in full, including work the session does in other directories (`/add-dir` folders, other repositories it moves into), and the hook's working directory only decides which of that repository's worktrees a response is attributed to. A session started outside an initialized repository (in a parent folder, or in another project) is not recorded, even when it later works inside one, and another repository the session visits receives nothing. This is the scope the per-checkout install has too. So open Claude Code in the repository, or in one of its worktrees, rather than in a folder above it. For sessions started elsewhere the hooks record nothing and exit quietly, and the short `cvc` process that each hook event starts reads the hook's input only to find the working directory; [Privacy.md](Privacy.md) says exactly what it reads. In an initialized repository without the step 2 acknowledgement they report `consent-required` and record nothing, without blocking the session. In a repository where capture was already acknowledged (for the VS Code extension or a per-checkout install), the plugin starts recording Claude Code sessions from the next session, with no new prompt. That does not include an acknowledgement recorded by v0.7.0 or earlier, or one that came with a copied or moved repository: run `cvc privacy acknowledge-capture` there again.

At session start a check can show you one line if `cvc` is not on the `PATH` Claude Code runs hooks with, if the only `cvc` there is in a relative `PATH` entry (which the plugin does not use), if the `cvc` found there could not be run, or if it is older than 0.7.1; each message says what to fix (the first and last point back to [Install a release](#install-a-release)), and the check is designed not to block the session (it always exits 0). If `cvc` is missing from that `PATH`, every `PostToolUse`, `Stop` and `SessionEnd` event also shows a non-blocking hook error, in every project (`cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)`): fix the `PATH` or disable the plugin. The plugin's hooks never run the acknowledgement, share or publish commands, and installing it changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](Privacy.md)). To update, run `/plugin marketplace update volute`: Claude Code does not auto-update third-party (non-Anthropic) marketplaces by default (per Claude Code's documentation). The marketplace pins the plugin to the CVC release tag, so you receive plugin changes with each CVC release: the plugin's files come only from the release tag, while the catalog entry that names it is read from `main`. To stop, run `/plugin disable cvc@volute` or `/plugin uninstall cvc@volute`; neither withdraws the step 2 acknowledgement. The plugin on one page: [`plugins/claude-code/README.md`](plugins/claude-code/README.md).

The plugin and the `volute` marketplace are independent of Anthropic: not made, reviewed, or endorsed by Anthropic, and not listed in Anthropic's plugin directory.

**The per-checkout install.** Step 3 also covers worktrees you create later. It records which `cvc` to run and adds CVC to Git's `post-checkout` hook. After that, `git worktree add` (and Claude Code's worktree option) gives the new worktree the same hooks, so its sessions are captured too. This holds only while the capture acknowledgement from step 2 stands. Worktrees that already exist are not changed: run `cvc harness install claude-code` in each one (the command lists them). If you set up hooks with v0.7.0, run `cvc privacy acknowledge-capture` in your main checkout first (an acknowledgement recorded by v0.7.0 no longer counts), then `cvc harness install claude-code` once more there to turn this on.

To stop, run `cvc harness uninstall claude-code`. It removes this checkout's hooks and stops new worktrees from getting them. Other worktrees keep their hooks and keep capturing: the command lists them, and you run it in each one. It does not withdraw the step 2 acknowledgement.

**Cursor and Antigravity.** Cursor runs Claude Code's hooks by default: its *Include Third-Party Plugins, Skills, and Other Configs* setting, which is on by default, makes it load the hooks in `.claude/settings.local.json`, `.claude/settings.json` and `~/.claude/settings.json`, and possibly those of Claude Code plugins. Antigravity's CLI can import installed Claude Code plugins. So a Cursor or Antigravity agent session can run `cvc ingest claude-code --hook` with that agent's own input: Cursor through the settings files (and possibly the plugin), Antigravity through an imported plugin (whose `PostToolUse`, `Stop` and startup `SessionStart` hooks it converts). CVC records nothing from those runs and is built to exit 0 silently for them. If a Cursor or Antigravity run still shows a hook error (for example because the plugin's wrapper script cannot be found), nothing was recorded. It recognises those runs by a top-level key in the hook's input that Claude Code does not send (`cursor_version`, or `conversation_id` without a `session_id`, for Cursor; `hookEventName`, `toolCall`, `lastUserInput`, `conversationId`, `transcriptPath` or `workspacePaths` for Antigravity), before it looks for a repository. Otherwise it reads the transcript up to its first complete line, at most 1 MiB, in memory, discarded on exit, before it opens the CVC database. Only a first line in another agent's format (Cursor's, Antigravity's or Codex's) counts as foreign, and it is passed over in silence only when Cursor's `CURSOR_VERSION` is set or the transcript's file name does not name the session (Claude Code's are `<session_id>.jsonl`); otherwise the hook reports `not a Claude Code transcript`, so that a line put at the top of a session's own transcript cannot silence it. Anything else, a damaged Claude Code transcript included, goes on to the parser, which reports what it finds. The `grok` CLI (Cursor's terminal agent, now Grok Build) also runs Claude Code's settings hooks and the hooks of the Claude Code plugins you enabled, with its own input: a run whose input has `workspaceRoot`, `sessionId` or `promptId`, or that grok's hook runner started (`GROK_HOOK_EVENT` or `GROK_HOOK_NAME` set), is grok's, and exits 0 silently in the same way. `CURSOR_AGENT=1` and `GROK_AGENT=1`, which Cursor's and grok's agents set in their shells, only silence errors, like `CURSOR_VERSION`. Claude Code itself, run in Cursor's integrated terminal or started from a grok agent's shell, is recorded as usual. Cursor and Antigravity sessions are not captured through this channel: they are captured through their own hooks ([Capture Antigravity sessions](#capture-antigravity-sessions), [Capture Cursor (Grok Build) sessions](#capture-cursor-grok-build-sessions)). Given another agent's transcript, `cvc ingest claude-code --transcript` fails with `not a Claude Code transcript` and records nothing.

<a id="other-agents"></a>**Other agents.** The conversation-id prefixes `codex:`, `opencode:`, `cursor:` and `antigravity:` (and `claude-code:`) are reserved, so that only that agent's own capture can create conversations under them. A capture acknowledgement made with this version does not cover those agents: each will need `cvc privacy acknowledge-capture` run again with a version that can capture it. See [Privacy.md](Privacy.md) and `Design.md` section 10.5 for the design and the known gaps of each.

### Capture Codex sessions

CVC records Codex sessions (the CLI, `codex exec`, the IDE extension and the desktop app, which all write the same local records) from the rollouts Codex writes under `~/.codex`, through Codex's own lifecycle hooks, with no cooperation from the model. Subagents are recorded as their own conversations (`codex:<thread id>`), nested under their parent in `cvc conversations`, and the commits a session makes can be linked when the session's own record names them.

1. `cvc init`, if this repository has no CVC store yet.
2. `cvc privacy acknowledge-capture`. An acknowledgement given by an older cvc does not cover Codex: run it again with this one, which lists Codex in what it covers.
3. `cvc harness install codex` writes CVC's hooks into the `.codex/hooks.json` of every checkout of this repository: the main checkout and each linked worktree. Which file Codex uses in a linked worktree was seen to differ between two live runs of Codex 0.177.4: in the first it loaded no project hooks there at all; in the second it used the main checkout's `.codex/hooks.json` and asked for no approval there. Writing every checkout's own file covers both. All of them are kept out of Git through the shared `info/exclude`, and a worktree created afterwards with `git worktree add` gets the file from CVC's `post-checkout` Git hook. When a checkout switches to a branch whose `.gitignore` un-ignores `.codex/hooks.json`, that hook removes CVC's entries from the file (the whole file when it holds nothing else) and says so in one line, so the machine-specific path cannot be committed. `--scope user` writes them into `~/.codex/hooks.json` instead, so they run in every repository you open with Codex and record in those whose capture covers Codex.
4. **Approve the hooks in Codex:** run `/hooks` in Codex (Settings, Hooks in the app) and trust them. Codex runs no new or changed hook until you do, and loads a project's hooks only in a project you trust. cvc never approves them for you, and never changes Codex's sandbox, approval or trust settings.
5. Start a Codex session in the repository. A session is recorded in the repository it was started in.

Sessions from before the hooks were installed or approved can be caught up with `cvc ingest codex --scan` (every Codex thread that started in this repository), `--session <thread id>` or `--transcript <rollout>`. `cvc harness status codex` shows where the hooks are installed, checkout by checkout (a checkout skipped because a `.gitignore` rule there un-ignores the file is named with that cause), and whether capture covers Codex here (cvc cannot see whether you approved them), and `cvc harness uninstall codex` removes CVC's entries from every checkout and nothing else. Codex's thoughts are linked to a commit only from the session's own record (the commit its own command made, read at the session's next ingest), never by the post-commit hook's time window, so another session's commit in the same worktree claims none of them. Codex's reasoning is stored as its summary only, marked as a provider summary. What is read, recorded and never read, and the known gaps, are in [Privacy.md](Privacy.md#codex). **Commits made by Codex.** Codex's default `workspace-write` sandbox keeps `.git` read-only, so the agent's `git commit` runs only outside the sandbox: when you approve its request to escalate, when an execution-policy rule of yours allows it (for example `prefix_rule(pattern = ["git", "commit"], decision = "allow")` in `~/.codex/rules/default.rules`), or under `danger-full-access`. That is your choice to make in Codex; cvc never changes Codex's sandbox, approval or rules. A commit made that way can be linked to the session that made it when the session's record names it, and while a branch, a tag or HEAD still reaches it. If a commit ever happens while CVC's store cannot be written, the post-commit hook writes nothing and names the commit in the agent's output, and the session's next ingest links it ([#193](https://github.com/meirka8/volute/issues/193)).

### Capture OpenCode sessions

CVC records OpenCode sessions (the TUI, `opencode run`, the server and the desktop app, which all keep every session in one local database) from OpenCode's own database, `~/.local/share/opencode/opencode.db`, read-only, for OpenCode 1.x and 2.x. A small plugin starts the ingest; the model is not involved. Subagents (OpenCode's child sessions) are recorded as their own conversations (`opencode:<session id>`), nested under their parent in `cvc conversations`, and a commit a session makes can be linked when its shell output names it.

1. `cvc init` in the repository, if it is not initialized yet.
2. `cvc privacy acknowledge-capture`. An acknowledgement given by an older cvc does not cover OpenCode: run it again with this one, which lists OpenCode in what it covers.
3. `cvc harness install opencode` writes CVC's plugin, `.opencode/plugins/cvc-capture.js`, into every checkout of the repository: the main checkout and each linked worktree, nested ones included, because OpenCode loads only the plugin of the checkout it runs in (OpenCode 1.19.6 does not load the main checkout's in a worktree nested inside it). The files are kept out of Git through `info/exclude`; a checkout where a `.gitignore` rule stops Git ignoring the file is skipped, with a warning. A worktree created later (`git worktree add`) gets its own from Git's `post-checkout` hook while capture covers OpenCode, and only where Git ignores the file. `cvc harness status opencode` reports each checkout. Or use `--scope user`, which writes it into `~/.config/opencode/plugins/` and runs it in every repository you open with OpenCode (it records only in those whose capture covers OpenCode).
4. Restart OpenCode: it loads plugins when it starts.
5. Start an OpenCode session in the repository. A session is recorded in the repository it was started in.

The plugin only starts `cvc ingest opencode --hook` in the background when a session goes idle and after a shell command that ran `git commit`, and gives OpenCode 1.x's shell commands the session's id (`OPENCODE_SESSION_ID`, which 2.x sets itself); it reads no session data, starts `cvc` with only the environment variables it needs, and changes nothing else OpenCode does. Without the plugin, a commit made from an OpenCode session starts the same ingest from CVC's post-commit hook. Sessions from before the plugin was installed are caught up with `cvc ingest opencode --scan` (every OpenCode session that started in this worktree; it says how many belong to another worktree, to be scanned there) or `--session <session id>`. A session is recorded only by a run in the worktree it started in. The ingest runs detached and takes a few seconds, so a session's responses, and their links to a commit, appear a few seconds after `opencode run` exits, not at once. `cvc harness uninstall opencode` removes CVC's own plugin file from every checkout, and stops new worktrees getting one, and nothing else (`--scope user` for the user's). Switching a checkout to a branch whose `.gitignore` un-ignores the plugin removes CVC's plugin there, with a one-line note, since it holds a machine-specific path.

**Known gaps.** cvc reads OpenCode's database read-only, including the write-ahead log while OpenCode runs, and never creates or changes a file of OpenCode's; if a session looks incomplete after OpenCode closes, `cvc ingest opencode --scan` catches up. A commit is linked to OpenCode's responses only when the session's own shell output names it (the `git commit` it ran), never by timing, and the response that runs `git commit` is linked by the ingest that records it, which can be a later one. A response a revert undid stays recorded and is never linked to a commit by CVC's own rescue. Only `opencode.db` (or the file `OPENCODE_DB` names, inside OpenCode's data directory) is read: a non-stable channel's `opencode-<channel>.db` is read only when `OPENCODE_DB` names it. What is read, recorded and never read is in [Privacy.md](Privacy.md#opencode).

### Capture Antigravity sessions

CVC records Antigravity conversations from the transcript Antigravity writes for each one (`transcript_full.jsonl` in its `brain` directory under `~/.gemini/antigravity-cli`, `~/.gemini/antigravity` or `~/.gemini/antigravity-ide`), through Antigravity's own hooks; the model is not involved. Checked against Antigravity CLI 1.6.1; the App and the IDE write the same files but have not been run against this build. Each conversation is `antigravity:<conversation id>`; a subagent is its own conversation, nested under the conversation that started it, and a commit the agent or a subagent makes can be linked when its shell output names it.

1. `cvc init` in the repository, if it is not initialized yet.
2. `cvc privacy acknowledge-capture`. An acknowledgement given by an older cvc does not cover Antigravity: run it again with this one, which lists Antigravity in what it covers.
3. `cvc harness install antigravity` writes a hook named `cvc` into `.agents/hooks.json` in every checkout of the repository (kept out of Git through `info/exclude`; a checkout whose `.gitignore` un-ignores the file is skipped and named), because Antigravity loads only the hooks of the folder a session starts in, not the main checkout's. A worktree created later gets the file from Git's `post-checkout` hook while capture covers Antigravity. `--scope user` writes it into `~/.gemini/config/hooks.json` instead, where it runs in every folder you open with Antigravity and records only in repositories whose capture covers Antigravity.
4. Trust the folder in Antigravity when it asks: Antigravity runs a project's hooks only in a folder you trust, and asks again in each linked worktree. cvc never marks a folder trusted.
5. Start an Antigravity conversation in the repository. A conversation is recorded in the repository it was started in (the first of its workspaces).

Antigravity waits for every hook before it goes on, so CVC's hook runs only at `Stop` and does almost nothing there: it checks the hook's input, starts `cvc ingest antigravity` in the background with the part of the input it needs (never the prompt Antigravity repeats in every hook's input), prints `{}` (no decision of its own), and returns. It writes nothing on stderr, which Antigravity copies into its log; `cvc harness status antigravity` says what keeps capture from working. Conversations from before the hook was installed are caught up with `cvc ingest antigravity --scan` (every conversation Antigravity's conversation index says started in this worktree), `--session <conversation id>` or `--transcript <path>`. `cvc harness uninstall antigravity` removes CVC's hook from every checkout and nothing else (`--scope user` for the user's file).

**Known gaps.** Capture follows the transcript: a step Antigravity does not write there is not recorded, and earlier versions left steps out of long conversations (#205 counts such gaps). A conversation that ends without a `Stop` (Antigravity closed in the middle of a turn) is recorded by the next hook or a scan. The scan reads Antigravity's conversation index as it was last checkpointed, so a conversation that is very new may need the hook or `--session`. A commit is linked to Antigravity's responses only when the session's own shell output names it, never by timing; a response a rewind took out of the transcript stays recorded and is never linked. A subagent is recorded with its root conversation, at the root's `Stop`, and is related to it only when the parent's own subagent file and transcript agree on it; a subagent that works on a branch of its own (`branch` mode) is attributed to the worktree its root runs in, so the paths it touched in its own worktree are not context items, and its title names its branch. Environment values of credential-named variables are not recorded; scrubbing of the rest is defense in depth, not a guarantee. What is read, recorded and never read is in [Privacy.md](Privacy.md#antigravity).

Windows is untested for the Claude Code path ([#97](https://github.com/meirka8/volute/issues/97)); the plugin's README says what to expect there.

See [`cvc-cli/README.md`](cvc-cli/README.md#agent-harness-capture-claude-code) for the limits and edge cases, and for sharing, consent, linking, and redaction. See [`cvc-mcp/README.md`](cvc-mcp/README.md) for MCP configuration.

### Capture Cursor (Grok Build) sessions

Cursor was renamed Grok Build on 2026-11-30. CVC records sessions of its desktop app and of its terminal agent, the `grok` CLI (which also installs `agent` and `cursor-agent`), from what Cursor's own hooks deliver, with the session's agent transcript beside it; the model is not involved. Checked against grok 2.0.25. **The desktop app is built from Cursor's documented hook payloads and has not been run against this build yet.** Each session is `cursor:<session id>`, and each subagent its own conversation nested under it, one interaction per prompt: the prompt, every tool call with its arguments and output, the response and, from the desktop app, the reasoning its hooks expose. A commit the agent makes is linked when its own shell output names it.

1. `cvc init` in the repository, if it is not initialized yet.
2. `cvc privacy acknowledge-capture`. An acknowledgement given by an older cvc does not cover Cursor: run it again with this one, which lists Cursor in what it covers.
3. `cvc harness install cursor` writes two files into every checkout of the repository, both kept out of Git through `info/exclude` (a checkout where Git does not ignore one, or tracks it, is skipped for that file and named): CVC's entries in `.cursor/hooks.json` for the desktop app, merged with yours (a file that holds Claude Code matcher groups is left alone, because Cursor refuses a file that mixes the two), and `.grok/hooks/cvc.json` for the CLI, which runs a `.cursor/hooks.json`'s own entries only behind a feature flag. A worktree created later gets both from Git's `post-checkout` hook while capture covers Cursor; a worktree Cursor or grok creates inside `~/.cursor` or `~/.grok` gets nothing. `--scope user` writes `~/.cursor/hooks.json` and `~/.grok/hooks/cvc.json` instead, where they run in every folder you open and record only in repositories whose capture covers Cursor.
4. Trust the folder: grok runs a project's hooks only in a folder you trust (`/hooks-trust`, or `--trust`), and Cursor's desktop app only in a workspace you trust. cvc never marks either trusted.
5. Start a session in the repository. A session is recorded in the repository it was started in (the first of its workspace roots).

Both products wait for every hook, so CVC's hook does almost nothing: it keeps the event, scrubbed and bounded, in the session's spool in this repository's CVC directory, prints `{}` (no decision, ever), and returns; after a turn's stop it also starts `cvc ingest cursor` in the background, and at the session's end it records in its own process, within 4 seconds, because grok ends its hooks' processes when it exits. A failure is shown as the hook's error (exit status 1, never 2), and never blocks the agent. `cvc ingest cursor --scan` records the turns that have ended in the spools of sessions started in this worktree (a turn of a session with an event in the last 10 minutes is left open), and `--session <id>` or `--transcript <path>` one session's. `cvc harness uninstall cursor` removes CVC's entries and file from every checkout and nothing else (`--scope user` for the user's files).

**Known gaps.** Capture is hook-driven: a session from before the hooks were installed, or an event a hook did not run for (an untrusted folder, a timeout), is not recorded, and there is no backfill from Cursor's own store ([#201](https://github.com/meirka8/volute/issues/201), which waits for a review of Cursor's terms). The CLI exposes reasoning only in `--output-format stream-json`, which cvc does not read, so CLI sessions have none. A subagent is recorded as its own conversation, nested under the session that started it, when the parent's own record confirms it (the call that started it returned its id, or the parent's transcript keeps its copy; a subagent's spool that its session never confirmed is deleted once the session is finished); a subagent that works in a worktree of its own is attributed to the parent's worktree. A turn undone with `/rewind` stays recorded, and is not told apart from the turns that stand. Remote windows (SSH, WSL, dev containers) and background subagents are untested. Environment values of credential-named variables are not recorded; scrubbing of the rest is defense in depth, not a guarantee. What is read, kept and recorded is in [Privacy.md](Privacy.md#cursor-grok-build).

## Agent Skill

An Agent Skill is a folder with a `SKILL.md` file that an agent loads when a task matches its description. The `cvc` skill in [`skills/cvc`](skills/cvc/SKILL.md) tells an agent what CVC records, how to look up why code exists before changing it (`git blame`, then the MCP tool `read_history` with the commit), how to record a decision (`commit_thought`), and how to check status without side effects. It lists only the commands and tools that exist in this version. `cvc why` ([#226](https://github.com/meirka8/volute/issues/226)) is planned and is marked that way.

The skill also sets hard rules for the agent: it never grants consent, answers a consent challenge, pushes `refs/cvc/main`, or edits `.git/cvc`. Consent stays with the person, who types the phrase at an interactive terminal. The skill does not change that mechanism, and a skill is text that an agent may ignore, so it is guidance, not a control. The controls are in [Privacy.md](Privacy.md). Installing the skill installs no hooks, writes no CVC state and grants no consent.

The format is the [agentskills.io](https://agentskills.io/specification) one, and the skill passes its reference validator (`skills-ref validate skills/cvc`). To install it, copy the `skills/cvc` folder into one of the directories that your agent reads. Each location below comes from that agent's own documentation (read on 2026-12-20). The agents themselves have not been run against this skill by the CVC project, so check that yours lists it, and restart it if it does not.

```bash
git clone --depth 1 https://github.com/meirka8/volute.git "${TMPDIR:-/tmp}/volute-skill"
mkdir -p .agents/skills && cp -R "${TMPDIR:-/tmp}/volute-skill/skills/cvc" .agents/skills/cvc   # this project only
```

| Agent | Where it looks for skills | Source |
| --- | --- | --- |
| Claude Code | Plugin: `/plugin marketplace add meirka8/volute`, then `/plugin install cvc@volute`; the skill appears as `cvc:cvc`. The plugin bundles it from the first release after 0.7.2; the current release (0.7.2) does not have it. Or copy the folder to `~/.claude/skills/cvc/` (all projects) or `.claude/skills/cvc/` (this project). | [Skills](https://code.claude.com/docs/en/skills), [Plugins reference](https://code.claude.com/docs/en/plugins-reference) |
| Codex | `.agents/skills/` in the repository (Codex scans from the working directory up to the repository root) or `$HOME/.agents/skills/`. Restart Codex if the skill does not appear. | [Codex skills](https://developers.openai.com/codex/skills) (redirects to learn.chatgpt.com/docs/build-skills) |
| OpenCode | `.opencode/skills/`, `.claude/skills/` or `.agents/skills/` in the project; `~/.config/opencode/skills/`, `~/.claude/skills/` or `~/.agents/skills/` globally. OpenCode takes the skill's id from its path, so keep the folder name `cvc`. | [OpenCode skills](https://opencode.ai/docs/skills/) |
| GitHub Copilot | `.github/skills/`, `.claude/skills/` or `.agents/skills/` in the repository; `~/.copilot/skills/` or `~/.agents/skills/` for you. Supported locations vary by surface (the app, the CLI, the cloud agent, agent mode in IDEs), so follow the guide for yours. | [About agent skills](https://docs.github.com/en/copilot/concepts/agents/about-agent-skills) |
| Goose | `~/.agents/skills/` (all sessions) or `.agents/skills/` (this project); it also reads `.goose/skills/` and `.claude/skills/`. | [Using skills](https://goose-docs.ai/docs/guides/context-engineering/using-skills/) |
| Gemini CLI | `.gemini/skills/` or `.agents/skills/` in the project; `~/.gemini/skills/` or `~/.agents/skills/` for you. Its documentation also describes `gemini skills install <git-url-or-local-path> --path <subdir>`, which this project has not run. The same page says Antigravity CLI replaced Gemini CLI on 18 June 2026. | [Gemini CLI skills](https://geminicli.com/docs/cli/skills/) |
| Antigravity | `.agents/skills/` in the workspace; `~/.agents/skills/` or `~/.gemini/config/skills/` globally. Run `/skills reload` in an open CLI session, or start a new conversation. | [Antigravity skills](https://antigravity.google/docs/skills) |

The skill needs the `cvc` CLI or the `cvc-mcp` server ([MCP setup](cvc-mcp/README.md)) to do anything. Without CVC installed, it tells the agent to carry on with the task.

## Build and test from source

Install a current stable Rust toolchain, then run from the repository root:

```bash
cargo build --workspace
cargo test --workspace
```

Install the locally built CLI with:

```bash
cargo install --path cvc-cli --locked
```

The JavaScript projects require a supported Node.js/npm installation:

```bash
cd cvc-plugin && npm ci && npm run compile
cd ../cvc-reviewer && npm ci && npm run build && npm test -- --run
```

These are independent project directories; a Rust workspace build does not build the VS Code extension or reviewer.

## Privacy and security

CVC is **local-first**, not local-only. The database, privacy/consent state, locks, and rewrite state are in `$(git rev-parse --git-common-dir)/cvc` and shared by linked worktrees. Normal CVC Git refs such as `refs/cvc/main` are in Git's shared refs namespace, not that directory. Hooks use Git's effective hooks path (`<common-dir>/hooks` by default, or `core.hooksPath`; relative hook paths are active-worktree-relative). `.thoughtignore`, context, `HEAD`, index, and branch state remain local to the active worktree. Captures are private by default, but explicit sharing/sync can publish selected data through Git. Future sharing of a conversation (`cvc share --future`) covers what passive capture (VS Code, Claude Code) records in it later; thoughts recorded through MCP stay private until shared explicitly. Commands that fetch from or push to a Git remote, such as `cvc push` and `cvc pull`, can also use the network, and the installers and npm launcher download release archives from GitHub. Review data before publication and restrict access to the repository and its Git common directory.

The CLI, MCP server, LSP, VS Code extension, and Claude Code harness adapter support linked worktrees. The VS Code extension intentionally supports one opened repository folder at a time; multi-root workspaces are not supported. MCP binds to one active repository/worktree and rejects cross-repository or sibling-worktree cwd targets. Claude Code hooks reach a session in one of two ways. `cvc harness install claude-code` writes them per checkout, and also makes a Git hook add them to each new worktree while the capture acknowledgement stands; existing worktrees need their own install. The Claude Code plugin is user-scoped instead: it needs no per-worktree install, its hooks run in every project, and it records nothing for a session started outside a CVC-initialized repository, while a session started inside one is recorded in full there, including work in other directories (see [Privacy.md](Privacy.md) for what each hook run does). Captures are attributed to the worktree they ran in. These boundaries do not change privacy, sharing, or auto-push semantics. Neither route's hooks run the acknowledgement, share or publish commands, and installing either changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](Privacy.md)).

Secret scrubbing and `.thoughtignore` are defense in depth, not guarantees. They can miss credentials, personal data, encoded values, or provider-specific formats. Git publication can be difficult or impossible to erase completely from objects, clones, forks, reflogs, caches, and backups. Rotate exposed credentials first; tombstones and local deletion are suppression mechanisms, not guaranteed physical erasure.

Read the detailed [privacy reference](Privacy.md). Report vulnerabilities privately according to the [security policy](SECURITY.md).

## Contributing and license

Contributions require DCO sign-off. See [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md).

Licensed under the [Apache License 2.0](LICENSE).
