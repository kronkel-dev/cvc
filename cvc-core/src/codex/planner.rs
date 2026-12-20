//! The pure planner of Codex rollouts: a [`RolloutWindow`] in, a [`Plan`] of
//! [`CaptureCandidate`]s out. See the [module docs](super) for the rules.
//!
//! # Where the next read resumes
//!
//! The cursor resumes at the start of the last response this plan closed, or
//! where the window started when it closed none, never further back. The
//! response read again there is already stored and is skipped by the engine
//! (its id is the same); reading it again gives the next response the names of
//! the calls whose results it reacts to and its parent, exactly as one read of
//! the whole rollout would. The offset of the `turn_context` that governs the
//! resume point is kept in the cursor's carry, so a later window knows the
//! model.
use super::rollout::{
    Generation, RolloutLine, RolloutWindow, ThreadKind, ThreadMeta, TurnContext, TURN_CONTEXT_CARRY,
};
use super::DRIFT;
use crate::claude_code::transcript::{commit_candidates_from_command, worktree_relative};
use crate::db::{RelationEvidence, RelationKind};
use crate::harness::candidate::{
    CaptureCandidate, ChildRef, ConversationRole, Finality, PartKind, Plan, PlanInput, Reasoning,
    ReasoningKind, SourcePosition, StimulusPart, ToolCallRecord, ToolProtocol,
};
use crate::harness::cursor::JsonlCursor;
use crate::harness::derived_interaction_id;
use crate::harness::drift::Drift;
use crate::models::{Author, ContextItem, ToolStatus};
use crate::privacy::is_safe_identifier;
use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// What an inline image is recorded as. It is a known part, deliberately not
/// recorded, so it is not counted as drift.
const IMAGE: &str = "[image]";

/// What harness context is counted as when it is skipped (see
/// `Builder::message`).
const HARNESS_CONTEXT: &str = "harness_context";

/// What an encrypted part of a message is recorded as: a known part,
/// deliberately not recorded (Codex 0.177.4 encrypts the task a subagent is
/// sent), so it is not counted as drift.
const ENCRYPTED: &str = "[encrypted]";

/// What an encrypted or opaque value in a tool call's arguments becomes.
/// Its field stays, so the placeholder names it.
pub const ENCRYPTED_ARGUMENT: &str = "[cvc: encrypted, not recorded]";

/// What a field that a tool's allow-list does not name becomes
/// ([`argument_allow_list`]).
pub const UNLISTED_ARGUMENT: &str = "[cvc: not recorded]";

/// `response_item` types that are not part of what this parser records: not
/// conversation text (search plumbing, snapshots, encrypted compactions,
/// request controls) or the result of a hosted tool whose payload is an image.
const RESPONSE_BOOKKEEPING: &[&str] = &[
    "additional_tools",
    "tool_search_call",
    "tool_search_output",
    "image_generation_call",
    "ghost_snapshot",
    "compaction",
    "compaction_summary",
    "configuration_update",
    "compaction_trigger",
    "context_compaction",
    "agent_message",
];

/// Paginated turn items that duplicate a `response_item` this parser reads,
/// or carry nothing it records.
const ITEM_BOOKKEEPING: &[&str] = &[
    "McpToolCall",
    "DynamicToolCall",
    "FunctionCallOutput",
    "WebSearch",
    "ImageView",
    "ImageGeneration",
    "Extension",
    "Plan",
    "EnteredReviewMode",
    "ExitedReviewMode",
    "ContextCompaction",
];

/// One tool call while the window is planned.
#[derive(Debug, Clone)]
struct Call {
    call_id: Option<String>,
    name: String,
    protocol: ToolProtocol,
    arguments: String,
    /// Set by the result, or by the call itself where it reports one.
    status: Option<ToolStatus>,
    /// Whether a result is to be waited for.
    expects_output: bool,
    has_output: bool,
    within: Option<usize>,
    /// The shell command it ran, for commit evidence.
    shell: Option<String>,
}

/// A child the window names, before its spawning response's key is known.
#[derive(Debug, Clone)]
struct Child {
    agent_id: String,
    spawn_call_id: Option<String>,
}

/// One response while the window is planned.
#[derive(Debug)]
struct Response {
    start: u64,
    start_ordinal: Option<u64>,
    /// The ordinal of the line before `start`, for the cursor.
    previous_ordinal: Option<u64>,
    /// The `turn_context` in force at `start`.
    turn_context: Option<u64>,
    timestamp: DateTime<Utc>,
    response_id: Option<String>,
    model: Option<String>,
    stimulus: Vec<StimulusPart>,
    reasoning: Vec<String>,
    texts: Vec<String>,
    unrecorded: Vec<String>,
    calls: Vec<Call>,
    children: Vec<Child>,
    context: Vec<String>,
    commits: Vec<String>,
    /// No more model output joins it.
    sealed: bool,
    /// A record that comes after it has been read (the next response, a
    /// message, a turn boundary): items that trail a response, such as a
    /// `FileChange` after its tool result, can no longer arrive.
    followed: bool,
    /// Its turn ended: a call still without a result never gets one.
    turn_ended: bool,
    outputs: usize,
}

impl Response {
    /// Closed in an incremental read.
    fn complete(&self) -> bool {
        self.followed
            && (self.turn_ended
                || self
                    .calls
                    .iter()
                    .all(|call| !call.expects_output || call.has_output))
    }
}

struct Builder<'a> {
    input: &'a PlanInput<'a>,
    meta: &'a ThreadMeta,
    drift: Drift,
    responses: Vec<Response>,
    /// What the next response reacts to.
    stimulus: Vec<StimulusPart>,
    stimulus_unrecorded: Vec<String>,
    calls: HashMap<String, (usize, usize)>,
    turn_context: Option<TurnContext>,
    loose_children: Vec<Child>,
    first_prompt: Option<String>,
    /// Where the thread's own history begins, by ordinal and by byte; each
    /// unit is combined only with positions of its own kind.
    own_from_ordinal: Option<u64>,
    own_from_byte: Option<u64>,
    /// The first response of the turn under way.
    turn_first_response: usize,
    last_ordinal: Option<u64>,
    last_time: Option<DateTime<Utc>>,
}

/// Plans `window` (see the [module docs](super)).
pub fn plan(window: &RolloutWindow, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
    let meta = &window.meta;
    let drift = Drift {
        malformed_lines: window.malformed,
        ..Drift::default()
    };
    if !meta.kind.is_captured() {
        // Codex's housekeeping threads are never recorded: nothing is read
        // from them, and the cursor passes them.
        return Plan {
            candidates: Vec::new(),
            pending: 0,
            resume: resume_cursor(window, window.end, last_ordinal(window), None),
            title: None,
            first_prompt: None,
            children: Vec::new(),
            parent: None,
            drift,
        };
    }
    // A position of one kind never orders against one of another: each is
    // applied in its own unit, and a line inherited by either is skipped.
    let starts = [input.own_history_start.cloned(), meta.own_history_start()];
    let own_from_ordinal = starts
        .iter()
        .filter_map(|start| match start {
            Some(SourcePosition::Ordinal(ordinal)) => Some(*ordinal),
            _ => None,
        })
        .max();
    let own_from_byte = starts
        .iter()
        .filter_map(|start| match start {
            Some(SourcePosition::Byte(byte)) => Some(*byte),
            _ => None,
        })
        .max();
    let mut builder = Builder {
        input,
        meta,
        drift,
        responses: Vec::new(),
        stimulus: Vec::new(),
        stimulus_unrecorded: Vec::new(),
        calls: HashMap::new(),
        turn_context: window.turn_context.clone(),
        loose_children: Vec::new(),
        first_prompt: None,
        own_from_ordinal,
        own_from_byte,
        turn_first_response: 0,
        last_ordinal: window.from.last_ordinal,
        last_time: None,
    };
    for line in &window.lines {
        builder.line(line);
        if line.ordinal.is_some() {
            builder.last_ordinal = line.ordinal;
        }
        if line.timestamp.is_some() {
            builder.last_time = line.timestamp;
        }
    }
    builder.finish(window)
}

/// The ordinal of the last line of `window`, else the cursor's.
fn last_ordinal(window: &RolloutWindow) -> Option<u64> {
    window
        .lines
        .iter()
        .rev()
        .find_map(|line| line.ordinal)
        .or(window.from.last_ordinal)
}

/// The cursor at `offset`, with the rollout's identity and the
/// `turn_context` position in the carry.
fn resume_cursor(
    window: &RolloutWindow,
    offset: u64,
    last_ordinal: Option<u64>,
    turn_context: Option<u64>,
) -> JsonlCursor {
    let mut cursor = window.from.at(offset);
    cursor.file_id = Some(window.meta.file_id.clone());
    cursor.last_ordinal = last_ordinal;
    let mut extra = match cursor.carry.extra.take() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    match turn_context {
        Some(position) => {
            extra.insert(TURN_CONTEXT_CARRY.into(), json!(position));
        }
        None => {
            extra.remove(TURN_CONTEXT_CARRY);
        }
    }
    cursor.carry.extra = (!extra.is_empty()).then_some(Value::Object(extra));
    cursor
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

impl Builder<'_> {
    fn paginated(&self) -> bool {
        self.meta.generation == Generation::Paginated
    }

    fn inherited(&self, line: &RolloutLine) -> bool {
        self.own_from_ordinal
            .is_some_and(|start| line.ordinal.is_some_and(|ordinal| ordinal < start))
            || self.own_from_byte.is_some_and(|start| line.offset < start)
    }

    /// The person's text, or in a subagent the delegating agent's task. A
    /// review's text is Codex's own request to review, whether or not its
    /// rollout names the thread that started it, so it is never a prompt.
    fn user_kind(&self) -> PartKind {
        if self.input.role == ConversationRole::Subagent
            || self.meta.is_subagent()
            || self.meta.kind == ThreadKind::Review
        {
            PartKind::Task
        } else {
            PartKind::Prompt
        }
    }

    fn line(&mut self, line: &RolloutLine) {
        if line.offset == 0 && line.kind == "session_meta" {
            return;
        }
        if line.kind == "turn_context" {
            // Settings, not history: read even when inherited, so the model
            // of the thread's own first turn is known.
            if let Some(context) = TurnContext::from_line(line) {
                self.turn_context = Some(context);
            }
            return;
        }
        if self.inherited(line) {
            return;
        }
        let payload = &line.payload;
        match line.kind.as_str() {
            "compacted" => {
                self.seal();
                if let Some(message) = str_field(payload, "message") {
                    self.push_stimulus(StimulusPart::compaction_summary(message));
                }
            }
            "token_usage_record" => {
                if let Some(current) = self.open_response() {
                    if current.response_id.is_none() {
                        current.response_id = str_field(payload, "response_id").map(str::to_owned);
                    }
                    current.sealed = true;
                }
            }
            "event_msg" => self.event(line),
            "response_item" => self.response_item(line),
            "inter_agent_communication" => {
                self.seal();
                if let Some(content) = str_field(payload, "content").map(without_tokens) {
                    let kind = if self.user_kind() == PartKind::Task {
                        PartKind::Task
                    } else {
                        PartKind::Meta
                    };
                    self.push_stimulus(StimulusPart {
                        kind,
                        name: None,
                        is_error: false,
                        text: content.into_owned(),
                    });
                }
            }
            // Bookkeeping, and record types this version does not know:
            // skipped and counted.
            other => self.drift.skip(other),
        }
    }

    fn event(&mut self, line: &RolloutLine) {
        let kind = str_field(&line.payload, "type").unwrap_or("");
        match kind {
            "task_started" | "turn_started" | "task_complete" | "turn_complete"
            | "turn_aborted" => {
                // Every response of the turn that ended: a call of any of
                // them still without a result never gets one.
                self.seal();
                for response in &mut self.responses[self.turn_first_response..] {
                    response.turn_ended = true;
                }
                self.turn_first_response = self.responses.len();
            }
            "item_completed" if self.paginated() => {
                if let Some(item) = line.payload.get("item") {
                    self.item(item, line);
                }
            }
            other => self.drift.skip(&format!("event_msg.{other}")),
        }
    }

    // ---- paginated turn items ------------------------------------------------------

    fn item(&mut self, item: &Value, line: &RolloutLine) {
        let kind = str_field(item, "type").unwrap_or("");
        match kind {
            "UserMessage" => {
                self.seal();
                let parts = self.user_input_parts(item.get("content"), "text");
                let kind = self.user_kind();
                for text in parts {
                    self.push_stimulus(StimulusPart {
                        kind,
                        name: None,
                        is_error: false,
                        text,
                    });
                }
            }
            // Text the person's own Codex hooks injected: harness context,
            // not recorded (see `message`).
            "HookPrompt" => {
                self.seal();
                self.drift.skip(HARNESS_CONTEXT);
            }
            "AgentMessage" => {
                let texts = self.content_texts(item.get("content"), &["Text", "text"]);
                let response = self.model_output(line);
                response.texts.extend(texts.0);
                response.unrecorded.extend(texts.1);
            }
            "Reasoning" => {
                let summaries: Vec<String> = item
                    .get("summary_text")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                // `raw_content` is never read: only the provider's summary
                // is recorded.
                if !summaries.is_empty() {
                    self.model_output(line).reasoning.extend(summaries);
                }
            }
            "CommandExecution" => self.command_execution(item),
            "FileChange" => {
                let paths: Vec<String> = item
                    .get("changes")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flat_map(|changes| changes.keys())
                    .filter_map(|path| self.context_path(path))
                    .collect();
                if let Some(response) = self.responses.last_mut() {
                    response.context.extend(paths);
                }
            }
            "SubAgentActivity" => {
                if let Some(agent) = str_field(item, "agent_thread_id") {
                    self.child(agent, None);
                }
            }
            "CollabAgentToolCall" => {
                if str_field(item, "tool") == Some("spawn_agent") {
                    let call = str_field(item, "id").map(str::to_owned);
                    for agent in item
                        .get("receiver_thread_ids")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        self.child(agent, call.clone());
                    }
                }
            }
            known if ITEM_BOOKKEEPING.contains(&known) => self.drift.skip(&format!("item.{known}")),
            unknown => self.unfamiliar(unknown),
        }
    }

    /// A code-mode command, or the structured twin of a shell call.
    fn command_execution(&mut self, item: &Value) {
        let id = str_field(item, "id");
        let command = match item.get("command") {
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
            Some(Value::String(command)) => command.clone(),
            _ => String::new(),
        };
        let output = str_field(item, "aggregated_output")
            .or_else(|| str_field(item, "stdout"))
            .unwrap_or("");
        let failed = matches!(str_field(item, "status"), Some("failed" | "declined"))
            || item
                .get("exit_code")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0);
        let status = if failed {
            ToolStatus::Failure
        } else {
            ToolStatus::Success
        };
        let commits = commit_candidates_from_command(&command, output);
        // The twin of a call this window knows: it says how the call ended.
        if let Some(&(r, c)) = id.and_then(|id| self.calls.get(id)) {
            let response = &mut self.responses[r];
            if failed {
                response.calls[c].status = Some(ToolStatus::Failure);
            }
            push_unique(&mut response.commits, commits);
            return;
        }
        // An inner command of a code-mode `exec` call: it belongs to the
        // latest such call, by turn and order.
        let Some(response) = self.responses.last_mut() else {
            self.drift.skip("item.CommandExecution");
            return;
        };
        let within = response
            .calls
            .iter()
            .rposition(|call| call.within.is_none() && call.name == "exec");
        response.calls.push(Call {
            call_id: None,
            name: "command".into(),
            protocol: ToolProtocol::Native,
            arguments: without_opaque(json!({ "command": command })).to_string(),
            status: Some(status),
            expects_output: false,
            has_output: true,
            within,
            shell: Some(command),
        });
        push_unique(&mut response.commits, commits);
    }

    // ---- response items ------------------------------------------------------------

    fn response_item(&mut self, line: &RolloutLine) {
        let payload = &line.payload;
        let kind = str_field(payload, "type").unwrap_or("");
        match kind {
            "message" => self.message(line),
            "reasoning" => {
                if self.paginated() {
                    // The `Reasoning` turn item is the source.
                    return;
                }
                let summaries: Vec<String> = payload
                    .get("summary")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| str_field(part, "text"))
                    .map(str::to_owned)
                    .collect();
                // `content` and `encrypted_content` are never read.
                if !summaries.is_empty() {
                    self.model_output(line).reasoning.extend(summaries);
                }
            }
            "function_call" => {
                let name = str_field(payload, "name").unwrap_or("function").to_owned();
                let namespace = str_field(payload, "namespace");
                let raw = str_field(payload, "arguments").unwrap_or("");
                let arguments: Value =
                    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()));
                let mcp = namespace.is_some_and(|ns| ns.starts_with("mcp__"))
                    || name.starts_with("mcp__");
                let full_name = match namespace {
                    Some(ns) if !ns.is_empty() => format!("{ns}.{name}"),
                    _ => name,
                };
                let shell = shell_command(&arguments);
                let arguments = recorded_arguments(&full_name, arguments);
                self.call(
                    line,
                    Call {
                        call_id: str_field(payload, "call_id").map(str::to_owned),
                        name: full_name,
                        protocol: if mcp {
                            ToolProtocol::Mcp
                        } else {
                            ToolProtocol::Native
                        },
                        arguments: arguments.to_string(),
                        status: None,
                        expects_output: true,
                        has_output: false,
                        within: None,
                        shell,
                    },
                );
            }
            "custom_tool_call" => {
                let name = str_field(payload, "name").unwrap_or("custom").to_owned();
                let input = str_field(payload, "input").unwrap_or("");
                if name == "apply_patch" {
                    let paths: Vec<String> = patch_paths(input)
                        .filter_map(|path| self.context_path(path))
                        .collect();
                    let response = self.model_output(line);
                    response.context.extend(paths);
                }
                let shell = (name == "exec").then(|| code_mode_command(input)).flatten();
                self.call(
                    line,
                    Call {
                        call_id: str_field(payload, "call_id").map(str::to_owned),
                        name,
                        protocol: ToolProtocol::Native,
                        arguments: without_opaque(Value::String(input.to_owned())).to_string(),
                        status: None,
                        expects_output: true,
                        has_output: false,
                        within: None,
                        shell,
                    },
                );
            }
            "local_shell_call" => {
                let action = payload.get("action").cloned().unwrap_or(Value::Null);
                let shell = shell_command(&action);
                self.call(
                    line,
                    Call {
                        call_id: str_field(payload, "call_id").map(str::to_owned),
                        name: "local_shell".into(),
                        protocol: ToolProtocol::Native,
                        arguments: without_opaque(action).to_string(),
                        status: None,
                        expects_output: true,
                        has_output: false,
                        within: None,
                        shell,
                    },
                );
            }
            "web_search_call" => {
                let status = match str_field(payload, "status") {
                    Some("failed") => ToolStatus::Failure,
                    _ => ToolStatus::Success,
                };
                let action = payload.get("action").cloned().unwrap_or(Value::Null);
                self.call(
                    line,
                    Call {
                        call_id: None,
                        name: "web_search".into(),
                        protocol: ToolProtocol::Server,
                        arguments: without_opaque(action).to_string(),
                        status: Some(status),
                        expects_output: false,
                        has_output: false,
                        within: None,
                        shell: None,
                    },
                );
            }
            "function_call_output" | "custom_tool_call_output" => self.output(payload),
            // A message another agent sent this subagent (Codex 0.177.4):
            // its task, or a follow-up. In a root thread it is a child's
            // report, which the child's own conversation records.
            "agent_message" if self.user_kind() == PartKind::Task => self.agent_message(payload),
            known if RESPONSE_BOOKKEEPING.contains(&known) => {
                self.drift.skip(&format!("response_item.{known}"))
            }
            unknown if self.paginated() => self.drift.skip(&format!("response_item.{unknown}")),
            unknown => self.unfamiliar(unknown),
        }
    }

    /// A `response_item` message. Assistant text comes from here in a legacy
    /// rollout only; a person's text, in a paginated one, from the
    /// `UserMessage` item.
    ///
    /// Harness context is told from a person's text by `content_item_kinds`
    /// where the message carries it, else by role (`developer`) and, for a
    /// legacy user-role message, by the tags Codex wraps it in. It is never
    /// recorded, only counted: it holds the machine's details
    /// (`<environment_context>`: the absolute working directory, shell and
    /// time zone), instructions from outside the repository (the person's own
    /// `AGENTS.md`) and Codex's own boilerplate, none of which is the
    /// conversation.
    fn message(&mut self, line: &RolloutLine) {
        let payload = &line.payload;
        let role = str_field(payload, "role").unwrap_or("");
        if role == "assistant" {
            if self.paginated() {
                return;
            }
            let (texts, unrecorded) = self.content_texts(payload.get("content"), &["output_text"]);
            if texts.is_empty() && unrecorded.is_empty() {
                // An encrypted message: nothing is recorded of it.
                return;
            }
            let response = self.model_output(line);
            response.texts.extend(texts);
            response.unrecorded.extend(unrecorded);
            return;
        }
        let content: Vec<&Value> = payload
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        let kinds: Vec<&str> = payload
            .get("internal_chat_message_metadata_passthrough")
            .and_then(|meta| meta.get("content_item_kinds"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let kinds = (kinds.len() == content.len()).then_some(kinds);
        let mut parts = Vec::new();
        for (index, part) in content.iter().enumerate() {
            let kind = kinds.as_ref().map(|kinds| kinds[index]);
            let person = match (kind, role) {
                (Some("user.text"), _) | (None, "user") if self.paginated() => continue,
                (Some("user.text"), _) => true,
                (None, "user") => !str_field(part, "text").is_some_and(is_injected_context),
                (Some(_), _) | (None, _) => false,
            };
            if !person {
                self.drift.skip(HARNESS_CONTEXT);
                continue;
            }
            let class = self.user_kind();
            let text = match str_field(part, "type") {
                Some("input_text" | "text") => str_field(part, "text").unwrap_or("").to_owned(),
                Some("input_image") => IMAGE.to_owned(),
                other => {
                    let name = other.unwrap_or("");
                    self.stimulus_unrecorded.push(DRIFT.placeholders.name(name));
                    self.drift.placeholder(DRIFT.placeholders, name)
                }
            };
            if !text.trim().is_empty() {
                parts.push(StimulusPart {
                    kind: class,
                    name: None,
                    is_error: false,
                    text,
                });
            }
        }
        // A message ends the response under way whether or not any of it is
        // recorded, so that what is recorded does not change the grouping.
        if !content.is_empty() {
            self.seal();
        }
        for part in parts {
            self.push_stimulus(part);
        }
    }

    /// A `response_item.agent_message` sent to this subagent: its plain
    /// text parts, in order, are one part of the next response's stimulus,
    /// of the subagent's task kind; an encrypted part is [`ENCRYPTED`], an
    /// unfamiliar one a counted placeholder. Like any message, it ends the
    /// response under way.
    fn agent_message(&mut self, payload: &Value) {
        let mut text = String::new();
        let parts: Vec<&Value> = payload
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        for part in &parts {
            match str_field(part, "type") {
                Some("input_text" | "output_text" | "text") => {
                    text.push_str(&without_tokens(str_field(part, "text").unwrap_or("")));
                }
                Some("encrypted_content") => text.push_str(ENCRYPTED),
                Some("input_image") => text.push_str(IMAGE),
                other => {
                    let name = other.unwrap_or("");
                    self.stimulus_unrecorded.push(DRIFT.placeholders.name(name));
                    text.push_str(&self.drift.placeholder(DRIFT.placeholders, name));
                }
            }
        }
        if !parts.is_empty() {
            self.seal();
        }
        if !text.trim().is_empty() {
            self.push_stimulus(StimulusPart {
                kind: PartKind::Task,
                name: None,
                is_error: false,
                text,
            });
        }
    }

    fn call(&mut self, line: &RolloutLine, call: Call) {
        let id = call.call_id.clone();
        let r = {
            self.model_output(line);
            self.responses.len() - 1
        };
        let response = &mut self.responses[r];
        response.calls.push(call);
        if let Some(id) = id {
            self.calls.insert(id, (r, response.calls.len() - 1));
        }
    }

    /// A tool's result: it closes its call, and is the next response's
    /// stimulus.
    fn output(&mut self, payload: &Value) {
        let (text, failed, unrecorded) = output_text(payload.get("output"));
        let text = without_tokens(&text).into_owned();
        for name in &unrecorded {
            self.drift.placeholder(DRIFT.placeholders, name);
        }
        self.stimulus_unrecorded.extend(unrecorded);
        let mut name = None;
        if let Some(&(r, c)) = str_field(payload, "call_id").and_then(|id| self.calls.get(id)) {
            let response = &mut self.responses[r];
            response.outputs += 1;
            let call = &mut response.calls[c];
            call.has_output = true;
            if call.status.is_none() || failed {
                call.status = Some(if failed {
                    ToolStatus::Failure
                } else {
                    ToolStatus::Success
                });
            }
            name = Some(call.name.clone());
            if let Some(command) = call.shell.clone() {
                let commits = commit_candidates_from_command(&command, &text);
                push_unique(&mut response.commits, commits);
                // A code-mode script's result carries the command's own
                // output as a JSON string, which is read as such.
                for inner in script_outputs(payload.get("output")) {
                    let commits = commit_candidates_from_command(&command, &inner);
                    push_unique(&mut response.commits, commits);
                }
            }
        } else if let Some(response) = self.responses.last_mut() {
            // A result whose call this window does not know still ends the
            // response under way: the model output after it is the next
            // response, whose stimulus it is.
            response.outputs += 1;
        }
        self.push_stimulus(StimulusPart::tool_result(name.as_deref(), failed, text));
    }

    // ---- shared --------------------------------------------------------------------

    /// An unfamiliar type: a placeholder that names it, in the response under
    /// way, else in the next response's stimulus.
    fn unfamiliar(&mut self, type_name: &str) {
        let text = self.drift.placeholder(DRIFT.placeholders, type_name);
        let name = DRIFT.placeholders.name(type_name);
        match self.open_response() {
            Some(response) => {
                response.texts.push(text);
                response.unrecorded.push(name);
            }
            None => {
                self.stimulus_unrecorded.push(name);
                self.push_stimulus(StimulusPart::meta(text));
            }
        }
    }

    fn child(&mut self, agent_id: &str, spawn_call_id: Option<String>) {
        if !is_safe_identifier(agent_id) {
            return;
        }
        let child = Child {
            agent_id: agent_id.to_owned(),
            spawn_call_id: spawn_call_id.filter(|id| is_safe_identifier(id)),
        };
        // A spawning call this window knows ties the child to its response.
        if let Some(&(r, _)) = child
            .spawn_call_id
            .as_deref()
            .and_then(|id| self.calls.get(id))
        {
            self.responses[r].children.push(child);
        } else {
            self.loose_children.push(Child {
                spawn_call_id: None,
                ..child
            });
        }
    }

    fn push_stimulus(&mut self, part: StimulusPart) {
        if part.kind == PartKind::Prompt && self.first_prompt.is_none() {
            self.first_prompt = Some(part.text.clone());
        }
        self.stimulus.push(part);
    }

    fn open_response(&mut self) -> Option<&mut Response> {
        self.responses.last_mut().filter(|r| !r.sealed)
    }

    /// A record that ends the response under way: it is sealed, and
    /// followed.
    fn seal(&mut self) {
        if let Some(response) = self.responses.last_mut() {
            response.sealed = true;
            response.followed = true;
        }
    }

    /// The response a model output belongs to: the one under way, unless it
    /// is sealed or its tool results have begun, which starts the next.
    fn model_output(&mut self, line: &RolloutLine) -> &mut Response {
        let continues = self
            .responses
            .last()
            .is_some_and(|r| !r.sealed && r.outputs == 0);
        if !continues {
            self.seal();
            let timestamp = line
                .timestamp
                .or(self.last_time)
                .or(self.meta.timestamp)
                .unwrap_or_else(Utc::now);
            self.responses.push(Response {
                start: line.offset,
                start_ordinal: line.ordinal,
                previous_ordinal: self.last_ordinal,
                turn_context: self.turn_context.as_ref().map(|c| c.offset),
                timestamp,
                response_id: None,
                model: self.turn_context.as_ref().and_then(|c| c.model.clone()),
                stimulus: std::mem::take(&mut self.stimulus),
                reasoning: Vec::new(),
                texts: Vec::new(),
                unrecorded: std::mem::take(&mut self.stimulus_unrecorded),
                calls: Vec::new(),
                children: Vec::new(),
                context: Vec::new(),
                commits: Vec::new(),
                sealed: false,
                followed: false,
                turn_ended: false,
                outputs: 0,
            });
        }
        self.responses
            .last_mut()
            .expect("a response was just opened")
    }

    /// `path` relative to the worktree, when it is inside it. A relative path
    /// is taken from the turn's working directory.
    fn context_path(&self, path: &str) -> Option<String> {
        let raw = Path::new(path);
        let absolute: PathBuf = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.turn_context.as_ref()?.cwd.as_ref()?.join(raw)
        };
        worktree_relative(absolute.to_str()?, self.input.worktree_root, &[])
    }

    fn content_texts(
        &mut self,
        content: Option<&Value>,
        text_types: &[&str],
    ) -> (Vec<String>, Vec<String>) {
        let mut texts = Vec::new();
        let mut unrecorded = Vec::new();
        for part in content.and_then(Value::as_array).into_iter().flatten() {
            match str_field(part, "type") {
                Some(kind) if text_types.contains(&kind) => {
                    if let Some(text) = str_field(part, "text") {
                        texts.push(text.to_owned());
                    }
                }
                other => {
                    let name = other.unwrap_or("");
                    texts.push(self.drift.placeholder(DRIFT.placeholders, name));
                    unrecorded.push(DRIFT.placeholders.name(name));
                }
            }
        }
        (texts, unrecorded)
    }

    /// The texts of a paginated `UserMessage`'s content (`UserInput`s).
    fn user_input_parts(&mut self, content: Option<&Value>, text_type: &str) -> Vec<String> {
        let mut texts = Vec::new();
        for part in content.and_then(Value::as_array).into_iter().flatten() {
            match str_field(part, "type") {
                Some(kind) if kind == text_type => {
                    if let Some(text) = str_field(part, "text") {
                        texts.push(text.to_owned());
                    }
                }
                Some("image" | "localImage" | "local_image") => texts.push(IMAGE.to_owned()),
                other => {
                    let name = other.unwrap_or("");
                    self.stimulus_unrecorded.push(DRIFT.placeholders.name(name));
                    texts.push(self.drift.placeholder(DRIFT.placeholders, name));
                }
            }
        }
        texts
    }

    fn finish(mut self, window: &RolloutWindow) -> Plan<JsonlCursor> {
        let finality = self.input.finality;
        if finality == Finality::Final {
            self.seal();
        }
        let closed = self
            .responses
            .iter()
            .take_while(|r| finality == Finality::Final || r.complete())
            .count();
        let pending = self.responses.len() - closed;
        let mut candidates: Vec<CaptureCandidate> = Vec::new();
        let mut children = Vec::new();
        let mut keys = HashSet::new();
        let mut previous = None;
        for response in &self.responses[..closed] {
            let key = response_key(
                response,
                &mut keys,
                self.meta.reverts().then(|| &self.meta.file_id.sha256[..16]),
            );
            let id = derived_interaction_id(self.input.harness, self.input.conversation_id, &key);
            for child in &response.children {
                children.push(ChildRef {
                    agent_id: child.agent_id.clone(),
                    kind: RelationKind::Subagent,
                    spawn_key: Some(key.clone()),
                    spawn_call_id: child.spawn_call_id.clone(),
                    evidence: RelationEvidence::ParentRecord,
                });
            }
            candidates.push(self.candidate(response, key, id.clone(), previous.take()));
            previous = Some(id);
        }
        for child in &self.loose_children {
            if !children
                .iter()
                .any(|known| known.agent_id == child.agent_id)
            {
                children.push(ChildRef {
                    agent_id: child.agent_id.clone(),
                    kind: RelationKind::Subagent,
                    spawn_key: None,
                    spawn_call_id: None,
                    evidence: RelationEvidence::ParentRecord,
                });
            }
        }
        let resume = match self.responses[..closed].last() {
            Some(last) if last.start > window.from.byte_offset => {
                resume_cursor(window, last.start, last.previous_ordinal, last.turn_context)
            }
            _ => {
                let carried = window.turn_context.as_ref().map(|c| c.offset);
                resume_cursor(
                    window,
                    window.from.byte_offset,
                    window.from.last_ordinal,
                    carried,
                )
            }
        };
        Plan {
            candidates,
            pending,
            resume,
            title: None,
            first_prompt: self.first_prompt,
            children,
            parent: self.meta.parent(),
            drift: self.drift,
        }
    }

    fn candidate(
        &self,
        response: &Response,
        key: String,
        id: crate::models::InteractionId,
        parent: Option<crate::models::InteractionId>,
    ) -> CaptureCandidate {
        let final_read = self.input.finality == Finality::Final;
        let author = if response
            .stimulus
            .iter()
            .any(|part| matches!(part.kind, PartKind::Prompt | PartKind::Task))
        {
            Author::Human
        } else {
            Author::System
        };
        let reasoning = join(&response.reasoning).map(|text| Reasoning {
            text,
            kind: ReasoningKind::ProviderSummary,
        });
        let tools = response
            .calls
            .iter()
            .map(|call| ToolCallRecord {
                protocol: call.protocol,
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                status: call.status.clone().unwrap_or(
                    if call.has_output || !(final_read || response.turn_ended) {
                        ToolStatus::Success
                    } else {
                        ToolStatus::Failure
                    },
                ),
                call_id: call.call_id.clone(),
                within: call.within,
            })
            .collect();
        let mut seen = HashSet::new();
        let context = response
            .context
            .iter()
            .filter(|path| seen.insert(path.as_str()))
            .map(|path| ContextItem {
                id: None,
                interaction_id: id.clone(),
                file_path: path.clone(),
                git_blob_sha: None,
                dirty_patch: None,
                start_line: None,
                end_line: None,
            })
            .collect();
        CaptureCandidate {
            key,
            id,
            parent,
            timestamp: response.timestamp,
            author,
            stimulus: response.stimulus.clone(),
            model_name: response.model.clone(),
            reasoning,
            response: join(&response.texts),
            tools,
            context,
            commit_candidates: response.commits.clone(),
            unrecorded: response.unrecorded.clone(),
            start: match response.start_ordinal {
                Some(ordinal) if self.paginated() => SourcePosition::Ordinal(ordinal),
                _ => SourcePosition::Byte(response.start),
            },
        }
    }
}

/// `resp:<response_id>`, else `ord:<first ordinal>`, else `off:<first byte>`;
/// a key already taken in this window falls back the same way.
/// The key of `response`: its `response_id`, else its first ordinal, else
/// its first byte. A reverted thread's rollout numbers its own records from
/// where the kept prefix ends, so the responses it undid had the same
/// ordinals and offsets: there the two positional keys are qualified by
/// `rollout` (the reverted rollout's own identity), so that a new response is
/// never taken for an undone one. Every other key is as it always was.
fn response_key(response: &Response, taken: &mut HashSet<String>, rollout: Option<&str>) -> String {
    let qualified = |unit: &str, position: u64| match rollout {
        Some(rollout) => format!("{unit}:{rollout}:{position}"),
        None => format!("{unit}:{position}"),
    };
    let fallback = qualified("off", response.start);
    let candidates = [
        response
            .response_id
            .as_ref()
            .map(|id| format!("resp:{id}"))
            .filter(|key| is_safe_identifier(key)),
        response
            .start_ordinal
            .map(|ordinal| qualified("ord", ordinal)),
        Some(fallback.clone()),
    ];
    let key = candidates
        .into_iter()
        .flatten()
        .find(|key| !taken.contains(key))
        .unwrap_or(fallback);
    taken.insert(key.clone());
    key
}

fn join(parts: &[String]) -> Option<String> {
    let joined = parts
        .iter()
        .map(String::as_str)
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!joined.is_empty()).then_some(joined)
}

fn push_unique(into: &mut Vec<String>, more: Vec<String>) {
    for candidate in more {
        if !into.contains(&candidate) {
            into.push(candidate);
        }
    }
}

/// The shell command a call's arguments name: `command` as a string or an
/// argv array (`["bash", "-lc", "git commit …"]`), or `cmd`.
fn shell_command(arguments: &Value) -> Option<String> {
    match arguments.get("command").or_else(|| arguments.get("cmd"))? {
        Value::String(command) => Some(command.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// The fields a tool's arguments may keep as they are, for the tools that
/// carry what one agent delegates to another (Codex 0.177.4's
/// `collaboration` namespace, `codex-rs/core/src/tools/handlers/
/// multi_agents_v2`). Every other field of their arguments is
/// [`UNLISTED_ARGUMENT`]. `None` for a tool without a list, whose
/// arguments are only rid of encrypted and opaque values
/// ([`without_opaque`]).
fn argument_allow_list(tool: &str) -> Option<&'static [&'static str]> {
    match tool {
        "collaboration.spawn_agent" => Some(&[
            "agent_type",
            "environment_ids",
            "fork_context",
            "fork_turns",
            "message",
            "model",
            "reasoning_effort",
            "service_tier",
            "task_name",
        ]),
        "collaboration.send_message" | "collaboration.followup_task" => {
            Some(&["message", "target"])
        }
        _ => None,
    }
}

/// A tool call's arguments as they are recorded: rid of encrypted and opaque
/// values everywhere ([`without_opaque`]), and of every top-level field the
/// tool's allow-list does not name ([`argument_allow_list`]). A field that
/// goes keeps its name, with a placeholder for its value.
///
/// In a tool of the `collaboration` namespace, a field that carries what is
/// delegated ([`ENCODED_PAYLOAD_FIELDS`]) fails closed: any value that
/// [`looks_encoded`] is taken for an encrypted payload, Fernet token or not.
fn recorded_arguments(tool: &str, arguments: Value) -> Value {
    let arguments = without_opaque(arguments);
    let delegation = tool.starts_with("collaboration.");
    match (argument_allow_list(tool), arguments) {
        (allowed, Value::Object(fields)) if allowed.is_some() || delegation => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| {
                    if allowed.is_some_and(|allowed| !allowed.contains(&key.as_str())) {
                        return (key, Value::String(UNLISTED_ARGUMENT.to_owned()));
                    }
                    let encoded = ENCODED_PAYLOAD_FIELDS.contains(&key.as_str())
                        && value.as_str().is_some_and(looks_encoded);
                    if encoded {
                        (key, Value::String(ENCRYPTED_ARGUMENT.to_owned()))
                    } else {
                        (key, value)
                    }
                })
                .collect(),
        ),
        (_, arguments) => arguments,
    }
}

/// The fields of a `collaboration` tool's arguments that carry what one
/// agent delegates to another, and so may carry it encrypted.
const ENCODED_PAYLOAD_FIELDS: &[&str] = &["message"];

/// Whether `text` looks like an encoded payload rather than words: at least
/// 64 characters, no white space, and only the characters of base64 and
/// URL-safe base64. Text a model writes for another agent has spaces; an
/// encrypted payload has none.
fn looks_encoded(text: &str) -> bool {
    text.len() >= 64
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'-' | b'_' | b'=')
        })
}

/// `text` with every Fernet token in it ([`is_opaque`]) replaced by
/// [`ENCRYPTED_ARGUMENT`], and the rest kept: a token can sit inside a
/// larger text (arguments that are not JSON, a tool's output, a message
/// another agent sent).
pub(crate) fn without_tokens(text: &str) -> std::borrow::Cow<'_, str> {
    const PREFIX: &str = "gAAAAA";
    if !text.contains(PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let token_byte = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'=');
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = text[at..].find(PREFIX) {
        let start = at + found;
        // A token starts where a run of token characters starts.
        if start > 0 && token_byte(bytes[start - 1]) {
            at = start + PREFIX.len();
            continue;
        }
        let end = start
            + bytes[start..]
                .iter()
                .take_while(|byte| token_byte(**byte))
                .count();
        if is_opaque(&text[start..end]) {
            out.push_str(&text[copied..start]);
            out.push_str(ENCRYPTED_ARGUMENT);
            copied = end;
        }
        at = end.max(start + PREFIX.len());
    }
    out.push_str(&text[copied..]);
    std::borrow::Cow::Owned(out)
}

/// `value` with every encrypted or opaque value replaced by
/// [`ENCRYPTED_ARGUMENT`]: the value of a field whose name says it is
/// encrypted, any string that is a Fernet token (what Codex 0.177.4
/// records for an encrypted `spawn_agent` message), and any such token
/// inside a string ([`without_tokens`]), at any depth.
pub(crate) fn without_opaque(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| {
                    if key.to_ascii_lowercase().contains("encrypted") {
                        (key, Value::String(ENCRYPTED_ARGUMENT.to_owned()))
                    } else {
                        (key, without_opaque(value))
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_opaque).collect()),
        Value::String(text) if is_opaque(&text) => Value::String(ENCRYPTED_ARGUMENT.to_owned()),
        Value::String(text) => Value::String(without_tokens(&text).into_owned()),
        other => other,
    }
}

/// Whether `text` is a Fernet token: URL-safe base64 of a version byte
/// `0x80` and a 64-bit time whose top bytes are zero (so it begins
/// `gAAAAA`), at least as long as the smallest token (an empty message).
fn is_opaque(text: &str) -> bool {
    const SMALLEST_TOKEN: usize = 100;
    text.len() >= SMALLEST_TOKEN
        && text.starts_with("gAAAAA")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'='))
}

/// The shell command of a code-mode `exec` script that is exactly one
/// call of `tools.exec_command` whose `cmd` is a literal, as Codex 0.177.4
/// writes it: `text(await tools.exec_command({cmd: "…"}))`, with or
/// without the `text(…)` and the `await`, other literal fields beside
/// `cmd`, and white space and a final `;` anywhere a script may have them.
/// Any other script is JavaScript this parser does not run, and gives
/// `None`: its command is not known exactly (its `CommandExecution` items,
/// where Codex writes them, still are).
fn code_mode_command(script: &str) -> Option<String> {
    let mut script = Script::new(script);
    let wrapped = script.eat_word("text") && script.eat('(');
    script.eat_word("await");
    if !(script.eat_word("tools") && script.eat('.') && script.eat_word("exec_command")) {
        return None;
    }
    if !(script.eat('(') && script.eat('{')) {
        return None;
    }
    let mut command = None;
    loop {
        if script.eat('}') {
            break;
        }
        let key = script.identifier()?;
        if !script.eat(':') {
            return None;
        }
        match script.literal()? {
            Literal::Text(text) if key == "cmd" => command = Some(text),
            Literal::Text(_) | Literal::Other if key != "cmd" => {}
            _ => return None,
        }
        if !script.eat(',') {
            if !script.eat('}') {
                return None;
            }
            break;
        }
    }
    if !script.eat(')') || (wrapped && !script.eat(')')) {
        return None;
    }
    script.eat(';');
    script.at_end().then_some(command).flatten()
}

/// A literal in a code-mode script.
enum Literal {
    Text(String),
    /// A number, `true`, `false` or `null`.
    Other,
}

/// A code-mode script, read token by token from the front.
struct Script<'a> {
    rest: &'a str,
}

impl<'a> Script<'a> {
    fn new(text: &'a str) -> Self {
        Self { rest: text }
    }

    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn at_end(&mut self) -> bool {
        self.skip_space();
        self.rest.is_empty()
    }

    fn eat(&mut self, token: char) -> bool {
        self.skip_space();
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// `word`, as a whole identifier.
    fn eat_word(&mut self, word: &str) -> bool {
        self.skip_space();
        let Some(rest) = self.rest.strip_prefix(word) else {
            return false;
        };
        if rest
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphanumeric() || next == '_' || next == '$')
        {
            return false;
        }
        self.rest = rest;
        true
    }

    fn identifier(&mut self) -> Option<String> {
        self.skip_space();
        let end = self
            .rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(self.rest.len());
        if end == 0 || self.rest.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        let (name, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(name.to_owned())
    }

    fn literal(&mut self) -> Option<Literal> {
        self.skip_space();
        let quote = self.rest.chars().next()?;
        if matches!(quote, '"' | '\'' | '`') {
            return self.string(quote).map(Literal::Text);
        }
        for word in ["true", "false", "null"] {
            if self.eat_word(word) {
                return Some(Literal::Other);
            }
        }
        let end = self
            .rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .unwrap_or(self.rest.len());
        if end == 0 || self.rest[..end].parse::<f64>().is_err() {
            return None;
        }
        self.rest = &self.rest[end..];
        Some(Literal::Other)
    }

    /// A string literal opened by `quote`, with JavaScript's escapes; a
    /// template literal only without `${`, whose value would be computed.
    fn string(&mut self, quote: char) -> Option<String> {
        let source: &'a str = self.rest;
        let offset = quote.len_utf8();
        let mut chars = source[offset..].char_indices();
        let mut text = String::new();
        while let Some((at, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &source[offset + at + c.len_utf8()..];
                    return Some(text);
                }
                '$' if quote == '`' && source[offset + at..].starts_with("${") => return None,
                '\n' | '\r' if quote != '`' => return None,
                '\\' => {
                    let (_, escaped) = chars.next()?;
                    match escaped {
                        'n' => text.push('\n'),
                        't' => text.push('\t'),
                        'r' => text.push('\r'),
                        '0' => text.push('\0'),
                        'b' => text.push('\u{8}'),
                        'f' => text.push('\u{c}'),
                        'v' => text.push('\u{b}'),
                        '\\' | '\'' | '"' | '`' | '$' | '/' => text.push(escaped),
                        // A line continuation, an `\x`, `\u` or any other
                        // escape: not read, so not known exactly.
                        _ => return None,
                    }
                }
                c => text.push(c),
            }
        }
        None
    }
}

/// The command output inside a code-mode script's result: the `output`
/// string of each part of it that is a JSON object (Codex 0.177.4's
/// `exec_command` result, `{"exit_code", "output", …}`).
fn script_outputs(output: Option<&Value>) -> Vec<String> {
    output
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|part| str_field(part, "text"))
        .filter_map(|text| serde_json::from_str::<Value>(text.trim()).ok())
        .filter_map(|value| str_field(&value, "output").map(str::to_owned))
        .collect()
}

/// The files an `apply_patch` input names.
fn patch_paths(input: &str) -> impl Iterator<Item = &str> {
    input.lines().filter_map(|line| {
        [
            "*** Add File: ",
            "*** Update File: ",
            "*** Delete File: ",
            "*** Move to: ",
        ]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .map(str::trim)
    })
}

/// Whether user-role text in a legacy rollout without `content_item_kinds`
/// is harness context. Codex wraps what it injects in a leading XML-like tag
/// (`<environment_context>`, `<user_instructions>`, `<turn_aborted>`,
/// `<permissions instructions>`, and tags of later versions) or an
/// `# AGENTS.md` heading. It fails closed: any text that opens with such a tag
/// is context, so a tag this version has never seen is not recorded as a
/// person's prompt. A prompt that itself opens with a tag is counted, not
/// recorded.
fn is_injected_context(text: &str) -> bool {
    let text = text.trim_start();
    if text.starts_with("# AGENTS.md") {
        return true;
    }
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        .count();
    if name_len == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    // The tag closes on its line, after its name and any attributes.
    let first_line = rest.lines().next().unwrap_or("");
    matches!(rest.as_bytes().get(name_len), Some(b'>' | b' ' | b'/'))
        && first_line[name_len..].contains('>')
}

/// A tool result's text, whether it failed, and the unfamiliar part types it
/// held. The wire form is a string (in older rollouts a JSON string
/// `{"output", "metadata": {"exit_code"}}`, or text that begins `Exit code:
/// N`), an array of content items, or `{content, success}`.
fn output_text(output: Option<&Value>) -> (String, bool, Vec<String>) {
    match output {
        Some(Value::String(raw)) => {
            if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(raw) {
                if let Some(text) = object.get("output").and_then(Value::as_str) {
                    let failed = object
                        .get("metadata")
                        .and_then(|meta| meta.get("exit_code"))
                        .and_then(Value::as_i64)
                        .is_some_and(|code| code != 0);
                    return (text.to_owned(), failed, Vec::new());
                }
            }
            (raw.clone(), exit_code_failed(raw), Vec::new())
        }
        Some(Value::Array(items)) => {
            let mut texts = Vec::new();
            let mut unrecorded = Vec::new();
            for item in items {
                match str_field(item, "type") {
                    Some("input_text" | "output_text" | "text") => {
                        texts.push(str_field(item, "text").unwrap_or("").to_owned())
                    }
                    Some("input_image" | "image") => texts.push(IMAGE.to_owned()),
                    other => {
                        let name = DRIFT.placeholders.name(other.unwrap_or(""));
                        texts.push(format!("[{name}]"));
                        unrecorded.push(name);
                    }
                }
            }
            let text = texts.join("\n");
            let failed = exit_code_failed(&text);
            (text, failed, unrecorded)
        }
        Some(Value::Object(object)) => {
            let (text, failed, unrecorded) = output_text(object.get("content"));
            let unsuccessful = object.get("success").and_then(Value::as_bool) == Some(false);
            (text, failed || unsuccessful, unrecorded)
        }
        _ => (String::new(), false, Vec::new()),
    }
}

/// Codex's shell output begins `Exit code: N` (legacy) or carries `Process
/// exited with code N` (unified exec).
fn exit_code_failed(text: &str) -> bool {
    text.lines().take(4).any(|line| {
        let line = line.trim();
        let code = line
            .strip_prefix("Exit code: ")
            .or_else(|| line.strip_prefix("Process exited with code "));
        code.and_then(|code| code.trim().parse::<i64>().ok())
            .is_some_and(|code| code != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_report_their_failures() {
        let text = |value: Value| output_text(Some(&value));
        assert!(!text(json!("Exit code: 0\nWall time: 0.1 seconds\nOutput:\nok")).1);
        assert!(text(json!("Exit code: 1\nWall time: 0.1 seconds\nOutput:\nno")).1);
        assert!(text(json!(r#"{"output":"no","metadata":{"exit_code":2}}"#)).1);
        assert_eq!(
            text(json!(r#"{"output":"fine","metadata":{"exit_code":0}}"#)).0,
            "fine"
        );
        assert!(text(json!({"content": "x", "success": false})).1);
        let (joined, failed, unrecorded) = text(json!([
            {"type": "input_text", "text": "a"},
            {"type": "input_image", "image_url": "data:image/png;base64,AAAA"},
            {"type": "input_audio", "data": "zzz"}
        ]));
        assert_eq!(joined, "a\n[image]\n[input_audio]");
        assert!(!failed);
        assert_eq!(unrecorded, ["input_audio"]);
        assert!(!joined.contains("AAAA"));
    }

    /// Fails closed: any leading tag is harness context, a known one or not.
    #[test]
    fn harness_context_is_told_by_any_leading_tag() {
        for context in [
            "<environment_context>\n  <cwd>/w</cwd>\n</environment_context>",
            "<user_instructions>x</user_instructions>",
            "<permissions instructions>x</permissions instructions>",
            "  <turn_aborted>",
            "<skills_instructions>a tag no version had yet</skills_instructions>",
            "<collaboration_mode mode=\"plan\">x</collaboration_mode>",
            "<ns:context/>",
            "# AGENTS.md instructions for /w",
            "# AGENTS.md",
            // Anything under that heading counts, failing closed.
            "# AGENTS.mdx and other headings like it",
        ] {
            assert!(is_injected_context(context), "{context:?}");
        }
        for prompt in [
            "Fix the parser.",
            "<",
            "< not a tag>",
            "<3 this works",
            "<no closing bracket on this line\n>",
            "1 < 2 > 0",
            "# Agents notes",
        ] {
            assert!(!is_injected_context(prompt), "{prompt:?}");
        }
    }

    /// Only a script that is exactly one `tools.exec_command` call with a
    /// literal `cmd` gives a command; anything computed gives none.
    #[test]
    fn a_code_mode_command_is_read_only_when_it_is_exact() {
        for (script, command) in [
            (
                r#"text(await tools.exec_command({cmd:"git commit -q -m x"}))"#,
                "git commit -q -m x",
            ),
            (
                "text(await tools.exec_command({cmd:`git commit -am 'a b'`}))",
                "git commit -am 'a b'",
            ),
            (
                r#"await tools.exec_command({ cmd: 'ls -la', yield_time_ms: 1000, tty: false });"#,
                "ls -la",
            ),
            (
                r#"text(await tools.exec_command({workdir: "/w", cmd: "echo \"hi\"\n"}))"#,
                "echo \"hi\"\n",
            ),
        ] {
            assert_eq!(
                code_mode_command(script).as_deref(),
                Some(command),
                "{script}"
            );
        }
        for script in [
            "text(await tools.exec_command({cmd:`git commit -m ${message}`}))",
            "text(await tools.exec_command({cmd: command}))",
            r#"text(await tools.exec_command({cmd:"a"})); text(await tools.exec_command({cmd:"b"}))"#,
            r#"text(await tools.exec_command({cmd:"a" + "b"}))"#,
            r#"text(await tools.exec_command({cmd:"\u0067it commit"}))"#,
            r#"text(await tools.write_stdin({cmd:"x"}))"#,
            r#"text(await tools.exec_command({}))"#,
            r#"text(await tools.exec_command({cmd:"unterminated))"#,
        ] {
            assert_eq!(code_mode_command(script), None, "{script}");
        }
    }

    /// Encrypted and opaque values go at any depth, and the allow-list of a
    /// delegation tool keeps only what it names.
    #[test]
    fn opaque_arguments_are_replaced_and_keep_their_field() {
        let token = format!("gAAAAAB{}", "x".repeat(120));
        let recorded = recorded_arguments(
            "collaboration.send_message",
            json!({"target": "/root/a", "message": token, "extra": 1}),
        );
        assert_eq!(
            recorded,
            json!({"target": "/root/a", "message": ENCRYPTED_ARGUMENT, "extra": UNLISTED_ARGUMENT})
        );
        let nested = recorded_arguments(
            "mcp__x__y",
            json!({"items": [{"encrypted_content": "abc"}, token, "gAAAAA short"]}),
        );
        assert_eq!(
            nested,
            json!({"items": [{"encrypted_content": ENCRYPTED_ARGUMENT}, ENCRYPTED_ARGUMENT, "gAAAAA short"]})
        );
        assert!(!is_opaque(&"A".repeat(200)));
    }

    #[test]
    fn shell_commands_and_patch_paths_are_read() {
        assert_eq!(
            shell_command(&json!({"command": ["bash", "-lc", "git commit -q -m x"]})).as_deref(),
            Some("bash -lc git commit -q -m x")
        );
        assert_eq!(
            shell_command(&json!({"cmd": "git status"})).as_deref(),
            Some("git status")
        );
        assert_eq!(shell_command(&json!({"path": "x"})), None);
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** Add File: /abs/b.rs\n*** End Patch";
        assert_eq!(
            patch_paths(patch).collect::<Vec<_>>(),
            ["src/a.rs", "/abs/b.rs"]
        );
    }
}
