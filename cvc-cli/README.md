# CVC CLI

`cvc` manages a repository-local Cognitive Version Control cache. Captures are **private by default** in `$(git rev-parse --git-common-dir)/cvc/index.db`; privacy/consent state, locks, and rewrite state share that directory across linked worktrees. CVC refs such as `refs/cvc/main` are normal shared Git refs, while hooks use Git's effective hooks path (`<common-dir>/hooks` by default, or `core.hooksPath`; relative paths are active-worktree-relative). `.thoughtignore`, context, `HEAD`, index, and branch stay active-worktree-local. Sync is opt-in per destination and is not a substitute for a secret-management or deletion system.

## Installation

```bash
cargo install --path cvc-cli
```

## Basic commands

```bash
cvc init
cvc status
cvc log
cvc conversations
cvc run -- <command> [args...]
cvc pull
```

`conversations` lists conversations most-recent-first with thought and linked counts and, for the selected remote (`--remote <name>`, default `origin`), their share and publication state, so it answers "what would I be sharing?". In a terminal it opens an [interactive view](#browse-and-share-interactively) for browsing and, on Linux and macOS, for sharing, unsharing and publishing, each only through the same typed phrase as the matching command. With `--plain`, in a pipe, or without a terminal it prints a plain listing instead, which only reads and prints ids and titles with control and format characters replaced by `?`. `--limit <N>` caps how many conversations are listed; the plain listing shows 20 by default. The same replacement applies to the first prompt and response lines `cvc log` prints, to remote names in command and hook messages, to the session id and block types `cvc ingest claude-code` reports, and to the text of errors and hook warnings, which also print any URL they quote without its user information.

In the plain listing a conversation reads `[shared, …]` while some of its thoughts are shared for that remote. When nothing is shared but this clone's records show the remote holds some of it, it reads `[published, not shared here]`, and `[unconfirmed, not shared here]` when they show only an unfinished publish with nothing published; a re-ingested session and a conversation imported by `cvc pull` read this way, never as `[private]`. It reads `[shared, future only]` when future sharing is on but nothing is shared and the remote holds nothing of it, and `[private]` otherwise, so `[private]` means private as far as this clone knows: this clone shares nothing in it for that remote and has no record of the remote holding any of it. After `cvc unshare` it is `[private]` again, and the `cvc share` picker offers it again; the picker lists imported conversations too. The `published` figure counts only thoughts that this clone shares for that remote and knows the remote holds, so a conversation imported by `cvc pull` is not counted as shared or published from this clone, however many of its thoughts the remote holds.

`init` creates the local SQLite cache and installs advisory `post-commit`, `pre-push`, `post-merge`, `post-rewrite`, and `post-checkout` hooks (respecting `core.hooksPath`); the MCP and LSP servers install only the first four.

The first four run the `cvc` binary named in `$(git rev-parse --git-common-dir)/cvc/harness/git-hooks.path`, never a `cvc` found on `PATH`, so an older release earlier on `PATH` cannot run the linker. `cvc init` writes that record with the absolute path of the `cvc` it runs as (steered from the npm launcher's versioned cache to `~/.cvc/bin/cvc` as `cvc harness install` is), and `cvc harness install` writes it with the binary it installs for; the MCP and LSP servers never write it, since their own executable is not `cvc`, so hooks they install stay inert until someone runs `cvc init` in a terminal (both say so). Before replacing a recorded binary, `cvc init` and `cvc harness install` ask it for its version and keep it, with a warning, when it reports a newer version than the binary they would record; `--force` replaces it anyway. The record lives in the common Git directory, so every linked worktree runs the same binary. When that binary is moved or removed, each hook prints one line (`CVC: post-commit hook skipped: the recorded cvc ... does not exist; run "cvc init" here`) and the Git command goes on; a missing or unusable record (a symlink, more than one line, not an absolute path) is reported the same way, and in a repository without CVC state (a global `core.hooksPath`) the hooks print nothing. Each hook is a marked block, `# CVC Hook: <hook> begin (vN)` to `# CVC Hook: <hook> end`, that keeps the exit status of the hook it is appended to. In `pre-push`, when the part of the hook before CVC's block exited with a non-zero status, the block starts nothing and prints one line saying so. CVC sets the mode (0755) only of a hook file it creates; an existing hook keeps its mode. `cvc init`, the MCP and LSP servers, and `cvc harness install` (which only upgrades blocks already there) replace the one-line `cvc hook <name> || :` blocks of earlier releases in place, leaving the rest of the file as it was. A cvc that finds a block from a newer cvc leaves the file alone and says so, and does not replace the recorded binary; a binary started by a block newer than it understands prints `CVC: hook skipped: this Git hook was installed by a newer cvc ...` and does nothing. Earlier releases (0.7.x and before) recognise their own one-line block inside the marked one, so an older `cvc-lsp`, `cvc-mcp` or `cvc init` adds no bare-`cvc` block next to it. The `post-checkout` hook starts a binary only when Git creates a worktree, and only if `cvc harness install` recorded one (see "Hooks in new worktrees" below); ordinary checkouts and switches do not start anything, with two exceptions: leaving an unborn (orphan) branch looks like a new worktree to Git, so it starts the recorded binary too (which acts only in a linked worktree and does nothing in the main one); and a branch switch in a checkout that has a `.codex/hooks.json` starts the binary of the Codex record, which checks the file against the new branch's ignore rules (see "Agent harness capture (Codex)"). A hook file that already exists and is not a shell script is left alone with a warning, for each of these hooks. `run` records its command and output as a private floating thought. The post-commit linker may associate recent eligible thoughts with a commit, but it does not share them. When it links, it prints one line naming the commit, `CVC: Linked N thought(s) to commit <sha>.`. It also prints a line naming the commit when nothing was linked (`CVC: nothing linked here yet; an agent session's next ingest links its thoughts to commit <sha>.`, since an agent session's thoughts are recorded after its commit), but only for a commit made from an agent's session, in a repository whose capture acknowledgement covers that agent or, for Claude Code, in a checkout with the per-checkout Claude Code harness installed, whether or not that session is being recorded there, which is how Claude Code plugin users get it. A person's own commit, without an agent's marker, gets no such line. An agent's session is recognised by the marker the agent sets for the commands it runs, which Git's hooks inherit: `CLAUDECODE=1` (Claude Code), `CODEX_THREAD_ID` (Codex), `OPENCODE_SESSION_ID` (OpenCode 2.x) and `CURSOR_AGENT=1` (Cursor) and `ANTIGRAVITY_AGENT=1` (Antigravity); an id marker counts when it is not empty, and a flag only when it is exactly `1`. A marker decides only whether the line is printed, never whether anything is linked: a person's terminal that inherited one (for example one opened from an agent's session) gets the line and nothing else, and `Co-authored-by:` trailers are never treated as markers. The count says how many thoughts were linked. The time window never links a thought an agent harness recorded (Claude Code since 0.8.0, Codex, OpenCode, Cursor and Antigravity): those are linked only from the commit their own session's record names, so a commit you make yourself from an agent's edits gets no link to that agent's thoughts. Nor does it link a thought imported by `cvc pull` (it keeps the links it arrived with, or stays floating). Thoughts recorded here through MCP, `cvc run` and the VS Code extension, and rows from before capture sources were recorded, keep the window. Links recorded by earlier versions are kept. Where the CVC store cannot be written (an agent's sandbox, a read-only mount), the hook writes nothing, prints no warning and exits 0; for a commit made from an agent's session it prints `CVC: the CVC store is read-only here; nothing linked yet to commit <sha>.` instead, so that the session's next ingest can still link the commit, and otherwise one note on stderr. Transcript ingestion reads the commit hash from this line (see below), so a quiet `git commit -q` still names its commit. Configure its conservative window with `git config cvc.linkWindow <seconds>` (`0..=2592000`, default `86400`; `0` disables automatic linking). Automatic linking uses only the documented time/file-context policy—not author, message, or file-set similarity heuristics; `CVC-Session` trailers are not implemented. Captures additionally record a local-only fingerprint of their active worktree, and automatic linking considers only thoughts captured in the committing worktree (legacy rows without a recorded origin remain broadly eligible; imported rows, which have none either, are never eligible); parallel linked worktrees cannot claim each other's floating thoughts. Thoughts captured in a worktree that is later removed stay floating rather than being linked elsewhere.

The optional pre-push range observer requires an explicit local target branch; it does not guess from a remote HEAD:

```bash
git config cvc.targetBranch refs/heads/main
```

It observes a single pushed local branch against that branch and may record exact range evidence within its advisory hook budget. The budget is cooperative: bounded traversal checks occur between operations, but one libgit2 call can exceed the nominal five seconds. Current exact evidence is SHA-1-only; unsupported object formats fail closed without creating a link.

## Exact derivation evidence and hooks

Record a range explicitly (Git revisions are resolved locally):

```bash
cvc relink observe-range <BASE> <TIP>
cvc relink observe-range <BASE> <TIP> --remote origin
```

With `--remote`, the command requires the displayed `I AUTHORIZE RANGE <base> <tip> <fingerprint> <nonce>` TTY acknowledgement (`<nonce>` is explained under [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)); this authorizes that range's source snapshots only for that destination, not sharing. A valid range has a unique merge base equal to `BASE`, `BASE` as a strict ancestor of `TIP`, at most 2,048 ordered members, and a canonical `cvc.changeset/v1` digest of the base-tree→tip-tree transition.

`post-rewrite` accepts only Git's exact `amend` (one old/new pair) and `rebase` pair stream. It validates and writes recoverable input to `$(git rev-parse --git-common-dir)/cvc/rewrite-inbox` before replaying it; permanent malformed entries are quarantined and retryable entries remain for later replay. It derives only from locally observed source provenance—never author/message/file-set heuristics—and does not guarantee a relink if the range, source evidence, or required Git objects are absent. `post-commit` scans its branch cursor; `post-merge` and `cvc pull` pull first and then run a longer pending squash scan. All hook failures are warnings and never fail the Git operation.

## Capturing agent sessions

CVC records an AI agent's sessions from the agent's own local record, through the agent's lifecycle hooks, with no cooperation from the model. The commands are the same for every agent (a *harness*, in CVC's terms):

```text
cvc ingest <harness> [--hook | --transcript <path> [--session <id>] | --session <id> | --scan] [--rescan]
cvc harness install|uninstall|status <harness>
```

`<harness>` is `claude-code`, `codex`, `opencode`, `cursor` or `antigravity`. This build can capture all five (Claude Code is stable; Codex, OpenCode and the Grok Build CLI were tested live; Cursor's desktop app and Antigravity are work in progress, experimental and untested against the real app; the VS Code extension is a separate channel, with no `cvc ingest` command); `cursor` covers Cursor's desktop app and its terminal agent, the `grok` CLI (Cursor was renamed Grok Build). A harness a build cannot capture is refused with `cvc <version> cannot capture <agent> yet`, and records nothing; with `--hook` the refusal still reads the agent's payload off the pipe and writes the output that agent requires, so a hook does not break the agent.

### Choosing what to read

| Flag | Reads | Claude Code | Codex | OpenCode | Antigravity | Cursor |
| --- | --- | --- | --- | --- | --- | --- |
| `--hook` | The hook payload on stdin, then the record it names, from the saved cursor. Silent on success. Cannot be combined with any other flag. | Supported. | Supported: the session's root thread and its subagents. | Supported: the payload of CVC's plugin or post-commit hook, then the session's root and its child sessions. | Supported: checks the payload, starts the ingest detached and returns; prints `{}` on every event, nothing on stderr. | Supported: keeps the event in the session's spool and returns; after a turn's stop starts the ingest detached, and at the session's end ingests in the hook itself, within 4 seconds; prints `{}` on every event. |
| `--transcript <path>` | One record file, whole. `--session <id>` names the conversation it is recorded under (default: the file name). | Supported. | Supported, for one of Codex's own session records (a rollout) only; `--session` must name the rollout's own thread. | Refused: OpenCode's record is its database (`--transcript is not supported for OpenCode; pass --session <id> or --scan`). | Supported, for a conversation's `transcript_full.jsonl` or `transcript.jsonl` in Antigravity's `brain` directory only. | Supported, for a session's agent transcript under `~/.grok/agent-host/projects` or `~/.cursor/projects` only: records what the session's spool still holds, with the transcript's text. |
| `--session <id>` alone | The agent's own session with that id, found through the agent's own store. | Refused: `--session without --transcript is not supported for claude-code; pass --transcript`. | Supported: the thread's rollout, found through Codex's thread index, else by its file name. | Supported: the session (`ses_…` or `opencode:ses_…`) and its family, from its root, when the root started in this repository. | Supported: the conversation (`<id>` or `antigravity:<id>`), in whichever of Antigravity's data directories holds it. | Supported: the session (`<id>` or `cursor:<id>`), from its spool. |
| `--scan` | Every session of this repository the agent keeps. | Refused: `--scan is not supported for claude-code; pass --transcript`. | Supported: every thread that started in this repository (subagents through their root). | Supported: every session whose root started in this repository, from OpenCode's own session rows. | Supported: every root conversation whose first workspace is in this worktree, from Antigravity's conversation index. | Supported: every session started in this worktree that has events in this repository's spool. |
| `--rescan` | With a source, reads every record from its start and derives the commit links again (see [Ingestion](#ingestion)). Cannot be combined with `--hook`. | Supported with `--transcript`. | Supported with any source. | Supported with `--session` or `--scan`. | Supported with any source. |

`--rescan` needs a source (`--transcript`, `--session` or `--scan`); without one, `cvc` stops with a usage error. A refusal for a way of finding sessions that the agent does not offer is the same from any directory.

An operator's run (`--transcript`, `--session`, `--scan`) checks what it was given before it opens the CVC database. `--transcript` refuses a file that is not a regular file (a link, a pipe, a directory) and a transcript in another agent's format (`not a Claude Code transcript`), and records nothing. A `--session` id must be a safe identifier: 1 to 256 ASCII letters, digits, `.`, `_`, `-` or `:`. An id that starts with another agent's [reserved prefix](#conversation-ids-and-reserved-prefixes) is refused when it is recorded.

### What `cvc harness status` shows

```bash
cvc harness status claude-code
```

prints one `key: value` per line, for example:

```text
harness: Claude Code
checkout_hooks_installed: yes
note: hooks from the cvc Claude Code plugin or from other Claude Code settings files also record here while capture is covered; cvc does not check for them (see /plugin)
binary_for_new_worktrees: /opt/cvc/bin/cvc
capture_covered: true
capture_covers: VS Code, Claude Code, Codex, OpenCode, Cursor, Antigravity
```

- `harness:` is the agent's name.
- `<scope>_hooks_installed: yes|no` says whether cvc's own hook entries are present in that scope, one line per scope cvc installs the agent's hooks in (`checkout_` for Claude Code). It cannot see hooks that come from elsewhere, so for Claude Code it adds a `note:` that the plugin's hooks, or entries in other Claude Code settings files, also record while capture is covered.
- `binary_for_new_worktrees:` is the binary the recorded install runs in new worktrees, when there is one (Claude Code and OpenCode; Codex records one too, which `status` does not print).
- `capture_covered: true|false` says whether the repository's capture acknowledgement covers this agent's channel. When it is `false`, a `note:` says why and which command to run.
- `problem:` lines name something that stops the hooks from working, or that `status` could not read.
- `status` opens the CVC database to list the backlog, and prints `problem: cannot read where its sessions were read up to: …` when it cannot.
- `capture_covers:`, `capture_not_covered:` and `capture_unavailable_in_this_cvc:` are the same lines `cvc privacy status` prints (see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)).
- When a hook run left a session unread to its end and no run has read it since, these lines follow (see [Batches and the backlog](#batches-and-the-backlog)):

```text
backlog: 1 session(s) that a hook run left unread to the end, and that no run has read to the end since; catch up with `cvc ingest claude-code --transcript ~/.claude/projects/<workspace>/<id>.jsonl`
backlog_session: <session id>
backlog_transcript: <path of the session's transcript>
backlog_more: <count>
```

`backlog_session:` and `backlog_transcript:` are listed for up to ten sessions, and `backlog_more:` counts the rest. A repository with no backlog prints none of these lines. A hook run never prints them.

### Installing hooks

`cvc harness install <harness>` needs the capture acknowledgement to cover that harness's channel here (a Claude Code install needs the acknowledgement to stand, as before) and refuses, changing nothing, when it does not. It also finishes the one-time database upgrade (see [The one-time database upgrade](#the-one-time-database-upgrade)), so that the hooks it installs can record. `cvc harness uninstall <harness>` removes this checkout's entries; the capture acknowledgement stays. An agent that offers more than one place for its hooks takes `--scope` (Codex: `project`, the default, or `user`); `cvc harness uninstall` removes CVC's entries from the first of those places (Codex: the project), or from the one `--scope` names; `--scope user` needs no repository.

### Batches and the backlog

An agent kills a hook that runs past its timeout (30 seconds for the entries cvc writes), and a killed run that had committed nothing made no progress, however many events came after it. So a hook run commits as it goes:

- It reads the record in windows, 4 MiB at first, and commits each window in its own transaction together with its cursor. A run that ends between windows (stopped, failed or killed) has lost nothing and recorded nothing twice: the next event goes on from the cursor, which never moves backwards.
- It stops starting new windows before its deadline, the hook's start plus the agent's budget (20 seconds for Claude Code, within its 30 second timeout), and keeps a short reserve for linking commits. A run that stops early exits 0 and prints nothing; the next event continues.
- Only a window that reaches the end of the record is read as final. A response that a window cut, or whose tool results lie beyond it, stays open and is read whole in a later window. A response is never closed early at a window cut, and a tool result that lies past the cut is not recorded as missing; only a run that reaches the end of the record on a final event records a call that never got a result as a failure, as before.
- A window in which no response closes is read again twice as large, up to 512 MiB, and the grown size is kept with the cursor for the next run. Only window sizes carry over between runs, never content.
- An operator's run (`--transcript`, `--session`, `--scan`) has no deadline and reads each record whole, in one batch.

Hook runs therefore catch up on a long backlog across a few events instead of never. A response that no hook budget can afford to read (one so large that the window needed to read it does not fit) waits for an operator's run.

**The backlog.** A hook run that the deadline stopped before it had read a session to its end marks that session's backlog, because that event may have been the session's last. A later run that reads the whole session (and its subagents) to its end clears it. While it stands, `cvc harness status <harness>` lists the session with the path of its record and the command that catches up, `cvc ingest claude-code --transcript <file>`. The mark is kept with the cursor, so it stays when the record is gone; the status still shows the path the cursor last read, even when the file is gone. A hook never prints the backlog.

**Commit links.** Each batch stores, with the thoughts it records, the commits that its responses reported (full commit ids and the time of the response, no text). A later run orders every commit it knows, read in this run or stored by an earlier one, by time, and each claims only the family's still-floating responses after the previous commit, up to its own, in the worktree the commit was reported in. A commit that HEAD, a branch, a remote-tracking branch and a tag no longer reach (a rebase, an amend or a reset left it behind) claims nothing, whether a run read it or stored it earlier. `cvc.linkWindow` governs the time-window linker, not this rescue, as before. Hook runs thus reach the links that one `--transcript` run reaches, including a subagent recorded in a later batch than the commit its session made. The rescue waits until the whole family has been read, so a family member that keeps failing to ingest blocks that family's rescue until it is fixed: the failure is shown on every event, and nothing is linked wrongly in the meantime. A stored commit that `git gc` has removed no longer bounds the segments either.

### Conversation ids and reserved prefixes

A conversation's id says who recorded it:

- Claude Code's ids are the session id, unprefixed, as in every earlier version.
- Codex's ids are `codex:<thread id>`, one conversation per thread, a subagent's included. OpenCode's ids are `opencode:<session id>`, one conversation per session, a child session's included. Antigravity's ids are `antigravity:<conversation id>`. Cursor's ids are `cursor:<session id>`.
- The prefixes `claude-code:`, `codex:`, `opencode:`, `cursor:` and `antigravity:` are **reserved**, in any letter case. Only that agent's own ingestion may create a conversation under one. The MCP `commit_thought` tool, `cvc run` and the VS Code extension are refused if they try.

`cvc conversations` and the interactive view show which agent recorded each conversation (`recorded by Claude Code` in the plain listing, a `recorded by` column in the view), and nest an agent's subagent conversations under their parent, using the parent that the agent's own record named (for Claude Code, the `<session>:agent-<id>` form of the subagent's id). A conversation with thoughts from more than one source, such as a Claude Code session that also holds MCP thoughts, names no agent. In the plain listing a subagent is indented under its parent, in the order the subagents started, and one whose parent is not listed ends with `subagent of <parent id>`. A conversation whose session a hook run left unread to the end is marked `[backlog]` in the plain listing and `backlog` in the view, with `cvc harness status <agent>` named for the catch-up command. The share state stays the last bracket of a plain-listing line:

```text
2026-09-10 10:00    7 thought(s),   0 linked  7c1e9f5a-2b2f-4f4e-9c3b-0f2e7a1d5b60  recorded by Claude Code  [backlog]  [private]
      Greeting work
    2026-09-10 10:01    1 thought(s),   0 linked  7c1e9f5a-2b2f-4f4e-9c3b-0f2e7a1d5b60:agent-a1b2c3  recorded by Claude Code  [private]
          Explore: find the greeting helper
```

The agent shown is what CVC recorded in this clone, or, for a conversation imported by `cvc pull`, the agent its id's prefix names (`recorded by Codex (as its imported id says)`): that label is the publisher's claim, not proof of who recorded it.

### The one-time database upgrade

cvc 0.8 rebuilds the `interactions` table in the local database once, so that a later version can add an agent without another rebuild. It runs on the first command a person runs and waits for: `cvc status`, `cvc init`, `cvc privacy acknowledge-capture` or `cvc privacy status`, `cvc ingest` without `--hook`, or `cvc harness install`. In testing it took about 5 seconds on a 50,000-thought, 406 MiB store in memory-backed storage and 24 to 53 seconds on a spinning disk. Hooks, the language server and the MCP server do not run it on a database that already holds thoughts and that cvc 0.7.x has already opened, because it holds the write lock for as long as the copy takes. They do run it in two cases where it costs nothing new: on an empty database, and on a database created by cvc 0.6 that no 0.7.x has opened yet, which 0.7.x would rebuild in the same open so that Claude Code capture works there. So they stay quick; until it has run, Claude Code capture keeps working and capture by an agent this build did not have before is refused:

```text
CVC cannot record <Agent> sessions until its database is upgraded: run `cvc status` once to finish upgrading CVC's database. Nothing was recorded.
```

If the database was changed by another cvc build and has columns this version does not know, this version will not upgrade it, and says so:

```text
CVC cannot record <Agent> sessions in this repository: its database was changed by another cvc build and has columns this version does not know, so this version will not upgrade it. Nothing was recorded; a cvc that knows the database can record <Agent> here.
```

## Agent harness capture (Codex)

```bash
cvc harness install codex                # this repository: .codex/hooks.json in every checkout
cvc harness install codex --scope user   # every repository you open with Codex: $CODEX_HOME/hooks.json
cvc harness status codex
cvc harness uninstall codex [--scope project|user]   # default: project
```

`install` writes four hook entries, each running `<absolute path of cvc> ingest codex --hook` (override the path with `--binary`): `PostToolUse` with the matcher `Bash`, `Stop` and `SubagentStop` (30-second timeouts) and `SessionEnd` (3 seconds, Codex's limit). It keeps every other entry of the file as it is. The project scope writes the file in every checkout of the repository, the main checkout and each linked worktree. Which file Codex uses in a linked worktree was seen to differ between two live runs of Codex 0.177.4: in the first it loaded no project hooks there at all; in the second it used the main checkout's `.codex/hooks.json` and asked for no approval there. Writing every checkout's own file covers both. It adds `/.codex/hooks.json` to the shared `info/exclude`, refuses a `.codex/hooks.json` Git tracks in any checkout, and skips, with a warning that names it, every checkout where `git check-ignore` does not say Git ignores the file (a `.gitignore` rule there overrides the entry), so the binary's path is never written where a commit could carry it; run from such a checkout, `install` says first that this checkout is skipped and why. When a checkout later switches to a branch that un-ignores the file, CVC's `post-checkout` Git hook asks `git check-ignore` again and removes CVC's entries (the whole file when only CVC's were in it, else only CVC's, keeping yours and their order; the `.codex` directory stays), with one line saying so; a file that branch tracks is left alone, and one that cannot be read (not JSON, over 4 MiB, a link) is left alone with a warning. The same check runs when a checkout leaves an unborn branch, which Git reports like a new worktree. A checkout that switched to such a branch needs `cvc harness install codex` again once it is back on a branch that ignores the file. It also records the binary in `<common git dir>/cvc/harness/codex.path` and makes sure CVC's `post-checkout` Git hook is there, so that a worktree created later (`git worktree add`) gets the file too, under the same rules as Claude Code's propagation (see "Hooks in new worktrees"). It writes no other file: not Codex's `config.toml`, and no sandbox, approval or trust setting. **Codex runs the hooks only once you approve them in `/hooks`** (Settings, Hooks in the app), and a project's hooks only in a project you trust; `install` says so, and `status` notes that cvc cannot see whether you have. `status` lists each checkout's file, marks the one it runs in `(this checkout)`, and reports the project as installed when every checkout that an install writes holds CVC's entries; a skipped checkout is a note naming the `.gitignore` cause, not a problem to fix by reinstalling. `uninstall` removes CVC's entries only, from every checkout, deletes a file (and a `.codex` directory) it leaves empty, and clears the record, so new worktrees no longer get the hooks. It keeps the `/.codex/hooks.json` line in `info/exclude`, as the Claude Code uninstall keeps its own, and says so: a file left with your own hooks stays out of Git as before, and you can remove the line yourself. `cvc ingest codex --scan` reads every thread Codex's index lists and every rollout in Codex's session directories that started in this repository, since the index can lag behind, and says so when it finds none.

The hook prints nothing on stdout and never exits with status 2. It ingests the session's root thread (the payload's `session_id`) and its subagents: those its rollouts record spawning, those Codex's thread index records, and the one a `SubagentStop` names. A session is recorded in the repository its root thread started in (the first line of its rollout); a rollout that is not one of Codex's own session records, a run without a rollout (`codex exec --ephemeral`) and Codex's own housekeeping threads record nothing, in silence. Without the capture acknowledgement covering Codex, the hook fails with `consent-required` and says how to stop the hooks. See [Privacy.md](../Privacy.md#codex) for what is read and recorded, and Design.md section 10.5.2 for the details.

## Agent harness capture (Antigravity)

> **Work in progress: experimental, untested against the real Antigravity app.** This capture has not been run against the real application, so expect gaps and check `cvc conversations` before relying on it.

```bash
cvc harness install antigravity                # this repository: .agents/hooks.json in every checkout
cvc harness install antigravity --scope user   # every folder you open with Antigravity: ~/.gemini/config/hooks.json
cvc harness status antigravity
cvc harness uninstall antigravity [--scope project|user]   # default: project
```

`install` writes one hook named `cvc` with one `Stop` handler, `<absolute path of cvc> ingest antigravity --hook`, timeout 10 seconds (override the path with `--binary`), and keeps every other hook of the file as it is; a hook named `cvc` that cvc did not write is refused, never replaced. The project scope writes the file in every checkout, because Antigravity loads only the hooks of the folder a session starts in; it adds `/.agents/hooks.json` to the shared `info/exclude`, refuses a file Git tracks, skips a checkout where Git would not ignore it, records the binary in `<common git dir>/cvc/harness/antigravity.path`, and makes sure CVC's `post-checkout` Git hook gives a worktree created later the file (and takes CVC's hook out of a file that a switched-to branch un-ignores), as for Codex. Antigravity runs a project's hooks only in a folder you trust in Antigravity; cvc never changes that. `uninstall` removes CVC's hook only, from every checkout, and clears the record.

The hook does not ingest by itself: Antigravity waits for its hooks, so it checks the payload and starts `cvc ingest antigravity --hook` again detached, with only the keys that run needs (never `lastUserInput`, the prompt Antigravity repeats in every hook's input). See `Design.md` section 10.5.5 and [Privacy.md](../Privacy.md#antigravity).

## Agent harness capture (Cursor, Grok Build)

> **Cursor (Grok Build) status.** The `grok` CLI was tested live. Cursor's desktop app is **work in progress: experimental, untested against the real app**; expect gaps there and check `cvc conversations` before relying on it.

```bash
cvc harness install cursor                # this repository: .cursor/hooks.json and .grok/hooks/cvc.json in every checkout
cvc harness install cursor --scope user   # every folder you open: ~/.cursor/hooks.json and ~/.grok/hooks/cvc.json
cvc harness status cursor
cvc harness uninstall cursor [--scope project|user]   # default: project
```

`install` writes two files, both running `<absolute path of cvc> ingest cursor --hook` with a 30-second timeout (override the path with `--binary`):

- `.cursor/hooks.json`, for the desktop app: one entry per observed event (`beforeSubmitPrompt`, `afterAgentThought`, `afterAgentResponse`, `postToolUse`, `postToolUseFailure`, `afterShellExecution`, `afterFileEdit`, `subagentStart`, `subagentStop`, `preCompact`, `stop`, `sessionEnd`), `{"command", "timeout"}` and nothing else, added to the entries already there. An entry is CVC's only while it has exactly that shape and runs a `cvc` this install knows; any other is yours and stays. A file that holds a Claude Code matcher group, or whose `version` is not 1, is refused, because Cursor refuses a file that mixes the two.
- `.grok/hooks/cvc.json`, for the `grok` CLI, which runs a `.cursor/hooks.json`'s own entries only behind `[features] cursor_hook_entries` (off by default): the whole file is CVC's, one matcher group per event (`UserPromptSubmit`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `StopFailure`, `StopCancelled`, `SubagentStart`, `SubagentStop`, `PreCompact`, `SessionEnd`), and a `cvc.json` that is not exactly what cvc writes is refused and left alone. With the feature on, grok runs one of two hooks with the same command once, and ingest merges what both formats say of a call or a prompt by their ids.

The project scope writes both files in every checkout, adds `/.cursor/hooks.json` and `/.grok/hooks/cvc.json` to the shared `info/exclude`, and skips (and names) a checkout where Git tracks a file or does not say it ignores it. A worktree created later gets them from Git's `post-checkout` hook while capture covers Cursor; one inside `~/.cursor` or the grok CLI's home (a product's own parallel-agent worktree) gets nothing. `uninstall` removes CVC's entries and file and nothing else, deletes a file left with nothing of yours and the directories it created, and defaults to the project scope. cvc never writes either product's trust, permission or sandbox settings (grok's `trusted_folders.toml` among them): trust the folder yourself.

Each hook keeps its event, allow-listed, credential-named environment values replaced, scrubbed and bounded, in the session's spool (`<git common dir>/cvc/spool/cursor/<digest>.jsonl`, owner-only), prints `{}` and returns; after a turn's stop it starts `cvc ingest cursor --hook` again detached, and at the session's end it ingests itself, within 4 seconds, because grok ends its hooks' processes when it exits. A failure is the hook's error (exit status 1, one line on stderr), never status 2. See `Design.md` section 10.5.4 and [Privacy.md](../Privacy.md#cursor-grok-build).

## Agent harness capture (Claude Code)

Claude Code writes every session to a local JSONL transcript and runs documented lifecycle hooks. CVC turns that into deterministic capture: the hooks call `cvc`, which reads the transcript incrementally and records each completed assistant response as a private thought, with no cooperation needed from the model. This is first-party local capture; it is unrelated to sync ingestion (`cvc pull`), which imports another machine's already-shared projection.

Two routes put the hooks in place, and both run the same `cvc ingest claude-code --hook`: the per-checkout install below, and a Claude Code plugin (unrelated to the VS Code extension in `cvc-plugin/`) from this repository's Claude Code plugin marketplace, described under "Claude Code plugin" below.

```bash
cvc harness install claude-code
cvc harness uninstall claude-code
```

`install` writes `PostToolUse`, `Stop`, and `SessionEnd` hook entries into this checkout's `.claude/settings.local.json`, using the absolute path of the running `cvc` binary (override with `--binary <absolute path>`), and ensures that file is excluded from Git through the repository's `info/exclude`, adding the entry whenever it is missing, whatever else already ignores the file (such as a `.gitignore` rule or your global excludes file), so the file stays excluded even when those change: a machine-specific path must never be committed. A `.gitignore` rule in the checkout takes precedence over `info/exclude`; when one stops Git ignoring the file, `install` warns (see "Hooks in new worktrees" below). The recorded path is the binary the hooks run, so it should be one that an upgrade replaces in place. The installer scripts and the npm launcher both publish to `~/.cvc/bin`, and `install` steers there: when the running `cvc` is a copy in the launcher's versioned cache (`~/.cvc/mcp-cache/v<version>-<arch>-<os>/`) and `~/.cvc/bin/cvc` exists and reports a version at least as new as the running `cvc`, it records `~/.cvc/bin/cvc` instead and says so. If that file does not exist, reports an older version, or reports none, it keeps the cache path and warns on stderr, because the hooks would then keep running that release after an upgrade; run `install` again once the launcher has published this release to `~/.cvc/bin`. `--binary` overrides all of this. Upgrading from v0.7.0: run `cvc privacy acknowledge-capture` once more (v0.7.0 recorded the acknowledgement without the checkout and user it is now bound to; see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)), then `cvc harness install claude-code` once more in the checkout. It rewrites hooks that v0.7.0 recorded through the launcher (the cache path) to `~/.cvc/bin/cvc`, and it turns on the new-worktree behavior described below; one run does both. It requires an initialized repository and the capture acknowledgement described below, and refuses to install hooks that would only report `consent-required`. Claude Code picks the entries up when it next reloads its settings; if a running session does not, start a new session.

### Hooks in new worktrees

The settings file is per checkout, but the install is per repository. Besides this checkout's entries, `install` does two things so that worktrees created later get the same hooks:

- It writes a record of the binary to `$(git rev-parse --git-common-dir)/cvc/harness/claude-code.path`: one absolute path and a newline, the same binary the entries run. Every worktree shares it. It is written atomically with mode `0600`. `install` will not write through a symlink, and fails its record step (with a warning, leaving the rest of the install in place) if the `harness` directory already exists and is owned by someone else or writable by group or others. The Git hook starts nothing from a record that is a symlink, or that sits in a symlinked `harness` directory, and says so on one line. `cvc hook post-checkout` also installs nothing from a record owned by someone else or, on Unix, writable by group or others. Those owner and mode checks govern what is written into settings, not which program the Git hook starts: the shell block cannot check them portably and starts the recorded binary first. The trust boundary is write access to the common Git directory, which also lets anyone edit `hooks/post-checkout` itself.
- It adds CVC's block to Git's `post-checkout` hook, creating the file if needed, and says so when it does. It never recreates any other hook you removed. `cvc init` installs the same block; with no record it does nothing. The block is wrapped in `# CVC Hook: post-checkout begin (v5)` and `# CVC Hook: post-checkout end` lines. Version 4 also follows OpenCode's record (`opencode.path`), and checks a checkout's OpenCode plugin after a branch switch, as for Codex's hooks file. Running `install` or `init` again leaves a current block alone and replaces an older version in place, with your own content above and below untouched; it never adds a second copy.

`install` refuses a `--binary` that is not an absolute path to an executable file, and records nothing then. It also refuses, exits 1 and changes nothing in a checkout whose `.claude/settings.local.json` Git tracks, or whose `.claude` is a symlink or a file. Where a `.gitignore` rule in the checkout overrides the `info/exclude` entry, so that Git does not ignore `.claude/settings.local.json`, `install` still installs the hooks, and prints `warning: Git does not ignore .claude/settings.local.json in this checkout: a .gitignore rule overrides the entry CVC added to .git/info/exclude. The file holds a machine-specific path; do not commit it, or fix the rule.` to stderr.

When Git creates a worktree with a checkout, the hook reads the record and runs the binary it names. It never looks `cvc` up on `PATH` or in `~/.cvc/bin`. That run (`cvc hook post-checkout`) installs the same entries into the new worktree and prints `CVC: installed the Claude Code capture hooks in this worktree (.claude/settings.local.json)`.

- It acts for `git worktree add`, which is what Claude Code's worktree option and the desktop app's worktree box run. A `--no-checkout` worktree gets nothing, because Git skips the hook.
- It acts only in a linked worktree, never in the main worktree (where you normally run `install`).
- Ordinary `git checkout` and `git switch` runs start nothing, except a branch switch in a checkout that has a `.codex/hooks.json`, which starts the Codex record's binary to check that file against the new branch's ignore rules.
- Git takes its own exit status for `git worktree add`, `git checkout` and `git switch` from the hook. The block always succeeds and keeps the status of any hook of yours it was appended to.
- It only ever creates `.claude/settings.local.json` in the new worktree; it never merges into one. If the file already exists there, for any reason, it installs nothing and says so. To add the hooks to such a worktree, run `cvc harness install claude-code` inside it.

It installs nothing, and prints one line to stderr, when:

- the recorded binary is gone or not an executable file (`CVC: Claude Code hooks not installed in this worktree: <binary> does not exist; run "cvc harness install claude-code" here`);
- the record exists but is unusable: a symlink, in a symlinked `harness` directory, unreadable, empty, more than one line, or not an absolute path (a Windows drive-relative or UNC path counts, and on Linux and macOS any drive-letter path) (`CVC: Claude Code hooks not installed in this worktree: the harness record <record path> is unusable; run "cvc harness install claude-code" here`). A path holding a control character is shown as `(a path with control characters)`. Only a missing record is silent, because then the harness was never installed;
- the capture acknowledgement is not granted (``CVC: Claude Code hooks not installed in this worktree: local capture is not acknowledged for this repository``), or the one on record was given for another checkout or user, or by an older cvc (``CVC: Claude Code hooks not installed in this worktree: capture was acknowledged for another checkout or user, or by an older cvc; run `cvc privacy acknowledge-capture` here``);
- Git tracks `.claude/settings.local.json` in that checkout. CVC writes a machine-specific path there and will not edit a tracked file; untrack it with `git rm --cached .claude/settings.local.json`. Other tracked `.claude` files, such as `settings.json` or `agents/`, do not matter;
- Git would not ignore `.claude/settings.local.json` in that worktree (CVC asks Git itself, with `git check-ignore`): a `.gitignore` rule there, such as the negation `!/.claude/settings.local.json`, takes precedence over the `info/exclude` entry CVC adds. CVC still adds its entry, but creates nothing, not even the `.claude` directory (``CVC: Claude Code hooks not installed in this worktree: `.claude/settings.local.json` would not be ignored by Git in this worktree: a `.gitignore` rule overrides the entry CVC adds to `.git/info/exclude`; CVC writes a machine-specific path there and will not create a file that a commit could carry (fix the rule, then run `cvc harness install claude-code` here)``);
- Git cannot be asked whether it ignores `.claude/settings.local.json` in that worktree, for example when `git` cannot be run from the hook or Git gives no answer (``CVC: Claude Code hooks not installed in this worktree: could not ask Git whether `.claude/settings.local.json` is ignored in this worktree; CVC writes a machine-specific path there and creates nothing it cannot confirm Git ignores (run `cvc harness install claude-code` here)``);
- `.claude/settings.local.json` already exists in that worktree (``CVC: Claude Code hooks not installed in this worktree: `.claude/settings.local.json` already exists in this worktree; CVC only creates it in a new worktree (run `cvc harness install claude-code` here to add the hooks)``);
- `.claude` in that worktree is a symlink or a file (a branch can commit one). CVC never follows it, and says so.

When the running `cvc` is the launcher's versioned cache copy and no stable `~/.cvc/bin/cvc` can take its place, `install` updates this checkout but does not write the record. Every worktree created from it would inherit a path that goes stale on upgrade. What it prints depends on whether an earlier install left a usable record. With one, new worktrees keep getting hooks that run the earlier binary: ``New worktrees keep getting hooks that run <recorded binary> (recorded earlier); this install was not recorded because it ran from the launcher's versioned cache.`` Without one: ``New worktrees will not get these hooks until you run `cvc harness install claude-code` again with a current cvc in ~/.cvc/bin.`` `--binary` overrides this and is recorded as given. A repository with no record gets no settings file in new worktrees.

Limits:

- Worktrees that already exist are not touched. `install` lists the ones without the hooks (up to ten, then a count), so you can run it in each once.
- A new worktree captures under its own checked-out `.thoughtignore`. A policy that was never committed does not carry over from the checkout you installed in.
- A switch away from an unborn (orphan) branch reaches the hook with the same arguments as a new worktree, so the shell block starts the recorded binary then too. In the main worktree the binary does nothing. Inside a linked worktree that has no settings file it installs the hooks there too, when a record exists; one that already has a settings file gets the "already exists" line and is left alone.
- A hook of yours that is not a shell script (Python, Perl, a compiled program) is left untouched, for every managed hook, and new worktrees are not followed until you make the call yourself. `harness install` knows the binary and prints ``warning: <path> is not a shell script; CVC did not modify it. Call `'<abs binary>' hook post-checkout "$@"` from it yourself (ignore its exit status) to enable Claude Code capture hooks in new worktrees.`` using the absolute path it recorded, and then prints `This install is per checkout: run it again in each linked worktree you use.` Use that absolute path, not a bare `cvc`, which depends on `PATH` and may be a stale release; in a Python hook, run it with `subprocess` and the hook's own arguments (`sys.argv[1:]`) and ignore the result. `cvc init` has no record to take the path from and prints the same warning with `cvc hook post-checkout "$@"` and a pointer to this section.
- A clone runs a `post-checkout` hook only if one is templated into it (`init.templateDir`). CVC does not do that, and a clone has no record to follow.

`uninstall` removes this checkout's entries and clears the record, so new worktrees stop getting the hooks (`New worktrees will no longer get the Claude Code hooks.`). It does not withdraw the capture acknowledgement. Other worktrees keep their own entries and keep capturing until you run `uninstall` in each. It lists every one that still carries them, with no cap, and says so for any worktree it could not check, any it could not list, and a main worktree it could not locate. Hooks that remain without an acknowledgement fail with `consent-required` and record nothing. The `post-checkout` Git hook stays; with no record it starts no `cvc`.

### Claude Code plugin

This repository is also a Claude Code plugin marketplace named `kronkel` (`.claude-plugin/marketplace.json`) with one Claude Code plugin, `cvc`, whose files are in `plugins/claude-code/`. The marketplace entry pins the plugin to the CVC release tag it names (`ref`, for example `v0.7.1`). The plugin's files come only from the release tag. The catalog entry that names that tag is read from `main`, and CI requires it to name this repository, this path and the tag of the current version, with no other fields. Installing it puts the capture hooks in place for every Claude Code session you start, without running `cvc harness install claude-code` in each checkout or worktree. Inside Claude Code:

```text
/plugin marketplace add meirka8/volute
/plugin install cvc@kronkel
```

The shell equivalents are `claude plugin marketplace add meirka8/volute` and `claude plugin install cvc@kronkel`. The marketplace used to be named `volute` (`cvc@volute`). That name is deprecated and kept for one release only; to switch, run `/plugin uninstall cvc@volute` and `/plugin marketplace remove volute` first, then the two commands above, and do not keep both installed (the hooks would run twice). The default install scope is user, so the hooks run in every Claude Code session you start, in every project and every worktree: in the terminal, the desktop app's Code tab and the IDE extensions, but, per Claude Code's documentation, not in cloud sessions. A session is recorded in the repository it was started in (see "Ingestion" below). Start a new session after installing.

Requirements:

- The `cvc` CLI, 0.7.1 or later, in an absolute directory on the `PATH` Claude Code sees. The installer scripts and the npm launcher put `cvc` in `~/.cvc/bin`. The desktop app and IDE-launched sessions inherit their environment from how they were started, which can differ from your terminal's. The plugin's hooks look for `cvc` only in absolute directories on that `PATH`. Relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them. Absolute directories on your `PATH` are trusted, including ones your tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`.
- If you installed CVC with npm: the packages `@kronkel/cvc` (the name for CLI users) and `@kronkel/cvc-mcp` both provide `cvc`, `cvc-mcp` and `cvc-lsp`, and the `cvc` they put on `PATH` is a Node launcher. Each time it runs, it checks `~/.cvc/bin/cvc --version`. If that build is older than the package, it downloads the matching release, verifies it, caches it under `~/.cvc/mcp-cache/` and publishes it to `~/.cvc/bin` (never downgrading). Then it runs the binary. For the plugin, put `~/.cvc/bin` on Claude Code's `PATH` ahead of npm's global bin directory, and run `cvc --version` once after each npm install or upgrade. Otherwise every hook event starts the Node launcher first, which adds latency in every project, and the first event after an install or upgrade may download a release (network access and writes under `~/.cvc`) within the hook's 30 second budget.
- In each repository you want captured, `cvc init` and `cvc privacy acknowledge-capture`, exactly as for the per-checkout install. The plugin's hooks never run the acknowledgement, share or publish commands, and installing it changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](../Privacy.md)). In a repository where capture was already acknowledged (for the VS Code extension or a per-checkout install), the plugin starts recording Claude Code sessions from the next session, with no new prompt. An acknowledgement that came with a copy of the repository does not count (see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)).

`PostToolUse`, `Stop` and `SessionEnd` each run `cvc ingest claude-code --hook` with a 30 second timeout: the same three events and the same command that `cvc harness install claude-code` writes. The plugin runs that command through a small shell wrapper, `/bin/sh "${CLAUDE_PLUGIN_ROOT}/scripts/run-cvc.sh" ingest claude-code --hook` (the script is `plugins/claude-code/scripts/run-cvc.sh`), followed by the guard `; s=$?; [ "$s" -ne 2 ] || s=1; exit "$s"`, which turns exit status 2 into 1, because Claude Code treats 2 as blocking. The wrapper finds `cvc` only in absolute directories on the `PATH` Claude Code runs hooks with. Relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them. Absolute directories on your `PATH` are trusted, including ones your tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`. Because `/bin/sh` is an absolute path, a project cannot supply the shell either. The per-checkout entries record an absolute path instead.

A `SessionStart` hook, on startup and on resume, runs a check: `/bin/sh "${CLAUDE_PLUGIN_ROOT}/scripts/check-cvc.sh"` (the script is `plugins/claude-code/scripts/check-cvc.sh`). It is designed not to block the session (it always exits 0). It shows you one line, as a message to you that, per Claude Code's documentation, is not added to Claude's context, in four cases. If `cvc` is not on the `PATH`:

```text
CVC: the cvc command is not on the PATH Claude Code runs hooks with, so the cvc plugin cannot capture this session. Install CVC (https://github.com/meirka8/volute#install-a-release) or add its directory (by default ~/.cvc/bin) to that PATH, then start a new session.
```

That one message is not the only sign. While `cvc` is missing from that `PATH`, every `PostToolUse`, `Stop` and `SessionEnd` event also shows a non-blocking hook error, in every project: `cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)`. Fix the `PATH`, or disable the plugin with `/plugin disable cvc@volute`.

If the only `cvc` on the `PATH` is in a relative entry, which the plugin does not use:

```text
CVC: the only cvc on the PATH Claude Code runs hooks with is in a relative PATH entry, which the cvc plugin does not use, so it cannot capture this session. Put cvc in an absolute directory on that PATH (by default ~/.cvc/bin), then start a new session.
```

The hook error above appears in that case too, until `cvc` is in an absolute directory or the plugin is disabled.

If a `cvc` is found on the `PATH` but cannot be run:

```text
CVC: the cvc found on the PATH Claude Code runs hooks with could not be run (for example an npm-installed cvc whose node is not on that PATH), so the cvc plugin cannot capture this session. Check that cvc --version works with that PATH, then start a new session.
```

And if the `cvc` on the `PATH` is older than the plugin needs:

```text
CVC: the cvc on PATH is older than the cvc plugin needs (0.7.1 or later), so its hooks report errors in projects without CVC. Upgrade CVC (https://github.com/meirka8/volute#install-a-release), then start a new session.
```

The check tests for the behavior the hooks depend on rather than comparing version numbers. It pipes a payload whose working directory and project directory do not exist into `cvc ingest claude-code --hook`: 0.7.1 and later exit 0 silently there, and an older `cvc` rejects the input, which names no session or transcript, so it records nothing either. In every other case the check prints nothing.

Which route to choose:

- **Claude Code plugin**: you use Claude Code across many repositories or worktrees (desktop worktree sessions included) and want one install per machine, with updates through `/plugin`. It requires `cvc` in an absolute directory on the `PATH` Claude Code sees.
- **`cvc harness install claude-code`**: you want capture confined to specific checkouts; you cannot or do not want to put `cvc` in an absolute directory on that `PATH`, because the entries it writes pin an absolute binary path; or your organization restricts Claude Code plugins and marketplaces.

Installing both is supported. Per Claude Code's documentation, Claude Code runs a plugin's hooks alongside the hooks in settings files, in parallel and without de-duplicating them. So in a checkout whose `.claude/settings.local.json` carries CVC's entries, both hooks run for each event. CVC serializes ingestion of a session with a per-session lock in the repository's CVC directory. The second run finds nothing new, because ids are deterministic and the cursor has advanced. Ingestion is idempotent: thought ids are derived from the session and response, so a second run over the same event adds no duplicate thoughts. The cost is one more short `cvc` process per event.

Per Claude Code's documentation, Claude Code does not auto-update third-party (non-Anthropic) marketplaces by default. Update with `/plugin marketplace update kronkel` (or turn on auto-update for the marketplace yourself); the marketplace pins the plugin to the CVC release tag, so you receive plugin changes with each CVC release. Stop with `/plugin disable cvc@kronkel` or `/plugin uninstall cvc@kronkel` (`cvc@volute` for an install from the old marketplace). Neither withdraws the capture acknowledgement, and the `cvc privacy` controls described below apply to what was already captured.

Windows is untested for the Claude Code path (public issue [#97](https://github.com/meirka8/volute/issues/97)). The plugin's hooks are all POSIX `sh` scripts, which Claude Code runs through Git Bash on Windows. Without Git Bash (Claude Code's PowerShell fallback), the hooks report non-blocking errors and nothing is captured.

### Ingestion

Each hook runs `cvc ingest claude-code --hook`, which reads Claude Code's JSON payload from stdin, finds the session's repository (see below), and ingests the transcript from the session's stored cursor, in batches (see [Batches and the backlog](#batches-and-the-backlog)). Claude Code's hook mode is the general hook-mode shell that every agent will share: it reads stdin and the environment first, and decides in a fixed order what to do next, as the sections below and [Privacy.md](../Privacy.md) describe.

A session is recorded in the repository it was started in: the repository that contains Claude Code's project directory (`CLAUDE_PROJECT_DIR`, which Claude Code gives every hook); any of its worktrees counts, and so does any subdirectory. The session is recorded there in full, including work it does in other directories (`/add-dir` folders, other repositories it moves into) and its end, wherever its working directory is by then. The hook's working directory only decides which of that repository's worktrees a response is attributed to. A session started outside an initialized repository (in a parent folder, or in another project) is not recorded, even when it later works inside one. Another repository that a session visits receives nothing. If Claude Code provides no `CLAUDE_PROJECT_DIR` (older Claude Code versions, or a manual run), the hook's working directory decides; if it is set but empty, nothing is recorded. This is the same scope the per-checkout install has, since Claude Code loads a checkout's settings only for sessions started there. Open Claude Code in the repository, or one of its worktrees, rather than in a folder above it.

Hook runs are silent on success. They are also silent when the session was not started in a CVC-initialized repository: Claude Code's project directory is not in a Git repository, is in a repository where `cvc init` was never run, is in a bare repository, no longer exists, or is in a repository owned by another user (Git itself refuses those). There `cvc ingest claude-code --hook` exits 0 and prints nothing, which keeps a user-scoped Claude Code plugin quiet in unrelated projects. Each hook event in such a session still starts a short `cvc` process. Claude Code passes it the hook's JSON input on stdin; for `PostToolUse` that input includes the tool's arguments and output, which can contain file contents and command output from that project. `cvc` reads up to 1 MiB of it into memory to find the working directory, then checks whether the session was started in a CVC-initialized repository. When it was not, it exits 0 and prints nothing: it reads no transcript, opens no CVC database, writes no file and uses no network, and the input is discarded when it exits. A `.git` entry that Git cannot open (for example a dangling gitfile) still reports an error that names the path, without blocking the session. An initialized repository without the capture acknowledgement still fails visibly with `consent-required: …`, a message that ends "…(or stop the hooks: `/plugin disable cvc@volute` for the Claude Code plugin, `cvc harness uninstall claude-code` for this checkout's hooks)". When the acknowledgement on record was given for another checkout or user, or by an older cvc, the message says so (see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)). Other failures in an initialized repository still surface; the status is never the blocking status 2.

Hook mode also ignores runs by other agents that load Claude Code's hooks: Cursor (by default), the `grok` CLI (Cursor's terminal agent, which runs Claude Code's settings hooks and the hooks of the Claude Code plugins you enabled) and Antigravity's CLI (which can import Claude Code plugins). An input with a top-level key that Claude Code does not send (`cursor_version`, or `conversation_id` without `session_id`; `workspaceRoot`, `sessionId` or `promptId`; `hookEventName`, `toolCall`, `lastUserInput`, `conversationId`, `transcriptPath` or `workspacePaths`), or a run grok's hook runner started (`GROK_HOOK_EVENT` or `GROK_HOOK_NAME` set), exits 0 silently before any repository is looked for. Otherwise the hook reads the transcript up to its first complete line, at most 1 MiB, in memory, discarded on exit, before it opens the CVC database, and only a first line in another agent's format (Cursor's, Antigravity's steps, Codex's rollout) counts as foreign; anything else goes on to the parser, so a Claude Code transcript of an unsupported version, or a damaged one, still fails visibly. A foreign first line is passed over silently only when `CURSOR_VERSION` is set or the transcript's file name does not name the payload's `session_id` (Claude Code names its transcripts `<session_id>.jsonl`); otherwise the hook fails visibly with `not a Claude Code transcript`. `CURSOR_VERSION` in the environment does not silence a well-formed Claude Code run, such as one in Cursor's integrated terminal, which may inherit it (not verified); besides a foreign first line, it only silences an input that is over 1 MiB, unreadable or not the JSON Claude Code sends, an input without `session_id` or `transcript_path`, and a transcript with no complete line yet. Manual mode (`--transcript`) refuses another agent's transcript (`not a Claude Code transcript`, exit 1) or a file that is not a regular file, before the CVC database is opened, and records nothing.

Hooks from the plugin and from a per-checkout install can both run for the same event, in parallel. CVC serializes ingestion of a session with a per-session lock in the repository's CVC directory, so the second run finds nothing new: ids are deterministic and the cursor has advanced. If a lock wait times out in hook mode, that run exits quietly and the next event catches up. On a filesystem that cannot take the per-session lock (some network filesystems), CVC proceeds without it, since ingestion is idempotent.

A hook run has the hook's 30 second budget: it commits the transcript in batches and stops before the budget runs out, and the next event continues from its cursor. A very large transcript, roughly tens of megabytes on first ingestion (for example when you resume an old, long session after installing the plugin), therefore takes several events. If the session ends before they have read it all, `cvc harness status claude-code` lists it; record the rest with `cvc ingest claude-code --transcript <file>`.

A transcript this version does not understand (another major version, or an entry whose shape is unknown) fails loudly with a non-zero status that Claude Code shows in the session without blocking it; CVC never returns the blocking status, and a failed run writes nothing. A content block whose type is merely unfamiliar, which Claude Code adds within a major version (its `fallback` model-switch marker, for example), does not fail the session: the block is kept as a bracketed placeholder naming its type, never its content, and `cvc ingest claude-code` reports how many such blocks it kept and their types. `PostToolUse` keeps ingestion near-real-time so a commit made mid-session can still link the reasoning that preceded it; `Stop` and `SessionEnd` close the final response of a turn or session. When a response runs `git commit`, ingest reads the commit's hash from the command's recorded output in four exact shapes: git's own `[branch sha]` summary line, the `CVC: Linked … to commit <sha>.` line the post-commit hook prints into the same output (which is how a quiet `git commit -q` still names its commit), a hash at the start of a line as `git log --oneline` or `git rev-parse --short HEAD` print, and a full 40-character hash. Every candidate must resolve to a commit in this repository whose time is consistent with the response, so output that merely mentions older commits links nothing. The verified commit then links that response and the reasoning before it directly, since the time-window linker cannot reach a response written before its commit existed. Subagent (Agent tool) transcripts stored beside the session are ingested in the same pass, each as its own conversation named `<session>:agent-<id>`; subagent hook invocations themselves are ignored because the parent session's hooks cover them. A session and its subagents share one rescue, because a subagent seldom commits itself and the session usually commits what a subagent wrote: a commit that the session or any of its subagents created links the still-floating responses of all of them in the same worktree, up to that commit and after the previous one. That is exact evidence within one Claude Code session, not a timing guess, and it only ever considers this session's own transcripts, so another session's or another worktree's thoughts are never linked. A subagent still running when the session commits has its earlier responses linked to that commit. If a subagent transcript fails, the error is shown on that run and on every later event until it is fixed, and the family's commit rescue waits meanwhile: it runs only once the whole family has been read, so that a commit in what is left unread is not passed over.

Record a finished session, or one that ran before the hooks were installed, explicitly:

```bash
cvc ingest claude-code --transcript ~/.claude/projects/<workspace>/<session>.jsonl
```

A session captured by an earlier version shows `linked 0` for its subagents in `cvc conversations`, and so can one whose subagent transcripts were recorded in a later run than the one that read its commit (a backfill, say). The rescue only looks at the part of a transcript a run reads, so repair such a session by reading it again from the start:

```bash
cvc ingest claude-code --transcript ~/.claude/projects/<workspace>/<session>.jsonl --rescan
```

`--rescan` ignores the saved cursors of the session and of its subagents and reads every file from byte 0, then derives the commit links again for every commit in them. It records nothing that is already recorded and brings back nothing you deleted, links only responses that have no link yet, and leaves every cursor where a normal run would end, so running it again changes nothing. It needs a source (`--transcript` for Claude Code, which supports no other), cannot be combined with `--hook`, and is never done by the hooks. A hook run does reach most of the links a rescan derives, because it stores the commits each batch reports (see [Batches and the backlog](#batches-and-the-backlog)); run `--rescan` to repair a session that was captured before that.

Ingestion is idempotent: every assistant response has a deterministic id within its session, so re-running never duplicates or replaces a thought, and never disturbs commit links it has already earned. One thought is recorded per assistant response: the prompt or tool results it reacted to become the prompt, its exposed thinking becomes `model_cot`, its text becomes the response, and its tool calls become tool executions carrying the status of their results. Paths the session read or edited inside the worktree become file context, subject to `.thoughtignore` `path:` rules; tool output is rendered into the following thought's prompt with bounded size. The conversation id is the Claude Code session id, so `cvc conversations` and `cvc share` work on it directly, and its title follows Claude Code's own: a title you set yourself outranks the generated one, and the first prompt stands in until either exists. Captures follow the usual boundaries: private by default, scrubbed on the way in, shared only per conversation and destination (a session's thoughts include the prompts it gave its agents and the results they returned, so sharing a session shares those, while each agent's own conversation is shared separately), and attributed to the worktree the hook ran in, so parallel checkouts cannot claim each other's thoughts.

## Privacy acknowledgement and destination consent

Inspect the local status for the selected remote (or the default remote):

```bash
cvc privacy status --remote origin
```

Passive collection (VS Code chat-session watching, and `cvc ingest <harness>` for each agent this build can capture, which today is Claude Code, including its hook-driven form) is disabled until the repository owner completes:

```bash
cvc privacy acknowledge-capture
```

This requires an interactive TTY and typing exactly `I UNDERSTAND LOCAL CAPTURE <nonce>`, where `<nonce>` is the five characters the prompt shows after the phrase (see the paragraph on non-interactive input below). The acknowledgement remains local and is never synced. It is per repository, and neither way of installing the Claude Code hooks grants it: `cvc harness install claude-code` refuses to run without it, and the Claude Code plugin's hooks never run the acknowledgement, share or publish commands, and installing it changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](../Privacy.md) and the paragraph on non-interactive input below). Hooks in a repository that has not granted it fail visibly with `consent-required` and record nothing.

The acknowledgement is bound to the checkout and the user that gave it: with the notice version, it records a SHA-256 hash of the canonical path of the repository's common Git directory together with the user (the numeric user id on Unix, `USERNAME` on Windows), and passive capture runs only where both match. Linked worktrees share the common directory, so one acknowledgement covers all of them. A repository copied together with its `.git` (an archive, `cp -a` or `rsync -a`, a backup restore, a container or VM image) carries the privacy state, but at another path, or for another user, the copy asks again; so does a repository that was moved. Run `cvc privacy acknowledge-capture` in the copy to turn capture on there; the original keeps its own. Until then, `cvc privacy status` prints `capture_acknowledged: false` followed by ``note: capture was acknowledged for another checkout or user, or by an older cvc; run `cvc privacy acknowledge-capture` here``, and the hooks, `cvc ingest claude-code` and `cvc harness install claude-code` refuse with ``consent-required: …; capture was acknowledged for another checkout or user, or by an older cvc; run `cvc privacy acknowledge-capture` here (or stop the hooks: …)``. The binding uses no host name, machine id, device or inode number, so a copy restored at the same path for a user with the same identity (an unchanged disk or container image) still counts as acknowledged. A repository opened at two paths, such as a directory mounted into a container at another path, keeps only the acknowledgement given last.

**What the acknowledgement covers.** Before it asks for the phrase, `cvc privacy acknowledge-capture` prints a notice with one entry for each passive channel this build can capture through, saying what that channel reads and records. The acknowledgement it records lists exactly those channels. In this version:

```text
Once you type the phrase below, CVC records without asking each time, privately, in this repository's local CVC store (inside .git, shared by all its worktrees; git push does not carry it):
  VS Code: the CVC extension reads the GitHub Copilot chat session files that VS Code keeps for this workspace, and records each chat request: your prompt, Copilot's response, the reasoning the chat exposes and the model's name.
  Claude Code: CVC's hooks, and `cvc ingest claude-code`, read the transcript of each Claude Code session started in this repository, with its subagents' transcripts and their .meta.json descriptions, and record each response: prompts, the tool output Claude read (file contents, command output), responses, the reasoning the transcript exposes, tool calls with their arguments, the paths they touched and the session's title. A session is recorded whole, including its work in other folders and repositories.
This acknowledgement covers VS Code and Claude Code, in this repository and all its worktrees, at this location and for this user. It covers no agent that a later version of cvc adds.
Text is scrubbed for likely secrets before it is stored, but scrubbing is defense in depth, not a guarantee: what is stored can still contain secrets and personal data. Nothing is shared until you share it with `cvc share`.
Acknowledging installs nothing, but it turns on what is already installed: the VS Code extension records once it sees the acknowledgement, and Claude Code hooks already in place (the cvc plugin, or `cvc harness install claude-code`) record from their next event.
```

The list is stored as `capture_acknowledged_channels` in `privacy.json`, beside the binding. Its rules:

- An acknowledgement that has no list (recorded by cvc 0.7.2 or earlier, or rewritten since by such a cvc) covers VS Code and Claude Code only, the two channels those versions asked about. Every acknowledgement covers at least those two.
- A channel name this version does not know grants nothing.
- An agent that a later cvc adds is not covered by an earlier acknowledgement. Run `cvc privacy acknowledge-capture` again with a cvc that can capture that agent, and read what its notice says. Until then, that agent's hooks fail with `consent-required: the capture acknowledgement here does not cover <Agent>: …; run `cvc privacy acknowledge-capture` again` and record nothing. Running the command again covers every channel the running cvc can capture through.
- Coverage never moves to another checkout, another user or another repository: it is part of the acknowledgement that the binding above ties to one location and user.
- Installing an agent's hooks stays a separate step, and `cvc harness install <harness>` refuses when the channel is not covered.
- Mixed versions: any cvc 0.7.x command that rewrites the privacy state drops the list, among them the one-time move of consent records that cvc 0.7.1 and 0.7.2 make, from `cvc privacy status`, `cvc conversations` and other commands that read a destination's state, for a push URL with user information. Capture by agents other than VS Code and Claude Code then stops with `consent-required`, which is the safe direction; run `cvc privacy acknowledge-capture` again with the newer cvc.

Once an acknowledgement stands, `cvc privacy status` ends with the coverage, channel by channel:

```text
capture_acknowledged: true
sharing_consented: false
auto_push: false
remote: origin
destination_fingerprint: <64 hexadecimal digits>
capture_covers: VS Code, Claude Code, Codex, OpenCode, Cursor, Antigravity
```

- `capture_covers:` lists the channels the acknowledgement covers here (`none` if it covers none).
- `capture_not_covered:` appears when this build can capture through a channel that the acknowledgement does not cover.
- `capture_unavailable_in_this_cvc:` lists the agents that this build cannot capture at all. They cannot be acknowledged yet.
- For an acknowledgement with no list, a `note:` line says so: ``note: this acknowledgement was recorded without a list of what it covers (by cvc 0.7.2 or earlier, or rewritten by such a cvc since), so it covers VS Code and Claude Code only. An agent added by a later cvc needs `cvc privacy acknowledge-capture` run with that cvc.``

`cvc harness status <harness>` prints the same lines for one agent (see [Capturing agent sessions](#capturing-agent-sessions)).

Upgrading from v0.7.0: v0.7.0 and earlier recorded the acknowledgement without a binding, and it counts as not given. Run `cvc privacy acknowledge-capture` once more in each repository you capture, before `cvc harness install claude-code`, which needs it. Until you do, passive capture stays off there, and Claude Code hooks report the `consent-required` message above.

Before any remote publication, separately acknowledge the *effective push URL* for a remote:

```bash
cvc privacy acknowledge-sharing --remote origin
```

The CLI displays that destination's fingerprint and requires the exact interactive `I AUTHORIZE SHARING <fingerprint> <nonce>` challenge. Consent is tied to the destination fingerprint, a hash of the effective push URL and the CVC ref that is computed over the push URL without any user information embedded in it (the user name and the password or token of `https://user:token@host/owner/repo.git`). Consent therefore covers the same destination whichever credentials the URL carries; changing anything else in the push URL requires a new acknowledgement. An scp-like address (`git@host:owner/repo.git`), a local path and a transport-helper address are hashed as written. For a push URL with user information, the consent, shares and publication state recorded by earlier versions, which hashed the whole URL, are moved to the current fingerprint by the first command that reads or changes that destination's state ([Privacy.md](../Privacy.md) has the details). Sharing consent does not enable auto-push.

Auto-push is off by default and also needs a TTY challenge for that same destination, `I AUTHORIZE AUTO PUSH ON <fingerprint> <nonce>` (or `OFF`):

```bash
cvc privacy set-auto-push on --remote origin
cvc privacy set-auto-push off --remote origin
```

Non-interactive input is rejected for acknowledgements. This is meant to stop scripts, IDEs, and MCP clients from granting capture, sharing, or auto-push consent through piped or queued input. It is a confirmation step, not a security boundary: a program that drives a terminal as you, such as an AI agent with terminal access, can still type a phrase. On Linux and macOS the answer is read from the controlling terminal itself, and anything already queued on it (a paste, type-ahead, or a line left over from a preceding challenge in the same command) is discarded when the prompt appears, so a challenge can only be satisfied by input typed after it was displayed. The prompt also waits until input has been quiet for about 250 ms, which is the short pause you may see before it appears, and if input keeps arriving for about 3 seconds no phrase is asked and the challenge is not confirmed (`input kept arriving at the terminal, so no phrase was asked: acknowledgement challenge did not match`).

A phrase that could be worked out before its prompt appears, because it is made of fixed words, the destination fingerprint and ids (the capture acknowledgement, the sharing and auto-push authorizations, and the phrases of `unshare`, `redact` and `relink observe-range --remote`), ends with `<nonce>`: five characters, capital letters and digits without `0`, `O`, `1` or `I`, drawn at random for that one prompt once input has gone quiet. Every prompt asks for a different one, so neither a phrase prepared in advance nor the answer to an earlier prompt answers it, even if it arrives after the prompt is shown. The share and publish phrases have no nonce: they already carry a token of the exact snapshot, or the id of the commit to be pushed, which only that command knows when it asks. A program that can read the screen can still read the nonce and type it, so the challenge remains a confirmation step. On Windows the prompt reads standard input and cannot discard type-ahead, which can then answer a share or publish phrase, though not a phrase with a nonce.

## Share and publish

Sharing records an exact private conversation snapshot for one destination. Future thoughts stay private unless requested explicitly:

```bash
cvc share <conversation-id> --remote origin
cvc share <conversation-id> --remote origin --future
cvc unshare <conversation-id> --remote origin
```

With `--future`, the thoughts that passive capture records in the conversation later (VS Code chat-session watching and Claude Code transcript ingestion) are marked shared for that remote as they are recorded, without a new phrase. Thoughts recorded through the MCP server's `commit_thought` are not: they are recorded private whatever the conversation's future sharing, and stay private until the conversation is shared again. When the conversation already holds thoughts recorded through MCP, `share --future` says so before its phrase.

Discover conversation ids with `cvc conversations`, or run `cvc share` with no id from a terminal for an interactive picker over the destination's unshared conversations. The picker is TTY-only and feeds the same typed challenge, so non-interactive callers must always name a conversation explicitly; before the challenge, `share` prints the conversation's title, counts, and activity range so the consent is legible.

`share` requires the displayed TTY challenge, which includes the destination fingerprint and snapshot count, and then prints `N thought(s) marked shared; future thoughts are private.` (`shared` with `--future`). With `--future` the phrase starts `I SHARE FUTURE`, so the standing grant over thoughts captured later is part of what you type: the phrase without `FUTURE` does not confirm a future share, and the phrase with it does not confirm a snapshot share. `unshare` makes the whole conversation private again for that remote, or changes nothing: it is refused if any thought of the conversation has been published to that remote, or is pending or of unknown state after an unfinished publish (`cvc privacy reconcile` settles those against the remote). The refusal comes before any phrase is asked, and says why: `Cannot unshare: 1 thought is already published to 'origin', and published thoughts cannot be recalled.`, or after an unfinished publish `Cannot unshare yet: an earlier publish to 'origin' did not finish cleanly. Run: cvc privacy reconcile --remote origin`. Otherwise it asks for the `I UNSHARE <conversation-id> <fingerprint> <nonce>` phrase and prints `N unpublished thought(s) made private.` It cannot recall content already published.

A thought can hold material that is not yours to publish: file contents and web pages the agent read, command output, and model output that your AI provider's terms govern. Publishing copies it to everyone who can read the remote; the repository's license does not cover material you have no right to license. CVC's typed phrases record your choice; they are not consent from anyone whose personal data a thought contains.

A conversation you pulled from a remote can be shared and published to another remote, the same way Git lets you push to one remote what you pulled from another. Consent stays per destination: pulling from one remote authorizes nothing for another, so sharing it asks the usual `I SHARE` phrase, and publishing it asks that destination's publishing authorization and the `I PUBLISH` phrase. Publishing it again copies content that someone else captured, which can hold their prompts, file contents, command output and personal data, so review it first, as the paragraph above says. `cvc share` with no id lists these conversations too: their state reads `[published, not shared here]` for the remote they came from and `[private]` for any other remote, until you share them here. A re-shared conversation keeps its imported id, which names the remote it came from by that remote's fingerprint (a hash of its push URL without user information), so readers of the new remote can see where it came from.

`cvc share <conversation-id> --remote origin --push` publishes the snapshot in the same command. Where auto-push was acknowledged for that destination, the share challenge is the only one: that standing grant already covers publication, exactly as it does for hooks and a bare `cvc push`. Without it, the `I PUBLISH` challenge follows, and declining it leaves the thoughts shared but unpublished.

Publish selected shared content manually:

```bash
cvc push --manual --remote origin
```

Manual publication requires destination sharing consent and a TTY `I PUBLISH <fingerprint> <candidate> <count>` challenge. A bare `cvc push` is treated as an auto-consent-gated path: it will not publish unless auto-push was explicitly enabled for that remote. Hooks use the same destination-specific auto-push gate.

Before the challenge, `push` states what it is about to publish:

```text
Publishing 21 new shared thought(s) to 'origin' (42 shared in total).
Type exactly 'I PUBLISH <fingerprint> a1b2c3d4e5f6 21' to continue:
```

`<candidate>` is the first 12 characters of the commit that will be pushed. `<count>` is the number of shared thoughts (the same thoughts that `cvc conversations` counts) that the destination's current `refs/cvc/main` does not already hold, checked against a fresh fetch just before the prompt. Thoughts it already holds are not counted again: after sharing one more 21-thought conversation, a second push asks for `21`, not `42`. If the remote ref was rewound or recreated, thoughts published earlier are sent and counted again. The total in parentheses counts only what this clone shares with that destination, not everything on the remote, since other clones may have published more; it is for orientation only. The `published` figures in `cvc conversations` count the thoughts this clone shares with a destination that it knows the destination already has.

Everything else the push changes is named on the same line rather than counted in the challenge; the candidate id covers it. Added commit links, tombstones, and derivation records follow the count (`, plus 3 commit link(s) and 1 tombstone(s)`). When tombstones also drop a thought, or records attached to it, from the current `refs/cvc/main` tree, the line names that removal too. That is suppression, not erasure: the ref's earlier commits still hold what was dropped, as can clones and third-party copies (see [Suppress, redact, and local rewrite plans](#suppress-redact-and-local-rewrite-plans)).

A push with no new thoughts says so, as in `Publishing 3 commit link(s) and 1 tombstone(s) to 'origin' (no new shared thoughts; 42 shared in total).`, and its challenge ends in `0`. A push that changes only the ref's format or index says `a format/index update of refs/cvc/main` instead. When nothing differs from the destination, `push` prints `No new shared thoughts to publish to 'origin' (42 shared in total).` and asks for no challenge. Hooks and an acknowledged auto-push print the result line (`Published 21 new shared thought(s) to 'origin' (42 shared in total).`) without a challenge.

If git's URL rewriting rules (`url.<base>.insteadOf` or `url.<base>.pushInsteadOf`) would send a fetch or push to a URL other than the one the remote was acknowledged for (a second rule that matches the already rewritten URL does this), or the remote's URL changed since the command started, the command refuses before connecting: nothing is sent and no rows are left in the unknown state. Remove the chained rule, or acknowledge the remote again once it resolves to the URL you intend.

A destination that declines the ref update, through a protected ref, a server hook, or a race lost after the advertisement, fails the push with the server's reason, publishes nothing, and leaves the affected rows in the unknown state until a reconciliation confirms what the destination holds. Reconcile ambiguous transport results before changing publication choices:

```bash
cvc privacy reconcile --remote origin
```

`pull` fetches the CVC ref and imports it into the local cache; receiving content from a remote does not grant local sharing intent for another destination.

### Browse and share interactively

Run `cvc conversations` in a terminal to open an interactive view of your captured conversations, most recent first, with their share and publication state for one remote at a time. Press `?` for help and `q` to quit. The view hides conversations that have no thoughts.

It opens only when standard input and output are both terminals, `TERM` names a terminal that can redraw (not `dumb` or empty, and on Linux and macOS not unset), and the window is at least 60 columns by 12 rows. In a smaller window, or one whose size cannot be read, `cvc conversations` prints the plain listing with one line saying why. `--plain`, a pipe, or no terminal prints the plain listing too. With nothing to list it says so, with a hint for the next step, instead of opening the view; for Claude Code capture the hint names both routes, the Claude Code plugin and `cvc harness install claude-code`.

When the view opens, and again after each share, unshare, publish or authorization, it waits until the terminal's input has been quiet for about 300 ms and discards whatever arrives meanwhile, so nothing typed or pasted before the screen appeared, or sent during the wait, acts in it. If input keeps arriving for about 3 seconds, the view closes without acting (`input kept arriving at the terminal, so the view was closed without acting on any of it`). When a phrase prompt cannot be asked for the same reason, the view says so instead, for example `Not shared: input kept arriving at the terminal, so no phrase was asked. Nothing was changed.` (likewise `Not unshared`, `Not published` and `Not authorized`).

**The screen.** The header shows the selected remote with a shortened location (user information, query and fragment removed), for example `github.com/acme/repo`, and the first 12 characters of its destination fingerprint; `publishing: authorized in this clone` (shortened to `publishing: authorized` on a narrow terminal), `publishing: not authorized yet`, or `publishing: unknown` when CVC's privacy state cannot be read, which turns sharing and publishing in the view off; the auto-push state, shown loudly when it is on; and `N shared thoughts waiting to publish`. These figures come from this clone's own records, and a publish fetches the remote first, so the count you are asked to confirm can differ. Each row shows when the conversation was last active (the column is headed `when (UTC)`), its thought and linked counts, its title, the agent that recorded it (the `recorded by` column, with `backlog` after it for a session a hook run left unread to the end; on a narrow terminal the column goes after `linked` and before the year, and the strip and the details still name the agent), and a state label. Subagent conversations nest under their session, collapsed behind a badge such as `+2 agents · 1 waiting`. Sharing a session does not share an agent's own conversation, which is shared separately. But the session's own thoughts include the prompt it gave each agent and the result each returned (tool arguments and tool results are captured), and those are shared with the session. Conversations pulled from a remote are dim and read-only in the view; re-share one with `cvc share <conversation-id> --remote <name>`.

| Key | Action |
| --- | --- |
| `↑` `↓`, `j` `k` | Move the selection |
| `PgUp` `PgDn`, `Home` `End` | Move a page, or to the first or last row |
| `→` or `l` | Show a session's subagents |
| `←` or `h` | Hide them; on a subagent, select its session |
| `Enter` | Open details for the selected conversation |
| `s` | Share the selected conversation |
| `u` | Unshare it |
| `p` | Publish shared thoughts to the selected remote |
| `r` | Choose another remote |
| `?` | Help |
| `q` | Quit from the list; in an overlay or the remote list, close it |
| `Esc` | Close a bar, an overlay or the remote list |

Letters are case-insensitive, so Shift and Caps Lock change nothing. Sharing with future thoughts is a choice made in the share bar rather than a separate key, and the phrase you then type says which you chose: it starts `I SHARE FUTURE` instead of `I SHARE`, as with `--future`. A key that cannot act right now is dimmed in the bottom bar, and pressing it says why.

| State | Meaning |
| --- | --- |
| `○ private` | This clone shares nothing in the conversation for the selected remote, and has no record of the remote holding any of it. |
| `◐ shared · N waiting` | Shared here; N shared thoughts are not yet published. |
| `◐ shared · future only` | Future sharing is on, but nothing in the conversation is shared yet and the remote holds nothing of it. |
| `● published` | Every shared thought is published. |
| `● published · N private` | Published, and N thoughts are not shared and the remote holds none of them (for example thoughts added after the share). The same `· N private` tail can follow `◐ shared`. |
| `● published · not shared here` | This clone's records show the remote holds it, but this clone has no share for it (for example after re-ingesting a transcript). |
| `? unconfirmed · not shared here` | This clone has no share for it, and its records for the remote show only an unfinished publish (pending or unknown), with nothing published. `cvc privacy reconcile` settles it. |
| `imported` | Pulled from a remote; read-only in the view (re-share one with `cvc share <conversation-id> --remote <name>`). |
| `· N not shared here` | When something is shared, a tail after `◐ shared` or `● published`: N thoughts that this clone has not shared but that the remote holds, by this clone's records. |
| `+future` | Added after another label, except `◐ shared · future only`, which already says it: thoughts that passive capture (VS Code, Claude Code) records later are shared as they are captured, without a new phrase. Thoughts recorded through MCP stay private. |

Every label describes this clone's own records for that remote, not a live check of the remote; `private` means private as far as this clone knows. On the Linux console (`TERM=linux`) or in a locale that is not UTF-8, the glyphs are replaced by ASCII stand-ins and the words stay the same; `NO_COLOR` is honored.

**Share, unshare and publish: a bar, then the phrase.** `s`, `u` and `p` do not act on their own. Each opens a short bar at the bottom of the screen that says what will happen next; nothing has happened yet, and `Esc` cancels. In the share bar, `Enter` means "this snapshot only" (the thoughts recorded so far) and `f` means "also future thoughts": thoughts that passive capture (VS Code, Claude Code) records later are marked shared as they are captured, without a new phrase, and reach the remote at the next publish. Thoughts recorded through MCP are not included; they stay private until the conversation is shared again. Where auto-push is on for that remote, every `git push` to that remote publishes them. Re-sharing a conversation whose future sharing is on, with `Enter`, turns future sharing off; the bar says so. `u` is refused, with the reason on screen, when any thought of the conversation has been published to the selected remote or is pending or unknown after an unfinished publish, because unsharing cannot recall content the remote may already hold. Otherwise every shared thought of the conversation becomes private again for that remote, and later thoughts stay private.

In a bar, `Enter` or `f` only continues to the phrase; it is never consent. The view then leaves the full-screen display and prints a short banner on the normal screen (the remote and its fingerprint, what the action will do, and that an empty line and Enter cancels), followed by the same typed phrase that the matching command asks for and whatever summary that command prints. It returns to the list afterwards:

| Key | Same as | Typed phrase |
| --- | --- | --- |
| `s` | `cvc share` | `I SHARE <conversation-id> <fingerprint> <count> <token>`; after `f`, `I SHARE FUTURE <conversation-id> <fingerprint> <count> <token>` |
| `u` | `cvc unshare` | `I UNSHARE <conversation-id> <fingerprint> <nonce>` |
| `p` | `cvc push --manual` | `I PUBLISH <fingerprint> <candidate> <count>` |

In the share phrase, `<count>` and `<token>` pin the exact set of thoughts the share covers, and `FUTURE` says that thoughts captured later are shared too; the publish phrase is explained above. `<nonce>` is drawn anew for each prompt (see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)). On Linux and macOS the prompt discards anything typed before it appears, so only text typed after the prompt can answer it. The view does not answer a phrase for you, and no key shares or publishes by itself. Two standing choices act later without a new phrase: `+future` shares new passively captured thoughts as they are captured (not thoughts recorded through MCP), and auto-push (set with `cvc privacy set-auto-push`, never from this view) publishes shared thoughts at every `git push` to that remote. Scrubbing can miss secrets and personal data, and published thoughts cannot be recalled, so review a conversation's content before you share it.

**Authorization.** Publishing needs a one-time authorization for the remote's push URL, compared without any user information it embeds; CVC checks only the URL, not who owns the repository or who can read it. While it is missing, `s` and `p` offer the `cvc privacy acknowledge-sharing` phrase (`I AUTHORIZE SHARING <fingerprint> <nonce>`) instead of the share or publish phrase. Authorizing does not continue into the share or the publish, so press `s` or `p` again afterwards. It never turns on auto-push, which is set with `cvc privacy set-auto-push`, never from this view.

**Remotes.** `r` lists the repository's remotes with each one's location, fingerprint prefix, whether publishing is authorized, and the auto-push state. Choosing a remote changes what the view shows and acts on; it never authorizes anything. Authorization belongs to a push URL, not a remote name: it grants nothing for a different URL, and a remote with the same push URL, user information aside, is already covered. The view starts on `--remote <name>` if you pass it, otherwise on `origin`, and does not remember the choice between runs.

**Windows.** In v0.7.1 the view only browses on Windows: `s`, `u` and `p` are disabled and point to `cvc share`, `cvc unshare` and `cvc push --manual` (and `cvc privacy acknowledge-sharing` to authorize publishing). Those commands still work there, but on Windows their typed phrase cannot yet discard keys typed ahead of the prompt, which is why the view does not start one. The type-ahead protection described under [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent) applies on Linux and macOS only.

**Words.** The view counts thoughts. A thought is one recorded step; for Claude Code, one assistant response. The commands use the same word (`thought(s)` in the output of `cvc share`, `unshare`, `push`, `pull`, `status`, `log` and the post-commit hook), so a count reads the same on the screen and in a command's output.

**Scripts and automation.** Use `cvc conversations --plain` in scripts and in any tool that drives `cvc` through a pseudo-terminal, which looks like a terminal and would otherwise get the view. The view adds no consent path of its own: each phrase is still typed at the prompt, as with the commands.

**In VS Code.** The extension's **Kronkel: Share with Remote in Terminal** command opens this view for you. On Linux and macOS, when `cvc --version` of the `cvc` the extension runs (`volute.cvcCliPath`, then `~/.cvc/bin`, then `PATH`) reports 0.7.1 or later, the command runs `cvc conversations` in a VS Code terminal and asks for nothing first: you choose the conversation and the remote in the view, and each share, unshare and publish still ends in the typed phrase of the matching command, which neither the view nor the extension answers for you. The view needs a terminal panel of at least 60 columns by 12 rows; in a smaller one the plain listing appears with a line saying why, so enlarge the panel and run the command again. On Windows, where the view only browses, and with a `cvc` older than 0.7.1 or one whose version cannot be read, the command keeps its earlier flow: it asks for a conversation id and a remote name in two input boxes and runs `cvc share <conversation-id> --remote <name>` in a terminal. The extension reads the version each time the command runs, so updating `cvc` in place needs no window reload; after installing `cvc` somewhere else, run **Kronkel: Check Setup** so the extension finds it.

## Suppress, redact, and local rewrite plans

To suppress an interaction in local CVC projections only:

```bash
cvc delete-local <interaction-uuid>
```

This creates local suppression; it does not erase Git objects, remote history, or third-party copies.

`redact` requires destination share or publication authority. On its first confirmed invocation it creates a **pending destination tombstone**, suppresses the local projection, and tells you the exact next command:

```bash
cvc push --manual --remote <name>
```

That manual, destination-consented push projects the tombstone. Fetching on a later `redact` invocation must observe that tombstone in the v5 baseline before the command can build a protected hard-redaction plan:

```bash
cvc redact <interaction-uuid> --remote origin --rewrite-plan ./redaction-plan.json
cvc redact-verify-plan ./redaction-plan.json --remote origin
cvc redact <interaction-uuid> --remote origin --rewrite-plan ./redaction-plan.json --apply-local
```

The plan file is written with mode `0600` on Unix. `redact-verify-plan` only checks that the remote tip remains current. `--apply-local` changes **only local** `refs/cvc/main`; neither plan command pushes or force-pushes. `cvc delete-local` creates local suppression only and never propagates. A tombstone is suppression, not physical erasure, and a current-ref replacement is not guaranteed deletion.

Redaction plans created today use v2 identity and are portable only between linked
worktrees that share the same common Git directory. Historical v1 plans remain
bound to their original worktree. Neither form implies portability to arbitrary clones.
Verification accepts only regular, non-symlink plan files up to 64 KiB and rejects
unknown, duplicate, or mismatched format/version fields before contacting a remote.

The local SQLite cache enables `secure_delete` and, after deletion, attempts a truncating WAL checkpoint and `VACUUM` compaction. This is best effort only: residual filesystem blocks, SSD wear leveling, snapshots, failed-operation WAL remnants, backups, and Git objects may still retain data.

If credentials may have been exposed, rotate them first. Git-host support/removal is best effort; clones, forks, reflogs, caches, backups, and host object retention may retain content. Remote hard rewrite is **NOT implemented** pending an atomic force-with-lease design. Do not use blind force-push commands.

## Troubleshooting

- Run `cvc init` in a Git repository before using capture or sync commands.
- Ensure the configured remote permits `refs/cvc/main` publication.
- The Claude Code plugin's `SessionStart` message says the `cvc` command is not on the `PATH` Claude Code runs hooks with. The plugin cannot capture that session, and nothing blocked it. While `cvc` is missing from that `PATH`, every `PostToolUse`, `Stop` and `SessionEnd` event also shows a non-blocking hook error, in every project (`cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)`), so fix the `PATH` or disable the plugin (`/plugin disable cvc@volute`). Install CVC (see the README's [Install a release](../README.md#install-a-release)) or add the directory holding `cvc` (by default `~/.cvc/bin`, where the installer scripts and the npm launcher put it) to that `PATH`, then start a new session. A desktop app or IDE session inherits its environment from how that app was started, which can differ from your terminal's, so `cvc` working in a terminal does not prove it works there. You see this message even in a checkout that has the per-checkout hooks, and it is accurate there: those hooks pin an absolute binary path, so they still capture the session. If you cannot or do not want to change that `PATH`, `cvc harness install claude-code` is the route that does not need it.
- The Claude Code plugin's `SessionStart` message says the only `cvc` on the `PATH` Claude Code runs hooks with is in a relative `PATH` entry, which the plugin does not use. Your `PATH` reaches `cvc` only through an entry such as `.` or `bin`, or through a quoted `~/.cvc/bin` (for example `export PATH="~/.cvc/bin:$PATH"`), which leaves a literal `~` in `PATH`; write it as `$HOME/.cvc/bin`, which the shell expands to an absolute path. The plugin's hooks look for `cvc` only in absolute directories, so a project cannot supply `cvc` through a relative entry. Put `cvc` in an absolute directory on that `PATH` (by default `~/.cvc/bin`) and start a new session. Until then the hook error quoted above appears on every event, in every project, and nothing is captured.
- The Claude Code plugin's `SessionStart` message says the `cvc` found on the `PATH` Claude Code runs hooks with could not be run. The `cvc` the hooks found exists but does not start with that `PATH`. A typical case is an npm-installed `cvc`, which is a Node launcher, when `node` is not on that `PATH`. Run `cvc --version` with the same `PATH` Claude Code sees (a desktop app or IDE session can differ from your terminal), fix what fails, and start a new session. Putting `~/.cvc/bin` ahead of npm's global bin directory on that `PATH` avoids the launcher once the binary has been published there.
- The Claude Code plugin's `SessionStart` message says the `cvc` on `PATH` is older than the plugin needs. Upgrade CVC to 0.7.1 or later (see the README's [Install a release](../README.md#install-a-release)) and start a new session. Until then an older `cvc` reports hook errors in every project without CVC, because only 0.7.1 and later stay silent where there is no initialized repository.
- You installed the Claude Code plugin but nothing is captured, and Claude Code showed nothing. Outside a CVC-initialized repository the hooks exit 0 and print nothing by design (unless Git itself cannot open the repository): in a project that is not a Git repository, in a repository where `cvc init` was never run, in a bare repository, in a directory that no longer exists, or in a repository owned by another user (Git refuses those). That silence is expected in a project that does not use CVC. If you want the project captured, run `cvc init` in it and then `cvc privacy acknowledge-capture`. A repository that is initialized but has no capture acknowledgement is not silent: its hooks report `consent-required`. A `.git` entry that Git cannot open, for example a dangling gitfile, reports an error that names the path; fix or remove that entry.
- Nothing is captured although the repository is initialized and capture is acknowledged. Was the session started in a parent folder, or in another project? A session is recorded in the repository it was started in, and one started outside an initialized repository is not recorded, even when it later works inside one. Open Claude Code in the repository, or one of its worktrees. For a finished session, `cvc ingest claude-code --transcript <file>` records it afterwards.
- Capture stopped, and hooks or `cvc privacy status` say that capture was acknowledged for another checkout or user, or by an older cvc. The acknowledgement is bound to the path of the repository's common Git directory and to the user who gave it. The repository was copied, moved or restored to another path with its `.git`, it is opened by another user, or the acknowledgement was recorded by v0.7.0 or earlier. Run `cvc privacy acknowledge-capture` in it (see [Privacy acknowledgement and destination consent](#privacy-acknowledgement-and-destination-consent)).
- A long or resumed Claude Code session is missing, for example an old session you resumed right after installing the plugin. A hook run has the hook's 30 second budget and commits in batches, and the next event continues from its cursor, so a very large transcript (roughly tens of megabytes on first ingestion) takes several events; `cvc harness status claude-code` lists a session that ended before they read it all. Record the rest with `cvc ingest claude-code --transcript <file>`.
- Every Claude Code hook event is slow, in every project, or the first event after installing or upgrading CVC takes long. If you installed CVC with npm and the npm launcher is the `cvc` found first on the `PATH`, every event starts the Node launcher first, and the first event after an install or upgrade may download a release within the hook's 30 second budget. Put `~/.cvc/bin` on Claude Code's `PATH` ahead of npm's global bin directory and run `cvc --version` once after each npm install or upgrade.
- A new worktree has no Claude Code hooks. This is about the per-checkout install; the Claude Code plugin needs no per-worktree install. If `git worktree add` printed a `CVC: Claude Code hooks not installed in this worktree: ...` line, it says why. If it printed nothing, there are four likely causes: there is no record (run `cvc harness install claude-code` in the main checkout and read its output); the worktree was made with `--no-checkout`; the client that made it created the worktree without running Git's hooks; or a hook of yours that `post-checkout` was appended to exits before the CVC block is reached. To give a worktree that missed out the hooks, run `cvc harness install claude-code` inside it.
- A hook or `cvc ingest` says `CVC cannot record <Agent> sessions until its database is upgraded`. Run `cvc status` once, and wait for it: it finishes the one-time database upgrade (see [The one-time database upgrade](#the-one-time-database-upgrade)). Nothing was recorded, and the next event or run records normally.
- A hook or `cvc harness install` says `consent-required: the capture acknowledgement here does not cover <Agent>`. The acknowledgement on record was given by a cvc that could not capture that agent, or an older cvc rewrote it since. Run `cvc privacy acknowledge-capture` again with a cvc that can capture that agent, and `cvc privacy status` shows what it covers.
- `cvc <version> cannot capture <Agent> yet`. This build has no capture for that agent; see [Capturing agent sessions](#capturing-agent-sessions) for what is available.
- Secret scrubbing is defense in depth, not a guarantee that all sensitive material is detected or removed.
