//! One hook payload of Cursor (Grok Build), read into the one event shape the
//! planner works with. Pure: a payload in, an [`Event`] out.
//!
//! Two products send two formats, and the `grok` CLI can send both for the
//! same moment:
//!
//! * **Cursor's format**: the desktop app's `hooks.json` entries, and the
//!   CLI's own entries of a `.cursor/hooks.json` (run only behind Grok's
//!   `cursor_hook_entries` feature). camelCase event names
//!   (`beforeSubmitPrompt`, `postToolUse`, `stop`, ...), snake_case fields,
//!   and always `cursor_version`. The session is `conversation_id`, the
//!   prompt `generation_id` (empty on the CLI's tool events).
//! * **Grok's format**: the CLI's own `.grok/hooks/*.json`. PascalCase event
//!   names in `hook_event_name` (`UserPromptSubmit`, `PostToolUse`, `Stop`,
//!   ...), each field in camelCase and snake_case side by side. The session
//!   is `session_id`, the prompt `promptId` (absent on tool events).
//!
//! Both name a tool call by the same id (`tool_use_id`), and a prompt by the
//! same id, so the planner merges what both say of one call or one prompt.
//!
//! # What is read
//!
//! Only the keys in [`PAYLOAD_KEYS`]. Everything else a payload carries
//! (`user_email`, `permission_mode`, an edit's old and new strings, a file
//! read's content) is never read. Of what is read, an [`Event`] keeps the
//! ids, the event's time, the prompt, the reasoning and response texts, each
//! tool call's name, arguments, output text and exit code, and a
//! subagent's id, type, task and parent. Nothing here is scrubbed or
//! bounded: whoever stores an event does that first
//! ([`crate::harness::adapter::RecordSource::record_event`]).
//!
//! # Drift
//!
//! A payload that is not a JSON object with a string `hook_event_name`, or
//! one whose fields have other JSON types than these, is refused
//! ([`EventError`], naming the key and its type, never a value). An event
//! name this version does not know is kept as [`Kind::Other`], which the
//! planner counts as a placeholder.
use crate::harness::adapter::json_type;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The top-level payload keys an event is read from, in both formats. The
/// shell copies exactly these into the adapter's slice of the payload, so no
/// other key reaches the adapter.
pub const PAYLOAD_KEYS: &[&str] = &[
    // Both formats.
    "hook_event_name",
    "session_id",
    "transcript_path",
    "cwd",
    "tool_name",
    "tool_input",
    "tool_use_id",
    "duration_ms",
    "reason",
    "error",
    // Cursor's format.
    "cursor_version",
    "conversation_id",
    "generation_id",
    "workspace_roots",
    "model",
    "prompt",
    "text",
    "tool_output",
    "error_message",
    "failure_type",
    "is_interrupt",
    "duration",
    "command",
    "output",
    "file_path",
    "status",
    "subagent_id",
    "subagent_type",
    "task",
    "parent_conversation_id",
    "tool_call_id",
    "git_branch",
    "is_parallel_worker",
    "is_background_agent",
    "summary",
    "trigger",
    "final_status",
    // Grok's format.
    "hookEventName",
    "sessionId",
    "promptId",
    "timestamp",
    "workspaceRoot",
    "tool_response",
    "last_assistant_message",
    "agent_id",
    "agent_type",
    "description",
    "source",
    "error_type",
    // The ingest a hook starts detached names itself (see the adapter).
    "cvc_ingest",
];

/// Which format a payload is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Cursor's `hooks.json` entries (the desktop app, and the CLI behind
    /// its feature flag).
    Cursor,
    /// The `grok` CLI's own hooks.
    Grok,
}

/// One hook event, as the planner reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub format: Format,
    /// The hook event's name, as the payload spells it.
    pub name: String,
    /// The session the event is of: a subagent's own events carry the
    /// subagent's id.
    pub conversation: String,
    /// The prompt (Cursor's generation) the event belongs to, when the
    /// payload names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// When the agent says the event happened (Grok's `timestamp`), in
    /// milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
    /// The model, where the payload names one (the desktop app's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub kind: Kind,
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "of",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Kind {
    SessionStart,
    /// A person's prompt (`beforeSubmitPrompt`, `UserPromptSubmit`), or a
    /// subagent's first message.
    Prompt {
        text: String,
    },
    /// A tool call that ran, or failed to.
    Tool(Tool),
    /// Reasoning the agent exposed (`afterAgentThought`).
    Thought {
        text: String,
    },
    /// The turn's response text (`afterAgentResponse`).
    Response {
        text: String,
    },
    /// The turn ended.
    Stop {
        outcome: Outcome,
        /// The turn's last assistant message, where the event carries it
        /// (Grok's `Stop`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_message: Option<String>,
    },
    /// A subagent started, named in its parent's session.
    SubagentStart(Subagent),
    /// A subagent's turn ended, named in the subagent's own session.
    SubagentStop {
        child: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// The conversation is about to be compacted.
    Compact {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
    },
    /// The conversation was compacted (Grok's `PostCompact`).
    Compacted,
    SessionEnd,
    /// An event that carries no conversation content (Grok's
    /// `Notification`, a hook before a tool runs): skipped and counted.
    Ignored,
    /// An event this version does not read; its name is [`Event::name`].
    Other,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    /// Grok's `StopCancelled`: interrupted, or refused.
    Cancelled,
    /// Grok's `StopFailure`: an API error.
    Failed,
    /// Grok's second `Stop` when the session shuts down: it names no turn.
    Shutdown,
}

/// One tool call, from whichever event reports it. Several events report
/// one call (Grok's `PostToolUse`, Cursor's `postToolUse` and
/// `afterShellExecution`): the planner merges them by [`Tool::id`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The call's arguments, as the payload gives them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// What the call returned, as text: a shell call's output as the model
    /// read it, an error's message, or the result's JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// The call failed to run (`postToolUseFailure`, `PostToolUseFailure`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub failed: bool,
    /// The file an edit wrote (`afterFileEdit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A subagent, as `subagentStart` or `SubagentStart` names it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subagent {
    pub child: String,
    /// The parent the payload names (Cursor's `parent_conversation_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The call that started it, where the payload names one (the desktop
    /// app's `tool_call_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// The branch of the worktree a parallel worker runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

impl Event {
    /// The event with every text it holds passed through `text`, and every
    /// tool call's arguments through `json`: how the adapter replaces
    /// credential values, scrubs and bounds an event before it is stored.
    pub fn map_texts(
        mut self,
        mut text: impl FnMut(String) -> String,
        mut json: impl FnMut(Value) -> Value,
    ) -> Self {
        let mut field = |value: &mut Option<String>| {
            if let Some(inner) = value.take() {
                *value = Some(text(inner));
            }
        };
        field(&mut self.model);
        match &mut self.kind {
            Kind::Prompt { text: inner }
            | Kind::Thought { text: inner }
            | Kind::Response { text: inner } => {
                let mut held = Some(std::mem::take(inner));
                field(&mut held);
                *inner = held.unwrap_or_default();
            }
            Kind::Tool(tool) => {
                field(&mut tool.name);
                field(&mut tool.output);
                field(&mut tool.path);
                if let Some(input) = tool.input.take() {
                    tool.input = Some(json(input));
                }
            }
            Kind::Stop { last_message, .. } => field(last_message),
            Kind::SubagentStart(subagent) => {
                field(&mut subagent.subagent_type);
                field(&mut subagent.task);
                field(&mut subagent.git_branch);
            }
            Kind::SubagentStop { summary, .. } => field(summary),
            Kind::Compact { trigger } => field(trigger),
            Kind::SessionStart
            | Kind::Compacted
            | Kind::SessionEnd
            | Kind::Ignored
            | Kind::Other => {}
        }
        self
    }

    /// Every text the event holds, for learning credential values from.
    pub fn texts(&self) -> Vec<&str> {
        let mut texts: Vec<&str> = Vec::new();
        match &self.kind {
            Kind::Prompt { text } | Kind::Thought { text } | Kind::Response { text } => {
                texts.push(text)
            }
            Kind::Tool(tool) => texts.extend(tool.output.as_deref()),
            Kind::Stop {
                last_message: Some(text),
                ..
            }
            | Kind::SubagentStop {
                summary: Some(text),
                ..
            } => texts.push(text),
            Kind::SubagentStart(subagent) => texts.extend(subagent.task.as_deref()),
            _ => {}
        }
        texts
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A payload that is not one of Cursor's or Grok's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    #[error("a Cursor hook payload has no {0}")]
    Missing(&'static str),
    /// Names the key and its JSON type, never a value.
    #[error("a Cursor hook payload's `{key}` is {found}, not {expected}")]
    Type {
        key: &'static str,
        found: &'static str,
        expected: &'static str,
    },
}

/// The fields of a payload, read with their types checked.
struct Fields<'a> {
    payload: &'a Map<String, Value>,
}

impl<'a> Fields<'a> {
    /// The string at `key`: `None` when absent, null or empty.
    fn text(&self, key: &'static str) -> Result<Option<&'a str>, EventError> {
        match self.payload.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str()).filter(|text| !text.is_empty())),
            Some(other) => Err(EventError::Type {
                key,
                found: json_type(other),
                expected: "a string",
            }),
        }
    }

    /// The first of `keys` that holds a string.
    fn first_text(&self, keys: &[&'static str]) -> Result<Option<&'a str>, EventError> {
        for key in keys {
            if let Some(text) = self.text(key)? {
                return Ok(Some(text));
            }
        }
        Ok(None)
    }

    fn flag(&self, key: &'static str) -> Result<bool, EventError> {
        match self.payload.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(other) => Err(EventError::Type {
                key,
                found: json_type(other),
                expected: "a boolean",
            }),
        }
    }

    fn value(&self, key: &'static str) -> Option<&'a Value> {
        self.payload.get(key).filter(|value| !value.is_null())
    }
}

/// Which format `payload` is in, by its top-level keys: `cursor_version` is
/// Cursor's alone, and Grok's format repeats the event name in camelCase.
pub fn format_of(payload: &Map<String, Value>) -> Option<Format> {
    if payload.contains_key("cursor_version") {
        return Some(Format::Cursor);
    }
    if payload.contains_key("hookEventName") || payload.contains_key("workspaceRoot") {
        return Some(Format::Grok);
    }
    match payload.get("hook_event_name").and_then(Value::as_str) {
        Some(name) if name.starts_with(|c: char| c.is_ascii_lowercase()) => Some(Format::Cursor),
        Some(_) if payload.contains_key("sessionId") => Some(Format::Grok),
        _ => None,
    }
}

/// The event `payload` reports. A payload in neither format, or without the
/// session it is of, is refused.
pub fn read(payload: &Map<String, Value>) -> Result<Event, EventError> {
    let format = format_of(payload).ok_or(EventError::Missing("hook_event_name"))?;
    let fields = Fields { payload };
    let name = fields
        .text("hook_event_name")?
        .ok_or(EventError::Missing("hook_event_name"))?
        .to_owned();
    let conversation = match format {
        Format::Cursor => fields.first_text(&["conversation_id", "session_id"])?,
        Format::Grok => fields.first_text(&["session_id", "sessionId"])?,
    }
    .ok_or(EventError::Missing("session_id"))?
    .to_owned();
    let generation = match format {
        Format::Cursor => fields.text("generation_id")?,
        Format::Grok => fields.text("promptId")?,
    }
    .map(str::to_owned);
    let at_ms = fields
        .text("timestamp")?
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&Utc).timestamp_millis());
    let model = fields.text("model")?.map(str::to_owned);
    let kind = match format {
        Format::Cursor => cursor_kind(&name, &fields)?,
        Format::Grok => grok_kind(&name, &fields)?,
    };
    Ok(Event {
        format,
        name,
        conversation,
        generation,
        at_ms,
        model,
        kind,
    })
}

fn owned(text: Option<&str>) -> Option<String> {
    text.map(str::to_owned)
}

fn cursor_kind(name: &str, fields: &Fields<'_>) -> Result<Kind, EventError> {
    Ok(match name {
        "sessionStart" => Kind::SessionStart,
        "beforeSubmitPrompt" => match fields.text("prompt")? {
            Some(text) => Kind::Prompt {
                text: text.to_owned(),
            },
            None => Kind::Other,
        },
        "afterAgentThought" => match fields.text("text")? {
            Some(text) => Kind::Thought {
                text: text.to_owned(),
            },
            None => Kind::Other,
        },
        "afterAgentResponse" => match fields.text("text")? {
            Some(text) => Kind::Response {
                text: text.to_owned(),
            },
            None => Kind::Other,
        },
        "postToolUse" | "postToolUseFailure" | "afterMCPExecution" => {
            let failed = name == "postToolUseFailure";
            let mut tool = Tool {
                id: owned(fields.text("tool_use_id")?),
                name: owned(fields.text("tool_name")?),
                input: fields.value("tool_input").cloned().map(json_text_object),
                failed,
                ..Tool::default()
            };
            let result = if failed {
                fields
                    .first_text(&["error_message", "error"])?
                    .map(|text| Value::String(text.to_owned()))
            } else {
                fields.value("tool_output").cloned()
            };
            if let Some(result) = result {
                let (output, exit_code) = result_text(&result);
                tool.output = output;
                tool.exit_code = exit_code;
            }
            Kind::Tool(tool)
        }
        "afterShellExecution" => {
            let command = fields.text("command")?;
            Kind::Tool(Tool {
                id: owned(fields.text("tool_use_id")?),
                name: Some("Shell".to_owned()),
                input: command.map(|command| serde_json::json!({ "command": command })),
                output: owned(fields.text("output")?),
                ..Tool::default()
            })
        }
        "afterFileEdit" => Kind::Tool(Tool {
            id: owned(fields.text("tool_use_id")?),
            name: Some("Write".to_owned()),
            path: owned(fields.text("file_path")?),
            ..Tool::default()
        }),
        "stop" => Kind::Stop {
            outcome: match fields.text("status")? {
                Some("aborted") | Some("cancelled") => Outcome::Cancelled,
                Some("error") => Outcome::Failed,
                _ => Outcome::Completed,
            },
            last_message: None,
        },
        "subagentStart" => match fields.text("subagent_id")? {
            Some(child) => Kind::SubagentStart(Subagent {
                child: child.to_owned(),
                parent: owned(fields.text("parent_conversation_id")?),
                subagent_type: owned(fields.text("subagent_type")?),
                task: owned(fields.text("task")?),
                tool_call_id: owned(fields.text("tool_call_id")?),
                git_branch: owned(fields.text("git_branch")?),
            }),
            None => Kind::Other,
        },
        "subagentStop" => match fields.text("subagent_id")? {
            Some(child) => Kind::SubagentStop {
                child: child.to_owned(),
                summary: owned(fields.text("summary")?),
            },
            None => Kind::Other,
        },
        "preCompact" => Kind::Compact {
            trigger: owned(fields.text("trigger")?),
        },
        "sessionEnd" => Kind::SessionEnd,
        "preToolUse"
        | "beforeShellExecution"
        | "beforeMCPExecution"
        | "beforeReadFile"
        | "beforeTabFileRead"
        | "afterTabFileEdit"
        | "workspaceOpen" => Kind::Ignored,
        _ => {
            // Checked all the same, so that a wrong type is never silent.
            fields.flag("is_parallel_worker")?;
            Kind::Other
        }
    })
}

fn grok_kind(name: &str, fields: &Fields<'_>) -> Result<Kind, EventError> {
    Ok(match name {
        "SessionStart" => Kind::SessionStart,
        "UserPromptSubmit" => match fields.text("prompt")? {
            Some(text) => Kind::Prompt {
                text: text.to_owned(),
            },
            None => Kind::Other,
        },
        "PostToolUse" | "PostToolUseFailure" => {
            let failed = name == "PostToolUseFailure";
            let mut tool = Tool {
                id: owned(fields.text("tool_use_id")?),
                name: owned(fields.text("tool_name")?),
                input: fields.value("tool_input").cloned().map(json_text_object),
                failed,
                ..Tool::default()
            };
            let result = if failed {
                fields
                    .text("error")?
                    .map(|text| Value::String(text.to_owned()))
            } else {
                fields.value("tool_response").cloned()
            };
            if let Some(result) = result {
                let (output, exit_code) = result_text(&result);
                tool.output = output;
                tool.exit_code = exit_code;
            }
            Kind::Tool(tool)
        }
        "Stop" | "StopFailure" | "StopCancelled" => {
            let outcome = match (name, fields.text("reason")?) {
                ("StopFailure", _) => Outcome::Failed,
                ("StopCancelled", _) => Outcome::Cancelled,
                (_, Some("shutdown")) => Outcome::Shutdown,
                _ => Outcome::Completed,
            };
            Kind::Stop {
                outcome,
                last_message: owned(fields.text("last_assistant_message")?),
            }
        }
        "SubagentStart" => match fields.text("agent_id")? {
            Some(child) => Kind::SubagentStart(Subagent {
                child: child.to_owned(),
                subagent_type: owned(fields.text("agent_type")?),
                task: owned(fields.text("description")?),
                ..Subagent::default()
            }),
            None => Kind::Other,
        },
        "SubagentStop" => match fields.text("agent_id")? {
            Some(child) => Kind::SubagentStop {
                child: child.to_owned(),
                summary: owned(fields.text("last_assistant_message")?),
            },
            None => Kind::Other,
        },
        "PreCompact" => Kind::Compact {
            trigger: owned(fields.text("source")?),
        },
        "PostCompact" => Kind::Compacted,
        "SessionEnd" => Kind::SessionEnd,
        "Notification" | "PreToolUse" | "PermissionDenied" => Kind::Ignored,
        _ => Kind::Other,
    })
}

/// A tool input that arrives as JSON text (an MCP call's arguments) is read
/// as the object it encodes; anything else stays as it is.
fn json_text_object(value: Value) -> Value {
    if let Value::String(text) = &value {
        if let Ok(object @ Value::Object(_)) = serde_json::from_str::<Value>(text) {
            return object;
        }
    }
    value
}

/// What a tool's result says, as text, and the exit code a shell result
/// names.
///
/// A result arrives as Grok's typed object (`{type: "Bash", exit_code,
/// output_for_prompt, output, ...}`), as that object's JSON text (Cursor's
/// `tool_output`), or as plain text (an error, or a result Grok cut to its
/// model-facing text). A shell result's text is what the model read
/// (`output_for_prompt`), else its output bytes as UTF-8; any other object
/// is kept as compact JSON.
pub fn result_text(result: &Value) -> (Option<String>, Option<i64>) {
    match result {
        Value::Null => (None, None),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(object @ Value::Object(_)) => result_text(&object),
            _ => (Some(text.clone()).filter(|text| !text.is_empty()), None),
        },
        Value::Object(fields) => {
            let exit_code = fields.get("exit_code").and_then(Value::as_i64);
            let shell = fields.get("type").and_then(Value::as_str) == Some("Bash")
                || (exit_code.is_some() && fields.contains_key("output_for_prompt"));
            if !shell {
                return (
                    Some(model_text(fields).unwrap_or_else(|| result.to_string())),
                    exit_code,
                );
            }
            let for_prompt = fields
                .get("output_for_prompt")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            let exit_code = exit_code.or_else(|| {
                for_prompt
                    .as_ref()
                    .and_then(|value| value.get("exitCode"))
                    .and_then(Value::as_i64)
            });
            let text = for_prompt
                .as_ref()
                .and_then(|value| value.get("output"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| match fields.get("output") {
                    Some(Value::Array(bytes)) => {
                        let bytes: Option<Vec<u8>> = bytes
                            .iter()
                            .map(|byte| byte.as_u64().and_then(|byte| u8::try_from(byte).ok()))
                            .collect();
                        bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    }
                    Some(Value::String(text)) => Some(text.clone()),
                    _ => None,
                })
                .or_else(|| {
                    fields
                        .get("output_for_prompt")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
            (text, exit_code)
        }
        other => (Some(other.to_string()), None),
    }
}

/// The text a tool's typed result gave the model, where the result names
/// it: `tool_output_for_prompt` (an edit), `content` (a file read, a
/// lookup), at the top or in the one object the result wraps (Grok wraps a
/// result in its kind: `{"FileContent": {...}, "type": "ReadFile"}`,
/// `{"success": {...}}`).
fn model_text(fields: &Map<String, Value>) -> Option<String> {
    const TEXT_KEYS: [&str; 2] = ["tool_output_for_prompt", "content"];
    let direct = |fields: &Map<String, Value>| {
        TEXT_KEYS
            .iter()
            .find_map(|key| fields.get(*key).and_then(Value::as_str))
            .map(str::to_owned)
    };
    direct(fields).or_else(|| {
        let mut inner = fields.values().filter_map(Value::as_object);
        match (inner.next(), inner.next()) {
            (Some(only), None) => direct(only),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(object) => object,
            _ => unreachable!(),
        }
    }

    #[test]
    fn the_two_formats_are_told_apart_by_their_keys() {
        assert_eq!(
            format_of(&object(
                json!({"cursor_version": "headless", "hook_event_name": "stop"})
            )),
            Some(Format::Cursor)
        );
        assert_eq!(
            format_of(&object(
                json!({"hookEventName": "stop", "hook_event_name": "Stop"})
            )),
            Some(Format::Grok)
        );
        assert_eq!(
            format_of(&object(
                json!({"hook_event_name": "Stop", "session_id": "s"})
            )),
            None
        );
    }

    #[test]
    fn a_wrong_type_is_named_without_its_value() {
        let error = read(&object(json!({
            "cursor_version": "1", "hook_event_name": "beforeSubmitPrompt",
            "conversation_id": "c", "prompt": ["a secret"]
        })))
        .unwrap_err();
        assert_eq!(
            error,
            EventError::Type {
                key: "prompt",
                found: "an array",
                expected: "a string"
            }
        );
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn an_unknown_event_is_kept_as_other() {
        let event = read(&object(json!({
            "cursor_version": "1", "hook_event_name": "afterFutureThing",
            "conversation_id": "c"
        })))
        .unwrap();
        assert_eq!(event.kind, Kind::Other);
        assert_eq!(event.name, "afterFutureThing");
    }

    #[test]
    fn a_shell_result_is_the_text_the_model_read() {
        let typed = json!({
            "type": "Bash", "exit_code": 1, "output": [104, 105],
            "output_for_prompt": "{\"exitCode\": 1, \"output\": \"hi\\n\"}"
        });
        assert_eq!(result_text(&typed), (Some("hi\n".to_owned()), Some(1)));
        assert_eq!(
            result_text(&Value::String(typed.to_string())),
            (Some("hi\n".to_owned()), Some(1))
        );
        let bytes = json!({"type": "Bash", "exit_code": 0, "output": [104, 105]});
        assert_eq!(result_text(&bytes), (Some("hi".to_owned()), Some(0)));
        assert_eq!(
            result_text(&json!("no such file")),
            (Some("no such file".to_owned()), None)
        );
    }

    #[test]
    fn an_event_round_trips_through_its_stored_form() {
        let event = read(&object(json!({
            "cursor_version": "headless", "hook_event_name": "postToolUse",
            "conversation_id": "c", "generation_id": "", "tool_use_id": "t",
            "tool_name": "Shell", "tool_input": {"command": "ls"},
            "tool_output": "{\"type\": \"Bash\", \"exit_code\": 0, \"output\": []}",
            "user_email": "someone@example.invalid"
        })))
        .unwrap();
        assert_eq!(event.generation, None);
        let stored = serde_json::to_string(&event).unwrap();
        assert!(!stored.contains("example.invalid"));
        assert_eq!(serde_json::from_str::<Event>(&stored).unwrap(), event);
    }
}
