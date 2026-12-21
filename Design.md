# Project Design Specification: Cognitive Version Control (CVC)

## 1. Executive Summary

**Cognitive Version Control (CVC)** augments Git with a private-by-default record of development intent. Git captures **what** changed and **when**; CVC may retain prompts, responses, tool metadata, and integration-exposed or explicitly supplied reasoning/context. CVC does **not** access or claim to record a model's hidden internal reasoning.

The system operates as a "Shadow DAG" (Directed Acyclic Graph), creating a parallel history of captured interaction data that is tightly coupled with, but distinct from, the Git commit graph.

## 2. Core Philosophy

- **The Artifact vs. The Process:** Code is the artifact; Intelligence is the process. We treat the _process_ as a first-class citizen in version control.
    
- **The Missing Layer:** Modern development is a dialogue between human intent and AI generation. Retaining the interaction data an integration exposes or a participant supplies can preserve useful decision context alongside the resulting code.
    
- **Native Integration:** The system must feel like a natural extension of Git, utilizing similar CLI patterns and storage locations.
    

## 3. Architecture: The "Double Helix" Model

The system maintains two intertwined graphs:

1. **The Git Graph:** The standard history of file snapshots (Blobs/Trees/Commits).
    
2. **The Cognitive Graph:** A history of interaction nodes (prompts, responses, and available reasoning/context fields).
    

### 3.1 The Unit of Change: The "Interaction Node"

Unlike Git, where the atomic unit is a snapshot of files, the atomic unit in CVC is an **Interaction Node**.

A Node consists of:

- **User Intent (The Stimulus):** The raw prompt, instruction, or signal that triggered the thought.
    
    - _Human:_ "Refactor this."
        
    - _System/Agent:_ Ticket description, Tool output, or Compiler error.
        
- **System State (The Context):** Context associated with the interaction and made available by the integration. It is not necessarily a complete inventory of everything the model received or used.
    
    - _Explicit Context:_ Files or code regions manually attached by the user.
        
    - _Dynamic Context:_ Files read or discovered by the agent during execution (e.g., via tool use).
        
- **The Derivation:** A model response and any reasoning content the integration exposes or a participant explicitly supplies. Hidden internal reasoning is not available to CVC.
    
- **The Outcome:** A linkage to the resulting Git Commit SHA.
    
    - _Cardinality:_ This is a **Many-to-One** relationship. A lengthy dialogue (multiple interaction nodes) often distills down into a single Git commit.
        

### 3.2 Storage Strategy: Hybrid Relational/CAS

To balance performance with query capability, we utilize a hybrid approach:

- **Database:** SQLite in the common Git directory's `cvc/` directory (`<common-git-dir>/cvc/index.db`) for the graph structure, metadata, and relational queries. This private CVC state is shared by linked worktrees; `.thoughtignore` and context resolution remain local to the active worktree.
    
- **Context Deduplication (The Git Link):** To avoid data bloat, we do **not** duplicate file content in SQLite if it already exists in Git.
    
    - _Clean State:_ If the context file matches a known Git Blob, we store the Blob SHA.
        
    - _Dirty State:_ If the user prompts while the file has uncommitted changes, we store a **diff/patch** in SQLite against the nearest Blob SHA.
        

## 4. Technical Stack

|   |   |   |
|---|---|---|
|**Component**|**Technology**|**Rationale**|
|**Core Logic & CLI**|**Rust**|System-level performance, memory safety, and excellent bindings for git internals (`git2` crate).|
|**Data Storage**|**SQLite**|Single-file portability, relational capabilities for complex querying ("Find all prompts regarding `auth.rs`"), and ACID compliance.|
|**Git Interface**|**libgit2**|Direct, high-performance interaction with the Git repository without shelling out to binaries.|
|**IDE Integration**|**LSP (Language Server Protocol)**|Allows the system to be editor-agnostic. The "LSP" will serve as the bridge between the IDE's chat window and the CVC backend.|

## 5. User Stories

### Story A: Prompt Recovery

**Scenario:** A developer asks the AI to refactor a class. The AI hallucinates a method that doesn't exist. The developer spends 20 minutes trying to fix the generated code before realizing the approach was fundamentally flawed.

- **Without CVC:** The developer does `git checkout .` to revert the code. They then have to re-type or re-paste the context into the AI chat to try again.
    
- **With CVC:** The developer runs `git cvc restore <node-id>`. The IDE chat window reverts to the state _exactly before_ the bad prompt was sent. The developer modifies the prompt slightly ("Don't use Method X") and branches the conversation.
    

### Story B: The "Archaeologist"

**Scenario:** A new developer joins the team and sees a complex regex function committed 6 months ago. `git blame` shows who committed it, but not _how_ they derived it.

- **With CVC:** The developer runs `git cvc blame utils.ts`. The system reveals the interaction history linked to that file, showing the specific conversation where the previous developer worked with the AI to construct the regex, including the edge cases they discussed.
    

### Story C: The Headless Agent (Agentic Flow)

**Scenario:** An autonomous agent picks up a GitHub Issue ("Fix Memory Leak"). The agent spends 30 minutes reading files, running profilers, and attempting fixes.

- **With CVC:** Steps that the agent or integration explicitly supplies or exposes can be recorded as a **Conversation**.
    
    - _Node 1:_ Author: `IssueTracker`, Prompt: "Fix issue #42..."
        
    - _Node 2:_ Author: `System`, Prompt: `profiler_output.txt`
        
    - _Node 3:_ Author: `Compiler`, Prompt: `Error: borrow checker failed`
        
- **Value:** The human developer can review the available submitted or exposed debugging context, not just the final code. This record can support review, but it is not a complete account of the agent's internal process.
    

### Story D: The Insightful Review (PR Workflow)

**Scenario:** A reviewer looks at a PR that refactors a critical authentication module. The code looks correct but complex. The reviewer wonders, "Did they consider the race condition in the token refresh?"

- **With CVC:** The reviewer opens the **CVC Reviewer Webapp** (Graphite-style UI). Alongside the code diff, they see the "Cognitive Timeline." If a stored response or supplied reasoning field linked to the auth commit discusses the race condition and test case, the reviewer can inspect that available context.
    
- **Value:** Faster reviews, fewer "Why did you do this?" round-trips, and higher confidence in the merged code.
    

## 6. CLI Command Menu (Draft)

The interface is designed as a custom git command (`git-cvc`), allowing it to be invoked as `git cvc <command>`.

### Initialization & Configuration

- `git cvc init`: Initializes the SQLite database in the common Git directory's `cvc/` directory.
    
- `git cvc status`: Shows the current divergence between the Git HEAD and the Cognitive HEAD.
    

### The "Thought" Workflow

- `git cvc log`: Displays the conversation history (DAG) in a pager.
    
- `git cvc show <node-id>`: Displays the stored fields of a specific interaction (prompt + integration-exposed or explicitly supplied reasoning + diff, when present).
    
- `git cvc commit -m "Intent"`: Manually records a cognitive snapshot (though this should ideally be automated via IDE hooks).
    

### Navigation & Restoration

- `git cvc checkout <node-id>`: Reverts the "Cognitive Head" to a previous state.
    
- `git cvc branch <name>`: Creates a new "Thought Branch" (experimenting with a different prompt strategy).
    

### Integration

- `git cvc link <commit-sha> <node-id>`: Manually associates a specific git commit with a specific interaction node (used for retro-fitting history).
    

## 7. Data Schema (SQLite Draft)

```
-- The Container: Grouping interaction trees into logical sessions
CREATE TABLE conversations (
    id TEXT PRIMARY KEY, -- UUID
    title TEXT,          -- Auto-generated summary (e.g. "Refactoring Auth")
    created_at INTEGER
);

-- The primary nodes in the graph
CREATE TABLE interactions (
    id TEXT PRIMARY KEY, -- UUID interaction ID (not a Git content address)
    conversation_id TEXT, -- The logic container
    parent_id TEXT,      -- Pointer to previous thought (DAG structure)
    timestamp INTEGER,
    
    -- "Author" tracks the source of the stimulus
    author TEXT,         -- 'human', 'agent', 'system' (tools/compiler), 'external' (issues)
    
    -- "User Prompt" acts as the generic Input/Stimulus field
    user_prompt TEXT,    -- The chat message, ticket body, or tool output
    
    model_name TEXT,
    model_cot TEXT,      -- optional integration-exposed or explicitly supplied reasoning
    model_response TEXT, -- Final visible response
    
    FOREIGN KEY(conversation_id) REFERENCES conversations(id),
    FOREIGN KEY(parent_id) REFERENCES interactions(id)
);

-- Efficient Context Storage (The "Git Link")
CREATE TABLE context_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    interaction_id TEXT,
    file_path TEXT,
    
    -- If file was clean:
    git_blob_sha TEXT,   -- Reference to Git's object store
    
    -- If file was dirty (uncommitted changes):
    dirty_patch TEXT,    -- The diff applied to the git_blob_sha
    
    -- Region specificity (optional)
    start_line INTEGER,
    end_line INTEGER,
    
    FOREIGN KEY(interaction_id) REFERENCES interactions(id)
);

-- Explicit Tool Usage Tracking (MCP, Function Calling)
-- Tracks the specific "actions" the model attempted during an interaction
CREATE TABLE tool_executions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    interaction_id TEXT,
    
    -- Protocol/Type: 'mcp', 'openai_function', 'native_exec'
    tool_protocol TEXT,
    
    -- Name: 'filesystem/read_file', 'git/status', 'postgres/query'
    tool_name TEXT,
    
    -- The raw arguments passed to the tool (JSON)
    arguments TEXT,
    
    -- Status: 'success', 'failure' (Output content is usually the Prompt for the *next* node)
    status TEXT,
    
    FOREIGN KEY(interaction_id) REFERENCES interactions(id)
);

-- Mapping thoughts to code
-- Supports Many-to-One: Multiple interaction nodes can link to a single Git commit.
CREATE TABLE artifact_links (
    interaction_id TEXT, -- UUID referring to interactions.id
    git_commit_hash TEXT,
    link_type TEXT NOT NULL DEFAULT 'generated', -- automatic: 'generated' or low-confidence 'temporal'
    linked_by TEXT, -- configured repository signature email; linking-identity attribution
    PRIMARY KEY (interaction_id, git_commit_hash)
);
```

### 7.1 Current privacy and publication schema

The implemented schema adds `interactions.visibility` (`private` by default), `capture_source`, and `scrubber_version`. Conversation and interaction share records are keyed by a destination fingerprint; publication is independently tracked as `pending`, `published`, or `unknown` for that exact destination. A new interaction takes on its conversation's future-sharing records only when its trusted `capture_source` takes part in future sharing; an MCP capture (`mcp`), whose conversation the client names, never does, and neither does a source that is not known (`legacy`). This prevents a consent, share, or observed publication at one URL from authorizing another URL, including a changed push URL.

Three further tables are local only and never projected: `harness_cursors`, `conversation_relations` and `harness_commit_evidence`, described in 10.5.0. They hold positions, ids, digests and flags, no captured text.

`tombstones` are local-only or destination-scoped for remote suppression. Their immutable wire form is `cvc.tombstone/v1` and contains an interaction UUID, timestamp, small reason code, and optional prior node object ID—never prompt or path text. Tombstones take precedence over every node, link, index, derivation event, and range-source representation during import and projection. Destination authority is not transitive: a share, publication observation, authorization, or tombstone from destination A grants nothing at destination B.

## 8. Software Architecture

We adhere to a strict separation between the "Brain" (Library) and the "Mouth" (LSP/CLI/MCP).

### 8.1 `cvc-core` (Rust Crate)

The foundational library containing no network or UI logic.

- **Modules:**
    
    - `db`: SQLite connection, schema migrations, query builders.
        
    - `git`: Bindings to `libgit2` for hashing, tree traversal, and diff generation.
        
    - `models`: Serde structs representing the Data Schema (Interactions, Tools, Context).
        
    - `graph`: Logic for traversing the Shadow DAG.
        

### 8.2 `cvc-lsp` (Rust Binary)

The integration server that runs alongside the IDE.

- **Role:** Wraps `cvc-core` and exposes it via JSON-RPC.
    
- **Concurrency:** Handles async event loops to ensure that recording a heavy "Thought" doesn't block the IDE's UI.
    

### 8.3 `cvc-cli` (Rust Binary)

The user-facing command line interface.

- **Role:** User-driven maintenance and querying (`init`, `status`, `restore`).
    
- **Dependency:** Imports `cvc-core` directly.
    

### 8.4 `cvc-mcp` (Rust Binary)

The Model Context Protocol Server for Agents.

- **Role:** Exposes CVC functionality as tools (`commit_thought`, `read_history`) for AI agents.
    
- **Dependency:** Imports `cvc-core` directly.
    
- **Architecture:** Runs as a standalone process spawned by the Client (Claude Desktop, Zed, Cursor), interacting directly with the SQLite database via `cvc-core` mechanisms.
    

## 9. Integration Protocols (Custom LSP Methods)

To avoid parsing fragile logs, CVC defines a set of **Custom LSP Notifications** (starting with `$/`) that the IDE or Agent MUST push. This shifts the burden of structure to the entity that actually knows what is happening.

### 9.1 Session Management

- **`$/cvc/session/start`**: Signal the beginning of a logical task (e.g., opening a chat window).
    
    - _Payload:_ `{ "title": "Refactor Auth", "timestamp": ... }`
        
- **`$/cvc/session/end`**: Explicit closure (optional).
    

### 9.2 The Interaction Loop

This is the heartbeat of the system.

1. **`$/cvc/turn/start`** (User Intent)
    
    - _Trigger:_ User hits "Send" in chat.
        
    - _Payload:_ `{ "prompt": "Fix this bug", "author": "human", "context_files": [...] }`
        
    - _Action:_ `cvc-core` snapshots the context (Git SHA or Dirty Diff).
        
2. **`$/cvc/tool/exec`** (Agent Action)
    
    - _Trigger:_ Model calls a tool (MCP or native).
        
    - _Payload:_ `{ "tool": "grep", "args": "...", "status": "success" }`
        
    - _Note:_ Sent _after_ execution to capture success/failure status.
        
3. **`$/cvc/turn/end`** (Model Response)
    
    - _Trigger:_ Model finishes streaming response.
        
    - _Payload:_ `{ "response": "I fixed it.", "model": "gpt-4" }` plus optional reasoning only when the provider exposes it.
        

### 9.3 Artifact Linking

- **`$/cvc/link/commit`**
    
    - _Trigger:_ User clicks "Commit" in the IDE.
        
    - _Payload:_ `{ "commit_sha": "a1b2...", "interaction_ids": ["..."] }`
        

## 10. Client-Side Implementation Strategy

To overcome the "Walled Garden" limitations of proprietary AI tools (like GitHub Copilot) and sandboxed IDEs, we employ distinct strategies depending on the environment.

### 10.1 The "Native Delegate" (Primary Strategy - VS Code)

- **Concept:** A lightweight VS Code Extension that registers a Chat Participant (e.g., `@cvc`).
    
- **Mechanism:**
    
    - **User Action:** The user invokes `@cvc` in the existing GitHub Copilot Chat sidebar.
        
    - **Interception:** The extension receives the prompt _before_ it is sent to the model.
        
    - **Logging:** It sends a `$/cvc/turn/start` notification to the `cvc-lsp`.
        
    - **Delegation:** It uses the `vscode.lm` API to invoke the available Language Model (e.g., GPT-4 via the user's existing Copilot subscription).
        
    - **Streaming:** The response is streamed back to the UI and simultaneously logged via `$/cvc/turn/end`.
        
- **Benefit:** Zero additional API-key friction when the existing Copilot subscription is usable, a native UI feel, and visibility into the fields returned through this integration.
    

### 10.2 The "Trojan Proxy" (Secondary Strategy - Cursor/Zed)

- **Concept:** A local proxy server (`cvc-proxy`) acting as an OpenAI/Anthropic-compatible endpoint.
    
- **Mechanism:**
    
    - **Configuration:** User sets the Tool's Base URL to `http://localhost:9000/v1` (or equivalent).
        
    - **Interception:** The proxy captures the full request body (Prompt + Context) and response stream.
        
    - **Hashing:** It computes the interaction hash and writes to SQLite.
        
    - **Forwarding:** It transparently forwards traffic to the real provider.
        
- **Status:** Retired for Cursor, which is captured from its own hooks (the Harness Adapter of 10.5.4), not by a proxy. The proxy remains only a proposal, unimplemented, for editors that offer neither an extension API nor hooks (Windsurf, Zed); nothing in this build provides it.
    
- **Benefit (as proposed):** AI-first editors whose native AI features (Composer, Flow, Cmd+K) are proprietary and do not expose standard Extension APIs.
    

### 10.3 The "MCP Logger" (Agentic Memory - The Agent Standard)

- **Concept:** An MCP Server (`cvc-mcp`) exposing tools for cognitive logging.
    
- **Mechanism:**
    
    - **Direction:** "Reverse" Tool Use. The model uses the tool to push data out, rather than pull data in.
        
    - **Setup:** The Agent is configured with the `cvc-mcp` server.
        
    - **Prompting:** The System Prompt asks the Agent to call `commit_thought` after a task step with a concise reasoning/context summary it can explicitly provide.
        
    - **Action:** The Agent calls `commit_thought(reasoning="...", context_summary="...")`.
        
- **Benefit:** Native integration for autonomous agents that records structured, integration-exposed or explicitly supplied reasoning/context. It does not obtain hidden internal reasoning. The MCP server also serves as an integration point for compatible CLIs.
    

### 10.4 The "Process Shim" (Legacy/Closed Box Fallback)

- **Concept:** A wrapper command for tools that do not support API Configuration (e.g., hardcoded binaries).
    
- **Mechanism:**
    
    - **User Action:** `cvc wrap -- gemini "Fix this"`
        
    - **Interception:** CVC spawns the child process and captures `stdin` (User Prompt) and `stdout` (Model Response).
        
    - **Context Snapshot:** CVC snapshots the `git status` immediately before execution to approximate the context available to the tool.
        
- **Benefit:** Ensures coverage for "dumb" or proprietary tools that lack MCP or API config, at the cost of lower data fidelity.
    

### 10.5 The "Harness Adapter" (Agent Records)

- **Concept:** Capture from an agent harness's own on-disk session record, driven by the harness's documented lifecycle hooks, so recording is infrastructure rather than model obedience. This build captures Claude Code (10.5.1), Codex (10.5.2), OpenCode (10.5.3), Cursor (Grok Build) (10.5.4) and Antigravity (10.5.5). A harness a build has no adapter for is refused: `cvc ingest <harness>` fails with `cvc <version> cannot capture <agent> yet` and records nothing. Everything that is not specific to an agent is shared (10.5.0), so that adding an agent adds a locator, a parser and planner, an installer and fixtures, and no new consent, locking, cursor, batching or linking code.
    
- **Honest scope:** Capture is hook-driven, which is not a guarantee. A hook that does not run, a timeout, an agent that does not write what CVC reads, or a record format CVC does not recognise leaves a session unrecorded or partly recorded. Scrubbing and `.thoughtignore` are defense in depth, not guarantees. Tombstones and `cvc delete-local` suppress; they do not erase.
    

#### 10.5.0 Common architecture

All of it is in `cvc-core/src/harness/` (the domain logic) and `cvc-cli/src/commands/ingest/` (the front); `cvc-core` has no network or UI code.

- **Registry and traits.**
    
    - `HarnessId` (`harness/id.rs`) names every harness CVC knows, whether or not this build can capture it: its display name, its `cvc ingest` name, the `capture_source` value its thoughts carry, the conversation-id prefix reserved for it and the passive consent channel that covers it. These are fixed for all five, so that a harness that has no adapter yet still cannot be impersonated.
    - The adapters this build has are listed once, in the `harnesses!` invocation in `harness/mod.rs` (`ClaudeCode => crate::claude_code::Adapter`): adding a harness is one line there. The traits have associated types, so dispatch is a generic call through `with_adapter`, not a trait object. `HarnessId::available()` is false for a harness without a line. The engine records only for the adapter registered for its harness: any other type that implements the traits records nothing, whichever harness it names.
    - An adapter implements four traits (`harness/adapter.rs`), and `HarnessAdapter` is their combination. `HookCaller`: who called the hook (and whether it is this harness at all), where the session started, which events matter, the time budget, the output contract and the hint on how to stop the hooks. `RecordSource`: locate a record from a hook payload, a file, a session id or a scan; screen it before the database is opened; resume and read it from a typed cursor; find the session's family. `Planner`: a pure `plan(window, input)` that turns a window of the record into capture candidates, a cursor to resume from and the commits the responses reported. `Installer`: install, uninstall and status of the agent's hooks. `CaptureCandidate` is every planner's output: stimulus parts, reasoning with its kind, the response, tool calls (with the call they are nested in), context items, commit candidates and placeholders.
    - The shared `seal` scrubs every field of a candidate in full with the capture's policy and only then bounds it, so no limit cuts a secret in half, and it is the only place that marks a provider summary of reasoning. Every agent's capture goes through the one capture boundary (`CvcStore::capture_harness_batch`), which needs a coverage grant for the agent's channel and keeps each batch's cursors, relations and commit evidence bound to that batch's own conversation.
    
- **The one hook-mode shell and its order of decisions** (`cvc-cli/src/commands/ingest/shell.rs`). A hook is a fresh `cvc ingest <harness> --hook` process, and the shell decides in this order, so that nothing is read before it must be:
    
    1. It reads stdin (at most 1 MiB, then drains up to 64 MiB so that the agent does not meet a closed pipe) and the environment. Nothing is validated yet.
    2. It writes the agent's output contract for the event and flushes it, before any work, so that a run killed at its timeout still leaves valid output. A silent contract writes nothing on any path.
    3. The adapter classifies the caller from the payload's top-level keys and the environment. Another agent's run exits 0, silent, having read no file. (This is how Claude Code's hook mode passes over Cursor, grok and Antigravity runs that load Claude Code's hooks.)
    4. The adapter says where the session started: a directory from the payload or the environment, "nowhere that can be named" (nothing is recorded), "not said" (the payload's working directory, else the process's), or, for an agent whose start is in its own record, the record itself. In that last case the shell reads the first line of the record, at most 4 MiB, from a regular file opened without following a link or waiting on a pipe, in memory, hands it to the adapter and discards it. No database is opened, and a record that cannot be read records nothing, rather than filing the event under another repository. Claude Code never does this.
    5. Unless the start is in a CVC-initialized repository, the run exits 0 and prints nothing. That covers no repository, `cvc init` never run, a bare repository, a missing directory and a repository owned by another user. A `.git` that cannot be opened fails visibly.
    6. The payload must have the shape the agent sends. From here on a failure is visible: exit status 1 with one stderr line. A shape error names the key and its JSON type, never a value.
    7. Consent: the capture acknowledgement must cover this agent's channel, or the run fails with `consent-required` and the adapter's hint on how to stop the hooks.
    8. The adapter locates and screens the record the payload names before the store is opened: it opens the record once (on Unix with `O_NOFOLLOW | O_NONBLOCK | O_NOCTTY`, then checks it with `fstat`), refuses anything that is not a regular file, and reads its first entry. A record that is positively not this agent's is passed over silently when something corroborates it, and refused visibly otherwise.
    9. The policy is loaded, the store is opened, the adapter's post-consent `record_event` runs (Claude Code's does nothing; an agent whose payloads are its record, as Cursor's are, spools them there), and the engine ingests, in batches, by the deadline of the run's start plus the agent's budget. A run that finds the session's lock held exits 0, and so does one that the deadline stopped between batches.
    
    - No path exits 2. Every exit path writes exactly the agent's contract: nothing for Claude Code, `{}` for an agent that requires JSON. A panic is caught: the run writes the contract, exits 1 and reports only cvc's own source location, never the panic message, which can carry what was being worked on.
    - `HookRequest.extra` is an allow-listed slice of the payload that holds only the keys an adapter names; everything else (`user_email` among it) is dropped before the adapter sees it.
    - **Detached runs.** An agent that waits for every hook to finish before it goes on (Antigravity, Cursor) gives a payload for a detached run (`HookCaller::detached_payload`). Its hook makes the decisions 1 to 8 above, and instead of step 9 records the event itself where the agent's payloads are its record (`RecordSource::RECORDS_EVENTS`: Cursor's spool, without opening the store), and then, for an event that can close a response (`HookCaller::ingests`), starts `cvc ingest <harness> --hook` again in a process of its own (its own process group, so that the agent's timeout does not end it), with `CVC_HOOK_DETACHED=1`, nothing on stdout or stderr, and on stdin only the allow-listed payload; then it returns. That run makes every decision again and ingests within the agent's budget. An agent that copies a hook's stderr into its own log and ignores its exit status (Antigravity, `HookCaller::hides_failures`) gets nothing on stderr and exit status 0 on every path; `cvc harness status` says what keeps capture from working. Every other agent's hook fails visibly, never with status 2.
    - The same engine serves an operator's run (`--transcript`, `--session`, `--scan`), which has no deadline and reads each record whole. An operator's run screens the file it is given before it opens the database.
    
- **Coverage per channel.**
    
    - The capture acknowledgement records which passive channels it covers (`PassiveChannel`: VS Code and the five harnesses), as the optional `capture_acknowledged_channels` list in `privacy.json`, beside the notice version and the binding of Design §10.5.1. The file version stays 1. A channel can be recorded only when this build has a notice for it (what the channel reads and records, shown before the typed phrase), so an acknowledgement never covers an agent the person was not told about; a notice names a scope exactly, so a later version that reads more through a channel gives it a new channel name and a new notice.
    - An acknowledgement without the list (recorded by 0.7.x, or rewritten by 0.7.x, which drops the list) covers VS Code and Claude Code only, and every acknowledgement covers at least those two. A channel name this version does not know grants nothing. Coverage never moves between checkouts, users or repositories, because the binding does not. A new agent needs a fresh acknowledgement from a cvc that can capture it, and until then its hook reports `consent-required`, which is the safe direction when 0.7.x rewrites the file.
    - The engine takes a single-use `CoverageGrant` for the agent's own channel before the family's lock is waited for, and again before each batch's read; a channel that is not covered reads nothing, records nothing and moves no cursor. The commit rescue (below) runs only while the channel is still covered.
    - `cvc privacy status` ends with `capture_covers:`, `capture_not_covered:` and `capture_unavailable_in_this_cvc:` lines, and `cvc harness status <harness>` prints the harness's own `capture_covered:` with the same lines.
    
- **The typed cursor.**
    
    - Where reading a record resumes is a typed cursor (`harness/cursor.rs`) stored in the local `harness_cursors` table, keyed by harness and conversation. Each kind of record has a codec with a `kind` name, a version and a reader for every version it ever wrote: JSONL (a path, a byte offset and the identity of the first line), a SQLite watermark, a sequence, steps and a spool. Every state rejects fields it does not know, so a state written by another codec is never half-read, and a state holds positions, identifiers, digests and flags only, never captured text.
    - **Epochs.** A cursor never moves backwards within a record; a record that was replaced (rewritten in place or truncated) starts a new epoch from its start. The store compares a batch's cursor with the stored one inside the batch's transaction: an earlier epoch or an older version keeps the stored one, the same epoch asks the codec whether it moved forward, and exactly the next epoch replaces it. An epoch is opened only on exact evidence that the record was replaced (a transcript rewritten in place or truncated, a record that moved and could not be followed, one reverted, one migrated to a new layout, one created again under the same key), and the cursor says why.
    - **Carry.** The engine keeps a small state with each root cursor between batches and runs: the rank of the session's title (so that a title the person set outranks a generated one found alone in a later window), the backlog mark, a grown window size and whether the commit rescue is pending. It holds positions, flags and digests only.
    - Claude Code's 0.7.x cursor table (`harness_ingest_cursors`) is still written, and every 0.7.x cursor was copied into the typed table as a path and an offset, so that a 0.7.x binary, and a cvc 0.8 after a downgrade, read their own cursor. When a typed row was written by another codec, Claude Code's cursor keeps advancing in its 0.7.x row beside it.
    
- **Batching with a time budget (#149).**
    
    - A hook run reads a record in windows of 4 MiB at first, and commits each window in one `IMMEDIATE` transaction together with its cursor, the relations its window names and the commits its responses reported: all of it or nothing, so a run that is stopped, fails or is killed between windows has lost nothing and recorded nothing twice.
    - The deadline is the hook's start plus the agent's budget (Claude Code: 20 seconds within a 30 second timeout; each agent states its own, below the timeout its hooks are given). A run keeps a reserve for the commit rescue and the commit of a batch already under way: 2 seconds, or an eighth of its time if that is less. It starts a batch only while the time left beyond the reserve covers twice the batch's estimated time, which is its bytes at the slowest rate measured in the run on a batch that closed responses, and never faster than one second per MiB. A window that does not fit is read smaller, down to 64 KiB. The wait for the family's lock is capped (16 of 20 seconds), and so are the database's busy wait and write retries. A run that the deadline stops exits 0 silently, and the next event continues.
    - Only a window that reaches the end of the record is planned with the event's finality. A window the limit cut is planned as incremental, so a response it cut, or one whose tool results lie beyond it, stays open and is read whole later, and no response is closed early and no missing result is recorded as a failure. Ids, chain parents and stimuli are derived exactly as for a hook run that read the record when it ended there.
    - A window in which no response closes is read again twice as large, up to 512 MiB, and the grown size is kept in the cursor's carry: only window sizes carry over between runs, never content. A response that no hook budget can afford waits for an operator's run, which reads the record whole.
    - A hook run that the deadline stopped marks the session's **backlog** in the root cursor's carry, because the event may have been the session's last, and the next run that reads the whole family to its end clears it. `cvc harness status <harness>` lists the backlog (`backlog`, `backlog_session`, `backlog_transcript`, `backlog_more`) with the catch-up command; a hook never prints it. The mark persists when the record is gone.
    - The family's lock (`ingest-<sha256(harness NUL key)>.lock` in the CVC directory) is taken on the family root and held for the whole run, all batches included. Claude Code's lock file name is the one 0.7.x uses, so mixed 0.7 and 0.8 hooks still exclude each other.
    
- **Durable commit evidence and the segmented rescue.**
    
    - The response that runs `git commit` is written before the commit exists, so the time-window linker can never link it (§11.2). The rescue links it from evidence in the agent's own record. Each batch commits, with its thoughts, the commits its responses reported, each resolved against the repository first (existence, and a time consistent with the response) and stored as the full commit id with the stored response's time (`harness_commit_evidence`). Once a batch has committed, the cursor is past its committing response, which is never read again; the stored evidence is what lets a later run link a response recorded afterwards, a subagent's for example, as one run of the whole family would.
    - Every commit the rescue knows, read in this run or replayed from the store, takes part in one order by time. Each claims the family's still-floating responses after the commit before it, up to its own time, in the worktree its reporting response was captured in, and only rows of the harness's own capture source (an MCP thought in the same conversation is never claimed). Every commit, read in this run or replayed, claims something only while HEAD of the run's worktree, a local branch, a remote-tracking branch or a tag reaches it, so a commit an amend or a reset left behind claims nothing (#251); candidates are resolved by object id only, never as a ref name. Every other stored commit (no longer reached, or reported in another worktree) claims nothing but still bounds the commit after it, and so does a commit of this run that nothing reaches.
    - The rescue runs only when the run read a commit, recorded something new or found the rescue pending, and only once every record of the family has been read to its end: it is skipped and left pending (a flag in the root cursor's carry) while the deadline cut any record short or a member failed, because a commit in what is left may be earlier than the commits read so far. `cvc.linkWindow` governs the time-window linker, not the rescue, as in 0.7.x.
    - Hook runs therefore reach the links that one manual `--transcript` run reaches. Links are `generated`, recorded through the existing relation and the trusted batch path, so the wire format is unchanged. The deprecated `claude_code::ingest*` entry points keep 0.7.x's linking, from the commits their own run read, held to the same reachability since 0.8.0.
    
- **The subagent relation.**
    
    - Claude Code encodes a subagent's parent in the subagent's id (`<session>:agent-<id>`). That is not generalised, because it requires the parent to be known the first time the child is seen and cannot express depth, the spawning call or a fork. For the other agents the relation is the local `conversation_relations` table (child, parent, kind `subagent` or `fork`, the harness, the spawning response and call where the agent records them, the kind of evidence, and the time): ids only, written in the same transaction as the child's thoughts, from exact evidence in the agent's own record or payload and never from a guess. The same relation again does nothing (a missing spawning call may be filled in once). A different parent, a conflicting spawning call, a cycle or a chain deeper than 8 is refused: it fails that child's ingestion and is reported, and the stored relation is never overwritten. When the conflict is met while recording the parent's batch, the parent's thoughts are still committed and the stored relation is kept.
    - A session family is an explicit set rooted at one conversation, never a prefix match: for Claude Code, the session and the subagent transcripts found beside it; for the others, the root and its recorded `subagent` relations, recursively. A fork is never family, because a fork does not share the commits of its source. The commit rescue and the family's lock use it.
    - Readers show the relation only where they have it. `cvc conversations` and the interactive view show which agent recorded a conversation and nest a subagent under its parent, from the relation, and for Claude Code from the id's `:agent-` form. FORMAT 5 carries no relation, so the Reviewer shows a new agent's subagents as separate conversations labelled with the agent; nesting them there waits for a later format version.
    
- **Reasoning provenance.**
    
    - Reasoning with no marker is "reasoning as the agent exposed it". It is never called the full reasoning: the provider may have summarised it without saying so, and Claude Code's thinking may be such a summary. Only where the agent's own record says that the text is a provider's summary of reasoning that it withheld or encrypted (Codex's summaries; OpenAI models' reasoning through OpenCode) is the text stored behind an in-band marker, `[cvc: provider summary of the model's reasoning ~cvc-<16 hex digits>]`, two newlines and then the text.
    - The marker follows the pattern of the stimulus encoding (version 2) of 10.5.1. Its token is `~cvc-` and the first 8 bytes, in hex, of SHA-256 over `"cvc.reasoning-boundary/v1"`, a zero byte, the interaction id, a zero byte, the kind's name, a zero byte and a candidate number `c` (4 bytes, big-endian), using the smallest `c` in 0 to 63 whose token occurs nowhere in the text. A reader (`cvc_core::reasoning::read`) trusts it only when it opens the text and the token verifies against the interaction's own id; anything else is shown as reasoning the agent exposed. It is added by the seal after the last scrub and after bounding, so it sits outside the text's size bound, it is never added to a withheld note or to empty text, and later scrubs leave it byte for byte.
    - It is a consistency check over public values, not a signature: a publisher can add or remove it, and a reader's label shows what the data says, not who wrote it. Imitating a marker can only make a reader understate, since an unmarked text is never called full.
    - It is in band, so **FORMAT 5 is unchanged**: `model_cot` stays a string, and 0.7.x clients and the deployed Reviewer read 0.8 data (and show the marker as part of the text). The agent is likewise read from the conversation id's prefix, not from a field.
    - Encrypted reasoning, provider signatures and redacted thinking content are never stored. Each record reader drops them before the planner sees a record; Claude Code's `redacted_thinking` blocks are dropped without a placeholder.
    
- **Namespacing and the reserved id prefixes.** Interaction ids are derived from the harness, the conversation id and the response key (domain-separated per harness, and byte for byte the 0.7.x derivation for Claude Code). A conversation id is the agent's own id for Claude Code (unprefixed, because ids are never rewritten) and `<harness>:<agent id>` for the others (`codex:<thread id>`, `opencode:<ses_…>`, `cursor:<conversation_id>`, `antigravity:<conversationId>`), at most 256 bytes, never containing `:agent-` when prefixed. The prefixes `claude-code:`, `codex:`, `opencode:`, `cursor:` and `antigravity:` are reserved in any letter case: the capture boundary lets only that harness's ingestion create a conversation under them, so MCP `commit_thought`, `cvc run` and the editor are refused. An agent label read from an id is the publisher's claim, not proven provenance.
    
- **Local tables, capture sources and the two opens.**
    
    - Three tables are local only and are never projected or published: `harness_cursors`, `conversation_relations` and `harness_commit_evidence`. They hold positions, ids, digests, the record's path (for Claude Code, the absolute transcript path) and flags, and no captured text; see [Privacy.md](Privacy.md). Deleting an interaction deletes its evidence rows (a foreign key with `ON DELETE CASCADE`), so `cvc delete-local` and tombstones leave the commit it reported linking nothing more; a session's cursor and relation rows survive without text.
    - The `interactions.capture_source` column keeps a shape check (a short lowercase name), and the allowed values (`mcp`, `vscode_passive`, `vscode_explicit`, `cli_run`, `sync_import`, `legacy`, `claude_code`, `codex`, `opencode`, `cursor`, `antigravity`) are checked by `BEFORE INSERT` and `BEFORE UPDATE OF capture_source` triggers, so that adding an agent is a trigger change in one transaction and not a table rebuild. Claude Code still stores `claude_code`. Moving to triggers rebuilt `interactions` once, with every row copied unchanged; the rebuild also records the marker that 0.7.x's own migration looks for, so a 0.7.x binary does not rebuild the table back.
    - There are two opens of the store. A default open (hooks, the language server, MCP) never runs the one-time rebuild on a database that already holds thoughts and was already widened by 0.7.x, because it holds the write lock for as long as the copy takes. Operator commands that a person runs and waits for do run it: `cvc status`, `cvc init`, `cvc privacy acknowledge-capture` and `cvc privacy status`, `cvc ingest` without `--hook`, and `cvc harness install`. Until it has run, Claude Code capture keeps working and capture by another agent is refused with a message that says to run `cvc status` once.
    
- **The drift rule** (`harness/drift.rs`). An agent changes its format without notice, so every adapter follows the same rule. An unknown major format, or a shape the adapter cannot read, fails loudly, and nothing of that record is written. An unfamiliar block, part, step or item inside a well-formed record is kept as a placeholder naming its type, never its content, and counted in the ingest report. A record type that carries no conversation content is skipped and counted. Claude Code keeps its own placeholder spelling (`[<type>]`, unsanitised) so that the bytes it has stored do not change; the other agents sanitise the name. Fixtures follow the same rule (`cvc-core/tests/fixtures/README.md`).
    
- **Liveness trade-offs.** These follow from failing closed and linking only on exact evidence; they are not bugs to work around.
    
    - A family member that keeps failing to ingest blocks that family's commit rescue until it is fixed, because the rescue needs the whole family read. The failure is returned on every event, so it is visible, and nothing is linked wrongly meanwhile.
    - A stored commit that `git gc` has removed, so that Git can no longer resolve it, stops bounding the segments.
    - A response that no hook budget can afford to read waits for an operator's run and is flagged as a backlog.
    

#### 10.5.1 Claude Code

Claude Code is the one harness this build captures, through `cvc ingest claude-code`. It runs on the engine of 10.5.0; what follows is specific to it. Its coverage is one of the two legacy channels that every acknowledgement covers, so a 0.7.x acknowledgement covers it.

- **Concept:** Capture from the session transcript Claude Code writes, driven by Claude Code's documented lifecycle hooks.
    
- **Mechanism:**
    
    - **Setup:** `cvc harness install claude-code` writes `PostToolUse`, `Stop`, and `SessionEnd` hook entries into the checkout-local `.claude/settings.local.json` with the absolute path of the `cvc` binary (a hook environment cannot be assumed to have `cvc` on `PATH`) and keeps that file out of Git through an entry in the repository's `info/exclude` (added whenever it is missing, even where a `.gitignore` rule or the user's global excludes file already ignores the file, so the file stays excluded if those change), and warns when a `.gitignore` rule in the checkout overrides that entry. The settings file is per checkout, but the install is per repository, so it does more:
        
        - _Record:_ the binary path is also written to `<common git dir>/cvc/harness/claude-code.path`: one absolute path and a newline, shared by every worktree, mode `0600`.
        - _Git hook:_ a managed `post-checkout` block uses that record to write the same entries into each new worktree (`git worktree add`, Claude Code's worktree option; `--no-checkout` worktrees get nothing). The block is POSIX shell, wrapped in versioned begin and end markers (`# CVC Hook: post-checkout begin (v5)`), so that installing is idempotent and an older block is replaced in place rather than appended a second time. It acts only for a checkout from the null ref with the branch flag set, which Git also passes when a switch leaves an unborn (orphan) branch; the block cannot tell the two apart, so it starts the recorded binary in both cases, and the binary does nothing in the main worktree. It runs the recorded binary directly and does not look `cvc` up on `PATH` or `HOME`, because a stale `cvc` there would be found first. It refuses a record that is a symlink, or in a symlinked directory, and starts nothing; every other record it cannot use (unreadable, empty, not an absolute path) it reports on one line. It cannot check the record's owner or mode portably, so those checks (below) govern what is written into settings, not which program the hook starts: the trust boundary is write access to the common Git directory, which also lets anyone edit the hook itself.
        - _Checks:_ the binary acts only in a linked worktree, never in the main worktree, so the unborn-branch case is closed in the main worktree and remains only inside a linked one. It installs only when the recorded file exists and is executable, the record is owned by the user and not writable by others, the capture acknowledgement is granted, `.claude` in the worktree is a real directory, Git does not track `.claude/settings.local.json`, Git ignores that path once CVC's `info/exclude` entry is added (CVC asks Git itself, with `git check-ignore` in the worktree), and nothing exists at that path yet; propagation only ever creates the file and never merges into one. Otherwise it prints one line and does nothing. A `.gitignore` rule in the worktree takes precedence over CVC's `info/exclude` entry; where one stops Git ignoring the path, the entry is still added, but neither the file nor the `.claude` directory is created. Propagation likewise creates nothing when Git cannot be asked (for example, `git` cannot be run from the hook, or Git gives no answer). A manual `cvc harness install claude-code` runs the same checks on the checkout it is run in, except the last two: it refuses, exits 1 and changes nothing when the file is tracked or `.claude` is a symlink or a file, it merges into an existing settings file, and it still installs where Git does not ignore the file, printing a warning to stderr.
        - _Exit status:_ Git takes its exit status for the checkout from the hook, so the block always succeeds and restores the status of any user hook it was appended to. A hook file that is not a shell script is never appended to.
        - _Uninstall:_ `cvc harness uninstall claude-code` removes the record as well as this checkout's entries. Every other worktree that still carries entries is listed, not touched.
        
    - **Plugin distribution:** The same hooks also ship as a Claude Code plugin, `cvc`, from the Claude Code plugin marketplace `kronkel` that this repository hosts (`.claude-plugin/marketplace.json`; the former `volute` marketplace stays for one release, v0.8.0, as `.claude-plugin/legacy-volute/marketplace.json`, with a deprecation notice and the same plugin at the same tag; the plugin's files are in `plugins/claude-code/`). Installed at the default user scope its hooks run in every Claude Code session on the machine, in every project and worktree, with one install and updates through `/plugin`; the marketplace pins the plugin to the CVC release tag, so plugin changes arrive with each CVC release. It carries no consent of its own: its hooks never run the acknowledgement, share or publish commands, and installing it changes no consent state. Those commands accept their phrase only at an interactive terminal, which is a confirmation step, not a security boundary (see [Privacy.md](Privacy.md)); the capture acknowledgement still gates every record. Because that acknowledgement is per repository and shared by every capture channel, installing the plugin starts Claude Code capture, for sessions started there, in every repository that already holds one. That acknowledgement is stored in `<common-git-dir>/cvc/privacy.json` as the notice version (`capture_acknowledged_version`) together with `capture_acknowledged_binding`, a SHA-256 of the canonical path of the common Git directory and the user (the real uid on Unix, `USERNAME` on Windows), and it counts only where both match, so a copied or moved repository, another user, or an acknowledgement from cvc 0.7.0 or earlier (which has no binding) reads as not acknowledged.
        
        - _Release-tag pinning:_ the marketplace entry is a `git-subdir` source pinned to the CVC release tag (`ref`, for example `v0.7.1`), checked by CI and the release gate. The plugin's files come only from the release tag. The catalog entry that names that tag is read from `main`, and CI requires it to name this repository, this path and the tag of the current version, with no other fields. Plugin changes reach users with each CVC release, once they run `/plugin marketplace update volute` (or auto-update, if they turned it on).
        - _Hooks:_ `PostToolUse`, `Stop` and `SessionEnd` run `cvc ingest claude-code --hook` (30 s timeout), the same events and command as the per-checkout install, through the wrapper `/bin/sh "${CLAUDE_PLUGIN_ROOT}/scripts/run-cvc.sh" ingest claude-code --hook`, followed by the guard `; s=$?; [ "$s" -ne 2 ] || s=1; exit "$s"`, which turns exit status 2 into 1, because Claude Code treats 2 as blocking. The wrapper finds `cvc` only in absolute directories on the `PATH` Claude Code runs hooks with. Relative entries (empty, `.`, `bin`, a literal `~`) are skipped, so a project cannot supply `cvc` through them. Absolute directories on the user's `PATH` are trusted, including ones their tools add for a project, such as direnv, an activated virtualenv or `node_modules/.bin`. Because `/bin/sh` is an absolute path, a project cannot supply the shell either. The per-checkout entries pin an absolute path instead. A `SessionStart` hook (startup and resume) runs `/bin/sh "${CLAUDE_PLUGIN_ROOT}/scripts/check-cvc.sh"`, which is designed not to block the session (it always exits 0). It shows the user one line, as a `systemMessage` that, per Claude Code's documentation, is not added to Claude's context, in four cases: `cvc` is not on the `PATH` Claude Code runs hooks with, the only `cvc` there is in a relative entry (which the wrapper does not use), a `cvc` is found but cannot be run (for example an npm-installed `cvc` whose `node` is not on that `PATH`), or the `cvc` there is older than the plugin needs (0.7.1 or later). Otherwise it prints nothing. The version case is detected by a capability probe rather than a version comparison: the script pipes a payload whose working directory and project directory do not exist into `cvc ingest claude-code --hook`, which 0.7.1 and later accept with exit 0 and no output. An older build rejects the input, which names no session or transcript, so it records nothing either, and the check tests the behavior the plugin depends on (an older `cvc` would otherwise report errors in every project without CVC).
        - _`PATH` versus an absolute path:_ the per-checkout entries pin an absolute binary path because a hook environment cannot be assumed to have `cvc` on `PATH`. A plugin ships as one static definition for every user, so it cannot record a machine-specific path and resolves `cvc` through the absolute directories on the `PATH` Claude Code sees. That is the trade: one install per machine and no per-worktree propagation, against a requirement (CLI 0.7.1 or later) that `cvc` be reachable in an absolute `PATH` directory and recent enough, which the `SessionStart` check makes visible. It is reported even in a checkout that has per-checkout entries, where it is accurate: those entries still capture, and only the plugin cannot. While `cvc` is missing from that `PATH` (or reachable only through a relative entry), every `PostToolUse`, `Stop` and `SessionEnd` event also shows a non-blocking hook error, in every project, besides the single `SessionStart` message: `cvc: command not found in an absolute PATH directory (the cvc plugin does not use relative PATH entries)`. If the first `cvc` on that `PATH` is the npm launcher (a Node program that, on each run, compares `~/.cvc/bin/cvc` with its package and may download a release before running the binary), every event pays its start-up cost, so users put `~/.cvc/bin` ahead of npm's global bin directory (see the plugin's README). Someone who cannot or will not meet the requirement, or who wants capture confined to named checkouts, uses the per-checkout install.
        - _Which sessions, and silence elsewhere:_ a user-scoped plugin runs in projects that have nothing to do with CVC, so a session is routed by the repository it was started in. Hook mode takes that start repository to be the one that contains Claude Code's project directory (`CLAUDE_PROJECT_DIR`, which Claude Code gives every hook); any of its worktrees counts, and so does any subdirectory. The session is recorded there in full, including work it does in other directories (`/add-dir` folders, other repositories it moves into) and its end, wherever its working directory is by then. The hook's working directory only decides which of that repository's worktrees a response is attributed to. A session started outside an initialized repository (in a parent folder, or in another project) is not recorded, even when it later works inside one, and another repository that a session visits receives nothing. If Claude Code provides no `CLAUDE_PROJECT_DIR` (older versions, or a manual run), the hook's working directory decides; if it is set but empty, nothing is recorded. That is the scope the per-checkout install has too, since Claude Code loads a checkout's settings only for sessions started there. When the start location is not in an initialized repository (not a Git repository, `cvc init` never run, a bare repository, a directory that no longer exists, or a repository owned by another user, which Git refuses), hook mode exits 0 and prints nothing. Each event still costs the `sh` wrapper and one short `cvc` process that reads the hook's JSON input from stdin (up to 1 MiB, in memory; for `PostToolUse` it includes the tool's arguments and output) to find the working directory, then exits. It reads no transcript, opens no CVC database, writes no file and uses no network, and the input is discarded on exit. A `.git` entry that Git cannot open (for example a dangling gitfile) still reports an error that names the path. An initialized repository without the capture acknowledgement still fails visibly (`consent-required`), and no failure uses the blocking status 2. A repository where `cvc init` was never run is silent too, so forgetting `cvc init` gives no message. Other agents run the same hooks with their own payloads: Cursor loads Claude Code's hook settings (and possibly its plugins) by default and sets `CLAUDE_PROJECT_DIR` itself, and Antigravity's CLI can import Claude Code plugins. So before it looks for a repository, hook mode classifies the payload by its top-level keys only (a tool's input, nested below, can carry any key): a top-level key that Claude Code does not send marks another agent's run, which exits 0 silently having read nothing but stdin. The keys are an explicit list: Cursor's `cursor_version` (which every Cursor hook input carries), Cursor's `conversation_id` only in a payload without `session_id`, and Antigravity's `hookEventName`, `toolCall` and `lastUserInput` (documented in its changelog) and `conversationId`, `transcriptPath` and `workspacePaths`; never a pattern such as "any camelCase key", which a future Claude Code key could match and so silently stop all capture. `CLAUDE_PROJECT_DIR` proves nothing about the caller and is not consulted for this. After the capture acknowledgement check and before the store is opened, hook mode opens the transcript once (on Unix with `O_NOFOLLOW | O_NONBLOCK | O_NOCTTY`, refusing a handle that is not a regular file) and reads it up to its first complete, non-blank line, at most 1 MiB (`FIRST_ENTRY_BYTES`). Only a positive match with another agent's format counts as foreign: Cursor's (a top-level `role` and no `type`), Antigravity's steps (a top-level `step_index`) and Codex's rollout envelope (`type` `session_meta` with an object `payload`). A Claude Code entry is a JSON object with a non-empty string `type` (what every entry kind in the Claude Code 2.x transcripts CVC supports carries, and the first thing the parser requires), so an unsupported major version or an unknown chained shape still fails loudly. Anything else (invalid JSON, a cut-short line, a byte order mark, a non-object, a `type` that is not a string, a first line that does not end within the bound) is left to the parser, which reports it, so that a damaged Claude Code transcript is never passed over. A foreign first entry is passed over silently only when something else corroborates it, `CURSOR_VERSION` being set or the transcript's file stem differing from the payload's `session_id` (Claude Code names its transcripts `<session_id>.jsonl`), and otherwise fails visibly with `IngestError::NotClaudeCode` ("not a Claude Code transcript"), so that a foreign-shaped line prepended to a session's own transcript cannot silence it. `cvc ingest claude-code --transcript` always fails on a foreign first entry with that error, which is distinct from the version-pinning errors. `CURSOR_VERSION` in the environment is a weaker signal, since a Claude Code session in Cursor's integrated terminal may inherit it (not verified), and it never silences a well-formed run: besides corroborating a foreign first entry, it only turns a payload that is oversize, unreadable or not the JSON Claude Code sends, a payload without `session_id` or `transcript_path`, and a transcript with no complete entry yet (which the next event reads), into silence.
        - _Both routes at once:_ per Claude Code's documentation, a plugin's hooks are not de-duplicated against settings-file hooks, and they run in parallel. In a checkout whose `.claude/settings.local.json` carries CVC's entries, both hooks therefore run for each event, and installing both is supported. CVC serializes ingestion of a session with a per-session lock in the repository's CVC directory. The second run finds nothing new, because ids are deterministic and the cursor has advanced. Ingestion is idempotent (below): thought ids are derived from the session and response, so a second run over the same event adds no duplicate thoughts. The cost is one more short `cvc` process per event.
        
    - **Ingestion:** Each hook runs `cvc ingest claude-code --hook`: a fresh process that finds the session's start repository (from Claude Code's project directory, see above) and the worktree to attribute to (from the hook's working directory), reads the JSONL transcript from a per-session byte cursor stored in the local database, in batches that each commit with the cursor (10.5.0), and records every closed assistant response (all entries of one API request) as one interaction. The stimulus (a person's text, a subagent's task, harness-injected context, a compaction summary, and tool results) becomes `user_prompt` as ordered, typed parts (see *Stimulus encoding*), exposed thinking becomes `model_cot`, text becomes `model_response`, `tool_use` blocks become tool executions carrying the status of their `tool_result`, and in-worktree Read/Edit/Write paths become context items (a Read's `offset` and `limit` give its item a line range; the model chooses both numbers, so they are held to `1..=2147483647` and never wrapped, a number below 1 gives no range, and a range with a negative line that an earlier version stored is published without it). A response is closed when all of its tool results are present, when the conversation has visibly moved on, or on `Stop`/`SessionEnd`.
        
    - **Server-side tools:** A tool the model provider runs (`server_tool_use`: web search, web fetch, code execution) never gets a user-side `tool_result`. The API delivers its result inside the same assistant message, as a block whose type ends in `_tool_result`, matched to the call by `tool_use_id`. Such a call is recorded as a `server:<name>` execution with `tool_protocol` `"server"`, and its status is taken from that block: `failure` when the block reports an error (its `content` is an error object carrying an `error_code` or a `type` ending in `_error`, or it sets `is_error`), when a code execution's `return_code` is a non-zero integer, or when no result block arrives in the response; `success` otherwise. Only a `[<block type>]` placeholder reaches `model_response`, never the result's content, which is third-party text. Records written by 0.7.0 predate this: they looked for a user-side result a provider-side call never has, so they carry `tool_protocol` `"native"` with a `server:` name and status `failure` whatever happened. Rows are never replaced, so they stay as written, and readers treat that combination as "result not recorded" rather than as a failure.
        
    - **Stimulus encoding (version 2):** `user_prompt` holds the stimulus as ordered parts of five kinds: `prompt` (a person's text, including the `[image]` and `[document]` placeholders and Claude Code's interruption lines), `task` (in a subagent conversation, the text its delegating agent sent: no person types into a subagent), `meta` (context the harness injected), `compaction_summary`, and `tool_result` (named for the tool and flagged `error` when the harness flagged it). Version 1 joined the parts with bracketed prefixes that tool output could imitate, so a reader could not tell a person's words from text a tool returned. Version 2 starts every part with a marker that carries a *boundary token* `B`: `~cvc-` followed by 16 lowercase hex digits, the first 8 bytes of SHA-256 over `"cvc.stimulus-boundary/v2"`, a zero byte, the interaction id as 36 lowercase ASCII characters, a zero byte, the *shape* (the part kinds in order, joined by commas, a failed tool result still being `tool_result`), a zero byte, and a candidate number `c` as 4 big-endian bytes. The writer uses the smallest `c` in 0 to 63 whose token occurs in no part's content and no tool name. Markers are `[prompt B] `, `[task B] `, `[meta B] `, `[compaction summary B]` and a newline, and `[tool_result NAME B] ` or `[tool_result NAME error B] `, each at the start of the text or after a blank line; `NAME` is the tool's name when it matches `[A-Za-z0-9_.:-]{1,200}`, `unknown-tool` when it does not, and `redacted-tool` when the scrubber would change it. A reader (`cvc_core::stimulus::read`) trusts a marker only when the text opens with one, every occurrence of its token sits where the writer puts one (a marker, a `…[cvc: truncated N bytes B]` or `[cvc: withheld B]` note, or the closing `[cvc: omitted N parts B]` note), and the token equals the boundary recomputed from the interaction's own id and the parsed shape. Text that carries such a token but does not verify is shown as one block and never parsed as version 1; text with no such token is version 1 (or text no harness wrote) and reads exactly as before, so stored rows and published nodes are never rewritten. Tool output that imitates a marker stays content. The token is a consistency check, not a signature: it is computed from public values, so it exposes tool output that imitates the structure (the interaction id does not exist until after the output was written) and stored text changed without recomputing it, and it does not authenticate who wrote the text. Tampering with an agent's transcript before capture is not a threat this encoding addresses.
        
    - **Bounds:** Each part is scrubbed in full before it is cut, and each tool name on its own, so no detector sees half of a secret. A part that cannot be scrubbed (more matches than the per-value limit, larger than the scrubber's limit, or beyond the 8 MiB a single stimulus may ask the scrubber to read) is recorded as a `[cvc: withheld B]` note and the other parts are kept; one part never stops the capture of the session. A tool result then keeps at most 6 KiB of its head and 2 KiB of its tail around a note that says exactly how many bytes were removed, and the whole stimulus fits 64 KiB: markers and notes are reserved first, tool results shrink evenly (never below 256 bytes each) before a person's text is cut, and parts that still do not fit, or come after the 512th, are summarized by one closing note. A cut never lands inside a `[CVC_REDACTED:v1:…]` marker or a multibyte character. The model's text (`model_response`), its reasoning (`model_cot`) and the arguments of its tool calls get the same treatment where the capture is built, and so does a title Claude Code recorded: each is scrubbed in full with the capture's policy and only then bounded (256 KiB for the text and the reasoning; 16 KiB per string, 64 KiB per call and 2 MiB per response for tool arguments, kept valid JSON; 120 bytes for a title; a cut never lands inside a character or a redaction marker), so no size limit cuts a secret in half, and one the scrubber cannot process is recorded as `[cvc: withheld N bytes that could not be scrubbed]` (text) or `{"bytes":N,"cvc_withheld":true}` (arguments, valid JSON with its keys in alphabetical order like the `cvc_truncated` form; `N` is the number of bytes that were withheld) instead of failing the capture, so no single field holds a session's cursor back. A response is also captured within what the capture boundary takes: its first 255 tool calls and 256 context items, with a last tool record (`tool_protocol` `"cvc"`, `tool_name` `cvc-omitted`, arguments `{"context_items":M,"cvc_omitted":true,"tool_calls":N}`) when calls or items were left out, a context path scrubbed in full and left out when it cannot be, and, for a capture the boundary refuses all the same, a stand-in with the same id, the stimulus, a withheld-response note and no calls or items (or, when not even that can be stored, a skipped and counted response), so that a capture the boundary refuses cannot hold back the cursor, which only moves when a whole batch is stored. The scrub budget of a stimulus counts bytes actually scanned, and a person's text and a subagent's task are scrubbed before tool output. When the text is scrubbed again (a harness capture's final pass, a push's validation, an import) a verified stimulus is scrubbed part by part around its markers and notes, so a detector cannot reach across a part boundary and the text comes back byte for byte when nothing needed redacting.
        
    - **Identity:** Interaction ids are derived deterministically from the session id and request id, so ingestion is idempotent and never replaces rows (replacing would drop links already earned). The conversation id is the Claude Code session id; a compaction boundary's logical parent keeps the chain continuous. The conversation title follows Claude Code's: a user-set `custom-title` outranks a generated `ai-title` (the legacy `summary` counts as generated), and the first prompt stands in until either exists.
        
    - **Pinning:** The parser is pinned to transcript major version 2 and fails loudly, writing nothing, on another major version or an entry whose shape is unknown; entries outside the `uuid` chain are bookkeeping and skipped whatever they carry (2.1.300 caches request messages as chain-less `api-request-blob` entries), and a chained entry of an unknown type is refused if it carries a message. A content block of an unfamiliar type inside a well-formed message is kept as a placeholder naming the type, never its content, and counted in the ingest report: Claude Code adds block types within a major version (`fallback`, a model-switch marker carrying no content, is skipped outright), and refusing a whole session over one of them would lose everything the session recorded.
        
- **Linking (0.8.0, #256):** Claude Code's thoughts are linked to a commit only by the commit evidence of their own session's transcript (the rescue below), never by the post-commit linker's time window or path overlap (`HarnessId::links_only_by_own_commit_evidence`, now true for every harness). Through 0.7.x the window linked every floating Claude Code thought of the worktree without context items as `temporal`, and one response whose context paths overlapped the commit pulled its whole session in as `generated`, so a finished session's later responses, or a turn undone with `/rewind`, could be claimed by a commit the session never made. A commit a person makes by hand from Claude Code's edits now links that session's thoughts only when the session's own output names it. Stores are append-only: links recorded before 0.8.0 are kept, and only commits made afterwards follow this rule. Known gap: responses a `/rewind` undid are not yet recognised in the transcript, so a commit the same session makes later can still claim them through the rescue, as reasoning since its previous commit.

- **Benefit:** Threaded session capture from the harness transcript without model cooperation, subject to scrubbing, size bounds and placeholders for unfamiliar blocks. The response that *ran* `git commit`, written before the commit exists, and the session's reasoning before it, are linked directly from the transcript: ingest reads the commit the session's own Git tool call created (from git's `[branch sha]` summary, from the `to commit <sha>` line CVC's post-commit hook prints into that same output, from a line-leading hash as `git log --oneline` prints, or from a full hash; the hook names the commit on every commit in a harness-installed checkout, and on every commit made from an agent's session (recognised by the marker the agent sets for its shell commands, `HarnessId::commit_marker`: `CLAUDECODE=1`, `CODEX_THREAD_ID`, `OPENCODE_SESSION_ID`, `CURSOR_AGENT=1` or `ANTIGRAVITY_AGENT=1`) in a repository whose capture acknowledgement covers that agent's channel (which covers plugin and other user-scoped installs; the marker only decides that the line is printed and never links anything by itself), precisely so a quiet `git commit -q` still leaves this evidence), verifies the SHA against the repository (by object id: existence, a plausible time, and reachability from HEAD, a branch, a remote-tracking branch or a tag), and links that response and the still-floating reasoning since the previous commit to it as `generated`, segmented per commit and idempotent across re-ingests. This is exact, locally observed evidence, not the cross-session timing heuristic the linker is forbidden to use; it is recorded through the existing `generated` relation, so the wire format is unchanged. Subagent (Agent tool) transcripts, which Claude Code stores beside the session as `<session>/subagents/agent-<id>.jsonl` with every entry marked as a side chain, are ingested in the same pass: each becomes its own conversation keyed `<session>:agent-<id>`, titled from its sibling meta file, with its own cursor. The commit-link rescue treats a session and its subagents as one family, because a subagent seldom runs `git commit` itself and the session usually commits what a subagent wrote: once the session and every subagent transcript are ingested, one rescue takes the commits that any of them created and links the still-floating responses of all of those conversations in the same worktree to them as `generated`, segmented per commit exactly as above and through the same trusted batch path. This is still exact, locally observed evidence within one Claude Code session (a subagent's entries carry the session id of the session that spawned it), not the cross-session timing heuristic: the family is the session's own conversation plus the subagent transcripts found beside it, never a match on the id's prefix, so no other session's conversation, and no other worktree's thought, is claimed, and a response that is already linked is left as it is. If a subagent transcript fails to ingest, the error is returned, on this event and on every later one until it is fixed, and the rescue waits, because it runs only once the whole family has been read (10.5.0). The deprecated `claude_code::ingest*` entry points, which no front calls, still rescue what was ingested before a failed member, as 0.7.x did. A subagent still running when the session commits has its earlier responses linked to that commit, the same timing approximation a session's own segments use. A session captured before this rescue is repaired with `cvc ingest claude-code --transcript <file> --rescan`, which reads the session and its subagents again from the start, ignoring their saved cursors: the thoughts already recorded are skipped (ids are deterministic, and a thought deleted locally stays deleted), and the links of every commit in the transcripts are derived again. The hook never rescans, but since 0.8 it reaches most of the same links: each batch stores the commits its responses reported, and later hook runs replay them in time order (10.5.0), so a subagent recorded in a later batch than its session's commit is linked to it. A cross-conversation edge from the spawning response to the subagent conversation is not recorded, because the schema has no such relation today.
    

#### 10.5.2 Codex (available, #190)

Codex is captured through `cvc ingest codex`, on the engine of 10.5.0; what follows is specific to it (`cvc-core/src/codex/`). Its channel is not a legacy one: an acknowledgement covers it only when it was given by a cvc that can capture Codex, which lists `codex` in `capture_acknowledged_channels` (an older acknowledgement reports `consent-required` until `cvc privacy acknowledge-capture` is run again).

- **Trigger:** Codex's lifecycle hooks (stable since Codex 0.124; checked against the hook schemas of Codex 0.177.4). `cvc harness install codex` writes four entries, each `<absolute cvc> ingest codex --hook`: `Stop` (the turn's end, taken as final, as for Claude Code), `SubagentStop` (a child thread ended), `PostToolUse` with the matcher `Bash` (near real time, so that a commit the session's own command made is linked from its record soon after, see *Linking*) and `SessionEnd` (a sweep; Codex allows it at most three seconds, so its entry has a 3-second timeout and its run a 2-second budget, against 30 and 20 for the others). The hook prints nothing on stdout on every path (Codex accepts empty output from every one of these events) and never exits with status 2.
    - _Scopes:_ `--scope project` (the default) writes `.codex/hooks.json` in every checkout of the repository, the main checkout and each linked worktree, because which file Codex 0.177.4 uses in a linked worktree differed between live runs (the first loaded no project hooks there; the second used the main checkout's file and asked for no approval there), and every checkout's own file covers both; it keeps them out of Git through the shared `info/exclude` entry, as for `.claude/settings.local.json`, refuses a `.codex/hooks.json` that Git tracks in any checkout, and skips, saying so, every checkout where `git check-ignore` does not say Git ignores the file (a `.gitignore` rule there overrides the entry, or Git gives no answer), so the absolute binary path is never written where a commit could carry it; with no checkout left it installs nothing. It also writes the record `<common git dir>/cvc/harness/codex.path` and the managed `post-checkout` block (version 5, which tries the Claude Code, Codex, OpenCode and Antigravity records each on its own, so that a record naming an older cvc does not stop the others, and runs a binary several name once; on a branch switch in a checkout that has a `.codex/hooks.json` it runs the Codex record's binary, which asks `git check-ignore` again and, when the new branch's `.gitignore` un-ignores the file or Git gives no answer, removes CVC's entries from it, the whole file when nothing else is in it (keeping the order of what stays, and the `.codex` directory), and says so in one line, warning instead when the file cannot be read; leaving an unborn branch gets the same check: fail closed, so the machine-specific path never stays where `git add` takes it; a file the branch tracks is left alone), so a worktree created later gets the file the way Claude Code's propagation works (10.5.1): create-only, never replacing a file that appears meanwhile (the file is linked into place, `link(2)`, or created with `O_EXCL` where there are no hard links), while the acknowledgement covers Codex, and only where Git says it ignores the file. `cvc harness status codex` reports each checkout, naming the `.gitignore` cause of a skipped one as a note, and calls the project installed when every checkout an install writes holds CVC's entries; uninstalling removes the entries from every checkout and clears the record, and keeps the `info/exclude` line (as for Claude Code). `--scope user` writes `$CODEX_HOME/hooks.json` (default `~/.codex`), so the hooks run in every repository the person opens with Codex and record only in those whose capture covers Codex. Only the person's own entries and CVC's are in those files; installing merges, uninstalling removes CVC's entries only, and a file left empty is deleted.
    - _Trust:_ Codex runs a hook only once the person has approved it in Codex's `/hooks` (Settings, Hooks in the app), and loads a project's hooks only in a project the person trusts. Codex records both in its own `config.toml`, which CVC never opens: CVC never approves its own hooks and never changes Codex's sandbox, approval or trust settings. `cvc harness install codex` says so, and `cvc harness status codex` notes that cvc cannot see whether the hooks were approved.
- **Where a session started:** Codex sends no project directory, so the start is the first line of the rollout the hook names (`session_meta.cwd`; the one case where hook mode reads a record's first line before the repository is known, 10.5.0). The hook's `cwd` picks the worktree. A rollout that is not one of Codex's own session records, a compressed one, a run with no rollout (`codex exec --ephemeral`) and Codex's housekeeping threads start nowhere that can be named, and record nothing. When the rollout is a subagent's, its root thread's rollout must start in the same repository, or the run records nothing.
- **The locator** reads only Codex's own session records, for hook payloads, `--transcript`, `--session` and `--scan` alike. Codex's thread index, `$CODEX_HOME/state_5.sqlite`, is read through `harness/foreign_sqlite.rs`: a regular file only, opened `immutable=1` with `SQLITE_OPEN_READ_ONLY` and `query_only`, so SQLite takes no lock, reads no write-ahead log, runs no recovery and creates or changes no file in Codex's directory. Only `threads.id`, `threads.rollout_path` and `threads.cwd` and the two ids of `thread_spawn_edges` are read. The index is a hint that may be stale (what Codex has not checkpointed is not seen), any SQLite error counts as no index, and where it answers nothing the session directories are searched by file name.
- **Reading:** a rollout is opened once per read without following a link, refused unless it is a regular file, and read in parts (its first line, the `turn_context` line whose position the cursor carries, and the window), so that a hook reads a plain rollout window by window. What is still read whole: a `.jsonl.zst` rollout, decoded in memory up to 512 MiB (its first line alone is read as a stream, stopping at the first newline); an operator's run, which reads each record to its end; placing a cursor in a replaced rollout, which walks its lines (each bounded at 64 MiB); and, outside `SessionEnd`, another thread's rollout of at most 16 MiB whose children a run needs to know; offsets count the decoded stream, so a cursor stays valid when Codex compresses a rollout or restores it. The cursor is a `JsonlCursor` with the identity of the rollout's first line (`file_id`) and the last ordinal read:
    - _Archived:_ an archived thread's rollout has moved to `archived_sessions/`; the index's `rollout_path` finds it, the identity is the same, and reading goes on from the cursor in the same epoch.
    - _Reverted:_ a rollout with another first line that names the prefix it keeps (`history_base`), or a revert file (`rollout-<time>-<thread>_<rollout id>.jsonl`, which only Codex's `thread/revert` writes) that keeps none (a revert to before the first turn writes no `history_base`), opens the next epoch (`reverted`) and is read from its start; the planner skips the inherited records and qualifies its positional keys with the file's identity. The responses the revert undid lie between the last kept record this file holds and its first own record; the time of its first line is not a bound, since Codex writes it when it reverts, so where the file holds no kept record the span reaches back to the thread's start. No rescue links a response in it. A rescan reads a revert file from its start even where an earlier cvc took it for a migration.
    - _Migrated or rewritten:_ a rollout with another first line, no `history_base` and a name that is not a revert file's (`codex migrate-rollouts`), or with the same first line where the cursor no longer lands on a line boundary, opens the next epoch (`migrated`, `rewritten`) and resumes after the last ordinal the cursor read, with the `turn_context` in force there carried by its position. A cursor with no ordinal (the legacy format) cannot be placed in the new file and resumes at its end, so nothing is recorded twice.
- **Parser and planner** (`rollout.rs`, `planner.rs`; #191, #192): they read the legacy envelope (content from `response_item`, `event_msg` only for turn boundaries) and the paginated format (content from `event_msg.item_completed`, `response_item` only for tool calls and their results), refuse the format before Codex 0.32, an unknown `history_mode` and a `cli_version` of another major version, group one interaction per sampling request (`token_usage_record`'s `response_id`, keyed `resp:<id>`, else `ord:<ordinal>` or `off:<byte>`), skip a thread's inherited records (`subagent_history_start_ordinal`, `forked_from_ordinal_exclusive`, `history_base`), and never record compaction or internal threads. Encrypted content, raw reasoning, `replacement_history`, `base_instructions`, the account fields of `session_meta` and harness context (`<environment_context>`, `AGENTS.md` instructions, Codex's own instructions and hook-injected text) are never read into a capture; harness context is counted instead. Reasoning is the provider's `summary` only, stored behind the marker of 10.5.0. A tool call's arguments are stored without encrypted or opaque values (a field whose name says it is encrypted, or a Fernet token such as the encrypted `message` Codex 0.177.4 records for `collaboration.spawn_agent`), each replaced by `[cvc: encrypted, not recorded]` under its own field name, and, for the delegation tools of the `collaboration` namespace, without any field their allow-list does not name (`[cvc: not recorded]`); there a `message` that looks encoded (at least 64 characters, no white space, only base64 or URL-safe base64 characters) fails closed and is replaced too. A Fernet token inside a larger text (arguments that are not JSON, a tool's output, a message another agent sent) is replaced, and only the token. A subagent's task is the plain-text part of the `agent_message` it was sent (Codex 0.177.4 encrypts the task itself and writes its header, the message type, task name and sender, in plain text; the encrypted part is recorded as `[encrypted]`); a root thread's `agent_message`, a child's report, is counted, not recorded, since the child's own conversation holds it. A code-mode `exec` script that is exactly one `tools.exec_command` call with a literal `cmd` (`text(await tools.exec_command({cmd: "…"}))`, other literal fields allowed) is read as that shell command, so its result, whose JSON carries the command's own `output`, is commit evidence even where Codex writes no `CommandExecution` item for it; any other script is JavaScript that cvc does not evaluate, so its command and the paths it touches are not known exactly and are not guessed (the `CommandExecution` items Codex does write still are commit evidence, and `apply_patch` inputs and `FileChange` items still give paths). The shapes are pinned to what Codex 0.160.1 and 0.177.4 wrote (structure only, never values); the legacy envelope follows Codex's documented types.
- **Conversations and the family:** conversation ids are `codex:<thread id>`. A hook run always ingests the session's root thread (the payload's `session_id`, which Codex 0.131 and later make the root's id in subagent events too), then its family: the subagents its rollouts record spawning (`CollabAgentToolCall`, `SubAgentActivity`), those the index records in `thread_spawn_edges` (all of them, nested ones included, in one run), and the child a `SubagentStop` names. A child's parent relation comes from Codex's own session records; a fork is recorded without a relation to its source, and a review is related to the thread that started it where Codex's own session records show it. A child is titled from its nickname and role.
- **Operator runs:** `--transcript <rollout>`, `--session <thread id>` (found through the index, else by file name) and `--scan` (every captured thread whose start directory is in this repository and that no root's family reaches, from the union of the index and the session directories' file names, one rollout per thread: the index is an aid that misses what Codex has not checkpointed) read each record whole. A scan that finds nothing says so.
- **Linking:** Codex's thoughts are linked only by the commit evidence of their own session's record (the rescue of 10.5.0), never by the post-commit linker's time window (`HarnessId::links_only_by_own_commit_evidence`, true for every harness, Claude Code included since 0.8.0). The window links every floating thought of the worktree without context items, and Codex's carry none, so in the first live run it handed a commit the responses another session wrote after its own commit and responses a revert had undone. The post-commit line for such a commit says that the session's next ingest links it, and still names the commit.
- **Commit evidence and the read-only `.git` (#193):** Codex sets `CODEX_THREAD_ID` for its commands (10.5.1's commit markers), and ingest reads the commit a session's own shell command created from its output (git's `[branch sha]` summary, or the `to commit <sha>` line of CVC's post-commit hook), from the paginated `CommandExecution` item or the legacy `function_call_output` text, and verifies it against the repository as for Claude Code. What Codex 0.177.4's sources and documentation say, not verified by running Codex:
    - Codex's default `workspace-write` sandbox keeps `<writable root>/.git` read-only, recursively, and a linked worktree's resolved Git directory too, so an agent's `git commit` inside the sandbox fails. It succeeds where it runs outside the sandbox: an escalation the person approves, an execution-policy rule that allows it (rules let a matching command run outside the sandbox without a prompt; for example `prefix_rule(pattern = ["git", "commit"], decision = "allow")` in `~/.codex/rules/default.rules`, a choice for the person to make, which CVC never writes), or `danger-full-access`. CVC's post-commit hook runs with the commit, so outside the sandbox it can write.
    - Codex runs hook commands with the filesystem access of the person who configured them, not inside the turn's sandbox (`core/src/hook_environment_executor.rs`), so `cvc ingest codex --hook` can write `.git/cvc`.
    - Codex's own Git helpers run with `core.hooksPath` pointed at a disabled directory (`git-utils/src/operations.rs`), and its baseline commits are made only in Codex's internal directories, never in a person's repository (`git-utils/src/baseline.rs`), so CVC's hooks never run for them; and ingest links only a commit the session's own tool output names and the repository resolves.
    - **Decision: the link is deferred to the session's next ingest.** Where a commit happens while the store is not writable (a sandbox that lets the commit through but not `.git/cvc`, a read-only mount), the post-commit hook writes nothing, prints no warning and exits 0; for a commit made from an agent's session (its marker set, capture acknowledged) it still prints `CVC: the CVC store is read-only here; nothing linked yet to commit <sha>.`, and otherwise one note on stderr. It tells by opening the store for appending, which changes nothing. The line lands in the agent's own record, so the session's next ingest, which runs outside the sandbox, links the committing response and the reasoning before it, as for any commit (10.5.0's rescue); with `-q` that line is the only evidence, without it git's summary is too. A commit no record names stays unlinked: on doubt, no link.
- **Known gaps:** a hook Codex does not run (not approved, an untrusted project, a timeout) records nothing until a later event or an operator run; a subagent still running when its root's turn ends (`Stop`) has its open response closed then, as for Claude Code; `codex exec --ephemeral` and Codex cloud tasks leave no local rollout; remote-executor and WSL paths are not normalised, so such a session records nothing; Codex calls its rollout "not a stable interface", so an unfamiliar shape fails loudly or becomes a counted placeholder (10.5.0's drift rule).

#### 10.5.3 OpenCode (available, #194)

OpenCode is captured through `cvc ingest opencode`, on the engine of 10.5.0; what follows is specific to it (`cvc-core/src/opencode/`). Its channel, like Codex's, is covered only by an acknowledgement given by a cvc that can capture OpenCode (`opencode` in `capture_acknowledged_channels`). Checked against OpenCode's source at v1.19.5 (`810c0eba`) and v2.2.6 (`dc2ffcf8`), and the structure of a database OpenCode 1.19.6 created; not by running OpenCode.

- **Trigger:** a plugin, `cvc-capture.js` (`opencode/plugin/`), one file for both plugin APIs: 1.x calls its `server` (`event` on `session.idle`, debounced; `tool.execute.after` for a `bash` call whose command runs `git commit`; `shell.env`, which gives the agent's shell `OPENCODE_SESSION_ID`, 1.x setting none of its own) and 2.x its `setup` (`event.subscribe` for `session.execution.succeeded`, `failed` and `interrupted`; `tool.hook("execute.after", …)`). Each trigger starts `<absolute cvc> ingest opencode --hook` detached and never awaited, with an allow-listed environment and `{session_id, hook_event_name, cwd}` on stdin (an idle still pending when OpenCode exits is started at exit, its payload passed through a file in a private, owner-only temporary directory); no handler returns a value, throws, or changes a tool's input or output. An idle run is final, a commit's incremental. The run's budget is 20 s, cvc's own (OpenCode does not wait for it). Without the plugin, CVC's post-commit hook starts the same run, detached, for a commit made with `OPENCODE_SESSION_ID` set where the acknowledgement covers OpenCode.
    - _Scopes:_ `--scope project` (the default) writes `.opencode/plugins/cvc-capture.js` in every checkout of the repository, the main checkout and each linked worktree, nested ones included, as Codex's project hooks are (10.5.2): OpenCode 1.19.6 loads only the plugin of the checkout it runs in, and a worktree nested inside the main checkout does not load the main checkout's (`opencode debug config` there shows `plugin: []`; live UAT, #268). Where 2.x also loads an ancestor's, a second trigger is harmless: the lock and deterministic ids make it a no-op. It keeps the files out of Git through the shared `info/exclude` entry, refuses a plugin file Git tracks in any checkout, refuses before writing anything when any checkout holds a file of that name that is not CVC's, and skips, saying so, every checkout where `git check-ignore` does not say Git ignores the file, so the binary's path is never written where a commit could carry it; with no checkout left it installs nothing. It writes the record `<common git dir>/cvc/harness/opencode.path` and the managed `post-checkout` block, so that a worktree created later gets the plugin as Codex's hooks propagate: create-only, while the acknowledgement covers OpenCode, and only where Git says it ignores the file; and a branch switch (or leaving an unborn branch) in a checkout that has the plugin runs the OpenCode record's binary, which removes CVC's plugin (never a file that is not exactly CVC's, never one the branch tracks, the directories staying) when Git no longer says it ignores it, with one line. `cvc harness status opencode` reports each checkout, `binary_for_new_worktrees` from the record, and the project as installed when every checkout an install writes holds the plugin; uninstall removes CVC's plugin from every checkout and clears the record. A run's links appear a few seconds after `opencode run` exits: the plugin starts the exit ingest detached. `--scope user` writes `$XDG_CONFIG_HOME/opencode/plugins/cvc-capture.js` (default `~/.config`). The file is the template with the binary's path as its one JSON string literal; cvc recognises its own file only while it is exactly that, refuses to overwrite any other file of that name, removes only its own, and refuses a linked directory or file. Uninstall defaults to the project scope.
- **The record:** `$XDG_DATA_HOME/opencode/opencode.db` (default `~/.local/share/opencode`, on every OS), or the file `OPENCODE_DB` names, refused when it, or the data directory, is a link or resolves outside the data directory. It is opened through `harness/foreign_sqlite.rs` (`open_live_allowing`), read-only, `query_only`, with a 250 ms busy timeout: while its `-wal` and `-shm` both exist, with `mode=ro` and `readonly_shm=1` (SQLite reads OpenCode's log and shared-memory index, takes shared locks and writes neither, not even read marks), otherwise `immutable=1`. Both go through a VFS that opens a database's files read-only and never creates or deletes one, so a sidecar that disappears before SQLite opens it fails the live open, and the database file alone is read instead. Each window (the session row, its messages and parts, and its children) and each family walk is read in one read transaction. A run that has read OpenCode's log does not go on reading the database file alone: if OpenCode closes the database during the run, the run's later reads (telling undone responses among them) fail, and the commit rescue waits for a later run. On macOS, only databases on APFS, HFS or UFS are read live: elsewhere SQLite would lock with a `.lock` file beside the database, so they are read as a snapshot, which takes no lock. On Windows, cvc's handles on OpenCode's log can delay OpenCode removing it when it closes the database until the read ends: a read holds them for one window, which a hook keeps within its 20-second budget (usually well under a second). Codex's thread index stays on `immutable=1`. The connection has an allow-list enforced by SQLite's authorizer: a statement naming any other table or column is refused while it is prepared. Allowed: the session tables' `id`, `parent_id`, `fork_session_id` and `fork_boundary` (2.x), `directory`, `title`, `version`, `agent`, `revert` and times; the message and part tables' ids, order, times and JSON; and `sqlite_master`'s `type` and `name`. Of other sessions a scan reads only id and directory, and a family walk ids and creation times. Columns an early 1.x lacks are read as absent. Every read is bounded: rows over 8 MiB are counted and never read, at most 5,000 messages and 10,000 parts per message, windows end at the engine's byte limit.
- **Layouts:** 1.x (`session`, `message`, `part`) and 2.x (`session_v2`, `session_message`, and `session_part` from 2.2), detected by the tables present; neither fails loudly. A database upgraded to 2.x keeps its 1.x tables while OpenCode copies each 1.x session, in one transaction, into the 2.x tables with the same session and message ids and creation times. Each session is read from one layout only, the one whose session row was updated last (the 2.x copy on a tie), so keys (`msg:<message id>`) and cursors agree across the copy and nothing is recorded twice. A session written by an OpenCode of a major version other than 0, 1 or 2 fails loudly.
- **Order and cursor:** messages by `seq` (2.x) or `(time_created, id)` (1.x), never by id alone (the time prefix of OpenCode's ids wrapped on 2026-08-14); parts by `ordinal` (2.x, `session_part` rows before inline `content`, as OpenCode reads them) or id (1.x). The cursor (`opencode-message` v1) is the last recorded step's `(time_created, id)`; a read starts at that message, kept as context, and a rescan never commits behind it.
- **Planner:** one interaction per closed step (`time.completed`, set on abort and error too); a final read of the session whose own idle started the run also closes a running step that a later assistant step follows (a step followed only by a queued prompt stays open). Stimulus: the person's message for a turn's first step (a `task` in a child session; 2.x's subagent preamble is stripped), the previous step's tool results for a later one, compaction summaries (1.x `summary: true` steps, 2.x `compaction` messages) as `compaction_summary`; OpenCode's own text (`synthetic`), mentioned agents and attachments (by MIME type) as `meta`; 2.x `system` and `skill` messages are harness context, counted and never recorded. A tool call left `pending` or `running` under a closed step was interrupted and is a failure. A fork's inherited messages (those up to a 2.x fork's `fork_boundary`, and any created before the session) are skipped. Provider metadata (OpenAI's encrypted reasoning, Anthropic's signatures), file data, error details (`responseHeaders`) and token counts are dropped as rows are decoded. Reasoning is marked a provider summary when OpenAI's metadata is on it.
- **Where a session started:** the session's own `directory`. The payload's `cwd` only chooses the repository to look in; a root is recorded only by a run in the worktree it started in. A root that started in another worktree is left to that worktree (a scan says how many), and one that started elsewhere, or outside any Git repository (OpenCode's `global` project), is passed over.
- **The family (#197):** a hook for any member climbs `parent_id` to the root while each parent's row is in the store, and ingests the root, then its child sessions level by level from their own `parent_id` rows (in creation order, to the relation depth limit), each in the root's directory. A child's relation is its row's, as store-index evidence; a child a `task` or `subagent` call names is related only when its own row names the calling session. A resumed child is one conversation. Forks are not children.
- **Reverts:** a pending revert ends the window before the message it starts at, and the cursor never passes it. The family's rescue never links a recorded response whose message OpenCode has since deleted (a revert, once the person prompted again, or a deleted session) or hides (a pending revert): `undone` compares the family's floating responses with the messages still there, and fails, leaving the rescue pending, when OpenCode's database cannot be read.
- **Commit evidence:** 2.x sets `OPENCODE_SESSION_ID` for its shell; the plugin sets it for 1.x. Ingest reads the commit a `bash` call created from its output (`[branch sha]`, or CVC's `to commit <sha>` line) and verifies it against the repository by object id, as for the other harnesses. OpenCode's responses are linked to a commit only by that evidence: the post-commit linker's time window never links them (`HarnessId::links_only_by_own_commit_evidence`), so another session's commit, or a person's, claims none of them.
- **Known gaps:** a run that finds no `-wal` and `-shm` reads the database file alone, which holds everything OpenCode has checkpointed (as it does when its last connection closes); a commit's own response is recorded, and its link made, by a later ingest; where 2.x keeps a subagent call's child id is not verified (the child's own `parent_id` is authoritative); full tool output that OpenCode spills to `tool-output/` is not read (what the database holds is recorded); a non-stable channel's `opencode-<channel>.db` is read only when `OPENCODE_DB` names it.

#### 10.5.4 Cursor (Grok Build) (available, #198; desktop app: work in progress)

> Status: the `grok` CLI was tested live. Cursor's desktop app is work in progress, experimental and untested against the real app.

Cursor is captured through `cvc ingest cursor`, on the engine of 10.5.0; what follows is specific to it (`cvc-core/src/cursor/`). Cursor was renamed Grok Build on 2026-11-30. One harness covers its desktop app (3.3x, Cursor's `hooks.json`, camelCase events) and its terminal agent, the `grok` CLI (2.0.x, its own `.grok/hooks/*.json` in Claude Code's matcher-group format, PascalCase events), which share the hook payloads of Cursor's format, the transcript layout, the session and prompt ids and the commit markers. Its channel is covered only by an acknowledgement given by a cvc that can capture Cursor (`cursor` in `capture_acknowledged_channels`). Checked against grok 2.0.25 (#199; fixtures in `cvc-core/tests/fixtures/cursor/v2.0.25/`); the desktop app's payloads are taken from Cursor's documentation and have not been run against this build, so the parser stays tolerant of them (unknown events are counted placeholders).

- **Trigger:** both products run hooks synchronously and wait for each. `cvc harness install cursor` writes, in every checkout (or with `--scope user` in `~/.cursor/hooks.json` and `~/.grok/hooks/cvc.json`):
    - `.cursor/hooks.json`, for the desktop app: one entry per event (`beforeSubmitPrompt`, `afterAgentThought`, `afterAgentResponse`, `postToolUse`, `postToolUseFailure`, `afterShellExecution`, `afterFileEdit`, `subagentStart`, `subagentStop`, `preCompact`, `stop`, `sessionEnd`), each `{"command": "<absolute cvc> ingest cursor --hook", "timeout": 30}`, merged with the file's own. An entry is CVC's only while it has exactly that shape and runs a `cvc` this install knows (the binary being installed, the one the repository's record names, or the running one). A file that holds a Claude Code matcher group, or whose `version` is not 1, is refused, because Cursor refuses a file that mixes the two.
    - `.grok/hooks/cvc.json`, for the CLI, whose own entries of a `.cursor/hooks.json` run only behind `[features] cursor_hook_entries` (off by default): the whole file is CVC's, one matcher group per event (`UserPromptSubmit`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `StopFailure`, `StopCancelled`, `SubagentStart`, `SubagentStop`, `PreCompact`, `SessionEnd`), and it is CVC's only while it is exactly what CVC writes. With the feature on, grok runs a Cursor entry and another hook with the same command once, and ingest merges what both formats report of one call or one prompt by their ids.
    - The project scope's other rules are Antigravity's (10.5.5): the shared `info/exclude` entries `/.cursor/hooks.json` and `/.grok/hooks/cvc.json`, a checkout where Git tracks a file or does not say it ignores it is skipped for that file, the record `<common git dir>/cvc/harness/cursor.path`, and the managed `post-checkout` block (version 6), which gives a new worktree both files, create-only, and on a branch switch removes CVC's hooks from a file Git would no longer ignore. Nothing is written into a worktree inside `~/.cursor` or grok's home, where the products keep their parallel agents' worktrees. Uninstall removes CVC's entries and file and nothing else, deletes a file left with nothing of the person's and the directories it created, and defaults to the project scope. CVC never writes either product's trust, permission or sandbox settings (grok's `trusted_folders.toml`): both run a project's hooks only in a folder the person trusts.
    - Every hook prints `{}` on every event and observes only: in the CLI a Cursor-format entry that prints anything but JSON denies the call, and `PostToolUse` output is read as a replacement of the tool's output, so nothing else is ever printed; no exit status 2, no `failClosed`, no before-tool or permission hook. A failure is visible (exit status 1, one stderr line), and neither product blocks on it.
- **The record is a spool** (`spool.rs`). The hooks deliver what the transcript lacks (a call's output and exit code, the desktop app's reasoning, the ids that tie a call to its prompt) once, so `record_event` keeps each event, read through the allow-list of `event::PAYLOAD_KEYS` into one shape for both formats (`event.rs`), with credential-named environment values replaced, scrubbed with the policy and bounded (the seal's own bounds), as one JSON line (`{v, received_ms, root, subagent, event}`) appended in one write, under the spool's own lock, to `<common git dir>/cvc/spool/cursor/<digest>.jsonl` (directory 0700, file 0600, opened without following a link, at most 256 MiB). The hook does this before it returns, so the events keep the order the agent sent them in, and opens no store. After a turn's stop it starts the ingest detached; at a session's end it ingests itself within 4 seconds, because grok ends every process its hooks started when it exits (observed with a headless `grok -p`, which exits right after `SessionEnd`).
- **Reading:** a `JsonlCursor` over the spool, with its first line as its identity. Each read first compacts the spool under its lock: what lies before the committed cursor is recorded, so it is removed (the cursor that commits then opens the next epoch, `EpochReason::Recreated`), and a spool left with nothing is deleted; `RecordSource::settle`, which the engine calls once a run's batches have committed, does the same for every spool the run read, so a session's last turn does not stay in the spool, and `cvc delete-local` of a Cursor thought does it for that conversation (only what is recorded; an open turn stays). `settle` learns whether the run read the whole family without a failure (`SettleRun::complete`) and its deadline, past which it leaves compaction to the next run; its failure is returned after a rescue's. A read under a hook's deadline waits for the spool's lock no longer than the deadline, reads and parses the transcript once a run, and, with less than a second left, plans nothing and leaves the window for a later run. An operator's final run leaves the open turn of a session with an event in the last 10 minutes open (`Window::live`), unless the window holds the session's end. Every directory component of a project hooks file (`.grok`, then `.grok/hooks`; `.cursor`) is checked for links before anything is read, written or removed there. A spool whose identity or line boundary no longer fits the cursor is read from its start in the next epoch; the deterministic ids skip what is recorded. A line of a newer spool format fails loudly; a line that is not one is skipped and counted.
- **Where a session started:** the first of the payload's `workspace_roots` (Cursor's format) or its `workspaceRoot` (grok's), else the hook's `GROK_WORKSPACE_ROOT` or `CURSOR_PROJECT_DIR`; the payload's `cwd` (or the first root) picks the worktree. A window of several roots is recorded in the repository of the first.
- **Parser and planner** (`planner.rs`): one interaction per generation, keyed `gen:<generation_id>` (grok's `promptId`). An event joins the generation it names; a tool event, which names none, joins the turn the spool is in. Events of both formats about one call merge by `tool_use_id`, and two prompt events of one generation are one prompt. A generation closes at its stop (`stop`, `Stop`, `StopFailure`, `StopCancelled`, `subagentStop`), when the next prompt starts another, at the session's end, or on a final run; an open one stays pending and the cursor rests on its first event, whose carry names the last recorded generation (the next one's parent, and a late duplicate event of it records nothing). Only a session's end, or an operator's run, is final: a run started by a stop must not close the next turn, whose events may already be arriving. Tool events from before any prompt (hooks installed mid-turn) join the generation the stop names; a turn whose generation is never named is counted, not recorded. The stimulus is the prompt (the text in `<user_query>`), each call's output as a `tool_result`, and a note where the conversation was compacted; reasoning is `afterAgentThought`'s text; the response is the turn's text from the transcript, matched to the turn whose calls include every call of the generation by id, with the hooks' last message (`afterAgentResponse`, `Stop.last_assistant_message`) after it when the transcript (which can lag behind the stop) does not end with it. A shell result's text is what the model read (`output_for_prompt`). An unknown event or transcript block is a counted placeholder; a payload of no known shape fails loudly, naming the key and its type.
- **The transcript** (`home.rs`, `transcript.rs`): `<home>/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` (grok's home is `$GROK_HOME`, else `~/.grok`), or the same layout under `~/.cursor/projects` (the desktop app, from the documentation), only when the path resolves there, read whole up to 64 MiB, and only for text: a transcript that cannot be read is counted and the turn is recorded without it.
- **Subagents (#200):** a subagent's spool carries a mark (`<digest>.subagent`: its id and its parent's, ids only), written by its parent's start event and by its own marked events, so that a scan, a hook and the locator never take it for a session's, whatever its first line: a hook naming a subagent ingests the session at the top of its family, and one whose parent is not known yet as a subagent. When a session is finished (a final run that read the whole family without a failure, within its deadline, leaves its spool empty), `settle` deletes the spools of its subagents that no relation confirms (the family's recorded relations, not the members that run happened to read), and the marks of members whose spools are gone. Every subagent is its own conversation (`cursor:<subagent_id>`, role `Subagent`): its events carry its own id as their session. The parent's `subagentStart` (or grok's `SubagentStart`) is kept in the parent's spool, and a copy goes to the subagent's spool, which gives the subagent's first turn its `task` when it has no prompt of its own (the desktop app fires `beforeSubmitPrompt` for top-level sessions only) and its title, and marks the spool a subagent's (a scan never records it as a session). The relation (kind `subagent`, evidence `parent_record`, the spawning generation's key, and `tool_call_id` where the desktop app sends a safe one) is written by the batch that records the spawning generation, only when the parent's own record confirms it: the event names this parent in `parent_conversation_id` (or none), and the call that started it (by the event's `tool_call_id`, else a subagent-starting tool such as grok's `spawn_subagent`) returned the subagent's id as a whole token or the parent's transcript directory keeps its copy (`subagents/<id>/<id>.jsonl` or `subagents/<id>.jsonl`). The family is the root and its recorded subagents, recursively; a subagent's own hooks never ingest, its parent's stop or end records it, and `subagentStop.summary` (grok's `last_assistant_message`) is its response when nothing else is. Every member is attributed to the worktree the run records in, so a parallel worker in a worktree of its own (`git_branch`, desktop only) is attributed to its parent's.
- **Linking:** only by the session's own commit evidence (`links_only_by_own_commit_evidence`): the `[branch sha]` summary or CVC's `to commit <sha>` line in a shell call's output. Both products set `CURSOR_AGENT=1` and grok also `GROK_AGENT=1` in their agents' shells, which Git's hooks inherit, so the post-commit hook names a quiet commit; grok's hook processes carry `GROK_AGENT` too, and none of them is evidence. `Co-authored-by: Cursor` trailers are never evidence.
- **Claude Code's hooks under grok:** grok runs Claude Code's settings hooks and the hooks of the Claude Code plugins the person enabled, with its own payload: Claude Code's hook mode takes a payload with `workspaceRoot`, `sessionId` or `promptId`, or a run grok's hook runner started (`GROK_HOOK_EVENT`, `GROK_HOOK_NAME`), for grok's, silent (#189); `CURSOR_AGENT=1` and `GROK_AGENT=1` only silence errors, so a Claude Code started from such a shell is still recorded.
- **Known gaps:** the desktop app is unverified; grok exposes reasoning only in `--output-format stream-json`, which is not read; sessions from before the hooks were installed are not recorded, and the store backfill (#201) waits for a review of Cursor's terms (`state.vscdb` and `ai-code-tracking.db` are never opened); a turn undone with `/rewind` is not detected, so it stays recorded and a commit it made is still linked; a parallel worker's paths in its own worktree are not context items; background subagents (recorded at the parent's next stop or end) and remote windows are untested.

#### 10.5.5 Antigravity (available, #202; work in progress)

> Status: work in progress, experimental, untested against the real Antigravity app.

Antigravity is captured through `cvc ingest antigravity`, on the engine of 10.5.0; what follows is specific to it (`cvc-core/src/antigravity/`). Its channel, like Codex's, is covered only by an acknowledgement given by a cvc that can capture Antigravity (`antigravity` in `capture_acknowledged_channels`). Checked against Antigravity CLI 1.6.1 (#203; fixtures in `cvc-core/tests/fixtures/antigravity/v1.6.1/`) and Antigravity's hooks documentation; the App and the IDE keep the same files in their own data directories and have not been run against this build.

- **Trigger:** Antigravity's hooks run synchronously, in sequence, and the agent waits for each, so CVC's hook does almost nothing (10.5.0, *Detached runs*): `cvc harness install antigravity` writes one hook, named `cvc`, with one `Stop` handler (`<absolute cvc> ingest antigravity --hook`, timeout 10 s), and the hook starts the ingest detached and returns. A `Stop` with `fullyIdle: true` is final; one while a subagent or a background command still runs is incremental. No `PostToolUse` handler is installed: Antigravity's commits are linked from the record (below), so a per-tool trigger would only stall every tool call. The hook prints `{}` on every event, a decision on none: in live runs of Antigravity CLI 1.6.1 with a second `Stop` hook, `{}` was taken without a warning; a hook that returned `continue` kept the agent going whether it ran before or after CVC's (Antigravity runs hooks in name order and skipped the later hooks of that event once one returned `continue`), and a `{"decision":"stop"}` printed by an earlier hook did not override it; CVC's hook still prints no decision, so it never takes part; it writes nothing on stderr, which Antigravity copies into its log, and always exits 0.
    - _Scopes:_ `--scope project` (the default) writes `<root>/.agents/hooks.json` in every checkout, because a session started in a linked worktree loads only that worktree's file, with the shared `info/exclude` entry, the same skips and refusals as Codex's project scope (10.5.2), the record `<common git dir>/cvc/harness/antigravity.path`, and the managed `post-checkout` block (version 5), which gives a new worktree the file, create-only, and on a branch switch removes CVC's hook from a file Git would no longer ignore. `--scope user` writes `~/.gemini/config/hooks.json`, only when asked for. CVC's hook is CVC's only while it has exactly that shape (an `enabled` flag the person set excepted, which is kept) and runs a `cvc` this install knows (the binary being installed, the one the repository's record names, or the running one); any other hook named `cvc`, another binary's included, is the person's, refused on install and left on uninstall. Propagation writes nothing into a worktree inside one of Antigravity's data directories, where Antigravity keeps its branch-mode subagents' worktrees. Uninstall defaults to the project scope. Antigravity runs a project's hooks only in a folder the person trusts, which it records in its own settings: cvc never writes them.
- **The payload:** an allow-list (`HookCaller::PAYLOAD_KEYS`): `conversationId`, `rootConversationId`, `transcriptPath`, `cwd`, `workspacePaths`, `hookEventName`, `fullyIdle`. `lastUserInput` (the person's prompt, repeated in every event), a tool call's arguments, `result` and `error` are never kept or passed to the detached run. `PostToolUse.error` is empty even for a command that failed, so no status is ever taken from it.
- **Where a session started:** the first of `workspacePaths`; `cwd` picks the worktree. A subagent's own payload (its `conversationId` differs from `rootConversationId`) records nothing itself: its root's run records it.
- **Subagents (#204):** every subagent is its own conversation (`antigravity:<child id>`, role `Subagent`, so its first message is its `task`). The family is the root and, level by level to the relation depth limit, each child that two parts of its parent's own record agree on: the parent's `.system_generated/subagents/<child>.json` (read bounded: the child's id, `spawnStepIndex`, `subagentDescriptor.typeName` and `role`, `workspaceUris`) and the `invoke_subagent` result at that step of the parent's transcript, which names the same child; where Antigravity's conversation index lists the child, it must name that parent too (a child it lists as a root, or as another conversation's, is not related). The title is passed through the same credential-value replacement as every text. The relation (kind `subagent`, evidence `parent_record`, with the spawning response) is written by the batch that records that response; a hook payload, which names only the root, never relates anything. The child's title is its role and type, and for a `branch`-mode child the branch Antigravity created for it (`subagent-<Role>-<type>-<hex>`, whose worktree is under `<data>/worktrees/<root id>/`). Every member is attributed to the worktree the run records in, as the shared engine attributes a run, so a `branch`-mode child's paths in its own worktree are not context items; its commits are linked from its own shell output, and the family rescue reaches them while a local branch does.
- **The index as a cross-check:** where Antigravity's conversation index lists the conversation, a hook whose `workspacePaths` names another first workspace than the index, and an operator's `--transcript` or `--session` for a conversation the index says started outside this worktree or is a subagent's, are refused before the store is opened (an operator is told to ingest the root, which records its subagents). A conversation the index does not list yet is read: the index lags behind.
- **The locator** accepts only `<data>/brain/<conversationId>/.system_generated/logs/transcript_full.jsonl` (or `transcript.jsonl`), resolved, under one of `~/.gemini/antigravity-cli`, `antigravity` and `antigravity-ide`, whose `brain` is a real directory; the conversation directory must be the payload's `conversationId`. A conversation copied into several data directories is read from the copy written last. `--scan` reads, from each data directory's `conversation_summaries.db` (`foreign_sqlite`, `immutable=1`, an authorizer allow-list of `conversation_id`, `workspace_uris` and `parent_conversation_id`), the root conversations whose first workspace is in this worktree; the index is a hint, as of Antigravity's last checkpoint.
- **Reading:** a `JsonlCursor` with the transcript's identity (its first line). A transcript whose first line changed, whose cursor no longer lands on a line boundary, or whose line at the cursor is no longer the response the cursor names (the cursor's carry holds that response's key) was rewritten: the next epoch reads it from its start, and the deterministic ids skip what is recorded.
- **Parser and planner** (`transcript.rs`, `planner.rs`): one interaction per `PLANNER_RESPONSE`, keyed `step:<step_index>:<8 hex of a hash over the step's type, text, reasoning, model and tool calls>`, so that a step a rewind rewrites under the same index is another response and the same step read from either file is the same one; a `step_index` that repeats is the last line's. Tool results pair with calls by order: `GENERIC` in 1.6.1, a type per tool in the earlier generation; status from `exit_code` (or the earlier "exit code: N" text), the step's `status` and `error`; a background command's `RUNNING` result counts as started. Stimulus: the `<USER_REQUEST>` text (other prompt blocks are harness context, counted), system messages (a subagent's task when they come from another conversation), checkpoints as `compaction_summary`, and the previous response's tool results without their time header. The cursor rests on the last recorded response so that its results reach the next stimulus. Environment values of credential-named variables (`*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `*_PASSWD`, `*_API_KEY`, `*_ACCESS_KEY`, `*_PRIVATE_KEY`) are replaced in every text and argument before the seal scrubs anything, since the shared scrubber does not find a value by such a name. A JSON line that is not a step fails loudly; a torn line is skipped and counted; an unknown step type is a counted placeholder.
- **Linking:** only by the session's own commit evidence (`links_only_by_own_commit_evidence`): the `[branch sha]` summary or CVC's `to commit <sha>` line in a `run_command` result. Antigravity sets `ANTIGRAVITY_AGENT=1` in every agent shell (sandboxed or not) and Git's hooks inherit it, so the post-commit hook names a quiet commit; a hook process has `ANTIGRAVITY_CONVERSATION_ID` only. In the default Auto mode the terminal sandbox keeps `.git` read-only, the sandboxed `git commit` fails before any hook runs, and the commit that lands is a `BypassSandbox` retry, which is what the record names. A recorded response the transcript no longer holds (a rewind) is undone: no rescue links it.
- **Known gaps:** a step Antigravity does not write to the transcript is not recorded (#205 counts `step_index` gaps); a `branch`-mode subagent is attributed to its root's worktree, not its own; a conversation that ends without a `Stop` waits for a later event or an operator run; `--remote-agent` sessions and the encrypted legacy `.pb` conversations are not read; `conversations/*.db` is never opened.

### 10.6 Strategy Selection Matrix

|   |   |   |   |   |
|---|---|---|---|---|
|**Strategy**|**Ideal Use Case**|**Data Fidelity**|**Setup Friction**|**Notes**|
|**Native Delegate**|**VS Code / Copilot Sidebar**|High (Structured)|Medium (VS Code extension)|Uses `vscode.lm` API. Best for standard chat workflow.|
|**Trojan Proxy**|**Windsurf, Zed (proposal only; not implemented)**|Medium (Parsed)|Low (Config URL)|Retired for Cursor, which the Harness Adapter captures (10.5.4).|
|**MCP Logger**|**Agents (Claude, Devin, CLI)**|Structured (agent-supplied)|Low (Standard)|Records only fields the client or agent supplies.|
|**Harness Adapter**|**Claude Code, Codex, OpenCode, Cursor (Grok Build) and Antigravity sessions (available)**|Claude Code: high (from the harness transcript; scrubbed, size-bounded). Codex: high (from its rollouts), reasoning as provider summaries only. OpenCode: high (from its database, read-only), the newest responses after OpenCode's next checkpoint. Cursor: from its hook payloads, spooled, with the transcript's text; no reasoning from the grok CLI. Antigravity: from its transcript, which can be sparse|Low (Claude Code plugin: one install per machine, `cvc` on `PATH`; or `cvc harness install` once per repository, existing worktrees once each; Codex: `cvc harness install codex` once per repository or per user, then approval in Codex's `/hooks`; OpenCode: `cvc harness install opencode` once per checkout or per user, then an OpenCode restart)|Hook-driven; no model cooperation required; needs the capture acknowledgement to cover the agent.|
|**Process Shim**|**Legacy / Closed Binaries**|Low (Raw I/O)|Low (Wrapper)|Fallback only.|

## 11. Workflow & Lifecycle Scenarios

To ensure data integrity without disrupting the developer's flow, CVC employs an "Immediate Persistence, Late Binding" model.

### 11.1 The "Immediate Persistence" Rule

- **Logic:** Interactions are committed to the SQLite database immediately upon the completion of a turn (`$/cvc/turn/end`).
    
- **Rationale:** We cannot rely on memory buffers. IDE crashes, window reloads, or power failures would otherwise lose the locally available interaction record.
    
- **State:** At this stage, interactions are considered **"Floating"**. They exist, they are searchable, but they are not yet attached to a permanent Git artifact (Commit SHA).
    

### 11.2 The "Late Binding" of Artifacts

The connection between the Cognitive Graph and Git Graph is considered only after a standard `git commit`, normally through the `post-commit` hook. The hook is fail-safe: a linker error is reported as a warning and never fails the Git commit.

- **Which binary runs the hooks (#92):** the managed `post-commit`, `pre-push`, `post-merge` and `post-rewrite` blocks run the absolute binary named in `<common git dir>/cvc/harness/git-hooks.path` (the harness records' format and checks; `hooks::write_binary_record`), written by `cvc init` and `cvc harness install`, never a `cvc` found on `PATH`: an older release earlier on `PATH` would link what the current linker refuses, and mislinked provenance is worse than none. Linked worktrees share the record. A missing record or binary, or an unusable record, prints one line and runs nothing; the Git command always continues and the block keeps the exit status of the hook it is appended to (in `pre-push` it starts nothing when that status is not zero). An installer keeps a recorded binary that reports a newer version than the one it would record, unless given `--force`, and sets the mode only of a hook file it creates. Blocks are versioned (`# CVC Hook: <hook> begin (vN)`): an installer replaces older blocks (and the one-line blocks of 0.7.x and earlier) in place and leaves a newer block, and the record, alone; the block passes its version in `CVC_HOOK_BLOCK`, and `cvc hook` declines a version newer than it knows. Each block carries the one-line block of earlier releases in a branch that never runs, so that those releases' installers find their block present and do not append a bare-`cvc` one.

- **Policy and eligibility:** `LinkPolicy` considers floating nodes only when their timestamp is strictly after `max(first-parent commit time, now - link window)`. The first-parent time prevents a later commit from claiming earlier work; when there is no parent, the window bound is used. `cvc.linkWindow` accepts `0..=2592000` seconds (30 days), defaulting to `86400`; missing, malformed, negative, overflowing, or over-max values safely fall back to the default. `0` deliberately disables automatic linking. Nodes more than five minutes in the future are excluded; a first-parent timestamp beyond that skew fails closed and produces no automatic links.
- **Worktree affinity:** Every production capture records a local-only fingerprint of its canonical active worktree root (`capture_worktree`). Automatic linking considers only nodes captured in the committing worktree, plus legacy rows that carry no origin (sync-imported rows, which carry none either, are excluded by source, see below); parallel linked worktrees sharing the common database therefore cannot claim each other's floating thoughts, either temporally or through a shared conversation id. The fingerprint is never projected into sync wire formats, and a worktree whose origin cannot be computed produces no automatic links. Exact `rewrite_exact`/`squash_exact` relinking is evidence-based and deliberately unaffected.
- **Harnesses with their own commit evidence:** A node captured by a harness that records its own commit evidence (`HarnessId::links_only_by_own_commit_evidence`: every harness, Claude Code included since 0.8.0, #256) is never considered here, neither `generated` nor `temporal`. Such a harness links its nodes only from the commit its session's own record names (10.5.0's rescue), which reaches what one session made and nothing that another session, a revert or a `/rewind` left floating in the same worktree. Nor is a node imported by sync (`sync_import`, #259): it keeps the links it arrived with or stays floating, so a teammate's thought is never claimed by a local commit through time or path overlap. This policy now applies to MCP, VS Code, `cvc run` and legacy rows only. Links the linker recorded for Claude Code thoughts before 0.8.0 are kept; stores are never rewritten.
- **Changed paths:** The linker compares the commit tree with its first parent (or an empty tree for a root commit), considering both old and new paths so renames and deletions can overlap. A node with explicit file context qualifies only when a normalized context path overlaps a changed path.
- **Binding:** One eligible overlapping node qualifies its conversation, and all eligible nodes in that conversation receive a `generated` link. An eligible node with no explicit context items can receive a lower-confidence `temporal` link instead. The complete automatic decision is persisted atomically, so a failure cannot half-bind a conversation. `linked_by` records the configured repository signature email as linking-identity attribution; it is not an author-based eligibility filter. Conflicting automatic link type or provenance fails rather than silently overwriting an existing record.
- **No weak heuristics:** Automatic linking never infers provenance from author, commit message, file-set similarity, or a `CVC-Session` trailer; that trailer is not implemented.
- **No forced association:** Stale nodes, nodes with explicit but disjoint context, and abandoned conversations remain floating. This conservatism is intentional: mislinked provenance is worse than no link.
    

### 11.3 VS Code Context persistence

- **Invocation:** The user enters the CVC context by invoking the participant (e.g., `@cvc`).
    
- **Thread Stickiness:** In VS Code, subsequent messages in the same chat thread typically retain the context of the participant.
    
- **Session Boundary:** A "Conversation" (DB table) maps 1:1 with a VS Code Chat Session ID. If the user clears the chat or starts a new thread, a new Conversation ID is generated.
    
- **Harness Sessions:** A Claude Code session id is likewise its Conversation ID. Hook-driven ingestion keeps appending to that conversation across compaction, and each ingested response's parent is the previous response in the transcript's own chain.
    

## 12. Collaboration & Remote Sync (The Shadow Ref)

To enable collaboration without requiring a dedicated database server, CVC utilizes the existing Git Remote as the transport layer for the cognitive graph, utilizing a "Serverless" architecture.

### 12.1 Philosophy: Git as Transport, SQLite as Cache

- **The Problem:** Binary SQLite files cannot be merged. Storing them in Git causes conflicts and repo bloat.
    
- **The Solution:** The local SQLite DB acts as a high-speed **Cache/Index**. The "Truth" is stored as **Immutable JSON Blobs** inside Git's Object Database, referenced by a custom, hidden ref (`refs/cvc/main`).
    

### 12.2 The Sync Mechanism

The reader is compatible with sync formats **v1 through v5**. Two things that 0.8 added travel inside existing fields, so that the format is unchanged and 0.7.x clients and the deployed Reviewer keep reading 0.8 data: the agent that recorded a conversation is read from the conversation id's prefix (10.5.0), and a provider summary of reasoning begins with a verifiable in-band marker in `model_cot`, like the stimulus encoding of 10.5.1 and with the same limits: a consistency check over public values, not a signature. The subagent relation is local state and is not published. New outbound projections write format **v5**. V5 retains legacy-compatible node and link forms, preserves v4 tombstones, and adds immutable derivation evidence:

```text
nodes/<id[0..2]>/<interaction-id>.json   # immutable interaction node
by-commit/<commit-sha>/<interaction-id>  # zero-byte lookup index
links/<interaction-id>/<commit-sha>.json # immutable automatic-link event
tombstones/<id[0..2]>/<interaction-id>.json # immutable suppression record
events/<event-id[0..2]>/<event-id>.json     # immutable derivation event
ranges/<range-id[0..2]>/<range-id>.json     # immutable RangeEvidence
```

Interaction IDs are UUIDs; they are not Git content addresses. The JSON blobs are content-addressed Git objects separately. The `links/` event stream preserves node immutability: an interaction first pushed while floating can acquire an automatic link later. V5 derivation events are likewise immutable, canonical SHA-256-addressed explanations of a relation and its source events; range evidence is separately canonical SHA-256-addressed. Local trust observations and destination-specific source authorization are deliberately not portable claims in the Git tree. Tombstones are applied before nodes and suppress all legacy and sharded representations of their target **plus its v5 derivation/range closure** for that destination. They are suppression records, not proof of physical object deletion.

`RangeEvidence` is `cvc.range-evidence/v2`: SHA-1 object IDs, a repository identity, strict base/tip, ordered range members, base/result tree IDs, and a `cvc.changeset/v1` digest. The v2 identity hashes the canonical common Git directory, so every linked worktree of one repository produces one record for one range; the superseded v1 identity hashed the active worktree's uninterpreted git directory and so differed per worktree. Both bodies are read and verified; `format` and `version` are hashed inputs of the canonical ID, so the two can never collide and no stored record is ever silently upgraded. The changeset hashes a bounded canonical, length-prefixed sequence of sorted raw-path deltas. Each delta contains its status and complete old/new endpoints (existence, object kind, mode, SHA-1 object ID); rename/copy detection is disabled, so configuration cannot change the delete/add representation. It covers binary, symlink, gitlink, and type changes, not patch text. This implementation is SHA-1-only because the current libgit2/object handling is SHA-1-oriented; unsupported object formats fail closed.

**1. The Push Flow (Hydration):**

- **Trigger:** A user explicitly shares a conversation for a destination and then runs `cvc push --manual --remote <name>`, or enables destination-specific auto-push after separate acknowledgement. A bare `cvc push` is auto-consent-gated.
    
- **Scan:** CVC identifies new, un-synced Interaction Nodes in the local SQLite DB.
    
- **Verify:** Every node shared for this destination that is already in the fetched baseline is re-checked against the current privacy check on each push, because published bytes cannot be changed. A node that no longer passes (for example key material next to a private-key header or END line whose partner line is missing) stops the push with an error that names the node, says why, and gives the remedy: rotate the credential, suppress the node for the destination with `cvc redact <id> --remote <name> --rewrite-plan <file>` (which also removes it from the local database), and push again with `cvc push --manual --remote <name>`. The old bytes stay in the destination's Git history.
    
- **Serialize:** Each new node is serialized into an immutable JSON blob; later automatic links and derivations are serialized as separate immutable events, with referenced range evidence where applicable.
    
- **Write:** These JSONs are written as Git Blobs (Objects) into a custom Tree.
    
- **Update Ref:** The `refs/cvc/main` ref is updated to point to this new Tree.
    
- **Transport:** The custom ref is pushed only after destination consent and the required manual TTY acknowledgement (unless that destination has acknowledged auto-push).

**3. Redaction and local cleanup:** `cvc redact` confirms an authorized interaction and creates a pending, destination-scoped tombstone. The required next command is `cvc push --manual --remote <name>`, which projects that tombstone. A later `redact` may build a `RedactionPlan` only after the fetched v5 baseline contains the tombstone; `--apply-local` changes only the local current CVC ref. `cvc delete-local` is local suppression and never propagates. Projection prunes the tombstoned node, indexes, and derivation events, and each range that only those events referenced (a range no event references is not tied to the interaction and stays), while retaining the tombstone itself.

Tombstones are suppression, not physical erasure. SQLite uses `secure_delete` and attempts `wal_checkpoint(TRUNCATE)` followed by `VACUUM` after logical deletion, but those best-effort operations cannot guarantee removal from filesystem layers, SSD wear leveling, snapshots, backups, failed-operation WAL remnants, or immutable Git objects. Rotate exposed credentials first. Remote hard rewrite is unsupported pending an atomic force-with-lease design; no blind force-push procedure is supported.
    

**2. The Pull Flow (Ingestion):**

- **Trigger:** User runs `git cvc pull`.
    
- **Fetch:** CVC fetches the remote `refs/cvc/main`.
    
- **Diff:** It detects new node blobs, link/derivation events, range evidence, and tombstones in the remote tree that are missing locally.
    
- **Ingest:** It inserts new node blobs into the local SQLite cache and merges link/derivation events and ranges, including events for nodes already present locally. Remote evidence remains a remote assertion/observation; importing it does not establish local trust or destination authority.
    
- **Result:** The local "Cache" is now consistent with the distributed "Truth."
    

### 12.3 Conflict Resolution

- **Architecture:** Interaction IDs are UUIDs, while immutable node and link-event blobs are Git-content-addressed. Independent entries union cleanly in the append-only tree.
    
- **Scenario:** Alice and Bob both push new thoughts.
    
- **Result:** The `refs/cvc/main` tree can union independent blobs. If two automatic records name the same interaction and commit but disagree on link type or `linked_by`, ingestion fails rather than silently replacing provenance.
    

## 13. Future Considerations & Open Questions

While the Core Architecture is defined, the following areas represent edge cases and complex features deferred for future refinement.

### 13.1 Implemented privacy, secret detection, and retention caveats

- **The Risk:** Since interactions are synced to the remote, accidental pasting of API keys in chat could lead to permanent leaks in the Git Object DB.
    
- **Implemented boundary:** Aggregate capture is sanitized before any capture transaction. Built-in bounded detectors cover several high-confidence credential forms and credential-bearing JSON keys; a repository `.thoughtignore` can add path exclusions and literal/regex masks, which run after the built-ins and never match inside a redaction marker (a regex can still match across one; only what cvc writes counts as a marker, a known kind and a lowercase UUID), so scrubbing text again leaves it as it was. Detection is defense in depth, not a guarantee: novel encodings, secrets not matching a detector, and data already copied elsewhere may remain. Never put secrets in `.thoughtignore` itself.
- **Retention:** `cvc delete-local` creates local suppression and never propagates. `cvc redact` creates a pending destination tombstone; project it next with `cvc push --manual --remote <name>`. A remote tombstone hides the target from future CVC projections for that destination, but does not erase already reachable Git objects. SQLite `secure_delete`, WAL checkpoint/truncation, and `VACUUM` are best-effort local cleanup only. Rotate exposed credentials first. Host support/removal requests are best effort; clones, forks, reflogs, caches, backups, filesystem layers, SSD wear leveling, and snapshots may preserve data.
- **Protected rewrite:** `RedactionPlan` is a 0600 local plan built against a freshly fetched v5 baseline. `--apply-local` switches only local `refs/cvc/main`; it does not guarantee deletion. Remote hard rewrite is **not implemented** until an atomic force-with-lease transport exists. No blind force command is a supported recovery procedure.
- **Reference:** See [Privacy.md](Privacy.md) for the exact implemented `.thoughtignore` syntax, bounds, validation, and fail-closed behavior.
    

### 13.2 Garbage Collection (The "Floating Node" Buildup)

- **The Issue:** "Abandoned Thoughts" (chats that never resulted in a commit) accumulate indefinitely in SQLite.
    
- **Potential Solution:** A configurable `gc.ttl` (Time To Live). If a node is unlinked and older than 30 days, `git cvc gc` prunes it.
    

### 13.3 Exact Git rewrites and squashes

`post-rewrite` is installed as an advisory hook. It accepts only Git's strict, newline-terminated `amend` input (exactly one old/new full-OID pair) or `rebase` stream, verifies every new commit is reachable from HEAD, then durably queues the input before replay. It derives `rewrite_exact` only from trusted locally observed source events; malformed input is quarantined and retryable work remains in the inbox. Hook failure never blocks Git.

Squash recognition is intentionally exact, not heuristic. `cvc relink observe-range <BASE> <TIP>` records locally observed `RangeEvidence` only when `BASE` is a strict ancestor and the unique merge base of `TIP`; members are ordered and bounded. A one-parent candidate may receive `squash_exact` only if its parent→candidate `cvc.changeset/v1` equals the evidence's base→tip digest, exactly one locally trusted range matches, every referenced range object resolves, and source snapshots plus cursor/HEAD state pass transactional CAS checks. Missing evidence, ambiguous matching ranges, unavailable objects, or a deadline leave the target pending/floating—there is no guarantee of relinking.

Scans maintain a cursor per worktree and symbolic branch. Newly discovered candidates enter a bounded pending queue; attempts are ordered by least-recently attempted, then discovery order, so retryable/deadline work is not starved. The 5-second post-commit budget and longer pull/post-merge budgets are cooperative structural limits: checks occur between operations, but one libgit2 operation may exceed the nominal deadline.
    

### 13.4 Selective Synchronization (Private Thoughts)

- **The Need:** A user may want to commit the code publicly but keep the conversation private (e.g., "Explain this basic concept to me").
    
- **Implemented:** Interactions are private by default. Sharing records an exact current conversation snapshot for one remote; `--future` separately opts future thoughts that passive capture records (VS Code, Claude Code) into sharing for that remote, and the typed share phrase names that choice (`I SHARE FUTURE …`). Thoughts recorded through MCP are always recorded private and stay private until the conversation is shared again. Typed phrases that could be computed before their prompt is shown end with a per-prompt random nonce. Consent is a separate, destination-fingerprinted acknowledgement, and auto-push is off until separately acknowledged.
    

### 13.5 Large Context Blobs

- **The Constraint:** If a user pastes a 50MB log file into the chat, storing it in SQLite/Git might degrade performance.
    
- **Potential Solution:** Threshold-based external storage (LFS-like behavior) or aggressive summarization before storage.
    

## 14. The Pull Request Workflow & Visualization

To integrate the Cognitive Graph into the code review process (PRs), we treat the CVC data as an overlay that augments standard Git platforms.

### 14.1 The "CVC Reviewer" (Web App / UI)

A visualization layer that sits alongside GitHub/GitLab. It can be a local web view (`cvc ui`) or a hosted service (OAuth app).

- **Authentication:** Authenticates with the Git Host (e.g., GitHub).
    
- **Data Fetching:**
    
    - Fetches the PR's `base_sha` and `head_sha` to determine the Commit Range.
        
    - Fetches the blobs from `refs/cvc/main` (The "Bag of Thoughts") via the GitHub API.
        
- **Logic:**
    
    - It filters the "Bag of Thoughts" for interactions linked to commits within the PR range.
        
    - It reconstructs a timeline from linked code changes and stored interaction fields, including exposed or explicitly supplied reasoning when present. Nodes shaped like Claude Code harness captures are laid out as stimulus → reasoning → response → tool calls, and MCP, VS Code and `cvc run` nodes keep Thought / Action / Observation; the layout is inferred from node shape and is not a provenance signal.
        
- **Value:** Reviewers see the available captured interaction context without needing to clone the repo or run special CLI commands. This is not a view into hidden model reasoning.
    

### 14.2 The "CVC Bot" (Automated Summarization)

A CI/CD integration that posts summaries to the PR conversation.

- **Trigger:** On `pull_request` creation.
    
- **Action:**
    
    - Extracts the linked conversations from the commits.
        
    - Uses an LLM to generate a high-level summary of _why_ changes were made (e.g., "The Agent explored 3 patterns for the auth middleware and settled on JWT due to statelessness requirements").
        
    - Posts this summary as a comment on the PR.
