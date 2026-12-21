//! The agent transcript Cursor keeps for a conversation, parsed. Pure:
//! bytes in, turns out.
//!
//! The `grok` CLI writes `<home>/agent-host/projects/<slug>/agent-transcripts/
//! <id>/<id>.jsonl`, and the desktop app the same layout under `~/.cursor`.
//! A line is `{"role": "user" | "assistant", "message": {"content":
//! [block, ...]}}`, a block being `{"type": "text", "text"}` or `{"type":
//! "tool_use", "id", "name", "input"}`; a subagent's flat copy ends with
//! `{"type": "turn_ended", "status"}`. There are no tool results, no
//! reasoning and no timestamps, and Cursor says the shape is not a stable
//! contract.
//!
//! A user line's text wraps the person's prompt in `<user_query>` and adds
//! `<timestamp>`; after a compaction, a line of harness context
//! (`<available_subagent_types>`, `<dynamic_tools>`, ...) and the last query
//! again are appended. Only the query is a prompt: every other block is
//! counted as harness context.
//!
//! What fails loudly ([`TranscriptError::Shape`]): a JSON object that is
//! neither a line with a `role` nor a `turn_ended` record, or whose known
//! fields have other types. A block of a type no version is known to write
//! is kept as [`Block::Other`] (a placeholder, counted). A line that is not
//! JSON at all is skipped and counted.
use crate::harness::adapter::json_type;
use serde_json::{Map, Value};

/// Why a transcript could not be read. No message quotes the transcript.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranscriptError {
    #[error("a Cursor transcript line at byte {offset} is not one this cvc reads: {detail}")]
    Shape { offset: u64, detail: String },
}

/// One block of a line's content.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(String),
    ToolUse {
        /// The call's id; a subagent's flat copy gives none.
        id: Option<String>,
        name: String,
        input: Value,
    },
    /// A block of a type this version does not read: its type.
    Other(String),
}

/// One line of the transcript.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    User {
        /// The text of `<user_query>`, or the text outside every block when
        /// there is no such block.
        query: Option<String>,
        /// How many blocks of harness context the line held.
        context: usize,
        blocks: Vec<Block>,
    },
    Assistant {
        blocks: Vec<Block>,
    },
    /// The end of a subagent's turn, in its flat copy.
    TurnEnded,
    /// A line with a role this version does not read.
    OtherRole,
    /// Not JSON: skipped and counted.
    Malformed,
}

/// A parsed transcript.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transcript {
    pub lines: Vec<Line>,
}

/// One turn: a person's query and the assistant lines that follow it, up
/// to the next query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub query: Option<String>,
    /// The assistant's text blocks, in order.
    pub texts: Vec<String>,
    /// The ids of the tool calls the assistant made.
    pub tool_ids: Vec<String>,
    /// Block types this version does not read.
    pub unrecorded: Vec<String>,
}

impl Transcript {
    /// Parses whole lines of `bytes`, the first of which starts at byte
    /// `start` of the file.
    pub fn parse(bytes: &[u8], start: u64) -> Result<Self, TranscriptError> {
        let mut lines = Vec::new();
        let mut offset = start;
        for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
            let at = offset;
            offset += raw.len() as u64;
            let trimmed = raw.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let value = match serde_json::from_slice::<Value>(trimmed) {
                Ok(Value::Object(object)) => object,
                _ => {
                    lines.push(Line::Malformed);
                    continue;
                }
            };
            lines.push(
                line(&value).map_err(|detail| TranscriptError::Shape { offset: at, detail })?,
            );
        }
        Ok(Self { lines })
    }

    /// The turns, in order. Lines before the first query form a turn with
    /// no query.
    pub fn turns(&self) -> Vec<Turn> {
        let mut turns: Vec<Turn> = Vec::new();
        for line in &self.lines {
            match line {
                Line::User {
                    query: Some(query), ..
                } => turns.push(Turn {
                    query: Some(query.clone()),
                    ..Turn::default()
                }),
                Line::Assistant { blocks } => {
                    if turns.is_empty() {
                        turns.push(Turn::default());
                    }
                    let turn = turns.last_mut().expect("pushed above");
                    for block in blocks {
                        match block {
                            Block::Text(text) => turn.texts.push(text.clone()),
                            Block::ToolUse { id: Some(id), .. } => turn.tool_ids.push(id.clone()),
                            Block::ToolUse { id: None, .. } => {}
                            Block::Other(kind) => turn.unrecorded.push(kind.clone()),
                        }
                    }
                }
                _ => {}
            }
        }
        turns
    }
}

fn line(value: &Map<String, Value>) -> Result<Line, String> {
    match value.get("role") {
        None => {}
        Some(Value::String(role)) => {
            let blocks = content(value)?;
            return Ok(match role.as_str() {
                "user" => {
                    let (query, context) = user_query(&blocks);
                    Line::User {
                        query,
                        context,
                        blocks,
                    }
                }
                "assistant" => Line::Assistant { blocks },
                _ => Line::OtherRole,
            });
        }
        Some(other) => return Err(format!("`role` is {}, not a string", json_type(other))),
    }
    match value.get("type").and_then(Value::as_str) {
        Some("turn_ended") => Ok(Line::TurnEnded),
        Some(_) => Ok(Line::OtherRole),
        None => Err("it has neither a `role` nor a `type`".to_owned()),
    }
}

fn content(value: &Map<String, Value>) -> Result<Vec<Block>, String> {
    let message = match value.get("message") {
        Some(Value::Object(message)) => message,
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(other) => return Err(format!("`message` is {}, not an object", json_type(other))),
    };
    let items = match message.get("content") {
        Some(Value::Array(items)) => items,
        Some(Value::String(text)) => return Ok(vec![Block::Text(text.clone())]),
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(other) => {
            return Err(format!(
                "`message.content` is {}, not an array",
                json_type(other)
            ))
        }
    };
    items
        .iter()
        .map(|item| {
            let Value::Object(item) = item else {
                return Err(format!(
                    "a `message.content` item is {}, not an object",
                    json_type(item)
                ));
            };
            let text = |key: &str| -> Result<Option<String>, String> {
                match item.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(text)) => Ok(Some(text.clone())),
                    Some(other) => Err(format!(
                        "a block's `{key}` is {}, not a string",
                        json_type(other)
                    )),
                }
            };
            Ok(match item.get("type").and_then(Value::as_str) {
                Some("text") => Block::Text(text("text")?.unwrap_or_default()),
                Some("tool_use") => Block::ToolUse {
                    id: text("id")?,
                    name: text("name")?.unwrap_or_default(),
                    input: item.get("input").cloned().unwrap_or(Value::Null),
                },
                Some(other) => Block::Other(other.to_owned()),
                None => Block::Other(String::new()),
            })
        })
        .collect()
}

/// The person's query in a user line, and how many blocks of harness
/// context it held besides.
fn user_query(blocks: &[Block]) -> (Option<String>, usize) {
    let mut query: Option<String> = None;
    let mut outside: Vec<String> = Vec::new();
    let mut context = 0;
    for block in blocks {
        let Block::Text(text) = block else {
            continue;
        };
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let Some((before, tag, inner, after)) = next_block(rest) else {
                outside.push(rest.to_owned());
                break;
            };
            outside.push(before.to_owned());
            match tag {
                "user_query" => {
                    let inner = inner.trim();
                    if !inner.is_empty() {
                        query = Some(match query.take() {
                            Some(earlier) => format!("{earlier}\n\n{inner}"),
                            None => inner.to_owned(),
                        });
                    }
                }
                "timestamp" => {}
                _ => context += 1,
            }
            rest = after;
        }
    }
    if query.is_none() {
        let text = outside
            .iter()
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !text.is_empty() {
            query = Some(text);
        }
    }
    (query, context)
}

/// The first top-level `<tag>...</tag>` block of `text`: what comes before
/// it, its tag, its content and what comes after it.
fn next_block(text: &str) -> Option<(&str, &str, &str, &str)> {
    let mut from = 0;
    while let Some(open) = text[from..].find('<').map(|at| from + at) {
        let rest = &text[open + 1..];
        let end = rest.find('>')?;
        let tag = &rest[..end];
        let valid = !tag.is_empty()
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if valid {
            let close = format!("</{tag}>");
            let body = &rest[end + 1..];
            if let Some(at) = body.find(&close) {
                return Some((&text[..open], tag, &body[..at], &body[at + close.len()..]));
            }
        }
        from = open + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_is_the_prompt_and_other_blocks_are_context() {
        let bytes = br#"{"role":"user","message":{"content":[{"type":"text","text":"<timestamp>t</timestamp>\n<user_query>\nhello\n</user_query>"}]}}
{"role":"user","message":{"content":[{"type":"text","text":"<available_subagent_types>\nx\n</available_subagent_types>\n\n<dynamic_tools>\ny\n</dynamic_tools>"}]}}
{"role":"user","message":{"content":[{"type":"text","text":"plain words"}]}}
"#;
        let transcript = Transcript::parse(bytes, 0).unwrap();
        let queries: Vec<_> = transcript
            .lines
            .iter()
            .map(|line| match line {
                Line::User { query, context, .. } => (query.clone(), *context),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            queries,
            [
                (Some("hello".to_owned()), 0),
                (None, 2),
                (Some("plain words".to_owned()), 0)
            ]
        );
    }

    #[test]
    fn a_line_of_no_known_shape_fails_without_quoting_it() {
        let error = Transcript::parse(b"{\"secret\":\"value\"}\n", 7).unwrap_err();
        assert_eq!(
            error,
            TranscriptError::Shape {
                offset: 7,
                detail: "it has neither a `role` nor a `type`".to_owned()
            }
        );
        assert!(!error.to_string().contains("value"));
        let torn = Transcript::parse(b"{\"role\":\"user\",\"mess\n", 0).unwrap();
        assert_eq!(torn.lines, [Line::Malformed]);
    }

    #[test]
    fn turns_collect_texts_and_tool_ids() {
        let bytes = br#"{"role":"user","message":{"content":[{"type":"text","text":"<user_query>q</user_query>"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"a"},{"type":"tool_use","id":"t1","name":"Shell","input":{}}]}}
{"role":"assistant","message":{"content":[{"type":"future_block_kind"},{"type":"text","text":"b"}]}}
"#;
        let turns = Transcript::parse(bytes, 0).unwrap().turns();
        assert_eq!(
            turns,
            [Turn {
                query: Some("q".to_owned()),
                texts: vec!["a".to_owned(), "b".to_owned()],
                tool_ids: vec!["t1".to_owned()],
                unrecorded: vec!["future_block_kind".to_owned()],
            }]
        );
    }
}
