# Antigravity fixtures

Synthetic Antigravity records for the Antigravity adapter (public issues 202, 203, 204 and 205). They arrived with the hook-behaviour spike (#203), ahead of the parser, so that the parser is written against shapes that were observed rather than guessed. `cvc-core/tests/test_antigravity_transcript.rs` plans each transcript and pins the plan in a golden beside it, `<scenario>.transcript_full.plan.json` (`CVC_UPDATE_GOLDENS=1` rewrites them); the placeholders become `/fixture/worktree`, `/fixture/agy-data` and `abc1234` there. Steps of the earlier generation, whose version could not be pinned, are written inline in that test rather than kept as a fixture.

Every value in them was written for the fixture: the prompts, responses, commands, file names, ids, call ids, timestamps, token counts and commit names are invented. None comes from a real session. Their **shapes** come from five short sessions of Antigravity CLI (`agy`) 1.6.1 on Linux in a throwaway repository, driven by a person's signed-in account (December 2026, model `gemini-4-hydrogen-low` and `-medium`). Only record types, key names, key order, value types, the order of records and hook events, and the text that Antigravity itself writes around a result (headers, the sandbox note, the subagent and message envelopes, abridged) were taken from them. Hook payloads were logged as keys and value types only, with values kept for ids, paths and event names.

Placeholders:

- `__WORKTREE__`: the checkout the session ran in (for `worktree-user-hooks`, a linked worktree).
- `__AGY_DATA__`: the CLI's data directory, `~/.gemini/antigravity-cli` (the App uses `~/.gemini/antigravity`, the IDE `~/.gemini/antigravity-ide`; not observed here).
- `__AGY_CONFIG__`: the shared configuration directory, `~/.gemini/config`.
- `__COMMIT_SHORT__`: the short id of the commit the session made.

| File | What it shows |
|---|---|
| `v1.6.1/simple.*` | One prompt, one answer, no tools. |
| `v1.6.1/tool-commit.*` | `read_file`, `edit_file`, three `run_command` calls from one response (a check, a failing `false`, and a `git commit` that the terminal sandbox fails because `.git` is read-only), then the commit again with `BypassSandbox: true`. `transcript.jsonl` beside `transcript_full.jsonl`: the same steps, with every tool argument re-encoded as a JSON string. |
| `v1.6.1/subagent-background.*` | A background command (its step stays `RUNNING` in the transcript; completion arrives as a `SYSTEM_MESSAGE` from `<conversationId>/task-N`) and a `research` subagent (`inherit` workspace) that answers with `send_message`. `parent.subagent.json` is the parent's `.system_generated/subagents/<child id>.json`. The background command's late `PostToolUse` `result` (`Duration: …` then the usual result) is inferred from its logged length, not from its value. |
| `v1.6.1/branch-subagent-commit.*` | A `self` subagent with `Workspace: "branch"`: Antigravity creates a linked worktree under `__AGY_DATA__/worktrees/<root id>/` on a new branch `subagent-<Role>-<type>-<hex>` in the user's repository, and the subagent commits there (sandbox failure first, then `BypassSandbox`). |
| `v1.6.1/worktree-user-hooks.*` | A session started in a linked worktree with only a user-scope hook (`__AGY_CONFIG__/hooks.json`): the project hooks of the main checkout do not load, and the sandboxed `git log` fails because the worktree's Git directory is outside the workspace. |
| `v1.6.1/unknown-step.transcript_full.jsonl` | A step type no version has written (`FUTURE_STEP_KIND`), for the drift rule's placeholder. |
| `v1.6.1/conversation-db.schema.sql` | `conversations/<id>.db`, schema only, generated from `sqlite_master` (opened with `immutable=1`; no rows read). |
| `v1.6.1/conversation-summaries.schema.sql` | `conversation_summaries.db`, schema only, the same way; the FTS5 shadow tables are left out. |

A `<scenario>.hooks.jsonl` line is one hook process run, in the order Antigravity ran them: `seq`, `hook_process_cwd` (the directory of the `hooks.json` that named the hook), `hook_env` (the one variable Antigravity adds to a hook's environment), `stdin` (the payload, keys in the order Antigravity sent them) and `stdout` (what a non-steering hook printed: `{}`, or `{"decision":"stop"}` for `Stop`). Only one hook's runs are listed; with several named hooks, each event runs them one after the other in the order of their names.

Observed in 1.6.1 and kept in the shapes:

- A transcript line is compact JSON ending in `\n`. Keys: `step_index`, `source` (`USER_EXPLICIT`, `MODEL`, `SYSTEM`), `type`, `status`, `exit_code` (shell results only), `created_at` (UTC, `Z`), then `model`, `input_tokens`, `cache_read_tokens`, `output_tokens` on `PLANNER_RESPONSE`, then `content` and/or `tool_calls` (`[{name, args}]`, no call id). No `thinking` key appeared with these models.
- Every tool result is a `GENERIC` step. Its `content` is `Created At: <local time>\nCompleted At: <local time>\n` (one line while `RUNNING`) followed by the result body, which is byte for byte `.system_generated/steps/<step_index>/output.txt`; the `PostToolUse` hook's `result` had the same length in every observed run (its value was not logged). Command output keeps the terminal's `\r\n`.
- Older conversations in the same data directory, written by an earlier, unidentified version, use specific types instead (`RUN_COMMAND`, `CODE_ACTION`, `VIEW_FILE`, `LIST_DIRECTORY`, `CONVERSATION_HISTORY`). No fixture is kept for them until a version can be pinned.
- `USER_INPUT` content wraps the prompt in `<USER_REQUEST>` and adds harness context in `<ADDITIONAL_METADATA>` (the local time) and `<USER_SETTINGS_CHANGE>`.
- The database's `steps` table has a row per step and its `step_type` numbers match the transcript's types (14 `USER_INPUT`, 15 `PLANNER_RESPONSE`, 101 `SYSTEM_MESSAGE`, 132 `GENERIC`). A background step's row moves to done while its transcript line stays `RUNNING`.

What is deliberately not here: real text of any kind, the message files under `.system_generated/messages/` (they carry a provider `thinkingSignature`), the environment of an agent's shell beyond the variable names the public issue lists, and anything from the files the public issue 202 says are never read.
