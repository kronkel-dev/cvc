# OpenCode database fixtures

Synthetic OpenCode databases for the OpenCode reader and planner (`cvc-core/src/opencode/`, public issues 195 and 197). No binary database is committed: each version directory holds the schema as SQL and scenarios as JSON rows, and the tests build a database from them in a temporary directory (`cvc-core/tests/test_opencode_store.rs`).

Every value in the scenarios was written for the fixture: the prompts, responses, commands, ids, timestamps and paths are invented, and `__WORKTREE__` stands for the repository the test plans against. None comes from a real session.

| Directory | What it follows | What is in it |
|---|---|---|
| `v1.19.6/` | `schema.sql`: the structure of a database OpenCode 1.19.6 created, generated from its `sqlite_master` (no rows, migration markers included, were read). Message and part shapes: OpenCode's source at v1.19.5 (`810c0eba`, `packages/schema/src/v1/session.ts`). | `multi-step.json`: a multi-step tool turn that commits, an interrupted step (a tool call left `running`), a compaction, an unfamiliar part type, an open step, and message ids on both sides of the 2026-08-14 id wrap. `revert-and-fork.json`: a session with a pending revert, and a fork whose copied turn keeps its source's creation times. |
| `v2.2.6/` | `schema.sql`: the 1.19.6 structure with the DDL of OpenCode 2.2.6's later migrations applied, as written in OpenCode's source at v2.2.6 (`dc2ffcf8`, `packages/core/src/database/migration/`). **Not a dump of a real 2.x database.** Message shapes: `packages/schema/src/session-message.ts` and `packages/core/src/session/sql.ts` at the same commit. | `multi-step.json`: harness context (`system`), assistant parts both in `session_part` rows and inline, a commit, an `idle` marker, a compaction, a `synthetic` message, an unfamiliar message type and an open step. `upgraded.json`: a database upgraded from 1.x while OpenCode copies the 1.x sessions into the 2.x tables: one session copied (same ids and creation times), one still only in the 1.x tables. |

A scenario is `{"about": …, "<table>": [<row>, …], …}`. A row names its columns; a JSON object or array value is stored as its JSON text, and the test fills the columns a scenario leaves out that OpenCode requires (`slug`, `version`, `sandboxes`, `time_updated`). Rows of OpenCode's account, credential and share tables are added by the tests themselves, built at run time, so that the tests can show the reader never selects them.

The schemas are generated, never edited by hand: open a database the OpenCode version created read-only (`sqlite3 'file:<path>?immutable=1' -readonly .schema`), never select its rows, and keep its tables, indexes and their order as `sqlite_master` holds them.
