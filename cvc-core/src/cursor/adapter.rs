//! Cursor (Grok Build) on the harness registry: what is particular to
//! Cursor, and nothing else. The consent check, the lock, scrub-then-bound,
//! the cursor rules and the commit rescue are the shared ones
//! ([`crate::harness::engine`]).
//!
//! * **Trigger.** Every hook CVC installs runs `cvc ingest cursor --hook`.
//!   Both products wait for their hooks, so a hook does almost nothing: it
//!   keeps the event in the conversation's spool ([`super::spool`]),
//!   scrubbed and bounded, prints `{}` and returns; after a turn's stop it
//!   also starts the ingest as a detached process
//!   ([`HookCaller::detached_payload`]). At a session's end the hook ingests
//!   itself, within a few seconds: the grok CLI ends the processes its hooks
//!   started when it exits.
//! * **Where a session started.** The first of the payload's
//!   `workspace_roots` (Cursor's format) or its `workspaceRoot` (Grok's);
//!   the payload's `cwd` picks the worktree.
//! * **The record.** The conversation's spool, read from a [`JsonlCursor`],
//!   with the conversation's transcript beside it where the payload names
//!   one the locator accepts ([`super::home`]).
//! * **Conversations** are `cursor:<conversation_id>`.
use super::event::{self, EventError};
use super::home::{CursorHome, Owner, TrustedTranscript};
use super::hooks::{self, Kind};
use super::spool::{self, SpoolError, SpoolLine, Window, SPOOL_VERSION};
use super::transcript::{Transcript, TranscriptError};
use crate::antigravity::redact::{self, Redactor};
use crate::codex::reader::open_regular;
use crate::db::DbError;
use crate::harness::adapter::{
    json_type, CallerVerdict, HarnessStatus, HookCaller, HookEnv, HookEvent, HookRequest,
    InstallAction, InstallContext, InstallOutcome, InstallScope, Installer, Located,
    OutputContract, PayloadError, Planner, Read, ReadContext, RecordSource, Sniff, StartLocation,
    UninstallOutcome,
};
use crate::harness::candidate::{ConversationRole, Finality, Plan, PlanInput};
use crate::harness::cursor::JsonlCursor;
use crate::harness::drift::DriftRule;
use crate::harness::fields::{capture_text, captured_arguments, CapturedText};
use crate::harness::place::{place, plain_directory, Place};
use crate::harness::HarnessId;
use crate::privacy::is_safe_identifier;
use crate::repository::RepositoryLayout;
use serde_json::{Map, Value};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a run may take. The hook starts it detached and neither
/// product waits for it, so this is CVC's own bound.
const HOOK_BUDGET: Duration = Duration::from_secs(20);
/// How long the run at a session's end may take: it runs in the hook
/// itself, which the product waits for before it exits.
const END_BUDGET: Duration = Duration::from_secs(4);
/// What follows a `consent-required` message for Cursor.
pub const STOP_HINT: &str = "(or stop the hooks: `cvc harness uninstall cursor`)";
/// The most of a spool one read holds.
const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;
/// The most of a transcript read beside a spool.
const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
/// The time a run keeps for reading a transcript: with less left before its
/// deadline, the read leaves the window for a later run.
const TRANSCRIPT_RESERVE: Duration = Duration::from_secs(1);
/// How recent a session's last event must be for it to count as still
/// running: an operator's run then leaves its open turn open.
pub const LIVE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// The key the payload of a detached ingest carries: the hook kept the
/// event already, and the run only ingests.
const INGEST_KEY: &str = "cvc_ingest";
/// The events after which a hook starts an ingest: those that can close a
/// turn.
const INGEST_EVENTS: [&str; 8] = [
    "stop",
    "Stop",
    "StopFailure",
    "StopCancelled",
    "subagentStop",
    "SubagentStop",
    "sessionEnd",
    "SessionEnd",
];
/// The events of a session's end: the run is final.
const END_EVENTS: [&str; 2] = ["sessionEnd", "SessionEnd"];

/// Why a Cursor conversation could not be read. No message quotes the
/// record.
#[derive(Debug, thiserror::Error)]
pub enum CursorIngestError {
    #[error(transparent)]
    Spool(#[from] SpoolError),
    #[error(transparent)]
    Event(#[from] EventError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Payload(#[from] PayloadError),
    #[error("{0} is not one of Cursor's agent transcripts")]
    NotATranscript(PathBuf),
    #[error("a Cursor conversation id is not one cvc can record")]
    InvalidConversation,
    #[error("--session does not name the conversation whose transcript this is")]
    SessionMismatch,
    #[error("no hook event of Cursor conversation {0} is waiting in this repository's spool: cvc records Cursor's sessions from its hooks (`cvc harness install cursor`), and what it recorded already is not read again")]
    NoSpool(String),
    #[error("this command must run in a repository where `cvc init` ran")]
    NoRepository,
}

/// The Cursor adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct Adapter;

/// A conversation's spool, and its transcript where one was found.
#[derive(Debug)]
pub struct Source {
    cvc_dir: PathBuf,
    /// The agent's own id.
    conversation: String,
    transcript: Option<TrustedTranscript>,
    /// The transcript as this run parsed it: `Some(None)` when it could not
    /// be read.
    parsed: Option<Option<Transcript>>,
}

impl Source {
    pub fn spool(&self) -> PathBuf {
        spool::path(&self.cvc_dir, &self.conversation)
    }
}

#[cfg(test)]
thread_local! {
    /// The home this crate's unit tests point the adapter at.
    pub(crate) static TEST_HOME: std::cell::RefCell<Option<CursorHome>> =
        const { std::cell::RefCell::new(None) };
}

fn home() -> CursorHome {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return home;
    }
    CursorHome::from_process_env()
}

fn conversation(id: &str) -> Result<String, CursorIngestError> {
    HarnessId::Cursor
        .conversation_id(id)
        .map_err(|_| CursorIngestError::InvalidConversation)
}

/// The agent's own id of a Cursor conversation id, or `id` itself.
fn agent_id(id: &str) -> &str {
    id.strip_prefix(HarnessId::Cursor.reserved_prefix())
        .unwrap_or(id)
}

/// The layout of the repository this process runs in, if it is in one.
fn current_layout() -> Option<RepositoryLayout> {
    RepositoryLayout::discover(&std::env::current_dir().ok()?).ok()
}

fn located(
    cvc_dir: &Path,
    agent: &str,
    transcript: Option<TrustedTranscript>,
) -> Result<Located<Source>, CursorIngestError> {
    if !is_safe_identifier(agent) {
        return Err(CursorIngestError::InvalidConversation);
    }
    let conversation_id = conversation(agent)?;
    Ok(Located {
        family_root: conversation_id.clone(),
        conversation_id,
        role: ConversationRole::Root,
        source: Source {
            cvc_dir: cvc_dir.to_path_buf(),
            conversation: agent.to_owned(),
            transcript: transcript.filter(|transcript| {
                transcript.conversation == agent && transcript.owner == Owner::Conversation
            }),
            parsed: None,
        },
        title_seed: None,
    })
}

/// Whether `payload` is a subagent's own event: Grok marks a child's
/// events with its type; Cursor's `subagentStop` names the subagent as the
/// conversation.
fn is_subagents(payload: &Map<String, Value>, session: Option<&str>) -> bool {
    let grok_child = payload.contains_key("agent_type")
        && payload.get("hook_event_name").and_then(Value::as_str) != Some("SubagentStart");
    let cursor_child = payload.get("hook_event_name").and_then(Value::as_str)
        == Some("subagentStop")
        && payload.get("subagent_id").and_then(Value::as_str) == session;
    grok_child || cursor_child
}

impl HookCaller for Adapter {
    const PAYLOAD_KEYS: &'static [&'static str] = event::PAYLOAD_KEYS;

    /// A payload in Cursor's or Grok's format is Cursor's; one with
    /// Antigravity's own keys is Antigravity's.
    fn classify(&self, payload: &Map<String, Value>, _env: &dyn HookEnv) -> CallerVerdict {
        if payload.contains_key(INGEST_KEY) || event::format_of(payload).is_some() {
            return CallerVerdict::Ours { foreign_env: None };
        }
        if payload.contains_key("conversationId") || payload.contains_key("workspacePaths") {
            return CallerVerdict::Foreign(Some(HarnessId::Antigravity));
        }
        CallerVerdict::Ours { foreign_env: None }
    }

    fn request(&self, payload: Map<String, Value>) -> Result<HookRequest, PayloadError> {
        let malformed = |key: &str, what: &str, value: &Value| PayloadError::Malformed {
            harness: "Cursor",
            detail: format!("`{key}` is {}, not {what}", json_type(value)),
        };
        let text = |key: &str| -> Result<Option<String>, PayloadError> {
            match payload.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone()).filter(|text| !text.is_empty())),
                Some(other) => Err(malformed(key, "a string", other)),
            }
        };
        let event = text("hook_event_name")?;
        let session = match text("conversation_id")? {
            Some(id) => Some(id),
            None => match text("session_id")? {
                Some(id) => Some(id),
                None => text("sessionId")?,
            },
        };
        let record = text("transcript_path")?;
        let cwd = text("cwd")?;
        let mut roots: Vec<PathBuf> = match payload.get("workspace_roots") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(paths)) => paths
                .iter()
                .map(|path| match path {
                    Value::String(path) => Ok(PathBuf::from(path)),
                    other => Err(malformed("workspace_roots", "an array of strings", other)),
                })
                .collect::<Result<_, _>>()?,
            Some(other) => return Err(malformed("workspace_roots", "an array", other)),
        };
        if roots.is_empty() {
            roots.extend(text("workspaceRoot")?.map(PathBuf::from));
        }
        let subagent = is_subagents(&payload, session.as_deref())
            .then(|| session.clone())
            .flatten();
        // Grok's format sends the hook's working directory; Cursor's names
        // only the workspace roots.
        let cwd = cwd.map(PathBuf::from).or_else(|| roots.first().cloned());
        Ok(HookRequest {
            event,
            session,
            record: record.map(PathBuf::from),
            cwd,
            subagent,
            roots,
            extra: Map::new(),
        })
    }

    fn check_complete(&self, request: &HookRequest) -> Result<(), PayloadError> {
        if request.event.is_none() {
            return Err(PayloadError::Missing("hook_event_name"));
        }
        if request.session.is_none() {
            return Err(PayloadError::Missing("session_id"));
        }
        Ok(())
    }

    /// The first workspace root the payload names; with none, the one the
    /// hook's environment names (`GROK_WORKSPACE_ROOT`, `CURSOR_PROJECT_DIR`).
    fn start(&self, request: &HookRequest, env: &dyn HookEnv) -> StartLocation {
        let named = request.roots.first().cloned().or_else(|| {
            ["GROK_WORKSPACE_ROOT", "CURSOR_PROJECT_DIR"]
                .iter()
                .find_map(|name| env.var_os(name).filter(|value| !value.is_empty()))
                .map(PathBuf::from)
        });
        match named {
            Some(root) => match root.to_str().and_then(plain_directory) {
                Some(root) => StartLocation::Directory(root.to_path_buf()),
                None => StartLocation::NotNameable,
            },
            None => StartLocation::Unknown,
        }
    }

    /// Every event is kept: it is the record.
    fn wants(&self, _request: &HookRequest) -> bool {
        true
    }

    /// Only a session's end is final: a turn closes at its own stop, and a
    /// run started by a stop must not close the next turn, whose events may
    /// already be arriving.
    fn finality(&self, event: Option<&str>) -> Finality {
        match event {
            Some(event) if END_EVENTS.contains(&event) => Finality::Final,
            _ => Finality::Incremental,
        }
    }

    fn budget(&self, event: Option<&str>) -> Duration {
        match event {
            Some(event) if END_EVENTS.contains(&event) => END_BUDGET,
            _ => HOOK_BUDGET,
        }
    }

    /// `{}` on every event: no decision of CVC's. In the CLI a Cursor-format
    /// entry that prints anything but JSON denies the call, and `PostToolUse`
    /// output is read, so nothing else is ever printed.
    fn contract(&self, _event: Option<&str>) -> OutputContract {
        OutputContract::EmptyObject
    }

    fn stop_hint(&self) -> &'static str {
        STOP_HINT
    }

    /// Both products wait for their hooks: the hook keeps the event and, for
    /// an event that can close a turn, starts the ingest detached, from this
    /// payload, which names the conversation, its transcript and where it
    /// started, and nothing it said.
    ///
    /// Not at a session's end: the grok CLI ends every process its hooks
    /// started when it exits, which a headless run (`grok -p`) does right
    /// after its `SessionEnd` hook, so that hook keeps the event and ingests
    /// in its own process, within [`END_BUDGET`].
    fn detached_payload(&self, request: &HookRequest) -> Option<Map<String, Value>> {
        if request.extra.contains_key(INGEST_KEY)
            || request
                .event
                .as_deref()
                .is_some_and(|event| END_EVENTS.contains(&event))
        {
            return None;
        }
        let string = |value: Option<String>| value.map(Value::String);
        let path = |path: &Option<PathBuf>| {
            path.as_ref()
                .map(|path| Value::String(path.to_string_lossy().into_owned()))
        };
        let mut payload = Map::new();
        payload.insert(INGEST_KEY.to_owned(), Value::Bool(true));
        payload.insert("cursor_version".to_owned(), Value::String("cvc".to_owned()));
        for (key, value) in [
            ("hook_event_name", string(request.event.clone())),
            ("conversation_id", string(request.session.clone())),
            ("transcript_path", path(&request.record)),
            ("cwd", path(&request.cwd)),
        ] {
            if let Some(value) = value {
                payload.insert(key.to_owned(), value);
            }
        }
        payload.insert(
            "workspace_roots".to_owned(),
            Value::Array(
                request
                    .roots
                    .iter()
                    .map(|root| Value::String(root.to_string_lossy().into_owned()))
                    .collect(),
            ),
        );
        Some(payload)
    }

    /// A hook ingests after a stop or a session's end. A subagent's own
    /// events are kept and left to its parent's ingest (#200).
    fn ingests(&self, request: &HookRequest) -> bool {
        if request.extra.contains_key(INGEST_KEY) {
            return true;
        }
        request.subagent.is_none()
            && request
                .event
                .as_deref()
                .is_some_and(|event| INGEST_EVENTS.contains(&event))
    }
}

/// `event` as the spool keeps it: every credential value it names replaced,
/// then every text scrubbed with `policy` and bounded, and the arguments
/// scrubbed and bounded as a capture's are.
fn sealed(event: event::Event, policy: &crate::privacy::PreparedPolicy) -> event::Event {
    let mut redactor = Redactor::default();
    for value in redact::environment_values() {
        redactor.learn_value(&value);
    }
    for text in event.texts() {
        redactor.learn_text(text);
    }
    if let event::Kind::Tool(event::Tool {
        input: Some(input), ..
    }) = &event.kind
    {
        redactor.learn_json(input);
    }
    let mut budget = usize::MAX;
    event.map_texts(
        |text| match capture_text(redactor.text(&text), policy) {
            CapturedText::Kept(text) | CapturedText::Withheld(text) => text,
        },
        |input| {
            let arguments =
                captured_arguments(redactor.json(input).to_string(), &mut budget, policy);
            serde_json::from_str(&arguments).unwrap_or(Value::Null)
        },
    )
}

impl RecordSource for Adapter {
    const ID: HarnessId = HarnessId::Cursor;
    const RECORDS_EVENTS: bool = true;
    type Source = Source;
    type Cursor = JsonlCursor;
    type Window = Window;
    type Error = CursorIngestError;

    fn locate_hook(
        &self,
        request: &HookRequest,
        layout: &RepositoryLayout,
    ) -> Result<Located<Source>, CursorIngestError> {
        let session = request
            .session
            .as_deref()
            .ok_or(PayloadError::Missing("session_id"))?;
        let cvc_dir = layout.cvc_dir();
        // A subagent's events ingest the session at the top of its family;
        // a subagent whose parent is not known yet is recorded as a
        // subagent, never as a session of its own.
        match root_of(&cvc_dir, session) {
            Some(root) if root != session => located(&cvc_dir, &root, home().find(&root)),
            Some(_) => {
                let transcript = request
                    .record
                    .as_deref()
                    .and_then(|path| home().trusted(path).ok());
                located(&cvc_dir, session, transcript)
            }
            None => {
                let mut child = located(&cvc_dir, session, None)?;
                child.role = ConversationRole::Subagent;
                Ok(child)
            }
        }
    }

    fn locate_file(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<Located<Source>, CursorIngestError> {
        let layout = current_layout().ok_or(CursorIngestError::NoRepository)?;
        let transcript = home()
            .trusted(path)
            .ok()
            .filter(|transcript| transcript.owner == Owner::Conversation)
            .ok_or_else(|| CursorIngestError::NotATranscript(path.to_path_buf()))?;
        if let Some(id) = id {
            if agent_id(id) != transcript.conversation {
                return Err(CursorIngestError::SessionMismatch);
            }
        }
        let agent = transcript.conversation.clone();
        if !spool::path(&layout.cvc_dir(), &agent).is_file() {
            return Err(CursorIngestError::NoSpool(agent));
        }
        located(&layout.cvc_dir(), &agent, Some(transcript))
    }

    fn locate_session(
        &self,
        id: &str,
        layout: &RepositoryLayout,
    ) -> Result<Located<Source>, CursorIngestError> {
        let agent = agent_id(id);
        if !is_safe_identifier(agent) {
            return Err(CursorIngestError::InvalidConversation);
        }
        if !spool::path(&layout.cvc_dir(), agent).is_file() {
            return Err(CursorIngestError::NoSpool(agent.to_owned()));
        }
        located(&layout.cvc_dir(), agent, home().find(agent))
    }

    /// Every spool of this repository whose session started in this
    /// worktree.
    fn scan(&self, layout: &RepositoryLayout) -> Result<Vec<Located<Source>>, CursorIngestError> {
        let home = home();
        spool::conversations(&layout.cvc_dir())
            .into_iter()
            .filter(|spooled| !spooled.subagent)
            .filter(|spooled| {
                spooled
                    .root
                    .as_deref()
                    .is_some_and(|root| place(Path::new(root), layout) == Place::Here)
            })
            .filter_map(|spooled| {
                is_safe_identifier(&spooled.conversation).then(|| {
                    let transcript = home.find(&spooled.conversation);
                    located(&layout.cvc_dir(), &spooled.conversation, transcript)
                })
            })
            .collect()
    }

    fn scan_notes(&self, layout: &RepositoryLayout) -> Result<Vec<String>, CursorIngestError> {
        let elsewhere = spool::conversations(&layout.cvc_dir())
            .into_iter()
            .filter(|spooled| !spooled.subagent)
            .filter(|spooled| {
                spooled
                    .root
                    .as_deref()
                    .is_some_and(|root| place(Path::new(root), layout) == Place::OtherWorktree)
            })
            .count();
        Ok(match elsewhere {
            0 => Vec::new(),
            1 => vec!["1 Cursor session waiting in the spool belongs to another worktree of this repository; run `cvc ingest cursor --scan` there".to_owned()],
            n => vec![format!("{n} Cursor sessions waiting in the spool belong to another worktree of this repository; run `cvc ingest cursor --scan` there")],
        })
    }

    /// The spool is CVC's own; the transcript was accepted by its place.
    fn sniff(&self, _source: &Source) -> Sniff {
        Sniff::Ours
    }

    /// Keeps the event, scrubbed and bounded, in its conversation's spool.
    fn record_event(
        &self,
        request: &HookRequest,
        event: &HookEvent<'_>,
    ) -> Result<(), CursorIngestError> {
        if request.extra.contains_key(INGEST_KEY) {
            return Ok(());
        }
        let read = event::read(&request.extra)?;
        if !is_safe_identifier(&read.conversation) {
            return Err(CursorIngestError::InvalidConversation);
        }
        let line = SpoolLine {
            v: SPOOL_VERSION,
            received_ms: chrono::Utc::now().timestamp_millis(),
            root: request
                .roots
                .first()
                .and_then(|root| root.to_str())
                .map(str::to_owned),
            subagent: request.subagent.is_some(),
            event: sealed(read, event.policy),
        };
        spool::append(&event.layout.cvc_dir(), &line)?;
        // A subagent's start is copied into the subagent's own spool: its
        // task, for its first turn (the desktop app sends a subagent no
        // prompt event), and the mark that the spool is a subagent's.
        if let event::Kind::SubagentStart(subagent) = &line.event.kind {
            if is_safe_identifier(&subagent.child) && subagent.child != line.event.conversation {
                let mut copy = line.clone();
                copy.subagent = true;
                copy.event.conversation = subagent.child.clone();
                copy.event.generation = None;
                copy.event.model = None;
                let parent = line.event.conversation.clone();
                if let event::Kind::SubagentStart(copied) = &mut copy.event.kind {
                    copied.parent.get_or_insert_with(|| parent.clone());
                }
                spool::append(&event.layout.cvc_dir(), &copy)?;
                spool::mark_subagent(&event.layout.cvc_dir(), &subagent.child, Some(&parent))?;
            }
        }
        // A subagent's own event marks its spool, its parent not known yet.
        if line.subagent {
            spool::mark_subagent(&event.layout.cvc_dir(), &line.event.conversation, None)?;
        }
        Ok(())
    }

    /// The root and its recorded subagents.
    fn family(
        &self,
        root: &Located<Source>,
        store: &crate::db::CvcStore,
    ) -> Result<crate::harness::adapter::FamilyRead<Source>, CursorIngestError> {
        let family = crate::harness::family::Family::from_relations(
            store,
            HarnessId::Cursor,
            &root.family_root,
        )?;
        let home = home();
        let members = family
            .members()
            .filter_map(|member| {
                let agent = member.strip_prefix(HarnessId::Cursor.reserved_prefix())?;
                if !is_safe_identifier(agent) {
                    return None;
                }
                // A direct subagent's copy of its transcript is kept beside
                // its parent's.
                let transcript = root
                    .source
                    .transcript
                    .as_ref()
                    .and_then(|parent| home.subagent(parent, agent));
                Some(Located {
                    conversation_id: member.to_owned(),
                    family_root: root.family_root.clone(),
                    role: ConversationRole::Subagent,
                    source: Source {
                        cvc_dir: root.source.cvc_dir.clone(),
                        conversation: agent.to_owned(),
                        transcript,
                        parsed: None,
                    },
                    title_seed: None,
                })
            })
            .collect();
        Ok(crate::harness::adapter::FamilyRead {
            family,
            members,
            unread: false,
        })
    }

    /// Every spool the run read is compacted against the cursor its batches
    /// committed: what is recorded leaves the spool now, rather than when a
    /// later event (which may never come) reads it, and a spool left with
    /// nothing is deleted.
    fn settle(
        &self,
        root: &Located<Source>,
        members: &[Located<Source>],
        store: &crate::db::CvcStore,
        run: &crate::harness::adapter::SettleRun,
    ) -> Result<(), CursorIngestError> {
        let past_deadline = || {
            run.deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        };
        for located in std::iter::once(root).chain(members) {
            // Never past the run's deadline: the next run compacts.
            if past_deadline() {
                return Ok(());
            }
            match compact_recorded(
                store,
                &located.source.cvc_dir,
                &located.conversation_id,
                run.deadline,
            ) {
                Err(CursorIngestError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock && run.deadline.is_some() =>
                {
                    return Ok(())
                }
                other => other?,
            }
        }
        // Once the root is finished (a final run that read the whole family
        // without a failure left its spool empty), the spools of its
        // subagents that no relation confirms are removed: nothing will
        // record them. A confirmed subagent keeps its spool whether or not
        // this run read it; its mark goes once its spool is gone.
        let cvc_dir = &root.source.cvc_dir;
        if run.finality != Finality::Final
            || !run.complete
            || past_deadline()
            || root.source.spool().exists()
        {
            return Ok(());
        }
        let confirmed: Vec<String> = crate::harness::family::Family::from_relations(
            store,
            HarnessId::Cursor,
            &root.family_root,
        )?
        .members()
        .filter_map(|member| {
            member
                .strip_prefix(HarnessId::Cursor.reserved_prefix())
                .map(str::to_owned)
        })
        .collect();
        let mut family: Vec<String> = std::iter::once(root.source.conversation.clone())
            .chain(confirmed.iter().cloned())
            .collect();
        let marks = spool::marks(cvc_dir);
        let mut removed: Vec<String> = Vec::new();
        loop {
            let mut grew = false;
            for (child, parent) in &marks {
                let in_family = parent
                    .as_deref()
                    .is_some_and(|parent| family.iter().any(|agent| agent == parent));
                if !in_family || removed.contains(child) {
                    continue;
                }
                if confirmed.contains(child) {
                    if !spool::path(cvc_dir, child).exists() {
                        spool::remove_mark(cvc_dir, child)?;
                    }
                    continue;
                }
                spool::remove(cvc_dir, child)?;
                removed.push(child.clone());
                family.push(child.clone());
                grew = true;
            }
            if !grew {
                break;
            }
        }
        Ok(())
    }

    fn initial_cursor(&self, located: &Located<Source>) -> JsonlCursor {
        JsonlCursor::start(located.source.spool().to_string_lossy())
    }

    fn read(
        &self,
        source: &mut Source,
        from: &JsonlCursor,
        context: &ReadContext<'_>,
    ) -> Result<Read<Window, JsonlCursor>, CursorIngestError> {
        let opened = spool::open_for_read(
            &source.cvc_dir,
            &source.conversation,
            from,
            context.deadline,
        )?;
        let trusted = opened.trusted;
        let start = if context.rescan {
            0
        } else {
            trusted.byte_offset
        };
        let (bytes, limited) = match opened.file {
            Some(mut file) => {
                spool::read_lines(&mut file, start, context.limit.bytes, MAX_READ_BYTES)?
            }
            None => (Vec::new(), false),
        };
        let window_from = if context.rescan {
            trusted.at(0)
        } else {
            trusted.clone()
        };
        let mut window = Window::parse(&bytes, start, &window_from)?;
        window.withheld = redact::environment_values();
        if !window.lines.is_empty() {
            if source.transcript.is_some() && source.parsed.is_none() {
                // Too little time left to read the transcript: nothing is
                // planned without it, and a later run reads it all.
                let short = context.deadline.is_some_and(|deadline| {
                    deadline.saturating_duration_since(Instant::now()) < TRANSCRIPT_RESERVE
                });
                if short {
                    let mut empty = Window::parse(&[], trusted.byte_offset, &trusted)?;
                    empty.withheld = window.withheld;
                    return Ok(Read {
                        window: empty,
                        trusted,
                        replaced: opened.replaced,
                        record_len: Some(opened.len),
                        limited: true,
                        window_bytes: Some(0),
                        own_history_start: None,
                    });
                }
                // Read and parsed once a run, whatever its batches.
                source.parsed = Some(
                    source
                        .transcript
                        .as_ref()
                        .and_then(|transcript| read_transcript(transcript).ok()),
                );
            }
            match &source.parsed {
                Some(Some(transcript)) => window.transcript = Some(transcript.clone()),
                Some(None) => window.transcript_unread = true,
                None => {}
            }
            if let Some(parent) = &source.transcript {
                let home = home();
                window.confirmed = started(&window, &source.conversation)
                    .into_iter()
                    .filter(|child| home.keeps_subagent(parent, child))
                    .collect();
            }
            // A session with an event in the last few minutes may still be
            // running: an operator's final run leaves its open turn open.
            let now = chrono::Utc::now().timestamp_millis();
            window.live = window.lines.iter().any(|line| match &line.entry {
                spool::Entry::Event(event) => {
                    now.saturating_sub(event.received_ms) < LIVE_WINDOW.as_millis() as i64
                }
                spool::Entry::Malformed => false,
            });
        }
        let window_bytes = bytes.len() as u64;
        Ok(Read {
            window,
            trusted,
            replaced: opened.replaced,
            record_len: Some(opened.len),
            limited,
            window_bytes: Some(window_bytes),
            own_history_start: None,
        })
    }
}

/// The subagents the events of `window` say `conversation` started.
fn started(window: &Window, conversation: &str) -> Vec<String> {
    let mut children: Vec<String> = Vec::new();
    for spooled in &window.lines {
        if let spool::Entry::Event(line) = &spooled.entry {
            if let event::Kind::SubagentStart(subagent) = &line.event.kind {
                if line.event.conversation == conversation
                    && subagent.child != conversation
                    && !children.contains(&subagent.child)
                {
                    children.push(subagent.child.clone());
                }
            }
        }
    }
    children
}

/// The session at the top of `agent`'s family, by the subagent marks:
/// `agent` itself when it is no subagent, `None` when a parent on the way
/// is not known (or the chain is too deep, or loops).
fn root_of(cvc_dir: &Path, agent: &str) -> Option<String> {
    let mut current = agent.to_owned();
    for _ in 0..=crate::db::MAX_RELATION_DEPTH {
        match spool::subagent_mark(cvc_dir, &current) {
            None => return Some(current),
            Some(None) => return None,
            Some(Some(parent)) => current = parent,
        }
    }
    None
}

/// Removes from the spool of `conversation_id` what its committed cursor
/// says is recorded, deleting a spool left with nothing.
fn compact_recorded(
    store: &crate::db::CvcStore,
    cvc_dir: &Path,
    conversation_id: &str,
    deadline: Option<Instant>,
) -> Result<(), CursorIngestError> {
    let agent = agent_id(conversation_id);
    if !is_safe_identifier(agent) {
        return Ok(());
    }
    if let Some(Ok(committed)) = store
        .harness_cursor(HarnessId::Cursor, conversation_id)?
        .as_ref()
        .map(<JsonlCursor as crate::harness::cursor::CursorCodec>::decode_stored)
    {
        spool::open_for_read(cvc_dir, agent, &committed, deadline)?;
    }
    Ok(())
}

/// After `cvc delete-local` of an interaction of `conversation_id`: what the
/// conversation's spool still holds of recorded turns (everything before its
/// committed cursor) is removed. What is not recorded yet, the open turn of
/// a session still running included, stays to the normal flow.
pub fn purge_after_delete(
    store: &crate::db::CvcStore,
    layout: &RepositoryLayout,
    conversation_id: &str,
) -> Result<(), CursorIngestError> {
    let agent = agent_id(conversation_id);
    if HarnessId::from_conversation_id(conversation_id) != Some(HarnessId::Cursor)
        || !is_safe_identifier(agent)
    {
        return Ok(());
    }
    compact_recorded(store, &layout.cvc_dir(), conversation_id, None)
}

/// The transcript at `transcript`, read whole (bounded) and parsed. It only
/// adds the turns' own text, so one that cannot be read is left out.
fn read_transcript(transcript: &TrustedTranscript) -> Result<Transcript, CursorIngestError> {
    let trusted = home()
        .trusted(&transcript.path)
        .ok()
        .filter(|found| found == transcript)
        .ok_or_else(|| CursorIngestError::NotATranscript(transcript.path.clone()))?;
    let mut file = open_regular(&trusted.path)
        .map_err(|_| CursorIngestError::NotATranscript(trusted.path.clone()))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_TRANSCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(CursorIngestError::NotATranscript(trusted.path));
    }
    // A partial last line is left for a later read.
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    Transcript::parse(&bytes[..end], 0).map_err(|error: TranscriptError| {
        CursorIngestError::Io(std::io::Error::other(error.to_string()))
    })
}

impl Planner for Adapter {
    const DRIFT: DriftRule = super::DRIFT;
    const DEFAULT_TITLE: &'static str = super::DEFAULT_TITLE;

    fn plan(&self, window: &Window, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
        super::plan(window, input)
    }
}

// ---- the hooks' installation ----------------------------------------------------------

/// What a project install also needs.
pub const PROJECT_TRUST_NOTE: &str = "The grok CLI runs a project's hooks only in a folder you trust (`/hooks-trust`), and Cursor's desktop app only in a workspace you trust; cvc never marks either trusted.";
/// What a project install says of the worktrees created after it.
pub const NEW_WORKTREES_NOTE: &str = "Worktrees created from now on (git worktree add) get these hooks too, from Git's post-checkout hook, while capture is acknowledged for Cursor. `cvc harness uninstall cursor` stops this.";
/// What a project uninstall leaves in the repository's `info/exclude`.
pub const UNINSTALL_EXCLUDE_NOTE: &str = "The /.cursor/hooks.json and /.grok/hooks/cvc.json lines stay in the repository's info/exclude, so a file left with your own hooks stays out of Git as before; remove those lines yourself if you want Git to see the files.";
/// What the status says of the desktop app.
pub const DESKTOP_UNVERIFIED_NOTE: &str = "Cursor's desktop app is captured from the hook payloads Cursor documents; cvc has not yet been checked against a desktop session.";

fn action_words(action: hooks::Action) -> &'static str {
    match action {
        hooks::Action::Created => "installed",
        hooks::Action::Updated => "updated",
        hooks::Action::AlreadyPresent => "already present",
    }
}

fn combined(actions: &[hooks::Action]) -> hooks::Action {
    if actions.contains(&hooks::Action::Updated) {
        hooks::Action::Updated
    } else if actions.contains(&hooks::Action::Created) {
        hooks::Action::Created
    } else {
        hooks::Action::AlreadyPresent
    }
}

fn this_checkout(layout: &RepositoryLayout) -> Option<PathBuf> {
    let root = layout.worktree_root().ok()?;
    Some(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

/// Whether `path` resolves inside one of the products' own directories
/// (`~/.cursor`, the CLI's home), where they keep, among others, the
/// worktrees of their parallel agents: CVC writes nothing there.
pub fn in_agent_dirs(path: &Path) -> bool {
    let Ok(path) = fs::canonicalize(path) else {
        return false;
    };
    let home = home();
    [home.grok, home.cursor]
        .into_iter()
        .flatten()
        .filter_map(|dir| fs::canonicalize(dir).ok())
        .any(|dir| path.starts_with(dir))
}

/// The checkouts of the repository a project install writes, without those
/// inside the products' own directories.
pub fn project_roots(layout: &RepositoryLayout) -> anyhow::Result<Vec<PathBuf>> {
    Ok(crate::codex::hooks::checkout_roots(layout)?
        .into_iter()
        .filter(|root| !in_agent_dirs(root))
        .collect())
}

/// The commands CVC's hooks may hold: those of `installing`, of the binary
/// this repository's record names, and of this process's own binary.
pub fn known_commands(layout: Option<&RepositoryLayout>, installing: Option<&Path>) -> Vec<String> {
    let recorded = layout.and_then(|layout| {
        crate::harness::record::read_record(layout, HarnessId::Cursor)
            .ok()
            .flatten()
    });
    hooks::known_commands(
        installing
            .map(Path::to_path_buf)
            .into_iter()
            .chain(recorded)
            .chain(std::env::current_exe().ok()),
    )
}

/// The user's files that exist a place for: the desktop app's when
/// `~/.cursor` exists, the CLI's when its home does.
fn user_files() -> Vec<hooks::HooksFile> {
    let home = home();
    let mut files = Vec::new();
    if let Some(cursor) = home.cursor.clone().filter(|dir| dir.is_dir()) {
        files.push(hooks::user_file(Kind::Desktop, &cursor, Path::new("")));
    }
    if let (Some(grok), Some(hooks_dir)) = (home.grok.clone(), home.grok_hooks_dir()) {
        if grok.is_dir() {
            files.push(hooks::user_file(Kind::Cli, Path::new(""), &hooks_dir));
        }
    }
    files
}

impl Installer for Adapter {
    fn scopes(&self) -> &'static [InstallScope] {
        &[InstallScope::Project, InstallScope::User]
    }

    fn install(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
        binary: &Path,
    ) -> anyhow::Result<InstallOutcome> {
        let command = hooks::hook_command(binary)?;
        let known = known_commands(Some(context.layout), Some(binary));
        let mut warnings = Vec::new();
        let mut notes = Vec::new();
        let (location, action) = match scope {
            InstallScope::Project => {
                let roots = project_roots(context.layout)?;
                let here = this_checkout(context.layout);
                let skipped = hooks::prepare_project(context.layout, &roots)?;
                let mut actions = Vec::new();
                let mut location = None;
                for (n, (root, skips)) in roots.iter().zip(skipped).enumerate() {
                    let main = here.as_ref() == Some(root);
                    for (kind, skip) in Kind::ALL.into_iter().zip(skips) {
                        let file = hooks::checkout_file(root, kind);
                        let outcome = match skip {
                            Some(reason) => Err(anyhow::anyhow!(
                                "{reason}; the file would hold a machine-specific path a commit could carry"
                            )),
                            None => hooks::install(&file, &command, &known),
                        };
                        match outcome {
                            Ok(action) => {
                                if location.is_some() {
                                    let place = if n > 0 { "the linked worktree's " } else { "" };
                                    notes.push(format!(
                                        "{} in {place}{}",
                                        action_words(action),
                                        file.path.display()
                                    ));
                                }
                                location.get_or_insert_with(|| file.path.clone());
                                actions.push(action);
                            }
                            Err(error) => {
                                let warning = format!(
                                    "skipped {} in {}: {error:#}; sessions of {} started there are not captured",
                                    kind.relative_path(),
                                    root.display(),
                                    kind.product()
                                );
                                if main {
                                    warnings.insert(0, warning);
                                } else {
                                    warnings.push(warning);
                                }
                            }
                        }
                    }
                }
                let Some(location) = location else {
                    anyhow::bail!(
                        "nothing installed: no checkout of this repository could take CVC's Cursor hooks; fix what the warnings say, or use `--scope user`\n{}",
                        warnings.join("\n")
                    );
                };
                notes.push(PROJECT_TRUST_NOTE.to_owned());
                match crate::harness::record::write_record(context.layout, HarnessId::Cursor, binary)
                {
                    Ok(()) => match crate::hooks::install_post_checkout(context.layout) {
                        Ok(outcome)
                            if outcome.action == crate::hooks::HookAction::SkippedNotShell =>
                        {
                            warnings.push(format!(
                                "{} is not a shell script, so worktrees created from now on do not get these hooks; run `cvc harness install cursor` again after creating one",
                                outcome.hook_path.display()
                            ))
                        }
                        Ok(_) => notes.push(NEW_WORKTREES_NOTE.to_owned()),
                        Err(error) => warnings.push(format!(
                            "could not install the post-checkout Git hook, so worktrees created from now on do not get these hooks: {error:#}"
                        )),
                    },
                    Err(error) => warnings.push(format!(
                        "could not record this install for new worktrees: {error:#}"
                    )),
                }
                (location, combined(&actions))
            }
            InstallScope::User => {
                let files = user_files();
                if files.is_empty() {
                    anyhow::bail!(
                        "neither ~/.cursor nor the grok CLI's home exists; run Cursor or grok once first"
                    );
                }
                let mut actions = Vec::new();
                let mut location = None;
                for file in files {
                    match hooks::install(&file, &command, &known) {
                        Ok(action) => {
                            if location.is_some() {
                                notes.push(format!(
                                    "{} in {}",
                                    action_words(action),
                                    file.path.display()
                                ));
                            }
                            location.get_or_insert_with(|| file.path.clone());
                            actions.push(action);
                        }
                        Err(error) => warnings.push(format!(
                            "skipped {}: {error:#}; sessions of {} are not captured",
                            file.path.display(),
                            file.kind.product()
                        )),
                    }
                }
                let Some(location) = location else {
                    anyhow::bail!("nothing installed:\n{}", warnings.join("\n"));
                };
                (location, combined(&actions))
            }
            InstallScope::Checkout => {
                anyhow::bail!("Cursor's hooks are installed for the project or for the user")
            }
        };
        notes.push(DESKTOP_UNVERIFIED_NOTE.to_owned());
        Ok(InstallOutcome {
            scope,
            location,
            action: match action {
                hooks::Action::Created => InstallAction::Created,
                hooks::Action::Updated => InstallAction::Updated,
                hooks::Action::AlreadyPresent => InstallAction::AlreadyPresent,
            },
            warnings,
            notes,
        })
    }

    fn uninstall_without_repository(
        &self,
        scope: InstallScope,
    ) -> Option<anyhow::Result<UninstallOutcome>> {
        (scope == InstallScope::User).then(|| {
            let known = known_commands(current_layout().as_ref(), None);
            let mut removed = 0;
            let mut deleted_file = false;
            let mut notes = Vec::new();
            let mut location = None;
            for file in user_files() {
                let (was, deleted) = hooks::uninstall(&file, &known)?;
                if was {
                    removed += 1;
                    deleted_file |= deleted;
                    notes.push(format!("removed CVC's hooks from {}", file.path.display()));
                }
                location.get_or_insert(file.path);
            }
            Ok(UninstallOutcome {
                scope,
                location: location.unwrap_or_default(),
                removed,
                deleted_file,
                notes,
            })
        })
    }

    fn uninstall(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
    ) -> anyhow::Result<UninstallOutcome> {
        if scope != InstallScope::Project {
            if let Some(outcome) = self.uninstall_without_repository(scope) {
                return outcome;
            }
            anyhow::bail!("Cursor's hooks are installed for the project or for the user");
        }
        let known = known_commands(Some(context.layout), None);
        let roots = project_roots(context.layout)?;
        if roots.is_empty() {
            anyhow::bail!(
                "no checkout of this repository is outside Cursor's and grok's own directories"
            );
        }
        let mut notes = Vec::new();
        let mut removed = 0;
        let mut deleted_file = false;
        let mut any = false;
        for (n, root) in roots.iter().enumerate() {
            for kind in Kind::ALL {
                let file = hooks::checkout_file(root, kind);
                let (was, deleted) = hooks::uninstall(&file, &known)?;
                if deleted {
                    hooks::remove_empty_dirs(root, kind);
                }
                any |= was;
                if n == 0 {
                    removed += usize::from(was);
                    deleted_file |= deleted;
                } else if was {
                    notes.push(format!(
                        "removed CVC's hooks from the linked worktree's {}",
                        file.path.display()
                    ));
                }
            }
        }
        if crate::harness::record::clear_record(context.layout, HarnessId::Cursor)? {
            notes.push("New worktrees will no longer get the Cursor hooks.".to_owned());
            any = true;
        }
        if any {
            notes.push(UNINSTALL_EXCLUDE_NOTE.to_owned());
        }
        Ok(UninstallOutcome {
            scope,
            location: hooks::checkout_file(&roots[0], Kind::Desktop).path,
            removed,
            deleted_file,
            notes,
        })
    }

    /// The project scope counts as installed only when every checkout an
    /// install writes holds both files; each checkout is reported.
    fn status(&self, context: &InstallContext<'_>) -> anyhow::Result<HarnessStatus> {
        let known = known_commands(Some(context.layout), None);
        let mut status = HarnessStatus::default();
        match project_roots(context.layout) {
            Ok(roots) => {
                let here = this_checkout(context.layout);
                let mut any = false;
                let mut missing = false;
                let mut lines = Vec::new();
                for root in roots {
                    let this = if here.as_ref() == Some(&root) {
                        " (this checkout)"
                    } else {
                        ""
                    };
                    for kind in Kind::ALL {
                        let file = hooks::checkout_file(&root, kind);
                        if hooks::installed(&file, &known) {
                            any = true;
                            lines.push((
                                false,
                                format!("project hooks installed in {}{this}", file.path.display()),
                            ));
                            continue;
                        }
                        match crate::claude_code::settings::git_ignores(&root, kind.relative_path())
                        {
                            Some(true) => {
                                missing = true;
                                lines.push((
                                    true,
                                    format!(
                                        "no CVC hooks in {}{this}; run `cvc harness install cursor` to add them",
                                        file.path.display()
                                    ),
                                ));
                            }
                            _ => lines.push((
                                false,
                                format!(
                                    "skipped {}{this}: Git does not say it ignores {}, so CVC writes no hooks there",
                                    root.display(),
                                    kind.relative_path()
                                ),
                            )),
                        }
                    }
                }
                if any {
                    if !missing {
                        status.installed.push(InstallScope::Project);
                    }
                    for (problem, line) in lines {
                        if problem {
                            status.problems.push(line);
                        } else {
                            status.notes.push(line);
                        }
                    }
                }
            }
            Err(error) => status.problems.push(error.to_string()),
        }
        if user_files()
            .iter()
            .any(|file| hooks::installed(file, &known))
        {
            status.installed.push(InstallScope::User);
        }
        let cvc_dir = context.layout.cvc_dir();
        let (spools, bytes, stale) = spool::usage(&cvc_dir);
        if spools > 0 {
            let subagents = spool::conversations(&cvc_dir)
                .iter()
                .filter(|spooled| spooled.subagent)
                .count();
            status.notes.push(format!(
                "{spools} Cursor spool(s), {subagents} of them subagents', hold {bytes} bytes of hook events not recorded yet in this repository's CVC directory; `cvc ingest cursor --scan` records the turns that have ended (a turn of a session with an event in the last 10 minutes is left open)"
            ));
        }
        let orphaned = spool::marks(&cvc_dir)
            .iter()
            .filter(|(child, parent)| parent.is_none() && spool::path(&cvc_dir, child).exists())
            .count();
        if orphaned > 0 {
            status.problems.push(format!(
                "{orphaned} subagent spool(s) name no session that started them, so nothing records them; they hold hook events of subagents whose parent's start event never arrived"
            ));
        }
        if stale > 0 {
            status.problems.push(format!(
                "{stale} file(s) left by an interrupted spool compaction are in {}; the next ingest of their session removes them",
                spool::dir(&cvc_dir).display()
            ));
        }
        if !status.installed.is_empty() {
            status.notes.push(
                "the grok CLI and Cursor's desktop app run a project's hooks only in a folder you trust; cvc cannot see whether you have"
                    .to_owned(),
            );
            status.notes.push(DESKTOP_UNVERIFIED_NOTE.to_owned());
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests;
