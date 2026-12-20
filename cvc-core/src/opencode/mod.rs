//! OpenCode: reading OpenCode's own sessions from its database.
//!
//! OpenCode keeps every session of every project in one SQLite database,
//! `opencode.db` in its data directory, in one of two layouts: 1.x
//! (`session`, `message`, `part`) and 2.x (`session_v2`, `session_message`,
//! `session_part`), which a database upgraded to 2.x holds side by side.
//!
//! * [`adapter`]: the harness traits ([`Adapter`], registered in
//!   [`crate::harness`]).
//! * [`plugin`]: the OpenCode plugin the installer writes, which starts
//!   `cvc ingest opencode --hook`.
//! * [`home`]: where the database is, and the locator's rule that only that
//!   database is read.
//! * [`store`]: the database, read-only and through an allow-list of tables
//!   and columns, hiding the two layouts behind one interface.
//! * [`model`]: sessions, messages and parts in one shape for both layouts,
//!   with everything the planner does not use dropped as rows are decoded.
//! * [`family`]: a session and its child (subagent) sessions, from the
//!   store's own `parent_id` rows.
//! * [`cursor`] and [`planner`]: pure, over what the reader read: a window
//!   of one session becomes the engine's planner types
//!   ([`crate::harness::candidate`]).
//!
//! # Format generations
//!
//! | Generation | Recognised by | Handling |
//! |---|---|---|
//! | OpenCode 1.x (1.2.0 on, when sessions moved into SQLite) | `session`, `message`, `part` | message and part JSON, parts by id |
//! | OpenCode 2.x | `session_v2`, `session_message` (`session_part` from 2.2) | typed messages by `seq`, parts by `ordinal` |
//!
//! A database with neither set of tables fails loudly, as does a session
//! written by an OpenCode of a major version other than 0, 1 or 2 ([`DRIFT`]).
//! The JSON `storage/` tree OpenCode used before 1.2.0 is never read.
//!
//! # What is never read or kept
//!
//! The account, credential, share, permission and project tables; any column
//! of the session tables other than those [`store::ALLOW`] lists; `auth.json`
//! and every other file in OpenCode's data directory. Of the messages:
//! provider metadata (encrypted reasoning, signatures), file contents and
//! `data:` URLs (an attachment is kept as its MIME type), error details
//! (only an error's name), token counts and costs.
pub mod adapter;
pub mod cursor;
pub mod family;
pub mod home;
pub mod model;
pub mod planner;
pub mod plugin;
pub mod store;

pub use adapter::Adapter;
pub use cursor::MessageCursor;
pub use planner::plan;

use crate::harness::drift::{DriftRule, FormatPin, MalformedLine, PlaceholderStyle};
use crate::harness::HarnessId;

/// The formats this reader reads. A session records the OpenCode version
/// that created it; sessions imported from before 1.0 have a 0.x version and
/// the 1.x shape.
pub const DRIFT: DriftRule = DriftRule {
    pin: FormatPin {
        harness: HarnessId::OpenCode,
        supported_major: &[0, 1, 2],
        // The 1.x schema as OpenCode 1.19.6 created it (structure only); the
        // 2.x schema as OpenCode 2.2.6's migrations write it. Message and part
        // shapes follow OpenCode's source at those versions.
        verified: &["1.19.6", "2.2.6"],
    },
    placeholders: PlaceholderStyle::Sanitised,
    // A row whose JSON cannot be read is counted and skipped.
    malformed: MalformedLine::SkipAndCount,
};

/// The title an OpenCode conversation gets when nothing better is known.
pub const DEFAULT_TITLE: &str = "OpenCode session";
