//! A window of one Cursor conversation's spool becomes the engine's planner
//! types. Pure: no file, no database, no clock.
//!
//! # Responses
//!
//! One interaction is one prompt's turn, Cursor's *generation*: the prompt,
//! every tool call the agent made for it with its output, the reasoning
//! the hooks exposed and the response, keyed `gen:<generation id>` (Grok's
//! `promptId`, which equals Cursor's `generation_id`). An event belongs to
//! the generation it names; a tool event, which names none, to the turn
//! the spool is in when it arrives (hooks run while the turn waits for
//! them, so the spool keeps the turn's order). Several events about one
//! call (Grok's `PostToolUse`, Cursor's `postToolUse`, `afterShellExecution`
//! and `afterFileEdit`) are one call, by the call's id; two prompt events
//! of one generation are one prompt.
//!
//! A generation closes at its `stop` (or Grok's `Stop`, `StopFailure`,
//! `StopCancelled`, a subagent's `subagentStop`), when the next prompt
//! starts another, when the session ends, or when the run is final. A
//! generation still open stays pending, and the cursor never passes its
//! first event. Events that name no generation and arrive before any prompt
//! (the hooks were installed mid-turn) join the generation the next event
//! names; a turn whose generation the spool never learns is not recorded
//! (it has no key), and is counted.
//!
//! # Texts
//!
//! The response is the turn's assistant text: from the conversation's
//! transcript when it holds the turn (the turn whose tool calls include
//! every call of the generation, by id), and the hooks' response
//! (`afterAgentResponse`, Grok's `Stop.last_assistant_message`, a
//! subagent's summary) after it when the transcript does not end with it.
//! Reasoning is `afterAgentThought`'s text, which only the desktop app sends.
//! The stimulus is the prompt (a subagent's: its `task`), then each call's
//! output as a `tool_result`; a compaction before the turn is a `meta` note.
//!
//! Environment values of credential-named variables are replaced in every
//! text before the seal scrubs it ([`crate::antigravity::redact`]).
use super::event::{Kind, Outcome, Subagent, Tool};
use super::spool::{Entry, SpoolLine, Window};
use super::transcript::Turn;
use crate::antigravity::redact::Redactor;
use crate::claude_code::transcript::{commit_candidates_from_command, worktree_relative};
use crate::db::{RelationEvidence, RelationKind};
use crate::harness::candidate::{
    CaptureCandidate, ChildRef, ConversationRole, Finality, Plan, PlanInput, Reasoning,
    SourcePosition, StimulusPart, TitleHint, TitleRank, ToolCallRecord, ToolProtocol,
};
use crate::harness::cursor::{CursorCodec, JsonlCursor};
use crate::harness::derived_interaction_id;
use crate::harness::drift::{Drift, PlaceholderStyle};
use crate::harness::HarnessId;
use crate::models::{Author, ContextItem, InteractionId, ToolStatus};
use crate::privacy::is_safe_identifier;
use crate::stimulus::{is_valid_name, PartKind};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::HashSet;

/// The key in the cursor's carry naming the last generation recorded, whose
/// interaction is the next one's parent.
pub const LAST_KEY: &str = "last_generation";
/// The tools that run a shell command, by either format's name.
const SHELL_TOOLS: [&str; 5] = [
    "Shell",
    "run_terminal_command",
    "run_terminal_cmd",
    "Bash",
    "bash",
];
/// The tools that start a subagent, by either product's name.
const SPAWN_TOOLS: [&str; 5] = ["spawn_subagent", "Task", "Agent", "CallDynamicTool", "task"];

/// Whether `text` holds `token` as a whole: not inside a longer id.
fn names_token(text: &str, token: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')))
        .any(|word| word == token)
}

/// Arguments that name a file a tool read or changed.
const PATH_ARGS: [&str; 5] = [
    "file_path",
    "path",
    "target_file",
    "absolute_path",
    "filePath",
];

fn style() -> PlaceholderStyle {
    super::DRIFT.placeholders
}

/// The key of the generation `id`: `gen:<id>`.
pub fn generation_key(id: &str) -> String {
    format!("gen:{id}")
}

/// One tool call, merged from every event that reports it.
#[derive(Debug, Clone, Default)]
struct Call {
    tool: Tool,
}

impl Call {
    fn merge(&mut self, other: &Tool) {
        let tool = &mut self.tool;
        if tool.name.is_none() {
            tool.name.clone_from(&other.name);
        }
        if tool.input.is_none() {
            tool.input.clone_from(&other.input);
        }
        if tool.output.is_none() {
            tool.output.clone_from(&other.output);
        }
        if tool.exit_code.is_none() {
            tool.exit_code = other.exit_code;
        }
        if tool.path.is_none() {
            tool.path.clone_from(&other.path);
        }
        tool.failed |= other.failed;
    }

    fn name(&self) -> &str {
        self.tool.name.as_deref().unwrap_or("tool")
    }

    fn failed(&self) -> bool {
        self.tool.failed || self.tool.exit_code.is_some_and(|code| code != 0)
    }

    fn command(&self) -> Option<&str> {
        self.tool
            .input
            .as_ref()
            .and_then(|input| input.get("command"))
            .and_then(Value::as_str)
    }
}

/// One generation met in the window.
#[derive(Debug, Default)]
struct Generation {
    id: Option<String>,
    /// The offset of its first event.
    start: u64,
    at_ms: Option<i64>,
    prompt: Option<String>,
    compacted: Vec<Option<String>>,
    thoughts: Vec<String>,
    responses: Vec<String>,
    last_message: Option<String>,
    calls: Vec<Call>,
    spawns: Vec<Subagent>,
    model: Option<String>,
    unrecorded: Vec<String>,
    /// A subagent's task, from its parent's start event.
    task: Option<String>,
    closed: bool,
}

impl Generation {
    fn new(id: Option<String>, start: u64) -> Self {
        Self {
            id,
            start,
            ..Self::default()
        }
    }

    fn tool(&mut self, tool: &Tool) {
        if let Some(id) = &tool.id {
            if let Some(call) = self
                .calls
                .iter_mut()
                .find(|call| call.tool.id.as_ref() == Some(id))
            {
                call.merge(tool);
                return;
            }
        }
        self.calls.push(Call { tool: tool.clone() });
    }

    fn push_text(texts: &mut Vec<String>, text: &str) {
        if !text.trim().is_empty() && texts.last().map(String::as_str) != Some(text) {
            texts.push(text.to_owned());
        }
    }
}

/// The plan for `window`.
pub fn plan(window: &Window, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
    Planning::new(window, input).run()
}

/// The subagents the generations of `window` started, each with the key of
/// the generation that started it, in order. Only closed generations count.
pub fn spawns(window: &Window, input: &PlanInput<'_>) -> Vec<(String, Subagent)> {
    let mut planning = Planning::new(window, input);
    planning.read();
    planning.close_all_if_final();
    planning
        .generations
        .iter()
        .filter(|generation| generation.closed)
        .filter_map(|generation| {
            let key = generation_key(generation.id.as_deref()?);
            Some(
                generation
                    .spawns
                    .iter()
                    .map(move |spawn| (key.clone(), spawn.clone())),
            )
        })
        .flatten()
        .collect()
}

struct Planning<'a> {
    window: &'a Window,
    input: &'a PlanInput<'a>,
    /// The agent's own id for the conversation.
    agent_id: &'a str,
    drift: Drift,
    generations: Vec<Generation>,
    /// A compaction no generation has taken yet, and where it is.
    compaction: Option<(u64, Option<String>)>,
    /// A subagent's task, from its parent's start event copied into its
    /// spool, for the first generation that starts.
    task: Option<String>,
    /// The task again, for the subagent conversation's title.
    title_task: Option<String>,
    first_prompt: Option<String>,
    redactor: Redactor,
    /// The window holds the session's end: it is over, however recent.
    ended: bool,
}

impl<'a> Planning<'a> {
    fn new(window: &'a Window, input: &'a PlanInput<'a>) -> Self {
        let agent_id = input
            .conversation_id
            .strip_prefix(HarnessId::Cursor.reserved_prefix())
            .unwrap_or(input.conversation_id);
        Self {
            window,
            input,
            agent_id,
            drift: Drift::default(),
            generations: Vec::new(),
            compaction: None,
            task: None,
            title_task: None,
            first_prompt: None,
            redactor: learned(window),
            ended: false,
        }
    }

    fn run(mut self) -> Plan<JsonlCursor> {
        if self.window.transcript_unread {
            self.drift.skip("transcript-unread");
        }
        self.read();
        self.close_all_if_final();
        self.finish()
    }

    fn read(&mut self) {
        for spooled in &self.window.lines {
            match &spooled.entry {
                Entry::Malformed => self.drift.malformed(),
                Entry::Event(line) => {
                    if line.event.conversation != self.agent_id {
                        self.drift.skip("other-conversation");
                        continue;
                    }
                    self.event(line, spooled.offset);
                }
            }
        }
    }

    /// A final run closes every turn still open, unless the session may
    /// still be running ([`Window::live`]): a turn without its stop is left
    /// open then, and its own stop, or a run once the session has gone
    /// quiet, closes it.
    fn close_all_if_final(&mut self) {
        if self.input.finality == Finality::Final && (!self.window.live || self.ended) {
            for generation in &mut self.generations {
                generation.closed = true;
            }
        }
    }

    /// The open generation, if there is one: the last, when it is open.
    fn open(&mut self) -> Option<&mut Generation> {
        self.generations
            .last_mut()
            .filter(|generation| !generation.closed)
    }

    /// The generation `id` names, creating it (open) when the window has
    /// none: an open generation that knows no id yet takes it.
    fn named(&mut self, id: &str, offset: u64) -> &mut Generation {
        if let Some(at) = self
            .generations
            .iter()
            .rposition(|generation| generation.id.as_deref() == Some(id))
        {
            return &mut self.generations[at];
        }
        let adopts = self
            .open()
            .is_some_and(|generation| generation.id.is_none());
        if adopts {
            let generation = self.open().expect("checked above");
            generation.id = Some(id.to_owned());
            return self.generations.last_mut().expect("checked above");
        }
        self.start(Some(id.to_owned()), offset);
        self.generations.last_mut().expect("started above")
    }

    /// The generation an event that may name none belongs to.
    fn target(&mut self, generation: Option<&str>, offset: u64) -> &mut Generation {
        match generation {
            Some(id) => self.named(id, offset),
            None => {
                if self.open().is_none() {
                    self.start(None, offset);
                }
                self.generations.last_mut().expect("open above")
            }
        }
    }

    /// Starts a generation, closing the open one: the conversation moved on.
    fn start(&mut self, id: Option<String>, offset: u64) {
        if let Some(open) = self.open() {
            open.closed = true;
        }
        let mut generation = Generation::new(id, offset);
        if let Some((_, trigger)) = self.compaction.take() {
            generation.compacted.push(trigger);
        }
        generation.task = self.task.take();
        self.generations.push(generation);
    }

    fn event(&mut self, line: &SpoolLine, offset: u64) {
        let event = &line.event;
        let generation = event.generation.as_deref();
        let at_ms = line.at_ms();
        let target = match &event.kind {
            Kind::SessionStart => {
                self.drift.skip(&event.name);
                return;
            }
            Kind::Compacted | Kind::Ignored => {
                self.drift.skip(&event.name);
                return;
            }
            Kind::Compact { trigger } => {
                // Grok gives the compaction a prompt id of its own, which no
                // turn has: the note goes to the next turn.
                if self.compaction.is_none() {
                    self.compaction = Some((offset, trigger.clone()));
                }
                return;
            }
            Kind::SessionEnd => {
                self.ended = true;
                if let Some(open) = self.open() {
                    open.closed = true;
                }
                self.drift.skip(&event.name);
                return;
            }
            Kind::Prompt { text } => {
                let known = generation.and_then(|id| {
                    self.generations
                        .iter()
                        .position(|g| g.id.as_deref() == Some(id))
                });
                let target = match known {
                    Some(at) => &mut self.generations[at],
                    None => {
                        let adopts = generation.is_some()
                            && self
                                .open()
                                .is_some_and(|g| g.id.is_none() && g.prompt.is_none());
                        if adopts {
                            let open = self.open().expect("checked above");
                            open.id = generation.map(str::to_owned);
                        } else {
                            self.start(generation.map(str::to_owned), offset);
                        }
                        self.generations.last_mut().expect("there is one")
                    }
                };
                if target.prompt.is_none() {
                    target.prompt = Some(text.clone());
                }
                target
            }
            Kind::Tool(tool) => {
                let target = self.target(generation, offset);
                target.tool(tool);
                target
            }
            Kind::Thought { text } => {
                let target = self.target(generation, offset);
                Generation::push_text(&mut target.thoughts, text);
                target
            }
            Kind::Response { text } => {
                let target = self.target(generation, offset);
                Generation::push_text(&mut target.responses, text);
                target
            }
            Kind::Stop {
                outcome,
                last_message,
            } => {
                if *outcome == Outcome::Shutdown && generation.is_none() {
                    self.drift.skip("shutdown");
                    return;
                }
                let target = self.target(generation, offset);
                if target.last_message.is_none() {
                    target.last_message.clone_from(last_message);
                }
                target.closed = true;
                target
            }
            // The parent's start event, copied into this subagent's own
            // spool: its task, for its first turn and its title.
            Kind::SubagentStart(subagent) if subagent.child == self.agent_id => {
                if self.input.role == ConversationRole::Subagent && self.title_task.is_none() {
                    self.task.clone_from(&subagent.task);
                    self.title_task.clone_from(&subagent.task);
                }
                return;
            }
            Kind::SubagentStart(subagent) => {
                let target = self.target(generation, offset);
                if !target
                    .spawns
                    .iter()
                    .any(|spawn| spawn.child == subagent.child)
                {
                    target.spawns.push(subagent.clone());
                } else if let Some(spawn) = target
                    .spawns
                    .iter_mut()
                    .find(|spawn| spawn.child == subagent.child)
                {
                    fill_subagent(spawn, subagent);
                }
                target
            }
            Kind::SubagentStop { summary, .. } => {
                let target = self.target(generation, offset);
                if target.last_message.is_none() {
                    target.last_message.clone_from(summary);
                }
                target.closed = true;
                target
            }
            Kind::Other => {
                let name = event.name.clone();
                let placeholder = self.drift.placeholder(style(), &name);
                match self.open() {
                    Some(open) => {
                        open.unrecorded.push(style().name(&name));
                        open.responses.push(placeholder);
                    }
                    None => self.drift.skip("unattached-event"),
                }
                return;
            }
        };
        if target.at_ms.is_none() {
            target.at_ms = Some(at_ms);
        }
        if target.model.is_none() {
            target.model.clone_from(&event.model);
        }
    }

    fn finish(mut self) -> Plan<JsonlCursor> {
        let from = &self.window.from;
        let mut last = last_recorded(from);
        let mut previous = last
            .as_deref()
            .map(|key| derived_interaction_id(HarnessId::Cursor, self.input.conversation_id, key));
        let mut candidates = Vec::new();
        let mut children: Vec<ChildRef> = Vec::new();
        let mut keys = HashSet::new();
        let mut pending = 0;
        let mut rest: Option<u64> = None;
        let turns = self
            .window
            .transcript
            .as_ref()
            .map(|transcript| transcript.turns())
            .unwrap_or_default();
        let generations = std::mem::take(&mut self.generations);
        for generation in &generations {
            if !generation.closed {
                pending += 1;
                rest = Some(rest.map_or(generation.start, |rest| rest.min(generation.start)));
                continue;
            }
            let Some(id) = generation.id.as_deref() else {
                self.drift.skip("no-generation");
                continue;
            };
            let key = generation_key(id);
            if !is_safe_identifier(&key) || !keys.insert(key.clone()) {
                self.drift.skip("duplicate-generation");
                continue;
            }
            if last.as_deref() == Some(key.as_str()) {
                // Recorded already: a late event of the generation the cursor
                // rests after.
                continue;
            }
            let interaction =
                derived_interaction_id(HarnessId::Cursor, self.input.conversation_id, &key);
            match self.candidate(
                generation,
                &key,
                interaction.clone(),
                previous.clone(),
                &turns,
            ) {
                Some(candidate) => {
                    children.extend(self.children_of(generation, &key));
                    candidates.push(candidate);
                    previous = Some(interaction);
                    last = Some(key);
                }
                None => self.drift.skip("empty-generation"),
            }
        }
        // A compaction no turn took yet stays for the next window, unless
        // the run is final.
        if let Some((offset, _)) = self.compaction.take() {
            if self.input.finality == Finality::Final && (!self.window.live || self.ended) {
                self.drift.skip("compaction");
            } else {
                rest = Some(rest.map_or(offset, |rest| rest.min(offset)));
            }
        }
        let resume = with_last(&from.at(rest.unwrap_or(self.window.end)), last.as_deref());
        let title = self
            .title_task
            .take()
            .filter(|_| self.input.role == ConversationRole::Subagent)
            .map(|task| TitleHint {
                text: self.redactor.text(&task),
                rank: TitleRank::Generated,
            });
        Plan {
            candidates,
            pending,
            resume,
            title,
            first_prompt: self.first_prompt.take(),
            children,
            parent: None,
            drift: self.drift,
        }
    }

    /// The subagents `generation` started that its parent's own record
    /// confirms: the start event names this conversation as the parent (or
    /// none), and a call of the generation returned the subagent's id (grok's
    /// `spawn_subagent` result), or the parent's transcript keeps the
    /// subagent's copy ([`Window::confirmed`]).
    fn children_of(&self, generation: &Generation, key: &str) -> Vec<ChildRef> {
        generation
            .spawns
            .iter()
            .filter(|spawn| is_safe_identifier(&spawn.child) && spawn.child != self.agent_id)
            .filter(|spawn| {
                spawn
                    .parent
                    .as_deref()
                    .is_none_or(|parent| parent == self.agent_id)
            })
            .filter(|spawn| {
                self.window.confirmed.contains(&spawn.child)
                    || generation
                        .calls
                        .iter()
                        // The call that started it: the one the event names,
                        // else a spawning tool.
                        .filter(|call| match &spawn.tool_call_id {
                            Some(id) => call.tool.id.as_ref() == Some(id),
                            None => SPAWN_TOOLS.contains(&call.name()),
                        })
                        .any(|call| {
                            call.tool
                                .output
                                .as_deref()
                                .is_some_and(|output| names_token(output, &spawn.child))
                        })
            })
            .map(|spawn| ChildRef {
                agent_id: spawn.child.clone(),
                kind: RelationKind::Subagent,
                spawn_key: Some(key.to_owned()),
                spawn_call_id: spawn
                    .tool_call_id
                    .clone()
                    .filter(|id| is_safe_identifier(id)),
                evidence: RelationEvidence::ParentRecord,
            })
            .collect()
    }

    fn candidate(
        &mut self,
        generation: &Generation,
        key: &str,
        id: InteractionId,
        parent: Option<InteractionId>,
        turns: &[Turn],
    ) -> Option<CaptureCandidate> {
        let redactor = &self.redactor;
        let mut stimulus = Vec::new();
        for trigger in &generation.compacted {
            stimulus.push(StimulusPart::meta(match trigger {
                Some(trigger) => format!(
                    "[the conversation was compacted here ({}); Cursor's hooks carry no summary]",
                    style().name(trigger)
                ),
                None => "[the conversation was compacted here; Cursor's hooks carry no summary]"
                    .to_owned(),
            }));
        }
        if let Some(prompt) = generation.prompt.as_ref().or(generation.task.as_ref()) {
            let prompt = redactor.text(prompt);
            if self.input.role == ConversationRole::Subagent {
                stimulus.push(StimulusPart::task(prompt));
            } else {
                if self.first_prompt.is_none() {
                    self.first_prompt = Some(prompt.clone());
                }
                stimulus.push(StimulusPart::prompt(prompt));
            }
        }
        let mut tools = Vec::new();
        let mut paths: Vec<String> = Vec::new();
        let mut commits: Vec<String> = Vec::new();
        for call in &generation.calls {
            let name = redactor.text(call.name());
            if let Some(output) = &call.tool.output {
                let shown = is_valid_name(&name).then_some(name.as_str());
                stimulus.push(StimulusPart::tool_result(
                    shown,
                    call.failed(),
                    redactor.text(output),
                ));
            }
            let arguments = call
                .tool
                .input
                .clone()
                .map(|input| canonical(&redactor.json(input)))
                .unwrap_or_else(|| "{}".to_owned());
            tools.push(ToolCallRecord {
                protocol: protocol(&name),
                name,
                arguments,
                status: if call.failed() {
                    ToolStatus::Failure
                } else {
                    ToolStatus::Success
                },
                call_id: None,
                within: None,
            });
            if let Some(Value::Object(input)) = &call.tool.input {
                let lower = call.name().to_ascii_lowercase();
                if ["read", "write", "edit", "delete", "replace"]
                    .iter()
                    .any(|verb| lower.contains(verb))
                {
                    paths.extend(
                        PATH_ARGS
                            .iter()
                            .filter_map(|key| input.get(*key).and_then(Value::as_str))
                            .map(str::to_owned),
                    );
                }
            }
            paths.extend(call.tool.path.iter().cloned());
            if SHELL_TOOLS.contains(&call.name()) {
                if let (Some(command), Some(output)) = (call.command(), &call.tool.output) {
                    for commit in commit_candidates_from_command(command, output) {
                        if !commits.contains(&commit) {
                            commits.push(commit);
                        }
                    }
                }
            }
        }
        // The turn in the transcript that made every call of this one.
        let ids: Vec<&str> = generation
            .calls
            .iter()
            .filter_map(|call| call.tool.id.as_deref())
            .collect();
        let turn = (!ids.is_empty() && ids.len() == generation.calls.len())
            .then(|| {
                turns
                    .iter()
                    .find(|turn| ids.iter().all(|id| turn.tool_ids.iter().any(|t| t == id)))
            })
            .flatten();
        let mut texts: Vec<String> = Vec::new();
        let mut unrecorded = generation.unrecorded.clone();
        if let Some(turn) = turn {
            for text in &turn.texts {
                Generation::push_text(&mut texts, &redactor.text(text));
            }
            for kind in &turn.unrecorded {
                let placeholder = self.drift.placeholder(style(), kind);
                unrecorded.push(style().name(kind));
                texts.push(placeholder);
            }
        }
        let hooks = if generation.responses.is_empty() {
            generation.last_message.iter().cloned().collect()
        } else {
            generation.responses.clone()
        };
        for text in hooks {
            let text = redactor.text(&text);
            if texts.last().map(|last| last.trim()) != Some(text.trim()) {
                Generation::push_text(&mut texts, &text);
            }
        }
        let response = (!texts.is_empty()).then(|| texts.join("\n\n"));
        let reasoning = (!generation.thoughts.is_empty()).then(|| {
            Reasoning::exposed(
                generation
                    .thoughts
                    .iter()
                    .map(|text| redactor.text(text))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            )
        });
        if stimulus.is_empty() && response.is_none() && reasoning.is_none() && tools.is_empty() {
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
        let author = if stimulus
            .iter()
            .any(|part| matches!(part.kind, PartKind::Prompt | PartKind::Task))
        {
            Author::Human
        } else {
            Author::System
        };
        let timestamp = generation
            .at_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
        Some(CaptureCandidate {
            key: key.to_owned(),
            id,
            parent,
            timestamp,
            author,
            stimulus,
            model_name: generation
                .model
                .as_deref()
                .map(|model| redactor.text(model)),
            reasoning,
            response,
            tools,
            context,
            commit_candidates: commits,
            unrecorded,
            start: SourcePosition::Spool(generation.start),
        })
    }
}

fn fill_subagent(spawn: &mut Subagent, other: &Subagent) {
    if spawn.parent.is_none() {
        spawn.parent.clone_from(&other.parent);
    }
    if spawn.subagent_type.is_none() {
        spawn.subagent_type.clone_from(&other.subagent_type);
    }
    if spawn.task.is_none() {
        spawn.task.clone_from(&other.task);
    }
    if spawn.tool_call_id.is_none() {
        spawn.tool_call_id.clone_from(&other.tool_call_id);
    }
    if spawn.git_branch.is_none() {
        spawn.git_branch.clone_from(&other.git_branch);
    }
}

/// An MCP tool: Cursor names one `MCP:<tool>`, Grok `<server>__<tool>`.
fn protocol(name: &str) -> ToolProtocol {
    if name.starts_with("MCP:") || name.starts_with("mcp__") || name.contains("__") {
        ToolProtocol::Mcp
    } else {
        ToolProtocol::Native
    }
}

/// The generation the cursor says was recorded last.
pub fn last_recorded(cursor: &JsonlCursor) -> Option<String> {
    match cursor.carry().extra {
        Some(Value::Object(extra)) => extra
            .get(LAST_KEY)
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

/// `cursor`, naming `last` as the generation recorded last.
fn with_last(cursor: &JsonlCursor, last: Option<&str>) -> JsonlCursor {
    let Some(last) = last else {
        return cursor.clone();
    };
    let mut carry = cursor.carry();
    let mut extra = match carry.extra.take() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    extra.insert(LAST_KEY.to_owned(), Value::String(last.to_owned()));
    carry.extra = Some(Value::Object(extra));
    cursor.clone().with_carry(carry)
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

/// What the window teaches the redactor: every credential value its events
/// and transcript name, and the values the reader added.
fn learned(window: &Window) -> Redactor {
    let mut redactor = Redactor::default();
    for value in &window.withheld {
        redactor.learn_value(value);
    }
    for spooled in &window.lines {
        let Entry::Event(line) = &spooled.entry else {
            continue;
        };
        match &line.event.kind {
            Kind::Prompt { text } | Kind::Thought { text } | Kind::Response { text } => {
                redactor.learn_text(text)
            }
            Kind::Tool(tool) => {
                if let Some(input) = &tool.input {
                    redactor.learn_json(input);
                }
                if let Some(output) = &tool.output {
                    redactor.learn_text(output);
                }
            }
            Kind::Stop {
                last_message: Some(text),
                ..
            }
            | Kind::SubagentStop {
                summary: Some(text),
                ..
            } => redactor.learn_text(text),
            _ => {}
        }
    }
    if let Some(transcript) = &window.transcript {
        for turn in transcript.turns() {
            for text in &turn.texts {
                redactor.learn_text(text);
            }
        }
    }
    redactor
}
