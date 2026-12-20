//! A window of one OpenCode session, as the reader read it, becomes the
//! engine's planner types. Pure: no file, no database, no clock.
//!
//! # Responses
//!
//! One interaction is one closed assistant message, one model step: its
//! text, its reasoning and its tool calls with their results. A step is
//! closed once OpenCode set `time.completed`, which it also does on abort
//! and error; a tool call still `pending` or `running` under a closed step
//! was interrupted and is recorded as failed. A final read of the session
//! whose own idle started the run also closes a step that a later assistant
//! step follows: OpenCode moved on from it. A step followed only by a queued
//! prompt stays open. The key is
//! `msg:<message id>`, the same under both layouts.
//!
//! # Stimulus
//!
//! * The first step of a turn: the person's message (1.x: the user message
//!   the step's `parentID` names; 2.x: the messages since the previous
//!   step). Its text is a `prompt`, or a `task` in a child session, which no
//!   person types into; OpenCode's own text (1.x `synthetic` parts, 2.x
//!   `synthetic` messages), mentioned agents, subagent commands and
//!   attachments (by MIME type only, never their data) are `meta`.
//! * A later step: the previous step's tool results.
//! * A compaction's summary (1.x: the `summary: true` step that follows a
//!   compaction request; 2.x: a completed `compaction` message) is the
//!   `compaction_summary` of the response after it, and no response itself.
//!
//! 2.x `system` and `skill` messages are context OpenCode gives the model
//! (reminders, skill instructions): counted, never recorded.
//!
//! # Inherited history
//!
//! A fork copies its source's messages with their creation times, so a
//! message created before its session was is not the session's own: it is
//! skipped. A pending revert ends the window before what it hides (see
//! [`super::store`]).
use super::cursor::MessageCursor;
use super::model::{Assistant, Body, Message, Part, Session, Tool, ToolState, User};
use super::store::MessageWindow;
use crate::claude_code::transcript::{commit_candidates_from_command, worktree_relative};
use crate::codex::planner::{without_opaque, without_tokens};
use crate::db::{RelationEvidence, RelationKind};
use crate::harness::candidate::{
    CaptureCandidate, ChildRef, ConversationRole, Finality, Plan, PlanInput, Reasoning,
    ReasoningKind, SourcePosition, StimulusPart, TitleHint, TitleRank, ToolCallRecord,
    ToolProtocol,
};
use crate::harness::cursor::CursorCodec;
use crate::harness::derived_interaction_id;
use crate::harness::drift::Drift;
use crate::models::{Author, ContextItem, InteractionId, ToolStatus};
use crate::privacy::is_safe_identifier;
use crate::stimulus::{is_valid_name, PartKind};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::{HashMap, HashSet};

/// The first line OpenCode 2.x puts before a subagent's task.
const SUBAGENT_PREAMBLE: &str = "You are a subagent spawned by another session.";
/// The titles OpenCode gives a session before it generates one.
const DEFAULT_TITLE_PREFIXES: [&str; 2] = ["New session - ", "Child session - "];
/// Tools whose `filePath` argument is a file the step read or changed.
const FILE_TOOLS: [&str; 5] = ["read", "edit", "write", "multiedit", "patch"];

fn placeholders() -> crate::harness::drift::PlaceholderStyle {
    super::DRIFT.placeholders
}

/// The plan for `window`, read from `from`. `went_idle`: this session's own
/// idle started the run, so a final read may close a step that a later
/// assistant step follows (OpenCode moved on from it); a step followed only
/// by a queued prompt, or in any other session of the run, stays open.
pub fn plan(
    window: &MessageWindow,
    from: &MessageCursor,
    input: &PlanInput<'_>,
    went_idle: bool,
) -> Plan<MessageCursor> {
    Planning::new(window, from, input, went_idle).run()
}

struct Planning<'a> {
    window: &'a MessageWindow,
    from: &'a MessageCursor,
    input: &'a PlanInput<'a>,
    went_idle: bool,
    drift: Drift,
    /// Each user message's stimulus parts and placeholders, as first met.
    users: HashMap<&'a str, (Vec<StimulusPart>, Vec<String>)>,
}

/// What is carried from one message of the window to the next.
#[derive(Default)]
struct Carried<'a> {
    /// The previous step that is a response, closed.
    previous: Option<(&'a Message, &'a Assistant)>,
    /// The messages on the person's side since the previous step (2.x).
    between: Vec<StimulusPart>,
    summaries: Vec<String>,
    /// Placeholders of unfamiliar messages and parts since the previous
    /// step, the person's messages' included.
    unrecorded: Vec<String>,
    /// Of those, the ones not in a person's message.
    elsewhere: Vec<String>,
}

impl<'a> Planning<'a> {
    fn new(
        window: &'a MessageWindow,
        from: &'a MessageCursor,
        input: &'a PlanInput<'a>,
        went_idle: bool,
    ) -> Self {
        Self {
            window,
            from,
            input,
            went_idle,
            drift: Drift::default(),
            users: HashMap::new(),
        }
    }

    fn session(&self) -> &'a Session {
        &self.window.session
    }

    /// Whether `message` is the cursor's message or before it: context only.
    fn before_cursor(&self, message: &Message) -> bool {
        self.from
            .place()
            .is_some_and(|place| (message.time_created, message.id.as_str()) <= place)
    }

    fn run(mut self) -> Plan<MessageCursor> {
        let mut plan = Plan {
            candidates: Vec::new(),
            pending: 0,
            resume: self.from.clone(),
            title: title_hint(self.session()),
            first_prompt: None,
            children: Vec::new(),
            parent: None,
            drift: Drift::default(),
        };
        let mut carried = Carried::default();
        let mut keys = HashSet::new();
        let messages = &self.window.messages;
        for (index, message) in messages.iter().enumerate() {
            let copied = matches!(
                (message.seq, self.session().inherited_through_seq),
                (Some(seq), Some(through)) if seq <= through
            );
            if copied || message.time_created < self.session().time_created {
                self.drift.skip("inherited");
                continue;
            }
            let context = self.before_cursor(message);
            match &message.body {
                Body::User(user) => {
                    if !context
                        && plan.first_prompt.is_none()
                        && self.input.role == ConversationRole::Root
                    {
                        plan.first_prompt = user
                            .texts
                            .iter()
                            .find(|text| !text.synthetic && !text.text.trim().is_empty())
                            .map(|text| text.text.clone());
                    }
                    let mut unrecorded = Vec::new();
                    let parts = self.user_stimulus(user, &mut unrecorded);
                    carried.between.extend(parts.iter().cloned());
                    carried.unrecorded.extend(unrecorded.iter().cloned());
                    self.users.insert(&message.id, (parts, unrecorded));
                }
                Body::Synthetic(text) => {
                    if !text.trim().is_empty() {
                        carried.between.push(StimulusPart::meta(text.clone()));
                    }
                }
                Body::Compaction(Some(summary)) => carried.summaries.push(summary.clone()),
                Body::Compaction(None) => self.drift.skip("compaction"),
                Body::Shell { command } => carried
                    .between
                    .push(StimulusPart::meta(format!("[shell] {command}"))),
                Body::HarnessContext(kind) | Body::Bookkeeping(kind) => self.drift.skip(kind),
                Body::Idle => self.drift.skip("idle"),
                Body::Unknown(kind) => {
                    let placeholder = self.drift.placeholder(placeholders(), kind);
                    carried.unrecorded.push(placeholders().name(kind));
                    carried.elsewhere.push(placeholders().name(kind));
                    carried.between.push(StimulusPart::meta(placeholder));
                }
                Body::Unreadable(kind) => {
                    self.drift.placeholder(placeholders(), kind);
                    carried.unrecorded.push(placeholders().name(kind));
                    carried.elsewhere.push(placeholders().name(kind));
                }
                Body::Assistant(step) => {
                    let superseded = messages[index + 1..]
                        .iter()
                        .any(|later| matches!(later.body, Body::Assistant(_)));
                    let closed = step.completed.is_some()
                        || (self.input.finality == Finality::Final && self.went_idle && superseded);
                    if !closed {
                        if context {
                            continue;
                        }
                        plan.pending = messages[index..]
                            .iter()
                            .filter(|later| {
                                matches!(&later.body, Body::Assistant(step) if step.completed.is_none())
                            })
                            .count();
                        break;
                    }
                    if step.summary {
                        let text = texts(step);
                        if let Some(text) = text {
                            carried.summaries.push(text);
                        }
                        continue;
                    }
                    if !context {
                        if let Some(candidate) =
                            self.candidate(message, step, &carried, &mut keys, &mut plan.children)
                        {
                            plan.candidates.push(candidate);
                        }
                        plan.resume =
                            MessageCursor::after(message.time_created, &message.id, message.seq)
                                .with_carry(self.from.carry());
                    }
                    carried = Carried {
                        previous: Some((message, step)),
                        ..Carried::default()
                    };
                }
            }
        }
        plan.drift = self.drift;
        plan
    }

    /// What the person's (or the delegating agent's) message says.
    fn user_stimulus(&mut self, user: &User, unrecorded: &mut Vec<String>) -> Vec<StimulusPart> {
        let mut parts = Vec::new();
        for text in &user.texts {
            if text.text.trim().is_empty() {
                continue;
            }
            parts.push(if text.synthetic {
                StimulusPart::meta(text.text.clone())
            } else if self.input.role == ConversationRole::Subagent {
                StimulusPart::task(without_preamble(&text.text))
            } else {
                StimulusPart::prompt(text.text.clone())
            });
        }
        for agent in &user.agents {
            parts.push(StimulusPart::meta(format!("@{agent}")));
        }
        for (agent, description) in &user.subtasks {
            parts.push(StimulusPart::meta(format!(
                "[subtask @{agent}] {description}"
            )));
        }
        for mime in &user.files {
            parts.push(StimulusPart::meta(format!("[file: {mime}]")));
        }
        for kind in &user.unknown {
            parts.push(StimulusPart::meta(
                self.drift.placeholder(placeholders(), kind),
            ));
            unrecorded.push(placeholders().name(kind));
        }
        parts
    }

    fn stimulus(
        &self,
        step: &Assistant,
        carried: &Carried<'_>,
    ) -> (Vec<StimulusPart>, Vec<String>) {
        let mut parts: Vec<StimulusPart> = carried
            .summaries
            .iter()
            .map(|summary| StimulusPart::compaction_summary(summary.clone()))
            .collect();
        let mut unrecorded = carried.elsewhere.clone();
        let previous_results = |parts: &mut Vec<StimulusPart>| {
            if let Some((_, previous)) = carried.previous {
                parts.extend(tool_results(previous));
            }
        };
        match &step.parent_id {
            // 1.x: the turn is the user message the step answers.
            Some(parent) => {
                let first_step = carried
                    .previous
                    .is_none_or(|(_, previous)| previous.parent_id.as_ref() != Some(parent));
                if first_step {
                    if let Some((user, placeholders)) = self.users.get(parent.as_str()) {
                        parts.extend(user.iter().cloned());
                        unrecorded.extend(placeholders.iter().cloned());
                    }
                } else {
                    previous_results(&mut parts);
                }
            }
            // 2.x: what came since the previous step.
            None => {
                previous_results(&mut parts);
                parts.extend(carried.between.iter().cloned());
                unrecorded = carried.unrecorded.clone();
            }
        }
        (parts, unrecorded)
    }

    fn candidate(
        &mut self,
        message: &Message,
        step: &Assistant,
        carried: &Carried<'_>,
        keys: &mut HashSet<String>,
        children: &mut Vec<ChildRef>,
    ) -> Option<CaptureCandidate> {
        let key = format!("msg:{}", message.id);
        if !is_safe_identifier(&key) || !keys.insert(key.clone()) {
            self.drift.skip("unsafe-message-id");
            return None;
        }
        let (stimulus, mut unrecorded) = self.stimulus(step, carried);
        let reasoning_texts: Vec<&str> = step
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Reasoning { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let summary = step
            .parts
            .iter()
            .any(|part| matches!(part, Part::Reasoning { summary: true, .. }));
        let reasoning = (!reasoning_texts.is_empty()).then(|| Reasoning {
            text: reasoning_texts.join("\n\n"),
            kind: if summary {
                ReasoningKind::ProviderSummary
            } else {
                ReasoningKind::Exposed
            },
        });
        let response = texts(step);
        let id = derived_interaction_id(self.input.harness, self.input.conversation_id, &key);
        let mut tools = Vec::new();
        let mut paths = Vec::new();
        let mut commits = Vec::new();
        for part in &step.parts {
            match part {
                Part::Tool(tool) => {
                    tools.push(tool_record(tool));
                    paths.extend(tool_paths(tool));
                    if tool.name == "bash" {
                        if let (Some(command), Some(output)) = (
                            tool.input.get("command").and_then(|c| c.as_str()),
                            tool.output.as_deref(),
                        ) {
                            for commit in commit_candidates_from_command(command, output) {
                                if !commits.contains(&commit) {
                                    commits.push(commit);
                                }
                            }
                        }
                    }
                    if let Some(child) = &tool.child_session {
                        if is_safe_identifier(child)
                            && !children.iter().any(|c| &c.agent_id == child)
                        {
                            children.push(ChildRef {
                                agent_id: child.clone(),
                                kind: RelationKind::Subagent,
                                spawn_key: Some(key.clone()),
                                spawn_call_id: tool
                                    .call_id
                                    .clone()
                                    .filter(|id| is_safe_identifier(id)),
                                evidence: RelationEvidence::ParentRecord,
                            });
                        }
                    }
                }
                Part::Patch(files) => paths.extend(files.iter().cloned()),
                Part::Unknown(kind) => {
                    self.drift.placeholder(placeholders(), kind);
                    unrecorded.push(placeholders().name(kind));
                }
                Part::Unreadable(kind) => {
                    self.drift.placeholder(placeholders(), kind);
                    unrecorded.push(placeholders().name(kind));
                }
                Part::Bookkeeping(kind) => self.drift.skip(kind),
                Part::Text(_) | Part::Reasoning { .. } => {}
            }
        }
        if response.is_none() && reasoning.is_none() && tools.is_empty() && unrecorded.is_empty() {
            self.drift.skip("empty-step");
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
        Some(CaptureCandidate {
            key,
            parent: carried
                .previous
                .map(|(previous, _)| self.response_id(previous)),
            id,
            timestamp: millis(message.time_created),
            author,
            stimulus,
            model_name: step.model.clone(),
            reasoning,
            response,
            tools,
            context,
            commit_candidates: commits,
            unrecorded,
            start: match message.seq {
                Some(seq) => SourcePosition::Seq(seq),
                None => SourcePosition::Row {
                    time_ms: message.time_created,
                    id: message.id.clone(),
                },
            },
        })
    }

    fn response_id(&self, message: &Message) -> InteractionId {
        derived_interaction_id(
            self.input.harness,
            self.input.conversation_id,
            &format!("msg:{}", message.id),
        )
    }
}

/// The step's text, its non-empty parts joined.
fn texts(step: &Assistant) -> Option<String> {
    let texts: Vec<&str> = step
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// The results of `step`'s finished tool calls, as the next step's stimulus.
fn tool_results(step: &Assistant) -> Vec<StimulusPart> {
    step.parts
        .iter()
        .filter_map(|part| match part {
            Part::Tool(tool) => {
                let name = is_valid_name(&tool.name).then_some(tool.name.as_str());
                match tool.state {
                    ToolState::Completed => Some(StimulusPart::tool_result(
                        name,
                        false,
                        without_tokens(tool.output.as_deref().unwrap_or_default()).into_owned(),
                    )),
                    ToolState::Error => Some(StimulusPart::tool_result(
                        name,
                        true,
                        without_tokens(tool.output.as_deref().unwrap_or_default()).into_owned(),
                    )),
                    ToolState::Pending | ToolState::Running => None,
                }
            }
            _ => None,
        })
        .collect()
}

fn tool_record(tool: &Tool) -> ToolCallRecord {
    ToolCallRecord {
        protocol: ToolProtocol::Native,
        name: tool.name.clone(),
        // Encrypted and opaque values are not recorded (the shared rule).
        arguments: serde_json::to_string(&without_opaque(tool.input.clone()))
            .unwrap_or_else(|_| "{}".to_owned()),
        status: match tool.state {
            ToolState::Completed => ToolStatus::Success,
            // Failed, or interrupted under a closed step.
            ToolState::Error | ToolState::Pending | ToolState::Running => ToolStatus::Failure,
        },
        call_id: tool.call_id.clone(),
        within: None,
    }
}

/// The files a tool call read or changed, as OpenCode spells them.
fn tool_paths(tool: &Tool) -> Vec<String> {
    let mut paths = tool.files.clone();
    if FILE_TOOLS.contains(&tool.name.as_str()) {
        if let Some(path) = tool.input.get("filePath").and_then(|path| path.as_str()) {
            paths.push(path.to_owned());
        }
    }
    paths
}

/// The task a 2.x subagent was given, without OpenCode's opening line.
fn without_preamble(text: &str) -> String {
    match text.strip_prefix(SUBAGENT_PREAMBLE) {
        Some(rest) => rest.trim_start_matches(['\r', '\n']).to_owned(),
        None => text.to_owned(),
    }
}

/// The session's title, unless it is one OpenCode gives before it has one.
fn title_hint(session: &Session) -> Option<TitleHint> {
    let title = session.title.as_deref()?.trim();
    if title.is_empty()
        || DEFAULT_TITLE_PREFIXES
            .iter()
            .any(|prefix| title.starts_with(prefix))
    {
        return None;
    }
    Some(TitleHint {
        text: title.to_owned(),
        rank: TitleRank::Generated,
    })
}

fn millis(time: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(time)
        .single()
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_default())
}
