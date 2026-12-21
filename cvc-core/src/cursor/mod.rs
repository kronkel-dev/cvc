//! Cursor (Grok Build): reading what Cursor's hooks deliver, and Cursor's
//! own agent transcripts.
//!
//! Cursor was renamed Grok Build on 2026-11-30. Its desktop app (3.3x)
//! keeps Cursor's `hooks.json`, `~/.cursor` and the `cursor` command; its
//! terminal agent is the `grok` CLI (2.0.x), which has hooks of its own in
//! Claude Code's format and runs a `.cursor/hooks.json`'s own entries only
//! behind a feature flag. One harness, `cursor`, covers both: they share
//! the hook payload of Cursor's format, the transcript layout, the session
//! and prompt ids and the commit markers.
//!
//! * [`event`]: one hook payload, of either format, as one [`event::Event`].
//!   Pure.
//! * [`spool`]: the line format of CVC's own record of a conversation's
//!   events, and its parsing into a window. Pure.
//! * [`transcript`]: Cursor's agent transcript, parsed into turns. Pure.
//! * [`planner`]: a window of one conversation's spool, with its transcript
//!   where there is one, becomes the engine's planner types. Pure.
//!
//! # Formats
//!
//! Nothing Cursor writes carries a format version that names the shapes, so
//! the shapes are pinned to what was observed (structure only, the fixtures
//! in `tests/fixtures/cursor/`):
//!
//! | Source | Observed | Handling |
//! |---|---|---|
//! | Grok's hook payloads | `grok` 2.0.25 | read |
//! | Cursor's hook payloads, from the CLI | `grok` 2.0.25 (`cursor_version: "headless"`) | read |
//! | Cursor's hook payloads, from the desktop app | not yet: Cursor's documentation only | read, unverified |
//! | The CLI's transcript | `grok` 2.0.25 | read |
//! | The desktop app's transcript | not yet | read as the CLI's, unverified |
//!
//! A payload or a transcript line that is JSON but none of these shapes, or
//! that has a known field of another type, fails loudly
//! ([`event::EventError`], [`transcript::TranscriptError`]): nothing of it
//! is recorded. An event or a block of a type no version is known to send
//! is kept as a placeholder naming its type and counted. A transcript line
//! that is not JSON at all is skipped and counted.
//!
//! # What is never read or kept
//!
//! Of a payload, only the keys in [`event::PAYLOAD_KEYS`] are read, so
//! `user_email`, a file read's content and an edit's text never are.
//! `state.vscdb`, `ai-code-tracking.db`, Cursor's and Grok's settings and
//! credential files are never opened by this module or by any other of
//! CVC's. Environment values of credential-named variables are replaced in
//! every text ([`crate::antigravity::redact`]).
pub mod adapter;
pub mod event;
pub mod home;
pub mod hooks;
pub mod planner;
pub mod spool;
pub mod transcript;

pub use adapter::Adapter;
pub use event::{Event, EventError, Kind};
pub use planner::{generation_key, plan, spawns};
pub use spool::{SpoolLine, Window};
pub use transcript::{Transcript, TranscriptError};

use crate::harness::drift::{DriftRule, FormatPin, MalformedLine, PlaceholderStyle};
use crate::harness::HarnessId;

/// The record formats this parser reads. Neither payloads nor transcript
/// lines carry a version, so the major version gates nothing; the shapes
/// do. A line that is not JSON is skipped and counted.
pub const DRIFT: DriftRule = DriftRule {
    pin: FormatPin {
        harness: HarnessId::Cursor,
        supported_major: &[2, 3],
        // `grok` 2.0.25 (payloads of both formats and the transcript). The
        // desktop app's 3.35.11 is pinned for its documented payloads only.
        verified: &["2.0.25"],
    },
    placeholders: PlaceholderStyle::Sanitised,
    malformed: MalformedLine::SkipAndCount,
};

/// The title a Cursor conversation gets when nothing better is known.
pub const DEFAULT_TITLE: &str = "Cursor conversation";
