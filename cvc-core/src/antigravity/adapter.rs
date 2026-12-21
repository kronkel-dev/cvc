//! Antigravity on the harness registry: what is particular to Antigravity,
//! and nothing else. The consent check, the lock, scrub-then-bound, the
//! cursor rules and the commit rescue are the shared ones
//! ([`crate::harness::engine`]).
//!
//! * **Trigger.** Antigravity's `Stop` hook runs `cvc ingest antigravity
//!   --hook`. Antigravity runs hooks synchronously and waits for each, so
//!   the hook does almost nothing: it validates the payload, starts the
//!   ingest as a detached process with an allow-listed copy of the payload
//!   ([`HookCaller::detached_payload`]), prints Antigravity's contract and
//!   exits. A `Stop` with `fullyIdle: true` is final; one while a subagent
//!   or a background command still runs is not.
//! * **Where a session started.** The first of the payload's
//!   `workspacePaths`; the payload's `cwd` picks the worktree.
//! * **The record.** `transcript_full.jsonl` (or `transcript.jsonl`) of the
//!   conversation, read through [`super::home`]'s allow-list, from a
//!   [`JsonlCursor`].
//! * **Conversations** are `antigravity:<conversationId>`.
use super::home::{AntigravityHome, TrustedTranscript};
use super::hooks;
use super::planner::response_key;
use super::transcript::{
    recorded_response, AntigravityError, Entry, TranscriptWindow, RECORDED_KEY,
};
use crate::codex::reader::{open_regular, ReadError};
use crate::db::{CvcStore, DbError};
use crate::db::{RelationEvidence, RelationKind, MAX_RELATION_DEPTH};
use crate::harness::adapter::FamilyRead;
use crate::harness::adapter::{
    json_type, CallerVerdict, HarnessStatus, HookCaller, HookEnv, HookRequest, InstallAction,
    InstallContext, InstallOutcome, InstallScope, Installer, Located, OutputContract, PayloadError,
    Planner, Read, ReadContext, RecordSource, Sniff, StartLocation, UninstallOutcome,
};
use crate::harness::candidate::{ChildRef, ConversationRole, Finality, Plan, PlanInput};
use crate::harness::cursor::{CursorCodec, EpochReason, FileId, JsonlCursor};
use crate::harness::drift::DriftRule;
use crate::harness::family::{Family, UndoneSpan};
use crate::harness::place::{place, plain_directory, Place};
use crate::harness::HarnessId;
use crate::privacy::is_safe_identifier;
use crate::repository::RepositoryLayout;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a run may take. The hook starts it detached and Antigravity
/// does not wait for it, so this is CVC's own bound.
const HOOK_BUDGET: Duration = Duration::from_secs(20);
/// What follows a `consent-required` message for Antigravity.
pub const STOP_HINT: &str = "(or stop the hook: `cvc harness uninstall antigravity`)";
/// The event a `Stop` is taken as while the conversation is not fully idle
/// (`fullyIdle` is not `true`): a subagent or a background command still
/// runs, so the run is not final.
const BUSY_STOP: &str = "Stop (not idle)";
/// The most of a transcript one read holds.
const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;
/// The most of a first line read for the transcript's identity.
const MAX_FIRST_LINE: u64 = 64 * 1024 * 1024;

/// The keys of Antigravity's payload the adapter reads beyond the shared
/// ones. `lastUserInput` (the person's prompt), `toolCall`, `result` and
/// every other key are dropped before the adapter sees the payload.
const ROOT_KEY: &str = "rootConversationId";
const IDLE_KEY: &str = "fullyIdle";

/// Top-level keys every Antigravity hook payload carries.
const OWN_KEYS: [&str; 4] = [
    "hookEventName",
    "conversationId",
    "transcriptPath",
    "workspacePaths",
];

/// Why an Antigravity conversation could not be read. No message quotes the
/// record.
#[derive(Debug, thiserror::Error)]
pub enum AntigravityIngestError {
    #[error(transparent)]
    Transcript(#[from] AntigravityError),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Payload(#[from] PayloadError),
    #[error("{0} is not one of Antigravity's conversation transcripts")]
    NotATranscript(PathBuf),
    #[error("cannot tell where Antigravity keeps its conversations: set HOME")]
    NoHome,
    #[error(
        "the transcript the hook names belongs to another Antigravity conversation than the hook's"
    )]
    OtherConversation,
    #[error("no transcript of Antigravity conversation {0} was found")]
    NotFound(String),
    #[error("an Antigravity conversation id is not one cvc can record")]
    InvalidConversation,
    #[error("--session does not name the conversation whose transcript this is")]
    SessionMismatch,
    #[error("the transcript is larger than cvc reads in one pass (512 MiB)")]
    TooLarge,
    #[error("the run's time ran out before the family's undone responses could be told")]
    OutOfTime,
    #[error("Antigravity's conversation index says this conversation started in another repository or worktree; nothing of it is recorded here")]
    OtherProject,
    #[error("Antigravity's conversation index says this is a subagent's conversation; ingest the conversation that started it, which records its subagents")]
    SubagentConversation,
}

/// The Antigravity adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct Adapter;

/// A transcript to read.
#[derive(Debug)]
pub struct Source {
    transcript: TrustedTranscript,
}

impl Source {
    pub fn path(&self) -> &Path {
        &self.transcript.path
    }
}

/// One read of a transcript, and the subagents its responses started that
/// the conversation's own subagent files confirm.
#[derive(Debug)]
pub struct Window {
    pub transcript: TranscriptWindow,
    pub children: Vec<ChildRef>,
}

#[cfg(test)]
thread_local! {
    /// The home this crate's unit tests point the adapter at.
    pub(crate) static TEST_HOME: std::cell::RefCell<Option<AntigravityHome>> =
        const { std::cell::RefCell::new(None) };
}

fn home() -> Result<AntigravityHome, AntigravityIngestError> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return Ok(home);
    }
    AntigravityHome::from_process_env().ok_or(AntigravityIngestError::NoHome)
}

fn conversation(id: &str) -> Result<String, AntigravityIngestError> {
    HarnessId::Antigravity
        .conversation_id(id)
        .map_err(|_| AntigravityIngestError::InvalidConversation)
}

/// The conversation an Antigravity conversation id names.
fn conversation_of(conversation_id: &str) -> Option<&str> {
    conversation_id.strip_prefix(HarnessId::Antigravity.reserved_prefix())
}

/// What Antigravity's conversation index says of `transcript`'s
/// conversation, checked: a subagent's is refused, and so is one whose
/// first workspace is not in `layout`'s worktree. A conversation the index
/// does not list (yet) passes: the index lags behind.
fn check_index(
    transcript: &TrustedTranscript,
    layout: Option<&RepositoryLayout>,
) -> Result<(), AntigravityIngestError> {
    let Some(summary) = super::summaries::find(&transcript.data_dir, &transcript.conversation)
    else {
        return Ok(());
    };
    if summary.parent.is_some() {
        return Err(AntigravityIngestError::SubagentConversation);
    }
    match (layout, summary.workspaces.first()) {
        (Some(layout), Some(start)) if place(start, layout) != Place::Here => {
            Err(AntigravityIngestError::OtherProject)
        }
        _ => Ok(()),
    }
}

/// The layout of the repository this process runs in, if it is in one.
fn current_layout() -> Option<RepositoryLayout> {
    RepositoryLayout::discover(&std::env::current_dir().ok()?).ok()
}

fn located(transcript: TrustedTranscript) -> Result<Located<Source>, AntigravityIngestError> {
    let conversation_id = conversation(&transcript.conversation)?;
    Ok(Located {
        family_root: conversation_id.clone(),
        conversation_id,
        role: ConversationRole::Root,
        source: Source { transcript },
        title_seed: None,
    })
}

impl Adapter {
    /// An operator's transcript file, checked against Antigravity's index
    /// for the repository `layout` is in.
    pub fn locate_checked(
        &self,
        path: &Path,
        id: Option<&str>,
        layout: Option<&RepositoryLayout>,
    ) -> Result<Located<Source>, AntigravityIngestError> {
        let transcript = home()?
            .trusted(path)
            .map_err(|_| AntigravityIngestError::NotATranscript(path.to_path_buf()))?;
        if let Some(id) = id {
            if id != transcript.conversation
                && conversation_of(id) != Some(transcript.conversation.as_str())
            {
                return Err(AntigravityIngestError::SessionMismatch);
            }
        }
        check_index(&transcript, layout)?;
        located(transcript)
    }
}

impl HookCaller for Adapter {
    const PAYLOAD_KEYS: &'static [&'static str] = &[ROOT_KEY, IDLE_KEY];

    /// A payload with one of Antigravity's own keys is Antigravity's; one
    /// with Cursor's is Cursor's; one with the snake_case keys Claude Code
    /// and Codex send, and none of Antigravity's, is another agent's.
    fn classify(&self, payload: &Map<String, Value>, _env: &dyn HookEnv) -> CallerVerdict {
        if payload.contains_key("cursor_version") {
            return CallerVerdict::Foreign(Some(HarnessId::Cursor));
        }
        let ours = OWN_KEYS.iter().any(|key| payload.contains_key(*key));
        if !ours && (payload.contains_key("session_id") || payload.contains_key("hook_event_name"))
        {
            return CallerVerdict::Foreign(None);
        }
        CallerVerdict::Ours { foreign_env: None }
    }

    fn request(&self, mut payload: Map<String, Value>) -> Result<HookRequest, PayloadError> {
        let malformed = |key: &str, what: &str, value: &Value| PayloadError::Malformed {
            harness: "Antigravity",
            detail: format!("`{key}` is {}, not {what}", json_type(value)),
        };
        let mut text = |key: &str| -> Result<Option<String>, PayloadError> {
            match payload.remove(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text).filter(|text| !text.is_empty())),
                Some(other) => Err(malformed(key, "a string", &other)),
            }
        };
        let event = text("hookEventName")?;
        let session = text("conversationId")?;
        let record = text("transcriptPath")?;
        let cwd = text("cwd")?;
        let root = text(ROOT_KEY)?;
        let roots = match payload.remove("workspacePaths") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(paths)) => paths
                .into_iter()
                .map(|path| match path {
                    Value::String(path) => Ok(PathBuf::from(path)),
                    other => Err(malformed("workspacePaths", "an array of strings", &other)),
                })
                .collect::<Result<_, _>>()?,
            Some(other) => return Err(malformed("workspacePaths", "an array", &other)),
        };
        let idle = match payload.remove(IDLE_KEY) {
            None | Some(Value::Null) => None,
            Some(Value::Bool(idle)) => Some(idle),
            Some(other) => return Err(malformed(IDLE_KEY, "a boolean", &other)),
        };
        let event = match event.as_deref() {
            Some("Stop") if idle != Some(true) => Some(BUSY_STOP.to_owned()),
            _ => event,
        };
        // A subagent's payload names its root; the root's run records it.
        let subagent = match (&session, &root) {
            (Some(session), Some(root)) if session != root => Some(session.clone()),
            _ => None,
        };
        Ok(HookRequest {
            event,
            session,
            record: record.map(PathBuf::from),
            cwd: cwd.map(PathBuf::from),
            subagent,
            roots,
            extra: Map::new(),
        })
    }

    fn check_complete(&self, request: &HookRequest) -> Result<(), PayloadError> {
        if request.session.is_none() {
            return Err(PayloadError::Missing("conversationId"));
        }
        if request.record.is_none() {
            return Err(PayloadError::Missing("transcriptPath"));
        }
        Ok(())
    }

    /// The first workspace the payload names; with none, the payload's
    /// working directory.
    fn start(&self, request: &HookRequest, _env: &dyn HookEnv) -> StartLocation {
        match request.roots.first() {
            Some(root) => match root.to_str().and_then(plain_directory) {
                Some(root) => StartLocation::Directory(root.to_path_buf()),
                None => StartLocation::NotNameable,
            },
            None => StartLocation::Unknown,
        }
    }

    /// A subagent's own events are left to its root's.
    fn wants(&self, request: &HookRequest) -> bool {
        request.subagent.is_none()
    }

    fn finality(&self, event: Option<&str>) -> Finality {
        match event {
            Some("Stop") => Finality::Final,
            _ => Finality::Incremental,
        }
    }

    fn budget(&self, _event: Option<&str>) -> Duration {
        HOOK_BUDGET
    }

    /// `{}` on every event: no decision of CVC's, so a person's own hook
    /// that keeps the agent going (`Stop` → `continue`) decides alone.
    /// Antigravity CLI 1.6.1 took `{}` on `Stop` without a warning, and let
    /// another hook's `continue` win whatever CVC's hook printed.
    fn contract(&self, _event: Option<&str>) -> OutputContract {
        OutputContract::EmptyObject
    }

    fn stop_hint(&self) -> &'static str {
        STOP_HINT
    }

    /// Antigravity copies a hook's stderr into its own log and ignores its
    /// exit status.
    fn hides_failures(&self) -> bool {
        true
    }

    /// Antigravity waits for its hooks, so the ingest runs detached, from
    /// this allow-listed copy of the payload.
    fn detached_payload(&self, request: &HookRequest) -> Option<Map<String, Value>> {
        let path = |path: &Option<PathBuf>| {
            path.as_ref()
                .map(|path| Value::String(path.to_string_lossy().into_owned()))
        };
        let event = match request.event.as_deref() {
            Some(BUSY_STOP) => Some("Stop".to_owned()),
            other => other.map(str::to_owned),
        };
        // The allow-listed keys the request kept, and the shared fields.
        let mut payload = request.extra.clone();
        for (key, value) in [
            ("hookEventName", event.map(Value::String)),
            ("conversationId", request.session.clone().map(Value::String)),
            ("transcriptPath", path(&request.record)),
            ("cwd", path(&request.cwd)),
        ] {
            if let Some(value) = value {
                payload.insert(key.to_owned(), value);
            }
        }
        payload.insert(
            "workspacePaths".to_owned(),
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
}

impl RecordSource for Adapter {
    const ID: HarnessId = HarnessId::Antigravity;
    type Source = Source;
    type Cursor = JsonlCursor;
    type Window = Window;
    type Error = AntigravityIngestError;

    fn locate_hook(
        &self,
        request: &HookRequest,
        _layout: &RepositoryLayout,
    ) -> Result<Located<Source>, AntigravityIngestError> {
        let session = request
            .session
            .as_deref()
            .ok_or(PayloadError::Missing("conversationId"))?;
        let record = request
            .record
            .as_deref()
            .ok_or(PayloadError::Missing("transcriptPath"))?;
        let transcript = home()?
            .trusted(record)
            .map_err(|_| AntigravityIngestError::NotATranscript(record.to_path_buf()))?;
        if transcript.conversation != session {
            return Err(AntigravityIngestError::OtherConversation);
        }
        // The workspace the payload names must be the one the index has.
        check_index(&transcript, None)?;
        if let (Some(named), Some(listed)) = (
            request.roots.first(),
            super::summaries::find(&transcript.data_dir, &transcript.conversation)
                .and_then(|summary| summary.workspaces.first().cloned()),
        ) {
            let canonical =
                |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if canonical(named) != canonical(&listed) {
                return Err(AntigravityIngestError::OtherProject);
            }
        }
        located(transcript)
    }

    fn locate_file(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<Located<Source>, AntigravityIngestError> {
        self.locate_checked(path, id, current_layout().as_ref())
    }

    fn locate_session(
        &self,
        id: &str,
        layout: &RepositoryLayout,
    ) -> Result<Located<Source>, AntigravityIngestError> {
        let id = conversation_of(id).unwrap_or(id);
        if !is_safe_identifier(id) {
            return Err(AntigravityIngestError::InvalidConversation);
        }
        let transcript = home()?
            .find(id)
            .ok_or_else(|| AntigravityIngestError::NotFound(id.to_owned()))?;
        check_index(&transcript, Some(layout))?;
        located(transcript)
    }
    /// Every root conversation that started in this worktree, as
    /// Antigravity's conversation index says, whose transcript is there.
    fn scan(
        &self,
        layout: &RepositoryLayout,
    ) -> Result<Vec<Located<Source>>, AntigravityIngestError> {
        let home = home()?;
        let mut found: BTreeMap<String, TrustedTranscript> = BTreeMap::new();
        let mut places: HashMap<PathBuf, Place> = HashMap::new();
        for (data_dir, _) in home.data_dirs() {
            for summary in super::summaries::list(&data_dir) {
                if summary.parent.is_some() {
                    continue;
                }
                let Some(start) = summary.workspaces.first() else {
                    continue;
                };
                let here = *places
                    .entry(start.clone())
                    .or_insert_with(|| place(start, layout));
                if here != Place::Here {
                    continue;
                }
                let Some(transcript) = home.transcript_in(&data_dir, &summary.conversation) else {
                    continue;
                };
                let newer = found
                    .get(&summary.conversation)
                    .is_none_or(|held| modified(&transcript.path) > modified(&held.path));
                if newer {
                    found.insert(summary.conversation.clone(), transcript);
                }
            }
        }
        found.into_values().map(located).collect()
    }

    fn scan_notes(&self, layout: &RepositoryLayout) -> Result<Vec<String>, AntigravityIngestError> {
        let home = home()?;
        let mut elsewhere = HashSet::new();
        let mut places: HashMap<PathBuf, Place> = HashMap::new();
        for (data_dir, _) in home.data_dirs() {
            for summary in super::summaries::list(&data_dir) {
                let Some(start) = summary.workspaces.first() else {
                    continue;
                };
                if summary.parent.is_some() {
                    continue;
                }
                let near = *places
                    .entry(start.clone())
                    .or_insert_with(|| place(start, layout));
                if near == Place::OtherWorktree {
                    elsewhere.insert(summary.conversation);
                }
            }
        }
        Ok(match elsewhere.len() {
            0 => Vec::new(),
            1 => vec!["1 Antigravity conversation belongs to another worktree of this repository; run `cvc ingest antigravity --scan` there".to_owned()],
            n => vec![format!("{n} Antigravity conversations belong to another worktree of this repository; run `cvc ingest antigravity --scan` there")],
        })
    }

    /// The transcript was accepted by its place when it was located.
    fn sniff(&self, _source: &Source) -> Sniff {
        Sniff::Ours
    }

    fn initial_cursor(&self, located: &Located<Source>) -> JsonlCursor {
        JsonlCursor::start(located.source.transcript.path.to_string_lossy())
    }

    fn read(
        &self,
        source: &mut Source,
        from: &JsonlCursor,
        context: &ReadContext<'_>,
    ) -> Result<Read<Window, JsonlCursor>, AntigravityIngestError> {
        // The locator's check, again at every read.
        let transcript = home()?
            .trusted(&source.transcript.path)
            .ok()
            .filter(|transcript| *transcript == source.transcript)
            .ok_or_else(|| {
                AntigravityIngestError::NotATranscript(source.transcript.path.clone())
            })?;
        let read = read_transcript(&transcript, from, context)?;
        let children = confirmed_children(&transcript, &read.window);
        Ok(Read {
            window: Window {
                transcript: read.window,
                children,
            },
            trusted: read.trusted,
            replaced: read.replaced,
            record_len: read.record_len,
            limited: read.limited,
            window_bytes: read.window_bytes,
            own_history_start: read.own_history_start,
        })
    }

    /// The root and its subagents: each child its parent's subagent files
    /// and transcript agree on, level by level, read after the root.
    fn family(
        &self,
        root: &Located<Source>,
        store: &CvcStore,
    ) -> Result<FamilyRead<Source>, AntigravityIngestError> {
        let mut family = Family::from_relations(store, HarnessId::Antigravity, &root.family_root)?;
        let mut members = Vec::new();
        let mut seen = HashSet::from([root.source.transcript.conversation.clone()]);
        let mut level = vec![root.source.transcript.clone()];
        for _ in 0..MAX_RELATION_DEPTH {
            let mut next = Vec::new();
            for parent in &level {
                for (described, transcript) in confirmed(parent) {
                    if !seen.insert(described.child.clone()) {
                        continue;
                    }
                    let Ok(conversation_id) = conversation(&described.child) else {
                        continue;
                    };
                    family.add_member(conversation_id.clone());
                    members.push(Located {
                        conversation_id,
                        family_root: root.family_root.clone(),
                        role: ConversationRole::Subagent,
                        title_seed: described.title_seed(&transcript.data_dir),
                        source: Source {
                            transcript: transcript.clone(),
                        },
                    });
                    next.push(transcript);
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        Ok(FamilyRead {
            family,
            members,
            unread: false,
        })
    }

    /// Responses the agent undid are never linked: a recorded response that
    /// the conversation's transcript no longer holds (a rewind rewrote it,
    /// or a later line for the same step replaced it).
    fn undone(
        &self,
        store: &CvcStore,
        family: &Family,
        deadline: Option<Instant>,
    ) -> Result<Vec<UndoneSpan>, AntigravityIngestError> {
        let home = home()?;
        let mut spans = Vec::new();
        for conversation_id in std::iter::once(family.root()).chain(family.members()) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(AntigravityIngestError::OutOfTime);
            }
            let Some(id) = conversation_of(conversation_id) else {
                continue;
            };
            let responses =
                store.floating_harness_responses(HarnessId::Antigravity, conversation_id)?;
            if responses.is_empty() {
                continue;
            }
            // `None`: the transcript is gone, and every response is undone.
            let present = match home.find(id) {
                Some(transcript) => Some(response_keys(&transcript)?),
                None => None,
            };
            for (key, at) in responses {
                if !present
                    .as_ref()
                    .is_some_and(|present| present.contains(&key))
                {
                    spans.push(UndoneSpan {
                        conversation_id: conversation_id.to_owned(),
                        from: at,
                        to: at,
                    });
                }
            }
        }
        Ok(spans)
    }
}

impl Planner for Adapter {
    const DRIFT: DriftRule = super::DRIFT;
    const DEFAULT_TITLE: &'static str = super::DEFAULT_TITLE;

    fn plan(&self, window: &Window, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
        let mut plan = super::plan(&window.transcript, input);
        // A child is related by the batch that records the response that
        // started it.
        plan.children = window
            .children
            .iter()
            .filter(|child| {
                plan.candidates
                    .iter()
                    .any(|candidate| Some(&candidate.key) == child.spawn_key.as_ref())
            })
            .cloned()
            .collect();
        plan
    }
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// The identity of the transcript in `file`: its first complete line.
fn file_id(file: &mut fs::File, len: u64) -> Result<Option<FileId>, AntigravityIngestError> {
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    let mut length = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    let mut reader = file.take(len.min(MAX_FIRST_LINE));
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(None);
        }
        if let Some(newline) = buffer[..read].iter().position(|b| *b == b'\n') {
            hash.update(&buffer[..newline]);
            length += newline as u64;
            let digest = hash.finalize();
            return Ok(Some(FileId {
                sha256: digest.iter().map(|b| format!("{b:02x}")).collect(),
                len: length,
            }));
        }
        hash.update(&buffer[..read]);
        length += read as u64;
    }
}

/// Whether `offset` is on a line boundary of `file`.
fn on_boundary(file: &mut fs::File, offset: u64, len: u64) -> std::io::Result<bool> {
    if offset == 0 {
        return Ok(true);
    }
    if offset > len {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(offset - 1))?;
    let mut previous = [0u8; 1];
    file.read_exact(&mut previous)?;
    Ok(previous[0] == b'\n')
}

/// `cursor` without the mark that it rests on a recorded response.
fn unmarked(cursor: JsonlCursor) -> JsonlCursor {
    let mut carry = cursor.carry();
    if let Some(Value::Object(extra)) = carry.extra.as_mut() {
        extra.remove(RECORDED_KEY);
        if extra.is_empty() {
            carry.extra = None;
        }
    }
    cursor.with_carry(carry)
}

/// One read of `transcript` from `from`.
fn read_transcript(
    transcript: &TrustedTranscript,
    from: &JsonlCursor,
    context: &ReadContext<'_>,
) -> Result<Read<TranscriptWindow, JsonlCursor>, AntigravityIngestError> {
    let mut file = open_regular(&transcript.path)?;
    let len = file.metadata()?.len();
    let identity = file_id(&mut file, len)?;
    // Another first line, or a cursor that no longer lands on a line
    // boundary: the transcript was rewritten, and is read from its start.
    let same_file = match (&from.file_id, &identity) {
        (Some(stored), Some(current)) => stored == current,
        (Some(_), None) => false,
        (None, _) => true,
    };
    let mut replaced = (!same_file || !on_boundary(&mut file, from.byte_offset, len)?)
        .then_some(EpochReason::Rewritten);
    let restart = |from: &JsonlCursor| {
        let mut start = unmarked(from.at(0));
        start.file_id = identity.clone();
        start
    };
    let mut trusted = if replaced.is_some() {
        restart(from)
    } else {
        let mut trusted = from.clone();
        trusted.file_id = trusted.file_id.or_else(|| identity.clone());
        trusted
    };
    // A rescan reads it all again: the recorded responses are skipped by
    // id, and the commits they reported are collected again.
    let window_from = if context.rescan {
        unmarked(trusted.at(0))
    } else {
        trusted.clone()
    };
    let (mut window, mut limited) =
        read_window(&mut file, &window_from, transcript, context.limit.bytes)?;
    // The cursor names the response it rests on, and another line is there
    // now: the transcript was rewritten in place.
    if !context.rescan
        && replaced.is_none()
        && recorded_response(&trusted).is_some()
        && !window.lines.is_empty()
        && !window.resumes_at_recorded
    {
        replaced = Some(EpochReason::Rewritten);
        trusted = restart(from);
        (window, limited) = read_window(&mut file, &trusted, transcript, context.limit.bytes)?;
    }
    let window_bytes = window.end - window.start;
    Ok(Read {
        window,
        trusted,
        replaced,
        record_len: Some(len),
        limited,
        window_bytes: Some(window_bytes),
        own_history_start: None,
    })
}

/// The whole lines of `file` from `from`, at most `limit` bytes of them.
fn read_window(
    file: &mut fs::File,
    from: &JsonlCursor,
    transcript: &TrustedTranscript,
    limit: Option<u64>,
) -> Result<(TranscriptWindow, bool), AntigravityIngestError> {
    let start = from.byte_offset;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    let limited = match limit.filter(|limit| *limit < MAX_READ_BYTES) {
        None => {
            file.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_READ_BYTES {
                return Err(AntigravityIngestError::TooLarge);
            }
            false
        }
        Some(limit) => {
            file.take(limit + 1).read_to_end(&mut bytes)?;
            let limited = bytes.len() as u64 > limit;
            if limited {
                let end = bytes[..limit as usize]
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |newline| newline + 1);
                bytes.truncate(end);
            }
            limited
        }
    };
    let mut window = TranscriptWindow::parse(&bytes, start, from, transcript.encoding, limited)?;
    window.withheld = super::redact::environment_values();
    Ok((window, limited))
}

/// The most of a parent's transcript read to confirm its subagents.
const PARENT_READ_LIMIT: u64 = 64 * 1024 * 1024;

/// The subagents the responses of `window` started, each as a relation,
/// where the conversation's own subagent file for the child names the same
/// spawning step.
fn confirmed_children(transcript: &TrustedTranscript, window: &TranscriptWindow) -> Vec<ChildRef> {
    let described = super::subagents::described(transcript);
    if described.is_empty() {
        return Vec::new();
    }
    let input = PlanInput {
        harness: HarnessId::Antigravity,
        conversation_id: "",
        worktree_root: Path::new("/"),
        finality: Finality::Final,
        role: ConversationRole::Root,
        own_history_start: None,
    };
    super::spawns(window, &input)
        .into_iter()
        .filter(|spawn| {
            described.iter().any(|described| {
                described.child == spawn.child && described.spawn_step == spawn.result_step
            })
        })
        // Antigravity's index, where it lists the child, must name this
        // parent: a child it lists as a root, or as another conversation's,
        // is not this one's.
        .filter(|spawn| {
            super::summaries::find(&transcript.data_dir, &spawn.child).is_none_or(|summary| {
                summary.parent.as_deref() == Some(transcript.conversation.as_str())
            })
        })
        .map(|spawn| ChildRef {
            agent_id: spawn.child,
            kind: RelationKind::Subagent,
            spawn_key: Some(spawn.response_key),
            spawn_call_id: None,
            evidence: RelationEvidence::ParentRecord,
        })
        .collect()
}

/// The subagents of the conversation whose transcript is `parent` that its
/// subagent files and its transcript agree on, with their transcripts.
fn confirmed(parent: &TrustedTranscript) -> Vec<(super::subagents::Described, TrustedTranscript)> {
    let described = super::subagents::described(parent);
    if described.is_empty() {
        return Vec::new();
    }
    let Ok(home) = home() else {
        return Vec::new();
    };
    let Ok(mut file) = open_regular(&parent.path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if (&mut file)
        .take(PARENT_READ_LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > PARENT_READ_LIMIT
    {
        return Vec::new();
    }
    let Ok(window) =
        TranscriptWindow::parse(&bytes, 0, &JsonlCursor::start(""), parent.encoding, false)
    else {
        return Vec::new();
    };
    let spawned = confirmed_children(parent, &window);
    described
        .into_iter()
        .filter(|described| {
            spawned
                .iter()
                .any(|child| child.agent_id == described.child)
        })
        .filter_map(|described| {
            let transcript = home.transcript_in(&parent.data_dir, &described.child)?;
            Some((described, transcript))
        })
        .collect()
}

/// The keys of the responses `transcript` holds now, a step that repeats
/// being its last line's.
fn response_keys(
    transcript: &TrustedTranscript,
) -> Result<HashSet<String>, AntigravityIngestError> {
    let mut file = open_regular(&transcript.path)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_READ_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(AntigravityIngestError::TooLarge);
    }
    let window = TranscriptWindow::parse(
        &bytes,
        0,
        &JsonlCursor::start(""),
        transcript.encoding,
        false,
    )?;
    let mut last: HashMap<u64, String> = HashMap::new();
    for line in &window.lines {
        if let Entry::Step(step) = &line.entry {
            if step.kind == "PLANNER_RESPONSE" {
                last.insert(step.index, response_key(step));
            } else {
                last.remove(&step.index);
            }
        }
    }
    Ok(last.into_values().collect())
}

// ---- the hook's installation --------------------------------------------------------

/// What a project install also needs.
pub const PROJECT_TRUST_NOTE: &str = "Antigravity runs a project's hooks only in a folder you trust in Antigravity, and asks again for each linked worktree; cvc never marks a folder trusted.";
/// What a project install says of the worktrees created after it.
pub const NEW_WORKTREES_NOTE: &str = "Worktrees created from now on (git worktree add) get this hook too, from Git's post-checkout hook, while capture is acknowledged for Antigravity. `cvc harness uninstall antigravity` stops this.";
/// What a project uninstall leaves in the repository's `info/exclude`.
pub const UNINSTALL_EXCLUDE_NOTE: &str = "The /.agents/hooks.json line stays in the repository's info/exclude, so a file left with your own hooks stays out of Git as before; remove that line yourself if you want Git to see the file.";
/// What an install says of a hook the person turned off.
pub const DISABLED_NOTE: &str = "The cvc hook is turned off in this hooks file (\"enabled\": false), so Antigravity does not run it; cvc left that setting as it is.";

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

fn skip_reason(reason: &hooks::CreateRefused) -> String {
    match reason {
        hooks::CreateRefused::IgnoreUnknown => format!(
            "Git could not say whether it ignores {} there",
            hooks::PROJECT_HOOKS_RELATIVE_PATH
        ),
        _ => format!(
            "Git does not ignore {} there (a .gitignore rule overrides CVC's info/exclude entry)",
            hooks::PROJECT_HOOKS_RELATIVE_PATH
        ),
    }
}

fn this_checkout(layout: &RepositoryLayout) -> Option<PathBuf> {
    let root = layout.worktree_root().ok()?;
    Some(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

/// The commands CVC's hook may hold: those of `installing`, of the binary
/// this repository's record names, and of this process's own binary. A
/// hook of any other binary is the person's.
pub fn known_commands(layout: Option<&RepositoryLayout>, installing: Option<&Path>) -> Vec<String> {
    let recorded = layout.and_then(|layout| {
        crate::harness::record::read_record(layout, HarnessId::Antigravity)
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

fn user_hooks_file() -> anyhow::Result<hooks::HooksFile> {
    let home = home().map_err(|error| anyhow::anyhow!(error))?;
    Ok(hooks::user_file(&home.config_dir()))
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
                let roots = crate::codex::hooks::checkout_roots(context.layout)?;
                let here = this_checkout(context.layout);
                let skipped = hooks::prepare_project(context.layout, &roots)?;
                let mut actions = Vec::new();
                let mut location = None;
                for (n, (root, skip)) in roots.iter().zip(skipped).enumerate() {
                    let file = hooks::checkout_file(root);
                    if let Some(reason) = skip {
                        let why = skip_reason(&reason);
                        let warning = format!(
                            "skipped {}: {why}; the file would hold a machine-specific path a commit could carry, so nothing was written there, and Antigravity sessions started there are not captured (fix the rule, then run `cvc harness install antigravity` again)",
                            root.display()
                        );
                        if here.as_ref() == Some(root) {
                            warnings.insert(0, warning);
                        } else {
                            warnings.push(warning);
                        }
                        continue;
                    }
                    let (action, disabled) = hooks::install(&file, &command, &known)?;
                    if disabled {
                        warnings.push(format!("{} {DISABLED_NOTE}", file.path.display()));
                    }
                    location.get_or_insert_with(|| file.path.clone());
                    if n > 0 {
                        notes.push(format!(
                            "{} in the linked worktree's {}",
                            action_words(action),
                            file.path.display()
                        ));
                    }
                    actions.push(action);
                }
                let Some(location) = location else {
                    anyhow::bail!(
                        "nothing installed: Git does not ignore {} in any checkout of this repository; fix the .gitignore rule, or use `--scope user`",
                        hooks::PROJECT_HOOKS_RELATIVE_PATH
                    );
                };
                notes.push(PROJECT_TRUST_NOTE.to_owned());
                match crate::harness::record::write_record(
                    context.layout,
                    HarnessId::Antigravity,
                    binary,
                ) {
                    Ok(()) => match crate::hooks::install_post_checkout(context.layout) {
                        Ok(outcome)
                            if outcome.action == crate::hooks::HookAction::SkippedNotShell =>
                        {
                            warnings.push(format!(
                                "{} is not a shell script, so worktrees created from now on do not get this hook; run `cvc harness install antigravity` again after creating one",
                                outcome.hook_path.display()
                            ))
                        }
                        Ok(_) => notes.push(NEW_WORKTREES_NOTE.to_owned()),
                        Err(error) => warnings.push(format!(
                            "could not install the post-checkout Git hook, so worktrees created from now on do not get this hook: {error:#}"
                        )),
                    },
                    Err(error) => warnings.push(format!(
                        "could not record this install for new worktrees: {error:#}"
                    )),
                }
                (location, combined(&actions))
            }
            InstallScope::User => {
                let file = user_hooks_file()?;
                let gemini = file.dir.parent().map(Path::to_path_buf).unwrap_or_default();
                if !fs::metadata(&gemini).is_ok_and(|metadata| metadata.is_dir()) {
                    anyhow::bail!(
                        "{} does not exist; run Antigravity once first",
                        gemini.display()
                    );
                }
                let (action, disabled) = hooks::install(&file, &command, &known)?;
                if disabled {
                    warnings.push(DISABLED_NOTE.to_owned());
                }
                (file.path, action)
            }
            InstallScope::Checkout => {
                anyhow::bail!("Antigravity's hook is installed for the project or for the user")
            }
        };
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
            let file = user_hooks_file()?;
            let (removed, deleted_file) = hooks::uninstall(&file, &known)?;
            Ok(UninstallOutcome {
                scope,
                location: file.path,
                removed: usize::from(removed),
                deleted_file,
                notes: Vec::new(),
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
            anyhow::bail!("Antigravity's hook is installed for the project or for the user");
        }
        let known = known_commands(Some(context.layout), None);
        let roots = crate::codex::hooks::checkout_roots(context.layout)?;
        let mut notes = Vec::new();
        let mut main = (false, false);
        let mut any = false;
        for (n, root) in roots.iter().enumerate() {
            let file = hooks::checkout_file(root);
            let (removed, deleted_file) = hooks::uninstall(&file, &known)?;
            any |= removed;
            if deleted_file {
                // The directory goes only when nothing else is in it.
                let _ = fs::remove_dir(&file.dir);
            }
            if n == 0 {
                main = (removed, deleted_file);
            } else if removed {
                notes.push(format!(
                    "removed CVC's hook from the linked worktree's {}",
                    file.path.display()
                ));
            }
        }
        if crate::harness::record::clear_record(context.layout, HarnessId::Antigravity)? {
            notes.push("New worktrees will no longer get the Antigravity hook.".to_owned());
            any = true;
        }
        if any {
            notes.push(UNINSTALL_EXCLUDE_NOTE.to_owned());
        }
        Ok(UninstallOutcome {
            scope,
            location: hooks::checkout_file(&roots[0]).path,
            removed: usize::from(main.0),
            deleted_file: main.1,
            notes,
        })
    }

    /// The project scope counts as installed only when every checkout an
    /// install writes holds CVC's hook; each checkout is reported.
    fn status(&self, context: &InstallContext<'_>) -> anyhow::Result<HarnessStatus> {
        let known = known_commands(Some(context.layout), None);
        let mut status = HarnessStatus::default();
        match crate::codex::hooks::checkout_roots(context.layout) {
            Ok(roots) => {
                let here = this_checkout(context.layout);
                let mut any = false;
                let mut missing = false;
                let mut lines = Vec::new();
                for root in roots {
                    let file = hooks::checkout_file(&root);
                    let this = if here.as_ref() == Some(&root) {
                        " (this checkout)"
                    } else {
                        ""
                    };
                    if hooks::installed(&file, &known) {
                        any = true;
                        lines.push((
                            false,
                            format!("project hook installed in {}{this}", file.path.display()),
                        ));
                        if hooks::disabled(&file, &known) {
                            lines.push((true, format!("{} {DISABLED_NOTE}", file.path.display())));
                        }
                        continue;
                    }
                    match crate::claude_code::settings::git_ignores(
                        &root,
                        hooks::PROJECT_HOOKS_RELATIVE_PATH,
                    ) {
                        Some(true) => {
                            missing = true;
                            lines.push((
                                true,
                                format!(
                                    "no CVC hook in {}{this}; run `cvc harness install antigravity` to add it",
                                    file.path.display()
                                ),
                            ));
                        }
                        Some(false) => lines.push((
                            false,
                            format!(
                                "skipped {}{this}: {}, so CVC writes no hook there",
                                root.display(),
                                skip_reason(&hooks::CreateRefused::NotIgnored)
                            ),
                        )),
                        None => lines.push((
                            false,
                            format!(
                                "skipped {}{this}: {}",
                                root.display(),
                                skip_reason(&hooks::CreateRefused::IgnoreUnknown)
                            ),
                        )),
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
        match user_hooks_file() {
            Ok(file) if hooks::installed(&file, &known) => {
                status.installed.push(InstallScope::User);
                if hooks::disabled(&file, &known) {
                    status.problems.push(DISABLED_NOTE.to_owned());
                }
            }
            Ok(_) => {}
            Err(error) => status.problems.push(error.to_string()),
        }
        if !status.installed.is_empty() {
            status.notes.push(
                "Antigravity runs a project's hooks only in a folder you trust; cvc cannot see whether you have"
                    .to_owned(),
            );
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests;
