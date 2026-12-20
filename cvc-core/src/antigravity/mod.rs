//! Antigravity: reading Antigravity's own conversation transcripts.
//!
//! Antigravity (the App, the IDE and the CLI `agy`) keeps each conversation
//! under its data directory, `<data>/brain/<conversationId>/`, and writes its
//! steps as JSONL to `.system_generated/logs/transcript_full.jsonl` (every
//! tool argument whole) and `transcript.jsonl` (the same steps, with each
//! tool argument re-encoded as a JSON string).
//!
//! * [`transcript`]: one line is one step; a window of lines, parsed. Pure.
//! * [`planner`]: a window of one conversation becomes the engine's planner
//!   types ([`crate::harness::candidate`]). Pure.
//! * [`redact`]: what the planner takes out of every text before the seal
//!   scrubs it.
//!
//! # Format generations
//!
//! A transcript line carries no version. The shapes are pinned to what
//! Antigravity CLI 1.6.1 wrote (structure only, the fixtures in
//! `tests/fixtures/antigravity/v1.6.1/`):
//!
//! | Generation | Recognised by | Handling |
//! |---|---|---|
//! | 1.6.1 | every tool result is a `GENERIC` step; shell results carry `exit_code` | results paired with the response's `tool_calls` by order |
//! | Earlier (version not identified) | a result type per tool (`RUN_COMMAND`, `CODE_ACTION`, `VIEW_FILE`, ...) | the same pairing; a shell result's exit code from its text when it has no `exit_code` |
//!
//! A line that is JSON but not a step (no integer `step_index`, no string
//! `type`), or a step whose fields have other types than these, fails
//! loudly: it is a shape this version does not read ([`DRIFT`]). A step of a
//! type no version is known to write is kept as a placeholder naming its
//! type and counted. A line that is not JSON at all (a torn or interleaved
//! write, which Antigravity has been seen to leave) is skipped and counted.
//!
//! # What is never read or kept
//!
//! Only the transcript is read here. Of a step, the token counts are dropped
//! as it is parsed. The harness context Antigravity adds to a prompt (the
//! local time, settings changes) and earlier-conversation history it injects
//! are counted, never recorded. Environment values of credential-named
//! variables are not recorded ([`redact`]).
pub mod adapter;
pub mod home;
pub mod hooks;
pub mod planner;
pub mod redact;
pub mod subagents;
pub mod summaries;
pub mod transcript;

pub use adapter::Adapter;
pub use planner::{plan, spawns, Spawn};
pub use transcript::{AntigravityError, Step, TranscriptWindow};

use crate::harness::drift::{DriftRule, FormatPin, MalformedLine, PlaceholderStyle};
use crate::harness::HarnessId;

/// The transcript format this parser reads. Lines carry no version, so the
/// major version gates nothing; the shapes do ([`transcript`]). A line that
/// is not JSON is skipped and counted: a torn line in the middle of a long
/// conversation must not cost the rest of it.
pub const DRIFT: DriftRule = DriftRule {
    pin: FormatPin {
        harness: HarnessId::Antigravity,
        supported_major: &[1],
        // The transcript as Antigravity CLI 1.6.1 wrote it (structure only).
        verified: &["1.6.1"],
    },
    placeholders: PlaceholderStyle::Sanitised,
    malformed: MalformedLine::SkipAndCount,
};

/// The title an Antigravity conversation gets when nothing better is known.
pub const DEFAULT_TITLE: &str = "Antigravity conversation";
