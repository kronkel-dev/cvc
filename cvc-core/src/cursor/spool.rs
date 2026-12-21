//! The spool: CVC's own record of a Cursor conversation's hook events.
//!
//! Cursor's hooks deliver what its transcript lacks (each tool call's
//! output and exit code, the reasoning the desktop app exposes, the ids that
//! tie a call to its prompt), and deliver it once: no file keeps it. So each
//! hook event is kept, as an [`Event`], one JSON line per event, in a spool
//! of its conversation in CVC's own directory, and the planner reads the
//! spool as the conversation's record. A line holds only what the event
//! reader allow-lists, scrubbed and bounded before it is written.
//!
//! This module is the spool's line format and its parsing into a window.
//! Pure: bytes in, lines out.
use super::event::Event;
use super::transcript::Transcript;
use crate::harness::cursor::JsonlCursor;
use serde::{Deserialize, Serialize};

/// The spool line format this version writes and reads.
pub const SPOOL_VERSION: u32 = 1;

/// One spooled event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolLine {
    pub v: u32,
    /// When CVC received the event, in milliseconds since the epoch: the
    /// event's time when the payload gives none.
    pub received_ms: i64,
    pub event: Event,
}

impl SpoolLine {
    /// When the event happened, as far as the spool knows.
    pub fn at_ms(&self) -> i64 {
        self.event.at_ms.unwrap_or(self.received_ms)
    }
}

/// What one line of the spool holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Event(Box<SpoolLine>),
    /// Not a spool line this version reads: skipped and counted.
    Malformed,
}

/// One line, and where it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Spooled {
    pub offset: u64,
    pub entry: Entry,
}

/// Why a spool could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpoolError {
    #[error("the Cursor spool line at byte {0} was written by a newer cvc (spool format {1}); use that cvc")]
    Newer(u64, u32),
}

/// One read of a conversation's spool, and what the planner reads beside
/// it.
#[derive(Debug, Clone)]
pub struct Window {
    pub lines: Vec<Spooled>,
    /// Where the read started and ended.
    pub start: u64,
    pub end: u64,
    /// The cursor the read resumed from.
    pub from: JsonlCursor,
    /// The conversation's transcript, where it was found and read whole.
    pub transcript: Option<Transcript>,
    /// Values the planner must not record wherever they appear (the
    /// credential-named variables of the ingest's own environment).
    pub withheld: Vec<String>,
}

impl Window {
    /// Parses whole lines of `bytes`, which start at byte `start` of the
    /// spool.
    pub fn parse(bytes: &[u8], start: u64, from: &JsonlCursor) -> Result<Self, SpoolError> {
        let mut lines = Vec::new();
        let mut offset = start;
        for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
            let at = offset;
            offset += raw.len() as u64;
            if !raw.ends_with(b"\n") {
                // A line still being written: the read stops before it.
                offset = at;
                break;
            }
            let trimmed = raw.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let entry = match serde_json::from_slice::<SpoolLine>(trimmed) {
                Ok(line) if line.v == SPOOL_VERSION => Entry::Event(Box::new(line)),
                Ok(line) => return Err(SpoolError::Newer(at, line.v)),
                Err(_) => match serde_json::from_slice::<serde_json::Value>(trimmed)
                    .ok()
                    .and_then(|value| value.get("v").and_then(serde_json::Value::as_u64))
                {
                    Some(version) if version > u64::from(SPOOL_VERSION) => {
                        return Err(SpoolError::Newer(
                            at,
                            u32::try_from(version).unwrap_or(u32::MAX),
                        ))
                    }
                    _ => Entry::Malformed,
                },
            };
            lines.push(Spooled { offset: at, entry });
        }
        Ok(Self {
            lines,
            start,
            end: offset,
            from: from.clone(),
            transcript: None,
            withheld: Vec::new(),
        })
    }
}

/// The text of one spool line for `line`, with its newline.
pub fn render(line: &SpoolLine) -> String {
    let mut text = serde_json::to_string(line).expect("a spool line always renders");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::event::{Format, Kind};

    fn line(v: u32) -> SpoolLine {
        SpoolLine {
            v,
            received_ms: 1,
            event: Event {
                format: Format::Grok,
                name: "SessionStart".to_owned(),
                conversation: "c".to_owned(),
                generation: None,
                at_ms: None,
                model: None,
                kind: Kind::SessionStart,
            },
        }
    }

    #[test]
    fn lines_round_trip_and_a_partial_line_is_left_for_later() {
        let mut bytes = render(&line(1)).into_bytes();
        bytes.extend_from_slice(b"not json\n");
        let whole = bytes.len() as u64;
        bytes.extend_from_slice(b"{\"v\":1,");
        let window = Window::parse(&bytes, 10, &JsonlCursor::start("s")).unwrap();
        assert_eq!(window.lines.len(), 2);
        assert_eq!(window.lines[0].entry, Entry::Event(Box::new(line(1))));
        assert_eq!(window.lines[1].entry, Entry::Malformed);
        assert_eq!(window.end, 10 + whole);
    }

    #[test]
    fn a_newer_spool_fails_loudly() {
        let bytes = render(&line(2)).into_bytes();
        assert_eq!(
            Window::parse(&bytes, 0, &JsonlCursor::start("s")).unwrap_err(),
            SpoolError::Newer(0, 2)
        );
        assert_eq!(
            Window::parse(b"{\"v\":3,\"other\":true}\n", 0, &JsonlCursor::start("s")).unwrap_err(),
            SpoolError::Newer(0, 3)
        );
    }
}
