//! OpenCode's sessions, messages and parts as the reader hands them on: one
//! shape for both database layouts, holding only what the planner uses.
//!
//! Each row's JSON is decoded here and nowhere else, so what is dropped is
//! dropped before anything else sees it: provider metadata (OpenAI's
//! `reasoningEncryptedContent`, Anthropic's `signature`, every other
//! `metadata` and `native` field), file contents and `data:` URLs, error
//! details (`responseHeaders` can carry `set-cookie`; only an error's name is
//! kept), token counts, costs, snapshots and summaries of diffs. A type this
//! version does not know becomes [`Part::Unknown`] or [`Body::Unknown`],
//! naming its type only.
use serde_json::{Map, Value};

/// Which layout a session's messages are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layout {
    /// OpenCode 1.x: `session`, `message`, `part`.
    V1,
    /// OpenCode 2.x: `session_v2`, `session_message` and, from 2.2, `session_part`.
    V2,
}

impl Layout {
    pub const fn name(self) -> &'static str {
        match self {
            Layout::V1 => "1.x",
            Layout::V2 => "2.x",
        }
    }
}

/// A session row, its allow-listed columns only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub layout: Layout,
    pub parent_id: Option<String>,
    /// The source of a 2.x fork (`fork_session_id`); 1.x records none.
    pub fork_of: Option<String>,
    /// Where the session started: absolute, set when it was created.
    pub directory: String,
    pub title: Option<String>,
    /// The OpenCode version that created the session.
    pub version: String,
    /// The agent the session runs (`agent`).
    pub agent: Option<String>,
    pub time_created: i64,
    pub time_updated: i64,
    /// The message a pending revert starts at: it and everything after it
    /// are undone and hidden, and deleted when the person prompts again.
    pub revert_from: Option<String>,
    /// A 2.x fork's history copied from its source ends at this `seq`
    /// (from `fork_boundary`): those messages are not the fork's own.
    pub inherited_through_seq: Option<u64>,
}

/// Where a message is in its session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub time_created: i64,
    pub id: String,
}

/// One message, decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: String,
    pub time_created: i64,
    /// `session_message.seq` (2.x).
    pub seq: Option<u64>,
    pub body: Body,
}

impl Message {
    pub fn position(&self) -> Position {
        Position {
            time_created: self.time_created,
            id: self.id.clone(),
        }
    }
}

/// What a message is.
#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    User(User),
    Assistant(Assistant),
    /// Text OpenCode added on the person's side (a 2.x `synthetic` message).
    Synthetic(String),
    /// A finished compaction's summary (2.x `compaction`, `completed`).
    Compaction(Option<String>),
    /// The person's own shell command (2.x `shell`, `!command`).
    Shell {
        command: String,
    },
    /// Context OpenCode gives the model and never records here: 2.x
    /// `system` and `skill` messages (reminders, skill instructions).
    HarnessContext(&'static str),
    /// A turn ended (2.x `idle`).
    Idle,
    /// Bookkeeping: an agent, model or location switch.
    Bookkeeping(&'static str),
    /// A message type this version does not know.
    Unknown(String),
    /// A row larger than the reader reads, or whose JSON is not an object:
    /// counted, never read.
    Unreadable(&'static str),
}

/// A person's message, or a delegating agent's task in a child session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct User {
    pub texts: Vec<Text>,
    /// Attachments, by MIME type only.
    pub files: Vec<String>,
    /// Agents the person mentioned (`@agent`).
    pub agents: Vec<String>,
    /// A command that runs a subagent (1.x `subtask`): its agent and
    /// description.
    pub subtasks: Vec<(String, String)>,
    /// The message asks for a compaction (1.x `compaction` part).
    pub compaction: bool,
    /// Part types this version does not know.
    pub unknown: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    /// OpenCode wrote it, not the person (1.x `synthetic`).
    pub synthetic: bool,
}

/// One model step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Assistant {
    /// The user message the step answers (1.x `parentID`); 2.x has none.
    pub parent_id: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    /// The working directory OpenCode ran the step in (1.x `path.cwd`).
    pub cwd: Option<String>,
    /// A 1.x compaction summary (`summary: true`), not a response.
    pub summary: bool,
    /// When the step closed, also on abort and error.
    pub completed: Option<i64>,
    /// The error's name (`MessageAbortedError`, `APIError`), never its
    /// details.
    pub error: Option<String>,
    pub finish: Option<String>,
    pub parts: Vec<Part>,
}

/// One part of a model step.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Reasoning {
        text: String,
        /// The provider gave a summary of the reasoning, not the reasoning
        /// (OpenAI models).
        summary: bool,
    },
    Tool(Tool),
    /// Files a step changed (1.x `patch`), as OpenCode spells them.
    Patch(Vec<String>),
    /// Bookkeeping parts (`step-start`, `step-finish`, `snapshot`,
    /// `retry`, `compaction`, `agent`), skipped.
    Bookkeeping(&'static str),
    Unknown(String),
    Unreadable(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Pending,
    Running,
    Completed,
    Error,
}

/// A tool call and its result.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub call_id: Option<String>,
    pub name: String,
    pub state: ToolState,
    /// The call's arguments as the model gave them.
    pub input: Value,
    /// What the tool returned (completed), or its error text.
    pub output: Option<String>,
    /// A bash call's exit status (`metadata.exit`).
    pub exit: Option<i64>,
    /// The child session a `task` (1.x) or `subagent` (2.x) call ran.
    pub child_session: Option<String>,
    /// Files the call changed, as its metadata names them (`apply_patch`).
    pub files: Vec<String>,
}

// ---- decoding ---------------------------------------------------------------------

fn text_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn int_field(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(Value::as_i64)
}

fn object_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    object.get(key).and_then(Value::as_object)
}

/// Whether reasoning `metadata` (1.x) or `native` (2.x) says the provider
/// gave a summary: OpenAI's reasoning items, which carry an item id or
/// encrypted content beside their summary text.
fn is_provider_summary(object: &Map<String, Value>) -> bool {
    ["metadata", "native"].iter().any(|key| {
        object_field(object, key).is_some_and(|metadata| metadata.contains_key("openai"))
    })
}

/// The child session a task or subagent call ran, from its metadata, its
/// input (a resumed child, 2.x `sessionID`, 1.x `task_id`) or its result.
fn child_session(name: &str, state: &Map<String, Value>) -> Option<String> {
    if !matches!(name, "task" | "subagent") {
        return None;
    }
    let metadata = object_field(state, "metadata");
    let input = object_field(state, "input");
    let output = object_field(state, "output");
    metadata
        .and_then(|metadata| {
            text_field(metadata, "sessionId").or_else(|| text_field(metadata, "sessionID"))
        })
        .or_else(|| output.and_then(|output| text_field(output, "sessionID")))
        .or_else(|| {
            input.and_then(|input| {
                text_field(input, "sessionID").or_else(|| text_field(input, "task_id"))
            })
        })
        .filter(|id| id.starts_with("ses"))
}

fn files_of(metadata: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(files) = metadata.and_then(|metadata| metadata.get("files")) else {
        return Vec::new();
    };
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| match file {
            Value::String(path) => Some(path.clone()),
            Value::Object(file) => text_field(file, "filePath")
                .or_else(|| text_field(file, "file"))
                .or_else(|| text_field(file, "path")),
            _ => None,
        })
        .collect()
}

/// The text of 2.x tool content (`[{type: "text", text}, {type: "file", …}]`):
/// text items only, a file as `[file]`.
fn content_text(content: Option<&Value>) -> Option<String> {
    let items = content?.as_array()?;
    let texts: Vec<String> = items
        .iter()
        .filter_map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => item.get("text").and_then(Value::as_str).map(str::to_owned),
            Some(_) => Some("[file]".to_owned()),
            None => None,
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn tool_state(status: Option<&str>) -> ToolState {
    match status {
        Some("completed") => ToolState::Completed,
        Some("error") => ToolState::Error,
        Some("running") => ToolState::Running,
        // `pending` (1.x) and `streaming` (2.x): the call was still being
        // written.
        _ => ToolState::Pending,
    }
}

/// A tool part: 1.x `{callID, tool, state}` or 2.x `{id, name, state}`.
fn tool(part: &Map<String, Value>) -> Part {
    let name = text_field(part, "tool")
        .or_else(|| text_field(part, "name"))
        .unwrap_or_default();
    let call_id = text_field(part, "callID").or_else(|| text_field(part, "id"));
    let empty = Map::new();
    let state = object_field(part, "state").unwrap_or(&empty);
    let status = tool_state(state.get("status").and_then(Value::as_str));
    let metadata = object_field(state, "metadata");
    let output = match status {
        ToolState::Completed => {
            text_field(state, "output").or_else(|| content_text(state.get("content")))
        }
        ToolState::Error => match state.get("error") {
            Some(Value::String(error)) => Some(error.clone()),
            // A 2.x error is `{type, message, …}`: its message only.
            Some(Value::Object(error)) => text_field(error, "message"),
            _ => None,
        }
        .or_else(|| content_text(state.get("content"))),
        _ => None,
    };
    let input = match state.get("input") {
        Some(Value::Object(input)) => Value::Object(input.clone()),
        // A 2.x call still streaming holds its arguments as raw text.
        _ => Value::Object(Map::new()),
    };
    Part::Tool(Tool {
        child_session: child_session(&name, state),
        files: files_of(metadata),
        exit: metadata.and_then(|metadata| int_field(metadata, "exit")),
        call_id,
        name,
        state: status,
        input,
        output,
    })
}

/// One assistant part of either layout.
pub fn assistant_part(part: &Value) -> Part {
    let Some(part) = part.as_object() else {
        return Part::Unreadable("part");
    };
    let Some(kind) = part.get("type").and_then(Value::as_str) else {
        return Part::Unreadable("part");
    };
    match kind {
        "text" => {
            // 1.x marks text OpenCode itself wrote; it is not the model's.
            if part.get("synthetic").and_then(Value::as_bool) == Some(true) {
                return Part::Bookkeeping("synthetic-text");
            }
            Part::Text(text_field(part, "text").unwrap_or_default())
        }
        "reasoning" => Part::Reasoning {
            text: text_field(part, "text").unwrap_or_default(),
            summary: is_provider_summary(part),
        },
        "tool" => tool(part),
        "patch" => Part::Patch(
            part.get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|file| file.as_str().map(str::to_owned))
                .collect(),
        ),
        "step-start" => Part::Bookkeeping("step-start"),
        "step-finish" => Part::Bookkeeping("step-finish"),
        "snapshot" => Part::Bookkeeping("snapshot"),
        "retry" => Part::Bookkeeping("retry"),
        "compaction" => Part::Bookkeeping("compaction"),
        "agent" => Part::Bookkeeping("agent"),
        // A file a tool or the model attached: never its data.
        "file" => Part::Bookkeeping("file"),
        "subtask" => Part::Bookkeeping("subtask"),
        other => Part::Unknown(other.to_owned()),
    }
}

/// The MIME type of a file part or attachment, when it is a plain one.
fn mime(file: &Map<String, Value>) -> String {
    text_field(file, "mime")
        .filter(|mime| {
            mime.len() <= 100
                && mime
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'+' | b'-'))
        })
        .unwrap_or_else(|| "file".to_owned())
}

/// A 1.x user message's parts.
pub fn user_parts_v1(parts: &[Value]) -> User {
    let mut user = User::default();
    for part in parts {
        let Some(part) = part.as_object() else {
            user.unknown.push("unreadable-part".to_owned());
            continue;
        };
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                // `ignored` text is kept out of the model's context by OpenCode.
                if part.get("ignored").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                user.texts.push(Text {
                    text: text_field(part, "text").unwrap_or_default(),
                    synthetic: part.get("synthetic").and_then(Value::as_bool) == Some(true),
                });
            }
            Some("file") => user.files.push(mime(part)),
            Some("agent") => user.agents.extend(text_field(part, "name")),
            Some("subtask") => user.subtasks.push((
                text_field(part, "agent").unwrap_or_default(),
                text_field(part, "description").unwrap_or_default(),
            )),
            Some("compaction") => user.compaction = true,
            Some(other) => user.unknown.push(other.to_owned()),
            None => user.unknown.push("unreadable-part".to_owned()),
        }
    }
    user
}

/// The fields of a 1.x message row's JSON, with its parts: a user message
/// or an assistant step.
pub fn message_v1(data: &Map<String, Value>, parts: &[Value]) -> Body {
    match data.get("role").and_then(Value::as_str) {
        Some("user") => Body::User(user_parts_v1(parts)),
        Some("assistant") => {
            let time = object_field(data, "time");
            Body::Assistant(Assistant {
                parent_id: text_field(data, "parentID"),
                model: text_field(data, "modelID"),
                agent: text_field(data, "agent").or_else(|| text_field(data, "mode")),
                cwd: object_field(data, "path").and_then(|path| text_field(path, "cwd")),
                summary: data.get("summary").and_then(Value::as_bool) == Some(true),
                completed: time.and_then(|time| int_field(time, "completed")),
                error: object_field(data, "error").and_then(|error| text_field(error, "name")),
                finish: text_field(data, "finish"),
                parts: parts.iter().map(assistant_part).collect(),
            })
        }
        Some(other) => Body::Unknown(other.to_owned()),
        None => Body::Unreadable("message"),
    }
}

/// A 2.x message row: its `type` column, its JSON and, for an assistant,
/// its `session_part` rows (already in ordinal order) before any inline
/// `content`, as OpenCode reads them.
pub fn message_v2(kind: &str, data: &Map<String, Value>, parts: &[Value]) -> Body {
    match kind {
        "user" => {
            let mut user = User::default();
            if let Some(text) = text_field(data, "text") {
                user.texts.push(Text {
                    text,
                    synthetic: false,
                });
            }
            user.files = data
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .map(mime)
                .collect();
            user.agents = data
                .get("agents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|agent| agent.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            Body::User(user)
        }
        "assistant" => {
            let time = object_field(data, "time");
            let inline = data.get("content").and_then(Value::as_array);
            let content: Vec<Part> = parts
                .iter()
                .chain(inline.into_iter().flatten())
                .map(assistant_part)
                .collect();
            Body::Assistant(Assistant {
                parent_id: None,
                model: object_field(data, "model").and_then(|model| text_field(model, "id")),
                agent: text_field(data, "agent"),
                cwd: None,
                summary: false,
                completed: time.and_then(|time| int_field(time, "completed")),
                error: object_field(data, "error").and_then(|error| {
                    text_field(error, "type").or_else(|| text_field(error, "name"))
                }),
                finish: text_field(data, "finish"),
                parts: content,
            })
        }
        "synthetic" => Body::Synthetic(text_field(data, "text").unwrap_or_default()),
        "compaction" => Body::Compaction(
            (data.get("status").and_then(Value::as_str) == Some("completed"))
                .then(|| text_field(data, "summary"))
                .flatten(),
        ),
        "shell" => Body::Shell {
            command: text_field(data, "command").unwrap_or_default(),
        },
        "system" => Body::HarnessContext("system"),
        "skill" => Body::HarnessContext("skill"),
        "idle" => Body::Idle,
        "agent-switched" => Body::Bookkeeping("agent-switched"),
        "model-switched" => Body::Bookkeeping("model-switched"),
        "location-switched" => Body::Bookkeeping("location-switched"),
        other => Body::Unknown(other.to_owned()),
    }
}

/// The message a session's `revert` JSON starts at.
pub fn revert_from(revert: Option<&str>) -> Option<String> {
    let value: Value = serde_json::from_str(revert?).ok()?;
    value
        .get("messageID")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Provider metadata, file data and error details are dropped when a row
    /// is decoded; only what the planner uses is kept.
    #[test]
    fn large_and_private_values_are_dropped_on_decode() {
        let reasoning = json!({"type": "reasoning", "text": "thinking", "time": {"start": 1},
            "metadata": {"openai": {"itemId": "rs_1", "reasoningEncryptedContent": "ENCRYPTED"}}});
        let anthropic = json!({"type": "reasoning", "text": "more", "time": {"start": 1},
            "metadata": {"anthropic": {"signature": "SIGNED"}}});
        assert_eq!(
            assistant_part(&reasoning),
            Part::Reasoning {
                text: "thinking".into(),
                summary: true
            }
        );
        assert_eq!(
            assistant_part(&anthropic),
            Part::Reasoning {
                text: "more".into(),
                summary: false
            }
        );
        let data = json!({"role": "assistant", "parentID": "msg_u", "modelID": "m", "providerID": "p",
            "mode": "build", "agent": "build", "path": {"cwd": "/w", "root": "/w"}, "cost": 1.5,
            "tokens": {"input": 1, "output": 2, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1, "completed": 2},
            "error": {"name": "APIError", "data": {"message": "m", "responseHeaders": {"set-cookie": "COOKIE"}}}});
        let user = json!([{"type": "file", "mime": "image/png", "url": "data:image/png;base64,AAAA", "filename": "x.png"}]);
        let body = message_v1(data.as_object().unwrap(), &[reasoning, anthropic]);
        let rendered = format!("{body:?}");
        for dropped in ["ENCRYPTED", "SIGNED", "COOKIE", "responseHeaders"] {
            assert!(!rendered.contains(dropped), "{dropped}: {rendered}");
        }
        let Body::Assistant(step) = body else {
            panic!("an assistant step")
        };
        assert_eq!(step.error.as_deref(), Some("APIError"));
        assert_eq!(step.completed, Some(2));
        let user = user_parts_v1(user.as_array().unwrap());
        assert_eq!(user.files, ["image/png"]);
        assert!(!format!("{user:?}").contains("base64"));
    }

    #[test]
    fn tool_parts_of_both_layouts_decode_alike() {
        let v1 = json!({"type": "tool", "callID": "c1", "tool": "bash", "state": {"status": "completed",
            "input": {"command": "git commit -m x"}, "output": "[main abc1234] x", "title": "t",
            "metadata": {"exit": 0, "output": "[main abc1234] x"}, "time": {"start": 1, "end": 2}}});
        let v2 = json!({"type": "tool", "id": "c1", "name": "bash", "state": {"status": "completed",
            "input": {"command": "git commit -m x"}, "content": [{"type": "text", "text": "[main abc1234] x"}],
            "metadata": {"exit": 0}}, "time": {"created": 1}});
        assert_eq!(assistant_part(&v1), assistant_part(&v2));
        let task = json!({"type": "tool", "callID": "c2", "tool": "task", "state": {"status": "running",
            "input": {"description": "d", "prompt": "p", "subagent_type": "general"},
            "metadata": {"sessionId": "ses_child", "parentSessionId": "ses_root"}, "time": {"start": 1}}});
        let Part::Tool(task) = assistant_part(&task) else {
            panic!("a tool part")
        };
        assert_eq!(task.child_session.as_deref(), Some("ses_child"));
        assert_eq!(task.state, ToolState::Running);
        assert_eq!(
            assistant_part(&json!({"type": "hologram"})),
            Part::Unknown("hologram".into())
        );
        assert_eq!(assistant_part(&json!("text")), Part::Unreadable("part"));
    }
}
