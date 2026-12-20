//! Where reading an OpenCode session resumes: after the last response
//! recorded, by its message's place in the session.
//!
//! A message's place is `(time_created, id)`: its creation time in
//! milliseconds, then its id for messages created in the same millisecond.
//! Never the id alone: the time prefix of OpenCode's ids wrapped on
//! 2026-08-14, so ids are not in time order across that date. The same place
//! serves both layouts: OpenCode's 2.x migration copies a 1.x session's
//! messages with their ids and creation times, so a session recorded under
//! 1.x resumes where it was once OpenCode reads it from its 2.x tables. In
//! 2.x the reader also keeps the message's `seq`, for reports only.
use crate::harness::cursor::{Carry, CursorCodec, CursorError, Progress};
use serde::{Deserialize, Serialize};

/// See the module docs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageCursor {
    /// The last recorded response's `time_created`, in milliseconds; `None`
    /// before anything is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_created_ms: Option<i64>,
    /// Its message id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Its `seq` (2.x), for reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Carry::is_empty")]
    pub carry: Carry,
}

impl MessageCursor {
    /// The start of a session.
    pub fn start() -> Self {
        Self {
            time_created_ms: None,
            message_id: None,
            seq: None,
            carry: Carry::default(),
        }
    }

    /// After the message at `time_created_ms` with id `message_id`.
    pub fn after(time_created_ms: i64, message_id: impl Into<String>, seq: Option<u64>) -> Self {
        Self {
            time_created_ms: Some(time_created_ms),
            message_id: Some(message_id.into()),
            seq,
            carry: Carry::default(),
        }
    }

    /// The place, for ordering: `None` is before every message.
    pub fn place(&self) -> Option<(i64, &str)> {
        Some((self.time_created_ms?, self.message_id.as_deref()?))
    }
}

impl CursorCodec for MessageCursor {
    const KIND: &'static str = "opencode-message";
    const VERSION: u32 = 1;

    fn encode(&self) -> serde_json::Value {
        // A struct of plain fields always serializes.
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    fn decode(version: u32, _epoch: u64, state: &serde_json::Value) -> Result<Self, CursorError> {
        if version != 1 {
            return Err(CursorError::Version(version));
        }
        let cursor =
            Self::deserialize(state).map_err(|error| CursorError::State(error.to_string()))?;
        // Both halves of a place, or neither.
        if cursor.time_created_ms.is_some() != cursor.message_id.is_some() {
            return Err(CursorError::State("a place needs a time and an id".into()));
        }
        Ok(cursor)
    }

    /// By place; the start is behind every place.
    fn progress(&self, previous: &Self) -> Progress {
        match self.place().cmp(&previous.place()) {
            std::cmp::Ordering::Greater => Progress::Forward,
            std::cmp::Ordering::Equal => Progress::Same,
            std::cmp::Ordering::Less => Progress::Backward,
        }
    }

    fn describe(&self) -> String {
        match (self.place(), self.seq) {
            (None, _) => "the start".to_owned(),
            (Some(_), Some(seq)) => format!("message seq {seq}"),
            (Some((time, _)), None) => format!("the message created at {time} ms"),
        }
    }

    fn carry(&self) -> Carry {
        self.carry.clone()
    }

    fn with_carry(self, carry: Carry) -> Self {
        Self { carry, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_cursor_orders_by_time_then_id_never_by_id_alone() {
        // `msg_0…` sorts before `msg_f…`, yet was created later (the id's
        // time prefix wrapped).
        let before_wrap = MessageCursor::after(1_786_000_000_000, "msg_fff", None);
        let after_wrap = MessageCursor::after(1_786_000_000_001, "msg_000", None);
        assert_eq!(after_wrap.progress(&before_wrap), Progress::Forward);
        assert_eq!(before_wrap.progress(&after_wrap), Progress::Backward);
        let same_ms = MessageCursor::after(1_786_000_000_001, "msg_001", Some(4));
        assert_eq!(same_ms.progress(&after_wrap), Progress::Forward);
        assert_eq!(
            MessageCursor::start().progress(&before_wrap),
            Progress::Backward
        );
        assert_eq!(
            before_wrap.progress(&MessageCursor::start()),
            Progress::Forward
        );
        assert_eq!(after_wrap.progress(&after_wrap.clone()), Progress::Same);
    }

    #[test]
    fn a_cursor_round_trips_and_refuses_what_it_does_not_know() {
        let cursor = MessageCursor::after(5, "msg_a", Some(7));
        assert_eq!(
            cursor.encode(),
            json!({"time_created_ms": 5, "message_id": "msg_a", "seq": 7})
        );
        assert_eq!(
            MessageCursor::decode(1, 0, &cursor.encode()).unwrap(),
            cursor
        );
        assert_eq!(MessageCursor::start().encode(), json!({}));
        assert_eq!(cursor.describe(), "message seq 7");
        assert!(MessageCursor::decode(2, 0, &cursor.encode()).is_err());
        for state in [
            json!({"time_created_ms": 5}),
            json!({"message_id": "msg_a"}),
            json!({"time_created_ms": 5, "message_id": "msg_a", "text": "x"}),
        ] {
            assert!(MessageCursor::decode(1, 0, &state).is_err(), "{state}");
        }
    }
}
