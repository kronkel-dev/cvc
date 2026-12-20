//! Antigravity's transcript, one step per line, parsed. Pure: bytes in,
//! steps out.
//!
//! A 1.6.1 line is compact JSON: `step_index`, `source` (`USER_EXPLICIT`,
//! `MODEL`, `SYSTEM`), `type`, `status` (`DONE`, `RUNNING`, `ERROR`, ...),
//! `exit_code` on a shell result, `created_at`, then on a `PLANNER_RESPONSE`
//! `model` and token counts, then `content`, `thinking` and `tool_calls`
//! (`[{name, args}]`, with no call id). Token counts are dropped here.
//!
//! What fails loudly ([`AntigravityError::Shape`]): a JSON object without an
//! integer `step_index` or a string `type`, or with a known field of another
//! type. The message names the field and its JSON type, never a value.
//! What is skipped and counted instead: a line that is not a JSON object at
//! all (a torn or interleaved write).
use crate::harness::adapter::json_type;
use crate::harness::cursor::JsonlCursor;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

/// Why a transcript could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AntigravityError {
    /// A line is JSON but not a step this version reads.
    #[error(
        "an Antigravity transcript line at byte {offset} is not a step this cvc reads: {detail}"
    )]
    Shape { offset: u64, detail: String },
}

/// Which of Antigravity's two transcripts a window was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// `transcript_full.jsonl`: tool arguments as written.
    Full,
    /// `transcript.jsonl`: every tool argument re-encoded as a JSON string,
    /// decoded back here.
    ArgumentsAsStrings,
}

/// One tool call a response made.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub args: Value,
}

/// One step of the transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub index: u64,
    pub source: Option<String>,
    pub kind: String,
    pub status: Option<String>,
    pub exit_code: Option<i64>,
    pub created_at: Option<DateTime<Utc>>,
    pub model: Option<String>,
    pub content: Option<String>,
    pub thinking: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub error: Option<String>,
}

/// One line of a window.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Step(Box<Step>),
    /// Not a JSON object: skipped and counted.
    Malformed,
}

/// A line and where it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub offset: u64,
    pub entry: Entry,
}

/// A window of one conversation's transcript: whole lines read from `start`.
#[derive(Debug, Clone)]
pub struct TranscriptWindow {
    /// The cursor the window was read from.
    pub from: JsonlCursor,
    /// Where the first line starts.
    pub start: u64,
    /// Where the window ends, after its last complete line.
    pub end: u64,
    pub lines: Vec<Line>,
    /// The read stopped at its limit before the end of the record.
    pub limited: bool,
    /// The first line is the response the cursor rests on, which an earlier
    /// batch recorded: it is context for what follows and is not planned
    /// again. Set only when the window starts at the cursor and its first
    /// line is that very response (the key the cursor names).
    pub resumes_at_recorded: bool,
    /// Credential values the reader knows of besides those the window
    /// names (see [`super::redact`]): replaced wherever they appear. Never
    /// stored or printed.
    pub withheld: Vec<String>,
}

/// What the carry names the response the cursor rests on by.
pub(crate) const RECORDED_KEY: &str = "recorded_response";

/// The key of the recorded response `cursor` rests on, if it rests on one.
/// A key is a position and a digest, never text.
pub fn recorded_response(cursor: &JsonlCursor) -> Option<&str> {
    cursor
        .carry
        .extra
        .as_ref()
        .and_then(|extra| extra.get(RECORDED_KEY))
        .and_then(Value::as_str)
}

impl TranscriptWindow {
    /// The window of `bytes`, which start at byte `start` of the record:
    /// every complete line in it (a last line without its newline is left
    /// for a later read). `from` is the cursor it was read from.
    pub fn parse(
        bytes: &[u8],
        start: u64,
        from: &JsonlCursor,
        encoding: Encoding,
        limited: bool,
    ) -> Result<Self, AntigravityError> {
        let mut lines = Vec::new();
        let mut at = 0usize;
        while let Some(found) = bytes[at..].iter().position(|b| *b == b'\n') {
            let raw = &bytes[at..at + found];
            let offset = start + at as u64;
            at += found + 1;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            lines.push(Line {
                offset,
                entry: parse_line(raw, offset, encoding)?,
            });
        }
        let resumes_at_recorded = start == from.byte_offset
            && match (recorded_response(from), lines.first()) {
                (
                    Some(key),
                    Some(Line {
                        entry: Entry::Step(step),
                        ..
                    }),
                ) => step.kind == "PLANNER_RESPONSE" && super::planner::response_key(step) == key,
                _ => false,
            };
        Ok(Self {
            from: from.clone(),
            start,
            end: start + at as u64,
            lines,
            limited,
            resumes_at_recorded,
            withheld: Vec::new(),
        })
    }
}

/// One line, parsed.
pub fn parse_line(raw: &[u8], offset: u64, encoding: Encoding) -> Result<Entry, AntigravityError> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(raw) else {
        return Ok(Entry::Malformed);
    };
    let shape = |detail: String| AntigravityError::Shape { offset, detail };
    let index = match fields.remove("step_index") {
        Some(Value::Number(number)) if number.is_u64() => number.as_u64().unwrap_or_default(),
        Some(other) => {
            return Err(shape(format!(
                "`step_index` is {}, not a non-negative integer",
                json_type(&other)
            )))
        }
        None => return Err(shape("it has no `step_index`".to_owned())),
    };
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        Some(other) => {
            return Err(shape(format!(
                "`type` is {}, not a string",
                json_type(&other)
            )))
        }
        None => return Err(shape("it has no `type`".to_owned())),
    };
    let mut text = |key: &'static str| -> Result<Option<String>, AntigravityError> {
        match fields.remove(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(other) => Err(shape(format!(
                "`{key}` is {}, not a string",
                json_type(&other)
            ))),
        }
    };
    let source = text("source")?;
    let status = text("status")?;
    let created_at = text("created_at")?
        .and_then(|time| DateTime::parse_from_rfc3339(&time).ok())
        .map(|time| time.with_timezone(&Utc));
    let model = text("model")?;
    let content = text("content")?;
    let thinking = text("thinking")?;
    let error = match fields.remove("error") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text),
        // An error object: that there was one is what is kept, never what
        // it says.
        Some(Value::Object(_)) | Some(Value::Array(_)) => Some(String::new()),
        Some(other) => {
            return Err(shape(format!(
                "`error` is {}, not a string or an object",
                json_type(&other)
            )))
        }
    };
    let exit_code = match fields.remove("exit_code") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) if number.is_i64() => number.as_i64(),
        Some(other) => {
            return Err(shape(format!(
                "`exit_code` is {}, not an integer",
                json_type(&other)
            )))
        }
    };
    let tool_calls = match fields.remove("tool_calls") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(calls)) => calls
            .into_iter()
            .map(|call| tool_call(call, encoding).map_err(&shape))
            .collect::<Result<_, _>>()?,
        Some(other) => {
            return Err(shape(format!(
                "`tool_calls` is {}, not an array",
                json_type(&other)
            )))
        }
    };
    Ok(Entry::Step(Box::new(Step {
        index,
        source,
        kind,
        status,
        exit_code,
        created_at,
        model,
        content,
        thinking,
        tool_calls,
        error,
    })))
}

fn tool_call(call: Value, encoding: Encoding) -> Result<ToolCall, String> {
    let Value::Object(mut call) = call else {
        return Err(format!(
            "a tool call is {}, not an object",
            json_type(&call)
        ));
    };
    let name = match call.remove("name") {
        Some(Value::String(name)) => name,
        Some(other) => {
            return Err(format!(
                "a tool call's `name` is {}, not a string",
                json_type(&other)
            ))
        }
        None => return Err("a tool call has no `name`".to_owned()),
    };
    let args = match call.remove("args") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(args)) => Value::Object(match encoding {
            Encoding::Full => args,
            Encoding::ArgumentsAsStrings => args
                .into_iter()
                .map(|(key, value)| (key, decoded(value)))
                .collect(),
        }),
        Some(other) => other,
    };
    Ok(ToolCall { name, args })
}

/// A value of `transcript.jsonl`'s arguments: a JSON string that holds the
/// value's JSON, decoded; anything else as it is.
fn decoded(value: Value) -> Value {
    match &value {
        Value::String(text) => serde_json::from_str(text).unwrap_or(value),
        _ => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(raw: &str) -> Result<Entry, AntigravityError> {
        parse_line(raw.as_bytes(), 7, Encoding::Full)
    }

    #[test]
    fn a_step_is_parsed_and_its_counts_dropped() {
        let Entry::Step(step) = line(r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T10:00:02Z","model":"m","input_tokens":5,"content":"Hi","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}"#).unwrap() else {
            panic!("not a step");
        };
        assert_eq!(step.index, 3);
        assert_eq!(step.kind, "PLANNER_RESPONSE");
        assert_eq!(step.model.as_deref(), Some("m"));
        assert_eq!(step.tool_calls[0].name, "run_command");
        assert_eq!(step.tool_calls[0].args["CommandLine"], "ls");
        assert!(step.created_at.is_some());
    }

    #[test]
    fn a_line_that_is_not_json_is_malformed_and_a_foreign_shape_fails_loudly() {
        for torn in [r#"{"step_index":3,"sou"#, "[1,2]", "\"x\"", "not json"] {
            assert_eq!(line(torn).unwrap(), Entry::Malformed, "{torn}");
        }
        for (raw, needle) in [
            (r#"{"type":"X"}"#, "no `step_index`"),
            (r#"{"step_index":"secret-value","type":"X"}"#, "is a string"),
            (r#"{"step_index":-1,"type":"X"}"#, "an integer"),
            (r#"{"step_index":1}"#, "no `type`"),
            (
                r#"{"step_index":1,"type":"X","content":{"k":"secret-value"}}"#,
                "`content` is an object",
            ),
            (
                r#"{"step_index":1,"type":"X","tool_calls":{}}"#,
                "`tool_calls` is an object",
            ),
            (
                r#"{"step_index":1,"type":"X","tool_calls":[{"args":{}}]}"#,
                "no `name`",
            ),
            (
                r#"{"step_index":1,"type":"X","exit_code":"secret-value"}"#,
                "`exit_code` is a string",
            ),
        ] {
            let error = line(raw).unwrap_err().to_string();
            assert!(error.contains(needle), "{raw}: {error}");
            assert!(!error.contains("secret-value"), "{error}");
            assert!(error.contains("byte 7"), "{error}");
        }
    }

    #[test]
    fn arguments_encoded_as_strings_are_decoded() {
        let raw = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"git status\"","WaitMsBeforeAsync":"5000","Odd":"not json"}}]}"#;
        let Entry::Step(step) =
            parse_line(raw.as_bytes(), 0, Encoding::ArgumentsAsStrings).unwrap()
        else {
            panic!("not a step");
        };
        assert_eq!(
            step.tool_calls[0].args,
            serde_json::json!({"CommandLine": "git status", "WaitMsBeforeAsync": 5000, "Odd": "not json"})
        );
    }

    #[test]
    fn a_window_holds_complete_lines_only() {
        let bytes = b"{\"step_index\":0,\"type\":\"USER_INPUT\"}\n\n{\"step_index\":1,\"ty";
        let window = TranscriptWindow::parse(
            bytes,
            100,
            &JsonlCursor::start("t").at(100),
            Encoding::Full,
            false,
        )
        .unwrap();
        assert_eq!(window.lines.len(), 1);
        assert_eq!(window.lines[0].offset, 100);
        assert_eq!(window.end, 100 + 38);
        assert!(!window.resumes_at_recorded);
    }
}
