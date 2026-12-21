# Cursor fixtures

Synthetic records for the Cursor adapter (public issues 198, 199, 200 and 201). They arrived with the hook-behaviour spike (#199), ahead of the parser, so that the parser is written against shapes that were observed rather than guessed. `cvc-core/tests/test_cursor_planner.rs` reads them: it spools each scenario's hook events per conversation, as the hook does, and plans each conversation with its transcript. Each conversation's plan is pinned by a golden, `<scenario>.<role>.plan.json` (or `<scenario>.plan.json` for a scenario of one conversation); `CVC_UPDATE_GOLDENS=1` rewrites them, and a rewritten golden is reviewed like code.

On 2026-11-30 Cursor was renamed Grok Build. The desktop app (3.35.11 here) keeps Cursor's `hooks.json`, `~/.cursor` and the `cursor` command. The terminal agent is now the `grok` CLI (2.0.25 here, which also installs `agent` and `cursor-agent`). It has hooks of its own, and it also runs a project's `.cursor/hooks.json`. Both are kept here, because both write Cursor's transcript layout and Cursor's hook payloads.

Every value in these files was written for the fixture: the prompts, responses, commands, file names, ids, timestamps, durations, token counts and commit names are invented. None comes from a real session. Their **shapes** come from short sessions in a throwaway repository on Linux, run with a person's signed-in account in December 2026:
- `v2.0.25/`: one `grok -p … --output-format stream-json` run and one interactive `grok` session. That session had a commit, an explore subagent, a read of a missing file and a manual `/compact`.
- `v3.35.11/`: the schemas of the desktop app's local databases only. The desktop sessions are still to be run (#199).

Hook payloads were logged as keys, value types and string lengths. Values were kept only for ids, paths, event names and enumerations (`tool_name`, `status`, `reason`, `trigger`, `exit_code`). The logger sorted the keys, so key order within a payload is **not** the order the agent sent them in. Strings whose values were not logged, such as `permissionMode`, `source`, `phase`, `level` and `notificationType`, were filled in from the vendor's documentation and the logged lengths. That makes them plausible, not observed.

Placeholders:

- `__WORKTREE__`: the checkout the session ran in.
- `__GROK_HOME__`: the CLI's data directory, `~/.grok`.
- `__PROJECT_SLUG__`: the checkout's path with each `/` and `_` turned into `-`, as the transcript directory names it.
- `__COMMIT_SHORT__`: the short id of the commit the session made.

| File | What it shows |
|---|---|
| `v2.0.25/headless-shell.hooks.jsonl` | `grok -p` with only `.grok/hooks/*.json` hooks running: `SessionStart`, `UserPromptSubmit`, one `PostToolUse` (`run_terminal_command`), `Stop` (`end_turn`), `SessionEnd` and a second `Stop` (`shutdown`) at exit. The project's `.cursor/hooks.json` entries did not run: `[features] cursor_hook_entries` is off by default, and `grok inspect` lists each entry as a load error. |
| `v2.0.25/headless-shell.stream.jsonl` | The `--output-format stream-json` stream of the same run. It is the only CLI record seen that carries reasoning (`thinking` deltas). It carries `request_id`, which equals the hooks' `promptId`. |
| `v2.0.25/headless-shell.transcript.jsonl` | `__GROK_HOME__/agent-host/projects/__PROJECT_SLUG__/agent-transcripts/<session>/<session>.jsonl` of the same run. |
| `v2.0.25/commit-subagent-compact.hooks.jsonl` | The interactive session, run with `GROK_CURSOR_HOOK_ENTRIES=1` so that both hook files ran. Lines from `.grok/hooks/spike.json` (Grok's format) and `.cursor/hooks.json` (Cursor's format, `cursor_version: "headless"`) are interleaved in the order they ran. It covers a read, shell calls, a write, a `git commit`, a dynamic-tool lookup, globs, an explore subagent (`subagentStart`, the child's own tool call, `subagentStop`, the child's `SessionEnd`, then the parent's `spawn_subagent` result), a read of a missing file (a `postToolUse` whose `tool_output` is an error string; no `postToolUseFailure`), a manual compaction, and the session's end. The `afterAgentThought` and `workspaceOpen` entries never ran. |
| `v2.0.25/commit-subagent-compact.transcript.jsonl` | The parent's transcript. Lines are `{role, message: {content: [text \| tool_use]}}`. A `tool_use` has the same `id` as the hooks' `tool_use_id`. There are no results, no reasoning and no timestamps. After the compaction, the harness context (abridged here) and the last user query are appended. |
| `v2.0.25/commit-subagent-compact.subagent-flat.transcript.jsonl` | `agent-transcripts/<parent>/subagents/<child>.jsonl`: its `tool_use` blocks have no `id`, and it ends with `{"type": "turn_ended", "status": "success"}`. |
| `v2.0.25/commit-subagent-compact.subagent-dir.transcript.jsonl` | `agent-transcripts/<parent>/subagents/<child>/<child>.jsonl`: the same turn, with ids and no end record. |
| `v2.0.25/unknown-block.transcript.jsonl` | A content block type no version has written (`future_block_kind`), for the drift rule's placeholder. |
| `v3.35.11/state-vscdb.schema.sql` | `~/.config/Cursor/User/globalStorage/state.vscdb`, schema only, generated from `sqlite_master` (opened with `immutable=1`; no rows read). `ItemTable` holds credentials, and nothing may ever read it (#201). |
| `v3.35.11/ai-code-tracking.schema.sql` | `~/.cursor/ai-tracking/ai-code-tracking.db`, schema only, the same way. It holds AI-attributed line counts per commit and copies of file content. It is a second undocumented store and falls under the same terms review as `state.vscdb`. |

A `<scenario>.hooks.jsonl` line is one hook process run:
- `seq`.
- `hook_file`: which file named the hook.
- `event_key`: the key it was registered under.
- `hook_process_cwd`.
- `hook_env`: the hook-specific variables the agent set: `GROK_*`, `CLAUDE_PROJECT_DIR`, and for Cursor-format entries `CURSOR_PROJECT_DIR` and `CURSOR_VERSION`.
- `stdin`: the payload.
- `stdout`: what the observe-only hook printed, always `{}`.

Observed in 2.0.25 and kept in the shapes:

- **Grok-format payloads repeat their fields:** camelCase and snake_case side by side (`sessionId`/`session_id`, `toolResult`/`tool_response`). `hookEventName` is snake_case (`post_tool_use`) and `hook_event_name` is PascalCase.
- **Cursor-format payloads:**
  - `conversation_id` and `session_id` are the session's id, and `generation_id` is the prompt's id. Tool events carry an empty `generation_id`, and `model` is always empty.
  - `tool_output` is JSON text whose shape depends on the tool. A shell call's result has `exit_code` and `output` (the output's bytes, as an array of numbers), and `output_for_prompt` (JSON text of `{exitCode, output}`).
- **Tool ids** are two ids joined by a newline (`call-<id>-<n>\nfc_<id>_<m>`), the same in both payload formats and in the transcript.
- **Subagents:**
  - The subagent's own id is its session id: its tool events, `UserPromptSubmit`, `SubagentStop` and `SessionEnd` carry it.
  - `subagentStart` names the parent in `parent_conversation_id`, and `subagent_type` is `generalPurpose` there while Grok's payload says `general-purpose`.
  - `subagentStop.agent_transcript_path` is `null`, although the subagent's transcripts exist.
- **The agent's shell** sees `CURSOR_AGENT=1`, `GROK_AGENT=1`, `CURSOR_CONVERSATION_ID` (equal to the session id) and `CURSOR_REQUEST_ID` (equal to the prompt id).
- **The commit** the agent made carried no `Co-authored-by` trailer.
