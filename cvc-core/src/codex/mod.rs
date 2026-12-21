//! Codex: the adapter that records Codex sessions from Codex's own rollouts.
//!
//! Codex writes each thread's history as a JSONL *rollout* under
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`.
//!
//! * [`adapter`]: the harness traits ([`Adapter`], registered in
//!   [`crate::harness`]).
//! * [`home`]: where the session records are, and the locator's rule that
//!   only Codex's own session records are read.
//! * [`index`]: Codex's thread index (`state_5.sqlite`), read-only.
//! * [`reader`]: opening and reading a rollout (plain or `.jsonl.zst`), and
//!   placing a cursor in a replaced one.
//! * [`rollout`] and [`planner`]: pure, over bytes the reader read: a window
//!   of one rollout becomes the engine's planner types
//!   ([`crate::harness::candidate`]).
//! * [`hooks`]: the hooks file the installer writes.
//!
//! # Format generations
//!
//! | Generation | Recognised by | Handling |
//! |---|---|---|
//! | Before Codex 0.32 | a first line `{id, timestamp, instructions, …}` with no `type` | refused: [`rollout::CodexError::PreEnvelope`] |
//! | Legacy envelope | `{timestamp, type, payload}` lines, `history_mode` absent or `legacy` | content from `response_item`; `event_msg` only for turn boundaries |
//! | Paginated (about 0.145 on) | `session_meta.history_mode = "paginated"`, `ordinal` on every line | content from `event_msg.item_completed`; `response_item` only for tool calls, their outputs and pairing |
//!
//! One source per generation keeps the overlapping records from being
//! recorded twice. An unknown `history_mode`, or a `cli_version` of a major
//! version other than 0, fails loudly ([`DRIFT`]).
//!
//! # Responses
//!
//! One interaction is one sampling request: the model's output (reasoning
//! summary, message text, tool calls) up to the `token_usage_record` that names
//! its `response_id`, together with the results of its tool calls, which come
//! after. Where a rollout has no `token_usage_record`, a model output that
//! follows the response's own tool results starts the next response. Keys are
//! `resp:<response_id>`, else `ord:<first ordinal>`, else `off:<first byte>`
//! (see [`crate::harness::candidate`]). A response's tool results are the
//! stimulus of the response that follows, as for Claude Code.
//!
//! # What is never read or kept
//!
//! `encrypted_content` (of reasoning, messages and calls), raw reasoning
//! content (only the provider's `summary` is kept, flagged as a summary),
//! `compacted.replacement_history`, `base_instructions`, the account fields
//! of `session_meta` (`creator_user_id`, `creator_account_id`), rate limits
//! and token counts. An inline image is kept as `[image]`, never its data.
//! Harness context (`<environment_context>` with the machine's working
//! directory and shell, `AGENTS.md` instructions, Codex's permission and
//! collaboration boilerplate, and text the person's own Codex hooks inject)
//! is counted as `harness_context` and never recorded: only the person's
//! text, a delegating agent's task, tool results and compaction summaries
//! are a response's stimulus.
pub mod adapter;
pub mod home;
pub mod hooks;
pub mod index;
pub(crate) mod ordered_json;
pub mod planner;
pub mod reader;
pub mod rollout;

pub use adapter::Adapter;
pub use planner::plan;
pub use rollout::{
    CodexError, Generation, HistoryBase, RolloutLine, RolloutWindow, ThreadKind, ThreadMeta,
};

use crate::harness::drift::{DriftRule, FormatPin, MalformedLine, PlaceholderStyle};
use crate::harness::HarnessId;

/// The rollout formats this parser reads. Codex's versions are 0.x, so the
/// major version gates nothing within them; the shapes do ([`rollout`]).
/// A line that is not a record is skipped and counted: Codex appends from
/// several writers, and one torn line in the middle of a long thread must not
/// cost the rest of it.
pub const DRIFT: DriftRule = DriftRule {
    pin: FormatPin {
        harness: HarnessId::Codex,
        supported_major: &[0],
        // The paginated format as Codex 0.160.1 wrote it (structure only).
        // The legacy envelope's fixture follows Codex's documented types and
        // has not been checked against a real rollout of that generation.
        verified: &["0.160.1"],
    },
    placeholders: PlaceholderStyle::Sanitised,
    malformed: MalformedLine::SkipAndCount,
};

/// The title a Codex conversation gets when nothing better is known.
pub const DEFAULT_TITLE: &str = "Codex session";
