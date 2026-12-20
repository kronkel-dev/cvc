# Codex rollout fixtures

Synthetic rollouts for the Codex parser and planner (`cvc-core/src/codex/`, public issues 191 and 192). Every value in them was written for the fixture: the prompts, responses, commands, ids, timestamps and paths are invented, and `__WORKTREE__` stands for the repository the test plans against. None comes from a real session.

Their **shapes** come from two sources:

- Codex's own wire types at commit `4e4767ff` of `openai/codex` (`codex-rs/protocol/src/protocol.rs`, `models.rs`, `items.rs` and `codex-rs/history/src/rollout_payload.rs`): `RolloutLine`, `SessionMeta`, `SessionSource`/`SubAgentSource`, `HistoryPosition`, `TurnItem`, `ResponseItem`, `TokenUsageRecord` and `CompactedItem`.
- The structure of one local Codex rollout written by Codex 0.160.1 (paginated, code mode). Only its record types, key names and their order were read, never its values.

| Directory | Version the shapes follow | What is in it |
|---|---|---|
| `v0.31.0/` | before Codex 0.32 | `pre-envelope.jsonl`: the bare first-line format, which the parser refuses. |
| `v0.120.0/` | the legacy envelope (0.32 to about 0.144), as documented. **Not checked against a real rollout of that version.** | `legacy.jsonl`: harness context, a patch, a quiet commit, an inline image, an unfamiliar content part and item, and a compaction; `unknown-context-tag.jsonl`: harness context in tags no version has used (kept out, failing closed) and a tool result whose call is not in the rollout. |
| `v0.160.1/` | the paginated format as Codex 0.160.1 wrote it | `paginated.jsonl` (code mode, MCP, a file change, an unfamiliar turn item); the subagent family `family-root.jsonl`, `family-child.jsonl` (inherited prefix, resumed by a follow-up), `family-grandchild.jsonl` (nested, makes a commit); `review-thread.jsonl`; `compact-thread.jsonl` and `guardian-thread.jsonl` (never captured); `forked.jsonl`; `reverted.jsonl`; `unknown-history-mode.jsonl` (refused); `unanswered-call.jsonl` (a call that never gets a result, closed by its turn's end); `review-without-parent.jsonl`. |
| `v0.162.0/` | 0.162 on, where command output is capped for persistence | `capped-output.jsonl`. |

`<scenario>.plan.json` beside each scenario is the golden of what the planner makes of it (`test_codex_rollout.rs`). Regenerate the goldens with `CVC_UPDATE_GOLDENS=1 cargo test -p cvc-core --test test_codex_rollout` and review the diff.

The torn final line, the corrupt line in the middle of a file, the oversized line and the cursor checks are made by the tests from these files. The reader's tests (public issue 190, `cvc-core/src/codex/reader.rs` and `cvc-core/src/codex/adapter/tests.rs`) place these files in a temporary Codex home under the file names Codex gives them, compress them into `.jsonl.zst` at run time, move them to `archived_sessions/`, rewrite their first line for a reverted or migrated rollout, and write a synthetic `state_5.sqlite` holding only the columns the adapter reads. No real Codex home or index is read.
