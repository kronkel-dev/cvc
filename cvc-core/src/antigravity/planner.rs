//! A window of one Antigravity conversation's transcript becomes the
//! engine's planner types. Pure: no file, no database, no clock.
//!
//! # Responses
//!
//! One interaction is one `PLANNER_RESPONSE` step together with the results
//! of its tool calls. The transcript gives a call no id, so a response's
//! calls are paired, in order, with the tool-result steps that follow it:
//! `GENERIC` in 1.6.1, a type per tool (`RUN_COMMAND`, `CODE_ACTION`,
//! `VIEW_FILE`, ...) before. A result's status comes from the step itself:
//! its `exit_code` (a shell result's; an earlier version's text says
//! "exit code: N" instead), its `status` and its `error`. A background
//! command's result stays `RUNNING`: the call started the command, and its
//! completion arrives later as a system message.
//!
//! A response is closed once every call has its result, once the
//! conversation visibly moved on (a later response or prompt), or when the
//! run is final; a call still without a result then failed. A response that
//! is still being written (`RUNNING`), or waits for results, stays open, and
//! the cursor never passes it.
//!
//! The key is `step:<step_index>:<8 hex digits>`: the step's index and the
//! start of a hash over what the step says (its type, text, reasoning, tool
//! calls and model), so that a step Antigravity rewrites (a rewind, a
//! revert) under the same index is another response, and the same step read
//! from either transcript file is the same one. A `step_index` that repeats
//! in a window is the last line's.
//!
//! # The cursor
//!
//! The cursor rests on the line of the last recorded response, which its
//! carry names by key: the next window starts there and reads that response
//! as context, so that its tool results, which follow it, become the next
//! response's stimulus with their tools' names. A line there that is not
//! that response (the transcript was rewritten) is planned as any other.
//!
//! # Stimulus
//!
//! In order since the previous response: that response's tool results, the
//! person's prompt (`USER_INPUT`: the text in `<USER_REQUEST>`, or the
//! whole text when it has no such block; a `task` in a subagent), system
//! messages (`meta`, the text of the message; in a subagent, a message from
//! another conversation is its `task`), a checkpoint's summary
//! (`compaction_summary`), and the text of `EPHEMERAL_MESSAGE` and
//! `KNOWLEDGE_ARTIFACTS` steps (`meta`). The other blocks of a prompt
//! (`<ADDITIONAL_METADATA>`, `<USER_SETTINGS_CHANGE>`, any other tag) and
//! `CONVERSATION_HISTORY` steps are context Antigravity adds: counted as
//! `harness_context`, never recorded. A result's own header (`Created At:`,
//! `Completed At:`) is dropped.
use super::redact::Redactor;
use super::transcript::{Entry, Step, TranscriptWindow, RECORDED_KEY};
use crate::claude_code::transcript::{commit_candidates_from_command, worktree_relative};
use crate::harness::candidate::{
    CaptureCandidate, ConversationRole, Finality, Plan, PlanInput, Reasoning, SourcePosition,
    StimulusPart, ToolCallRecord, ToolProtocol,
};
use crate::harness::cursor::{CursorCodec, JsonlCursor};
use crate::harness::derived_interaction_id;
use crate::harness::drift::{Drift, PlaceholderStyle};
use crate::models::{Author, ContextItem, InteractionId, ToolStatus};
use crate::privacy::is_safe_identifier;
use crate::stimulus::{is_valid_name, PartKind};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// Step types that are a tool's result.
const RESULT_TYPES: [&str; 8] = [
    "GENERIC",
    "RUN_COMMAND",
    "CODE_ACTION",
    "VIEW_FILE",
    "GREP_SEARCH",
    "LIST_DIRECTORY",
    "MCP_TOOL",
    "INVOKE_SUBAGENT",
];
/// Step types whose text is context the model was given.
const META_TYPES: [&str; 2] = ["EPHEMERAL_MESSAGE", "KNOWLEDGE_ARTIFACTS"];
/// Step types that are context Antigravity adds: counted, never recorded.
const HARNESS_CONTEXT_TYPES: [&str; 1] = ["CONVERSATION_HISTORY"];
/// The tool that runs a shell command, and the argument naming it.
const SHELL_TOOL: &str = "run_command";
const COMMAND_ARGS: [&str; 2] = ["CommandLine", "Command"];
/// The tool that starts a subagent.
const SUBAGENT_TOOL: &str = "invoke_subagent";
/// What an `invoke_subagent` result says before the child's description.
const SUBAGENT_CREATED: &str = "Created the following subagent:";
/// Arguments that name a file a tool read or changed.
const PATH_ARGS: [&str; 5] = ["Path", "AbsolutePath", "TargetFile", "FilePath", "File"];
/// The prompt's own block in a `USER_INPUT`.
const USER_REQUEST: &str = "USER_REQUEST";
/// What Antigravity puts around a system message.
const SYSTEM_MESSAGE_TAG: &str = "SYSTEM_MESSAGE";

fn style() -> PlaceholderStyle {
    super::DRIFT.placeholders
}

/// A subagent a response started, as its result names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    /// The child's conversation id, as Antigravity spells it.
    pub child: String,
    /// The step index of the `invoke_subagent` result that names it
    /// (Antigravity's `spawnStepIndex`).
    pub result_step: u64,
    /// The key of the response that made the call.
    pub response_key: String,
    /// The workspaces the result names for the child (`file://` URIs).
    pub workspaces: Vec<String>,
}

/// The plan for `window`.
pub fn plan(window: &TranscriptWindow, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
    Planning::run(window, input).0
}

/// The subagents the responses of `window` started, in order, read from
/// their `invoke_subagent` results.
pub fn spawns(window: &TranscriptWindow, input: &PlanInput<'_>) -> Vec<Spawn> {
    Planning::run(window, input).1
}

/// A response met in the window.
struct Response<'a> {
    step: &'a Step,
    offset: u64,
    key: String,
    /// The response the cursor rests on: recorded already.
    context: bool,
    stimulus: Vec<StimulusPart>,
    unrecorded: Vec<String>,
    results: Vec<Option<&'a Step>>,
    moved_on: bool,
    /// When the response was written, or the last time the window gave.
    timestamp: DateTime<Utc>,
}

struct Planning<'a> {
    window: &'a TranscriptWindow,
    input: &'a PlanInput<'a>,
    drift: Drift,
    responses: Vec<Response<'a>>,
    /// Stimulus since the last response.
    pending: Vec<StimulusPart>,
    pending_unrecorded: Vec<String>,
    first_prompt: Option<String>,
    last_time: Option<DateTime<Utc>>,
    /// Every credential value the window names, and those the reader adds.
    redactor: Redactor,
}

impl<'a> Planning<'a> {
    fn run(
        window: &'a TranscriptWindow,
        input: &'a PlanInput<'a>,
    ) -> (Plan<JsonlCursor>, Vec<Spawn>) {
        let mut planning = Planning {
            window,
            input,
            drift: Drift::default(),
            responses: Vec::new(),
            pending: Vec::new(),
            pending_unrecorded: Vec::new(),
            first_prompt: None,
            last_time: None,
            redactor: learned(window),
        };
        planning.read();
        planning.finish()
    }

    fn read(&mut self) {
        // A step index that repeats is the last line's.
        let mut last_of: HashMap<u64, usize> = HashMap::new();
        for (at, line) in self.window.lines.iter().enumerate() {
            if let Entry::Step(step) = &line.entry {
                last_of.insert(step.index, at);
            }
        }
        for (at, line) in self.window.lines.iter().enumerate() {
            let step = match &line.entry {
                Entry::Malformed => {
                    self.drift.malformed();
                    continue;
                }
                Entry::Step(step) => step,
            };
            if last_of.get(&step.index) != Some(&at) {
                self.drift.skip("superseded-step");
                continue;
            }
            if let Some(time) = step.created_at {
                self.last_time = Some(time);
            }
            let context = at == 0 && self.window.resumes_at_recorded;
            self.step(step, line.offset, context);
        }
    }

    /// The response whose next call has no result yet, if the last
    /// response has one.
    fn awaiting(&mut self) -> Option<&mut Response<'a>> {
        self.responses
            .last_mut()
            .filter(|response| response.results.iter().any(Option::is_none))
    }

    fn step(&mut self, step: &'a Step, offset: u64, context: bool) {
        let kind = step.kind.as_str();
        if kind == "PLANNER_RESPONSE" {
            self.respond(step, offset, context);
            return;
        }
        let from_model = step.source.as_deref() == Some("MODEL");
        let is_result = RESULT_TYPES.contains(&kind);
        let known_other = matches!(kind, "USER_INPUT" | "SYSTEM_MESSAGE" | "CHECKPOINT")
            || META_TYPES.contains(&kind)
            || HARNESS_CONTEXT_TYPES.contains(&kind);
        // A step of a type no version is known to write answers a call
        // when the model wrote it while calls wait: the pairing stays in
        // order, and its text is a placeholder.
        if (is_result || (from_model && !known_other)) && self.awaiting().is_some() {
            self.result(step);
            return;
        }
        match kind {
            "USER_INPUT" => {
                self.moved_on();
                self.user_input(step);
            }
            "SYSTEM_MESSAGE" => {
                if let Some(text) = step.content.as_deref() {
                    self.pending.push(self.system_message(text));
                }
            }
            "CHECKPOINT" => match step.content.as_deref() {
                Some(text) if !text.trim().is_empty() => self
                    .pending
                    .push(StimulusPart::compaction_summary(self.redactor.text(text))),
                _ => self.drift.skip("checkpoint"),
            },
            kind if META_TYPES.contains(&kind) => match step.content.as_deref() {
                Some(text) if !text.trim().is_empty() => self
                    .pending
                    .push(StimulusPart::meta(self.redactor.text(text))),
                _ => self.drift.skip(kind),
            },
            kind if HARNESS_CONTEXT_TYPES.contains(&kind) => self.drift.skip("harness_context"),
            // A result with no call left to answer: its call is not in the
            // window.
            kind if is_result => self.drift.skip(&format!("unpaired-{kind}")),
            kind => {
                let placeholder = self.drift.placeholder(style(), kind);
                self.pending_unrecorded.push(style().name(kind));
                self.pending.push(StimulusPart::meta(placeholder));
            }
        }
    }

    fn moved_on(&mut self) {
        for response in &mut self.responses {
            response.moved_on = true;
        }
    }

    fn respond(&mut self, step: &'a Step, offset: u64, context: bool) {
        self.moved_on();
        let key = response_key(step);
        let timestamp = step
            .created_at
            .or(self.last_time)
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
        self.responses.push(Response {
            step,
            offset,
            key,
            context,
            stimulus: std::mem::take(&mut self.pending),
            unrecorded: std::mem::take(&mut self.pending_unrecorded),
            results: vec![None; step.tool_calls.len()],
            moved_on: false,
            timestamp,
        });
    }

    /// `step` answers the next call of the last response.
    fn result(&mut self, step: &'a Step) {
        let known = RESULT_TYPES.contains(&step.kind.as_str());
        let placeholder = (!known).then(|| self.drift.placeholder(style(), &step.kind));
        let Some(response) = self.awaiting() else {
            return;
        };
        let Some(slot) = response.results.iter().position(Option::is_none) else {
            return;
        };
        response.results[slot] = Some(step);
        let answered: &'a Step = response.step;
        let call = &answered.tool_calls[slot];
        let call_name = self.redactor.text(&call.name);
        let name = is_valid_name(&call_name).then_some(call_name.as_str());
        let failed = result_status(step) == ToolStatus::Failure;
        let text = match &placeholder {
            Some(placeholder) => placeholder.clone(),
            None => self.redactor.text(&result_body(step)),
        };
        if placeholder.is_some() {
            self.pending_unrecorded.push(style().name(&step.kind));
        }
        self.pending
            .push(StimulusPart::tool_result(name, failed, text));
    }

    fn user_input(&mut self, step: &Step) {
        let Some(content) = step.content.as_deref() else {
            self.drift.skip("empty-prompt");
            return;
        };
        let (prompt, context_blocks) = user_request(content);
        for _ in 0..context_blocks {
            self.drift.skip("harness_context");
        }
        let Some(prompt) = prompt else {
            return;
        };
        let prompt = self.redactor.text(&prompt);
        if self.input.role == ConversationRole::Subagent {
            self.pending.push(StimulusPart::task(prompt));
        } else {
            if self.first_prompt.is_none() {
                self.first_prompt = Some(prompt.clone());
            }
            self.pending.push(StimulusPart::prompt(prompt));
        }
    }

    fn system_message(&self, content: &str) -> StimulusPart {
        match system_message(content) {
            Some((Some(sender), text))
                if self.input.role == ConversationRole::Subagent && !sender.contains('/') =>
            {
                StimulusPart::task(self.redactor.text(&text))
            }
            Some((_, text)) => StimulusPart::meta(self.redactor.text(&text)),
            None => StimulusPart::meta(self.redactor.text(content)),
        }
    }

    fn finish(mut self) -> (Plan<JsonlCursor>, Vec<Spawn>) {
        let final_run = self.input.finality == Finality::Final;
        let mut plan = Plan {
            candidates: Vec::new(),
            pending: 0,
            resume: self.window.from.clone(),
            title: None,
            first_prompt: self.first_prompt.take(),
            children: Vec::new(),
            parent: None,
            drift: Drift::default(),
        };
        let mut spawns = Vec::new();
        let mut previous: Option<InteractionId> = None;
        let mut keys = HashSet::new();
        let count = self.responses.len();
        for at in 0..count {
            let response = &self.responses[at];
            let written = !matches!(response.step.status.as_deref(), Some("RUNNING"));
            let answered = response.results.iter().all(Option::is_some);
            let closed =
                response.context || final_run || response.moved_on || (written && answered);
            if !closed {
                plan.pending = count - at;
                break;
            }
            spawns.extend(self.spawns_of(response));
            let id = derived_interaction_id(
                self.input.harness,
                self.input.conversation_id,
                &response.key,
            );
            if response.context {
                previous = Some(id);
                continue;
            }
            plan.resume = resting_on(&self.window.from, response.offset, &response.key);
            if !is_safe_identifier(&response.key) || !keys.insert(response.key.clone()) {
                self.drift.skip("duplicate-response");
                continue;
            }
            let candidate = self.candidate(&self.responses[at], id.clone(), previous.clone());
            match candidate {
                Some(candidate) => {
                    plan.candidates.push(candidate);
                    previous = Some(id);
                }
                None => self.drift.skip("empty-response"),
            }
        }
        plan.drift = self.drift;
        (plan, spawns)
    }

    fn spawns_of(&self, response: &Response<'a>) -> Vec<Spawn> {
        response
            .step
            .tool_calls
            .iter()
            .zip(&response.results)
            .filter(|(call, _)| call.name == SUBAGENT_TOOL)
            .filter_map(|(_, result)| {
                let result = (*result)?;
                let (child, workspaces) = subagent_created(&result_body(result))?;
                Some(Spawn {
                    child,
                    result_step: result.index,
                    response_key: response.key.clone(),
                    workspaces,
                })
            })
            .collect()
    }

    fn candidate(
        &self,
        response: &Response<'a>,
        id: InteractionId,
        parent: Option<InteractionId>,
    ) -> Option<CaptureCandidate> {
        let step = response.step;
        let text = step
            .content
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| self.redactor.text(text));
        let reasoning = step
            .thinking
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| Reasoning::exposed(self.redactor.text(text)));
        let mut tools = Vec::new();
        let mut paths = Vec::new();
        let mut commits: Vec<String> = Vec::new();
        let unrecorded = response.unrecorded.clone();
        for (call, result) in step.tool_calls.iter().zip(&response.results) {
            let status = match result {
                Some(result) => result_status(result),
                // Never answered, and the response is closed: it failed.
                None => ToolStatus::Failure,
            };
            let protocol = match result {
                Some(result) if result.kind == "MCP_TOOL" => ToolProtocol::Mcp,
                _ => ToolProtocol::Native,
            };
            tools.push(ToolCallRecord {
                protocol,
                name: self.redactor.text(&call.name),
                arguments: canonical(&self.redactor.json(call.args.clone())),
                status,
                call_id: None,
                within: None,
            });
            if call.name.contains("file") {
                paths.extend(PATH_ARGS.iter().filter_map(|key| {
                    call.args
                        .get(*key)
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                }));
            }
            if call.name == SHELL_TOOL {
                let command = COMMAND_ARGS
                    .iter()
                    .find_map(|key| call.args.get(*key).and_then(Value::as_str));
                if let (Some(command), Some(result)) = (command, result) {
                    for commit in commit_candidates_from_command(command, &result_body(result)) {
                        if !commits.contains(&commit) {
                            commits.push(commit);
                        }
                    }
                }
            }
        }
        if text.is_none() && reasoning.is_none() && tools.is_empty() && unrecorded.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        let context = paths
            .iter()
            .filter_map(|path| worktree_relative(path, self.input.worktree_root, &[]))
            .filter(|path| seen.insert(path.clone()))
            .map(|file_path| ContextItem {
                id: None,
                interaction_id: id.clone(),
                file_path,
                git_blob_sha: None,
                dirty_patch: None,
                start_line: None,
                end_line: None,
            })
            .collect();
        let author = if response
            .stimulus
            .iter()
            .any(|part| matches!(part.kind, PartKind::Prompt | PartKind::Task))
        {
            Author::Human
        } else {
            Author::System
        };
        Some(CaptureCandidate {
            key: response.key.clone(),
            id,
            parent,
            timestamp: response.timestamp,
            author,
            stimulus: response.stimulus.clone(),
            model_name: step.model.as_deref().map(|model| self.redactor.text(model)),
            reasoning,
            response: text,
            tools,
            context,
            commit_candidates: commits,
            unrecorded,
            start: SourcePosition::Step(step.index),
        })
    }
}

/// `from` moved to rest on the recorded response `key` at `offset`.
fn resting_on(from: &JsonlCursor, offset: u64, key: &str) -> JsonlCursor {
    let mut carry = from.carry();
    let mut extra = match carry.extra.take() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    extra.insert(RECORDED_KEY.to_owned(), Value::String(key.to_owned()));
    carry.extra = Some(Value::Object(extra));
    from.at(offset).with_carry(carry)
}

/// The key of the response `step`: `step:<index>:<8 hex digits>`.
pub fn response_key(step: &Step) -> String {
    let mut hash = Sha256::new();
    hash.update(b"cvc.antigravity.step/v1\0");
    for field in [
        step.kind.as_str(),
        step.content.as_deref().unwrap_or_default(),
        step.thinking.as_deref().unwrap_or_default(),
        step.model.as_deref().unwrap_or_default(),
    ] {
        hash.update(field.as_bytes());
        hash.update(b"\0");
    }
    for call in &step.tool_calls {
        hash.update(call.name.as_bytes());
        hash.update(b"\0");
        hash.update(canonical(&call.args).as_bytes());
        hash.update(b"\0");
    }
    let digest = hash.finalize();
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("step:{}:{hex}", step.index)
}

/// `value` as compact JSON with every object's keys in sorted order.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(fields) => {
                let mut keys: Vec<&String> = fields.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&fields[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sorted(value)).unwrap_or_else(|_| "{}".to_owned())
}

/// What the window teaches the redactor: every credential value it names,
/// in any step's text, reasoning or tool arguments, and the values the
/// reader added.
fn learned(window: &TranscriptWindow) -> Redactor {
    let mut redactor = Redactor::default();
    for value in &window.withheld {
        redactor.learn_value(value);
    }
    for line in &window.lines {
        let Entry::Step(step) = &line.entry else {
            continue;
        };
        for text in [&step.content, &step.thinking, &step.error]
            .into_iter()
            .flatten()
        {
            redactor.learn_text(text);
        }
        for call in &step.tool_calls {
            redactor.learn_json(&call.args);
        }
    }
    redactor
}

/// How a result step says its call went.
fn result_status(step: &Step) -> ToolStatus {
    if step.error.is_some() {
        return ToolStatus::Failure;
    }
    match step.status.as_deref() {
        None | Some("DONE") | Some("RUNNING") => {}
        Some(_) => return ToolStatus::Failure,
    }
    let exit_code = step.exit_code.or_else(|| {
        // An earlier version wrote the code only in a shell result's text.
        (step.kind == "RUN_COMMAND")
            .then(|| step.content.as_deref().and_then(exit_code_in))
            .flatten()
    });
    match exit_code {
        Some(code) if code != 0 => ToolStatus::Failure,
        _ => ToolStatus::Success,
    }
}

/// The exit code a shell result's text states (`... exit code: N`,
/// `... exited with code N`), in its first lines.
fn exit_code_in(text: &str) -> Option<i64> {
    text.lines().take(8).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        let at = lower
            .find("exit code:")
            .map(|at| at + "exit code:".len())
            .or_else(|| {
                lower
                    .find("exited with code")
                    .map(|at| at + "exited with code".len())
            })?;
        let rest = lower[at..].trim_start();
        let digits: String = rest
            .chars()
            .enumerate()
            .take_while(|(n, c)| c.is_ascii_digit() || (*n == 0 && *c == '-'))
            .map(|(_, c)| c)
            .collect();
        digits.parse().ok()
    })
}

/// A result step's text without the header Antigravity puts before it.
fn result_body(step: &Step) -> String {
    let content = step.content.as_deref().unwrap_or_default();
    let mut rest = content;
    loop {
        let (line, after) = match rest.find('\n') {
            Some(newline) => (&rest[..newline], &rest[newline + 1..]),
            None => (rest, ""),
        };
        if line.starts_with("Created At: ") || line.starts_with("Completed At: ") {
            rest = after;
        } else {
            return rest.to_owned();
        }
    }
}

/// The prompt a `USER_INPUT` holds, and how many blocks of harness context
/// it holds besides. Text in `<USER_REQUEST>` is the prompt; any other
/// top-level `<TAG>...</TAG>` block is context; text outside every block is
/// the prompt too.
fn user_request(content: &str) -> (Option<String>, usize) {
    let mut prompt: Vec<&str> = Vec::new();
    let mut context = 0;
    let mut rest = content;
    while !rest.is_empty() {
        let Some((before, tag, inner, after)) = next_block(rest) else {
            prompt.push(rest);
            break;
        };
        prompt.push(before);
        if tag == USER_REQUEST {
            prompt.push(inner);
        } else {
            context += 1;
        }
        rest = after;
    }
    let text = prompt
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    ((!text.is_empty()).then_some(text), context)
}

/// The first `<TAG>...</TAG>` block in `text` whose opening tag starts a
/// line: the text before it, the tag, what is inside and what follows.
fn next_block(text: &str) -> Option<(&str, &str, &str, &str)> {
    let mut search = 0;
    while let Some(found) = text[search..].find('<') {
        let open = search + found;
        search = open + 1;
        if open > 0 && !text[..open].ends_with('\n') {
            continue;
        }
        let close = text[open..].find('>')?;
        let tag = &text[open + 1..open + close];
        if tag.is_empty()
            || !tag
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            continue;
        }
        let body_start = open + close + 1;
        let closing = format!("</{tag}>");
        let Some(end) = text[body_start..].find(&closing) else {
            continue;
        };
        let inner = &text[body_start..body_start + end];
        let after = &text[body_start + end + closing.len()..];
        return Some((&text[..open], tag, inner, after));
    }
    None
}

/// A system message's sender and text: the `[Message] ... sender=<id> ...
/// content=<text>` envelope inside `<SYSTEM_MESSAGE>`, or the text inside
/// the block when it holds no such envelope. `None` when there is no block.
fn system_message(content: &str) -> Option<(Option<String>, String)> {
    let open = format!("<{SYSTEM_MESSAGE_TAG}>\n");
    let close = format!("\n</{SYSTEM_MESSAGE_TAG}>");
    let start = content.rfind(&open)? + open.len();
    let end = content[start..]
        .rfind(&close)
        .map_or(content.len(), |end| start + end);
    let inner = &content[start..end];
    let Some(envelope) = inner.strip_prefix("[Message] ") else {
        return Some((None, inner.to_owned()));
    };
    let Some(at) = envelope.find(" content=") else {
        return Some((None, inner.to_owned()));
    };
    let header = &envelope[..at];
    let text = &envelope[at + " content=".len()..];
    let sender = header
        .split(' ')
        .find_map(|field| field.strip_prefix("sender="))
        .map(str::to_owned);
    Some((sender, text.to_owned()))
}

/// The child an `invoke_subagent` result names, and its workspaces.
fn subagent_created(body: &str) -> Option<(String, Vec<String>)> {
    let at = body.find(SUBAGENT_CREATED)? + SUBAGENT_CREATED.len();
    let rest = &body[at..];
    let open = rest.find('{')?;
    let mut stream = serde_json::Deserializer::from_str(&rest[open..]).into_iter::<Value>();
    let Some(Ok(Value::Object(created))) = stream.next() else {
        return None;
    };
    let child = created.get("conversationId")?.as_str()?;
    if !is_safe_identifier(child) {
        return None;
    }
    let workspaces = created
        .get("workspaceUris")
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some((child.to_owned(), workspaces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_is_its_request_and_the_rest_is_context() {
        let content = "<USER_REQUEST>\nDo it.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe time.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nx\n</USER_SETTINGS_CHANGE>";
        assert_eq!(user_request(content), (Some("Do it.".to_owned()), 2));
        assert_eq!(
            user_request("Plain prompt."),
            (Some("Plain prompt.".to_owned()), 0)
        );
        // A tag no version is known to write is context too.
        assert_eq!(
            user_request(
                "<FUTURE_CONTEXT>\nhidden\n</FUTURE_CONTEXT>\n<USER_REQUEST>\nA\n</USER_REQUEST>"
            ),
            (Some("A".to_owned()), 1)
        );
        // A tag inside the request is the person's text.
        assert_eq!(
            user_request("<USER_REQUEST>\nUse <b>bold</b>.\n</USER_REQUEST>"),
            (Some("Use <b>bold</b>.".to_owned()), 0)
        );
        assert_eq!(
            user_request("<ADDITIONAL_METADATA>\nt\n</ADDITIONAL_METADATA>"),
            (None, 1)
        );
    }

    #[test]
    fn a_system_message_is_read_from_its_envelope() {
        let content = "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=t sender=abc priority=P content=line one\nline two\n</SYSTEM_MESSAGE>";
        assert_eq!(
            system_message(content),
            Some((Some("abc".to_owned()), "line one\nline two".to_owned()))
        );
        assert_eq!(
            system_message("<SYSTEM_MESSAGE>\nfree text\n</SYSTEM_MESSAGE>"),
            Some((None, "free text".to_owned()))
        );
        assert_eq!(system_message("no envelope"), None);
    }

    #[test]
    fn exit_codes_are_read_from_older_texts() {
        assert_eq!(
            exit_code_in("Command failed with exit code: 2\nout"),
            Some(2)
        );
        assert_eq!(exit_code_in("Command exited with code 0."), Some(0));
        assert_eq!(exit_code_in("no code here"), None);
    }

    #[test]
    fn a_result_loses_its_header() {
        let step = Step {
            index: 1,
            source: None,
            kind: "GENERIC".into(),
            status: None,
            exit_code: None,
            created_at: None,
            model: None,
            content: Some("Created At: a\nCompleted At: b\nbody\nmore".into()),
            thinking: None,
            tool_calls: Vec::new(),
            error: None,
        };
        assert_eq!(result_body(&step), "body\nmore");
    }
}
