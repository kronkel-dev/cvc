//! Codex on the harness registry: what is particular to Codex, and nothing
//! else. The consent check, the lock, scrub-then-bound, the cursor rules and
//! the commit rescue are the shared ones ([`crate::harness::engine`]).
//!
//! * **Trigger.** Codex's hooks (`Stop`, `SubagentStop`, `PostToolUse` for
//!   `Bash`, `SessionEnd`) run `cvc ingest codex --hook`, which prints
//!   nothing and never exits with status 2 ([`super::hooks`]).
//! * **Where a session started.** Codex sends no project directory, so the
//!   start is the first line of the rollout the hook names
//!   (`session_meta.cwd`); for a subagent's rollout, its root thread's
//!   rollout must start in the same repository, or the run records nothing.
//! * **The record.** The rollout, read through [`super::reader`] from a
//!   [`JsonlCursor`]. The locator reads only Codex's own session records
//!   ([`super::home`]); Codex's index (`state_5.sqlite`, [`super::index`],
//!   read-only) says where a thread's rollout is now, so an archived thread
//!   is followed to `archived_sessions/`.
//! * **The family.** A hook run always ingests the session's root thread
//!   (the hook's `session_id`), then its subagents: those its rollouts
//!   recorded spawning, those Codex's index records in
//!   `thread_spawn_edges`, and the one a `SubagentStop` names. A child's
//!   parent relation comes from Codex's own session records.
//! * **Conversations** are `codex:<thread id>`; reasoning is the provider's
//!   summary only, marked as such by the seal.
use super::home::{CodexHome, TrustedRollout};
use super::hooks;
use super::index::Index;
use super::reader::{self, Body, ReadError};
use super::rollout::{CodexError, RolloutWindow, ThreadMeta};
use crate::db::MAX_RELATION_DEPTH;
use crate::db::{CvcStore, DbError, RelationEvidence, RelationKind};
use crate::harness::adapter::{
    json_type, Admission, CallerVerdict, FamilyRead, HarnessStatus, HookCaller, HookEnv,
    HookRequest, InstallAction, InstallContext, InstallOutcome, InstallScope, Installer, Located,
    OutputContract, PayloadError, Planner, Read, ReadContext, RecordSource, Sniff, StartLocation,
    UninstallOutcome,
};
use crate::harness::candidate::{ConversationRole, Finality, ParentRef, Plan, PlanInput};
use crate::harness::cursor::{CursorCodec, JsonlCursor};
use crate::harness::drift::DriftRule;
use crate::harness::family::Family;
use crate::harness::place::{place, Place};
use crate::harness::HarnessId;
use crate::privacy::is_safe_identifier;
use crate::repository::RepositoryLayout;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a hook run may take: below the 30 seconds its hooks are given.
const HOOK_BUDGET: Duration = Duration::from_secs(20);
/// `SessionEnd` gets at most three seconds from Codex.
const SESSION_END_BUDGET: Duration = Duration::from_secs(2);
/// What follows a `consent-required` message for Codex.
pub const STOP_HINT: &str =
    "(or stop the hooks: `cvc harness uninstall codex`, or turn them off in Codex's /hooks)";
/// The payload keys the adapter keeps beyond the shared ones.
const AGENT_TRANSCRIPT_KEY: &str = "agent_transcript_path";

/// Top-level keys of other agents' hook payloads that Codex does not send.
const CURSOR_KEYS: [&str; 1] = ["cursor_version"];
const ANTIGRAVITY_KEYS: [&str; 6] = [
    "hookEventName",
    "toolCall",
    "lastUserInput",
    "conversationId",
    "transcriptPath",
    "workspacePaths",
];

/// Why a Codex session could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CodexIngestError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Codex(#[from] CodexError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Payload(#[from] PayloadError),
    #[error("{0} is not one of Codex's own session records")]
    NotASessionRecord(PathBuf),
    #[error("cannot tell where Codex keeps its sessions: set CODEX_HOME or HOME")]
    NoCodexHome,
    #[error("the rollout the hook names belongs to another Codex session than the hook's")]
    OtherSession,
    #[error("the rollout at {0} now holds another Codex thread")]
    ThreadChanged(PathBuf),
    #[error("no rollout of Codex thread {0} was found")]
    NotFound(String),
    #[error("a Codex thread id is not one cvc can record")]
    InvalidThread,
    #[error("--session does not name the thread whose rollout this is")]
    SessionMismatch,
    #[error("{0} is not supported for Codex")]
    Unsupported(&'static str),
}

/// The Codex adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct Adapter;

/// A Codex rollout to read.
#[derive(Debug)]
pub struct Source {
    rollout: TrustedRollout,
    /// The thread the rollout holds.
    thread: String,
    /// The parent relation the run may record for this thread, if any.
    parent: Option<ParentRef>,
    /// Children a `SubagentStop` named, with their rollouts.
    hinted: Vec<(String, TrustedRollout)>,
    /// Whether this run may read other threads' rollouts whole (not in
    /// `SessionEnd`'s short budget; the next event does it then).
    read_parents: bool,
}

impl Source {
    pub fn path(&self) -> &Path {
        &self.rollout.path
    }
}

/// One read of a rollout, and the parent relation it may record.
#[derive(Debug)]
pub struct Window {
    rollout: RolloutWindow,
    parent: Option<ParentRef>,
}

#[cfg(test)]
thread_local! {
    /// The home this crate's unit tests point the adapter at, on their own
    /// thread, instead of the process's `CODEX_HOME`.
    pub(crate) static TEST_HOME: std::cell::RefCell<Option<CodexHome>> =
        const { std::cell::RefCell::new(None) };
}

fn home() -> Result<CodexHome, CodexIngestError> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return Ok(home);
    }
    CodexHome::from_process_env().ok_or(CodexIngestError::NoCodexHome)
}

fn conversation(thread: &str) -> Result<String, CodexIngestError> {
    HarnessId::Codex
        .conversation_id(thread)
        .map_err(|_| CodexIngestError::InvalidThread)
}

/// The thread a Codex conversation id names.
fn thread_of(conversation_id: &str) -> Option<&str> {
    conversation_id.strip_prefix(HarnessId::Codex.reserved_prefix())
}

/// The thread description in `rollout`'s first line.
fn first_meta(rollout: &TrustedRollout) -> Result<ThreadMeta, CodexIngestError> {
    let line = reader::first_line(&rollout.path, rollout.compressed)?;
    Ok(ThreadMeta::from_first_line(&line)?)
}

/// The most of another thread's rollout a run reads whole to see the
/// children it names.
const PARENT_READ_LIMIT: u64 = 16 * 1024 * 1024;

/// `thread`'s rollout and description: where Codex's index says it is, else
/// where its file name says, and only if that rollout holds `thread`.
fn locate_thread(
    home: &CodexHome,
    index: Option<&Index>,
    thread: &str,
) -> Option<(TrustedRollout, ThreadMeta)> {
    if !is_safe_identifier(thread) {
        return None;
    }
    let indexed = index
        .and_then(|index| index.rollout_path(thread))
        .and_then(|path| home.trusted(&path).ok());
    let rollout = indexed.or_else(|| home.find_rollout(thread))?;
    let meta = first_meta(&rollout).ok()?;
    (meta.thread_id == thread).then_some((rollout, meta))
}

/// Whether `parent`'s own rollout records spawning `child`, read whole (up
/// to [`PARENT_READ_LIMIT`]) and planned as the parent's own ingest would
/// plan it.
fn parent_names_child(home: &CodexHome, index: Option<&Index>, parent: &str, child: &str) -> bool {
    let Some((rollout, _)) = locate_thread(home, index, parent) else {
        return false;
    };
    let Ok(conversation_id) = conversation(parent) else {
        return false;
    };
    let Ok(mut body) = Body::open_within(&rollout.path, rollout.compressed, PARENT_READ_LIMIT)
    else {
        return false;
    };
    let path = rollout.path.to_string_lossy().into_owned();
    let Ok(read) = reader::read_window(&mut body, &path, &JsonlCursor::start(&path), None, false)
    else {
        return false;
    };
    let plan = super::plan(
        &read.window,
        &PlanInput {
            harness: HarnessId::Codex,
            conversation_id: &conversation_id,
            worktree_root: Path::new("/"),
            finality: Finality::Final,
            role: ConversationRole::Root,
            own_history_start: None,
        },
    );
    plan.children.iter().any(|named| named.agent_id == child)
}

/// The parent relation `meta`'s thread may be recorded with.
fn parent_relation(
    meta: &ThreadMeta,
    home: &CodexHome,
    index: Option<&Index>,
    store: Option<&CvcStore>,
    read_parents: bool,
) -> Option<ParentRef> {
    let claimed = meta.parent();
    let indexed = index.and_then(|index| index.spawn_parent(&meta.thread_id));
    match (claimed, indexed) {
        (Some(claimed), Some(indexed)) => (claimed.kind == RelationKind::Subagent
            && claimed.agent_id == indexed)
            .then_some(claimed),
        (None, Some(indexed)) => Some(ParentRef {
            agent_id: indexed,
            kind: RelationKind::Subagent,
            spawn_call_id: None,
            evidence: RelationEvidence::StoreIndex,
        }),
        (Some(claimed), None) if claimed.kind == RelationKind::Subagent => {
            let recorded = store.and_then(|store| {
                let child = conversation(&meta.thread_id).ok()?;
                let parent = conversation(&claimed.agent_id).ok()?;
                let relation = store.conversation_relation(&child).ok()??;
                Some(relation.parent_id == parent && relation.kind == RelationKind::Subagent)
            });
            let named = match recorded {
                Some(recorded) => recorded,
                None => {
                    read_parents
                        && parent_names_child(home, index, &claimed.agent_id, &meta.thread_id)
                }
            };
            named.then_some(claimed)
        }
        (Some(_), None) | (None, None) => None,
    }
}

/// `meta`'s thread, located: its own conversation, in its root's family when
/// it has a subagent relation and in a family of its own otherwise.
fn located(
    meta: &ThreadMeta,
    rollout: TrustedRollout,
    home: &CodexHome,
    index: Option<&Index>,
    store: Option<&CvcStore>,
    read_parents: bool,
) -> Result<Located<Source>, CodexIngestError> {
    let conversation_id = conversation(&meta.thread_id)?;
    let parent = parent_relation(meta, home, index, store, read_parents);
    let subagent = parent
        .as_ref()
        .is_some_and(|parent| parent.kind == RelationKind::Subagent);
    // The family the thread belongs to.
    let same_session = parent.as_ref().is_some_and(|parent| {
        parent.agent_id == meta.session_id
            || locate_thread(home, index, &parent.agent_id)
                .is_some_and(|(_, parent_meta)| parent_meta.session_id == meta.session_id)
    });
    let family_root = if subagent && meta.session_id != meta.thread_id && same_session {
        conversation(&meta.session_id)?
    } else {
        conversation_id.clone()
    };
    Ok(Located {
        conversation_id,
        family_root,
        role: if subagent {
            ConversationRole::Subagent
        } else {
            ConversationRole::Root
        },
        source: Source {
            rollout,
            thread: meta.thread_id.clone(),
            parent,
            hinted: Vec::new(),
            read_parents,
        },
        title_seed: meta.title_seed(),
    })
}

/// Whether `directory` is in the worktree `layout` records in.
fn in_repository(directory: Option<&Path>, layout: &RepositoryLayout) -> bool {
    directory.is_some_and(|directory| place(directory, layout) == Place::Here)
}

#[cfg(test)]
#[test]
fn an_invalid_thread_id_is_not_quoted() {
    let error = conversation("a:agent-secret-marker")
        .unwrap_err()
        .to_string();
    assert!(!error.contains("secret-marker"), "{error}");
}

impl Adapter {
    /// The run a hook payload asks for: the session's root thread, with the
    /// child a `SubagentStop` names as a hint. `layout` is where the shell
    /// chose to record; a root thread that started elsewhere passes the run
    /// over.
    fn admit(
        &self,
        request: &HookRequest,
        layout: Option<&RepositoryLayout>,
    ) -> Result<Admission<Source>, CodexIngestError> {
        let home = home()?;
        let session = request
            .session
            .as_deref()
            .ok_or(PayloadError::Missing("session_id"))?;
        let record = request
            .record
            .as_deref()
            .ok_or(PayloadError::Missing("transcript_path"))?;
        let rollout = home
            .trusted(record)
            .map_err(|_| CodexIngestError::NotASessionRecord(record.to_path_buf()))?;
        let meta = first_meta(&rollout)?;
        // Codex 0.131 and later name the root session; earlier ones the
        // thread itself.
        if session != meta.session_id && session != meta.thread_id {
            return Err(CodexIngestError::OtherSession);
        }
        if !meta.kind.is_captured() {
            return Ok(Admission::PassOver);
        }
        let index = Index::open(&home);
        let (root_rollout, root_meta) = if meta.thread_id == meta.session_id {
            (rollout, meta)
        } else {
            match locate_thread(&home, index.as_ref(), &meta.session_id) {
                Some((root_rollout, root_meta)) if root_meta.kind.is_captured() => {
                    // A session belongs to the repository its root started in.
                    if let Some(layout) = layout {
                        if !in_repository(root_meta.cwd.as_deref(), layout) {
                            return Ok(Admission::PassOver);
                        }
                    }
                    (root_rollout, root_meta)
                }
                _ => (rollout, meta),
            }
        };
        let read_parents = request.event.as_deref() != Some("SessionEnd");
        let mut located = located(
            &root_meta,
            root_rollout,
            &home,
            index.as_ref(),
            None,
            read_parents,
        )?;
        if let (Some(agent), Some(Value::String(path))) = (
            request.subagent.as_deref(),
            request.extra.get(AGENT_TRANSCRIPT_KEY),
        ) {
            if is_safe_identifier(agent) {
                if let Ok(child) = home.trusted(Path::new(path)) {
                    located.source.hinted.push((agent.to_owned(), child));
                }
            }
        }
        Ok(Admission::Ingest(located))
    }
}

/// The keys of Codex's hook payload the adapter reads, each a string or
/// null when present.
const HOOK_PAYLOAD_KEYS: [&str; 6] = [
    "session_id",
    "transcript_path",
    "cwd",
    "hook_event_name",
    "agent_id",
    AGENT_TRANSCRIPT_KEY,
];

impl HookCaller for Adapter {
    const PAYLOAD_KEYS: &'static [&'static str] = &[AGENT_TRANSCRIPT_KEY];

    /// Cursor's and Antigravity's payload keys mean another agent's run.
    fn classify(&self, payload: &Map<String, Value>, _env: &dyn HookEnv) -> CallerVerdict {
        if CURSOR_KEYS.iter().any(|key| payload.contains_key(*key))
            || (payload.contains_key("conversation_id") && !payload.contains_key("session_id"))
        {
            return CallerVerdict::Foreign(Some(HarnessId::Cursor));
        }
        if ANTIGRAVITY_KEYS
            .iter()
            .any(|key| payload.contains_key(*key))
        {
            return CallerVerdict::Foreign(Some(HarnessId::Antigravity));
        }
        CallerVerdict::Ours { foreign_env: None }
    }

    fn request(&self, mut payload: Map<String, Value>) -> Result<HookRequest, PayloadError> {
        let mut text = Vec::with_capacity(HOOK_PAYLOAD_KEYS.len());
        for key in HOOK_PAYLOAD_KEYS {
            text.push(match payload.remove(key) {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text),
                Some(other) => {
                    return Err(PayloadError::Malformed {
                        harness: "Codex",
                        detail: format!("`{key}` is {}, not a string", json_type(&other)),
                    })
                }
            });
        }
        let [session, record, cwd, event, subagent, _agent_transcript]: [Option<String>; 6] =
            text.try_into().expect("one value per key");
        let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
        Ok(HookRequest {
            event,
            session: non_empty(session),
            record: non_empty(record).map(PathBuf::from),
            cwd: non_empty(cwd).map(PathBuf::from),
            subagent: non_empty(subagent),
            roots: Vec::new(),
            extra: Map::new(),
        })
    }

    fn check_complete(&self, request: &HookRequest) -> Result<(), PayloadError> {
        if request.session.is_none() {
            return Err(PayloadError::Missing("session_id"));
        }
        if request.record.is_none() {
            return Err(PayloadError::Missing("transcript_path"));
        }
        Ok(())
    }

    /// The start is in the rollout's first line. A run without a rollout
    /// (`codex exec --ephemeral`) or with a rollout that is not one of
    /// Codex's own session records starts nowhere that can be named. No
    /// file is opened here.
    fn start(&self, request: &HookRequest, env: &dyn HookEnv) -> StartLocation {
        let (Some(record), Some(home)) = (request.record.as_deref(), CodexHome::from_env(env))
        else {
            return StartLocation::NotNameable;
        };
        match home.trusted(record) {
            Ok(rollout) if !rollout.compressed => StartLocation::FromRecordStart(rollout.path),
            _ => StartLocation::NotNameable,
        }
    }

    fn start_from_first_entry(&self, first_line: &[u8]) -> StartLocation {
        let line = first_line.strip_suffix(b"\n").unwrap_or(first_line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match ThreadMeta::from_first_line(line) {
            Ok(meta) if meta.kind.is_captured() => match meta.cwd {
                Some(cwd) if cwd.is_absolute() => StartLocation::Directory(cwd),
                _ => StartLocation::NotNameable,
            },
            _ => StartLocation::NotNameable,
        }
    }

    fn wants(&self, _request: &HookRequest) -> bool {
        true
    }

    /// `Stop` fires before Codex writes `task_complete`, and is taken as the
    /// turn's end, as for Claude Code. A subagent's stop leaves its parent's
    /// response open.
    fn finality(&self, event: Option<&str>) -> Finality {
        match event {
            Some("Stop") | Some("SessionEnd") => Finality::Final,
            _ => Finality::Incremental,
        }
    }

    fn budget(&self, event: Option<&str>) -> Duration {
        match event {
            Some("SessionEnd") => SESSION_END_BUDGET,
            _ => HOOK_BUDGET,
        }
    }

    /// Codex takes no output (or JSON) from these hooks; nothing is printed.
    fn contract(&self, _event: Option<&str>) -> OutputContract {
        OutputContract::Silent
    }

    fn stop_hint(&self) -> &'static str {
        STOP_HINT
    }
}

impl RecordSource for Adapter {
    const ID: HarnessId = HarnessId::Codex;
    type Source = Source;
    type Cursor = JsonlCursor;
    type Window = Window;
    type Error = CodexIngestError;

    fn locate_hook(
        &self,
        request: &HookRequest,
        _layout: &RepositoryLayout,
    ) -> Result<Located<Source>, CodexIngestError> {
        match self.admit(request, None)? {
            Admission::Ingest(located) => Ok(located),
            Admission::PassOver => {
                Err(CodexIngestError::Unsupported("a Codex housekeeping thread"))
            }
        }
    }

    fn admit_hook(
        &self,
        request: &HookRequest,
        layout: &RepositoryLayout,
        _foreign_env: Option<HarnessId>,
    ) -> Result<Admission<Source>, CodexIngestError> {
        self.admit(request, Some(layout))
    }

    fn locate_file(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<Located<Source>, CodexIngestError> {
        let home = home()?;
        let rollout = home
            .trusted(path)
            .map_err(|_| CodexIngestError::NotASessionRecord(path.to_path_buf()))?;
        let meta = first_meta(&rollout)?;
        if let Some(id) = id {
            if id != meta.thread_id && thread_of(id) != Some(meta.thread_id.as_str()) {
                return Err(CodexIngestError::SessionMismatch);
            }
        }
        let index = Index::open(&home);
        located(&meta, rollout, &home, index.as_ref(), None, true)
    }

    fn locate_session(
        &self,
        id: &str,
        _layout: &RepositoryLayout,
    ) -> Result<Located<Source>, CodexIngestError> {
        let thread = thread_of(id).unwrap_or(id);
        if !is_safe_identifier(thread) {
            return Err(CodexIngestError::InvalidThread);
        }
        let home = home()?;
        let index = Index::open(&home);
        let (rollout, meta) = locate_thread(&home, index.as_ref(), thread)
            .ok_or_else(|| CodexIngestError::NotFound(thread.to_owned()))?;
        located(&meta, rollout, &home, index.as_ref(), None, true)
    }

    /// Every captured thread that started in this repository and that no
    /// root's family reaches: those Codex's index lists and those Codex's
    /// session directories hold, one rollout per thread; each rollout's own
    /// first line decides. The index is only an aid: it is read as Codex
    /// last checkpointed it, so the threads Codex wrote since are missing
    /// from it, and the session directories are always searched too.
    fn scan(&self, layout: &RepositoryLayout) -> Result<Vec<Located<Source>>, CodexIngestError> {
        let home = home()?;
        let index = Index::open(&home);
        let mut checked: HashMap<PathBuf, bool> = HashMap::new();
        let mut here = |directory: Option<&Path>| match directory {
            Some(directory) => *checked
                .entry(directory.to_path_buf())
                .or_insert_with(|| in_repository(Some(directory), layout)),
            None => false,
        };
        let mut rollouts: Vec<(TrustedRollout, bool)> = match &index {
            Some(index) => index
                .threads()
                .into_iter()
                .filter(|thread| here(Some(&thread.cwd)))
                .filter_map(|thread| home.trusted(&thread.rollout_path).ok())
                .map(|rollout| (rollout, true))
                .collect(),
            None => Vec::new(),
        };
        for rollout in home.list_rollouts() {
            if !rollouts.iter().any(|(known, _)| *known == rollout) {
                rollouts.push((rollout, false));
            }
        }
        // One rollout per thread: a revert file over its base, then the one
        // the index names, then the newest.
        type Rank = (bool, bool, Option<std::time::SystemTime>);
        type Found = (Rank, Option<chrono::DateTime<chrono::Utc>>, Located<Source>);
        let mut found: BTreeMap<String, Found> = BTreeMap::new();
        for (rollout, indexed) in rollouts {
            let Ok(meta) = first_meta(&rollout) else {
                continue;
            };
            if !meta.kind.is_captured() || !here(meta.cwd.as_deref()) {
                continue;
            }
            let revert = meta.history_base.is_some()
                || reader::is_revert_file(&rollout.path.to_string_lossy(), &meta.thread_id);
            let located = located(&meta, rollout, &home, index.as_ref(), None, true)?;
            if located.family_root != located.conversation_id {
                continue;
            }
            let rank = (
                revert,
                indexed,
                fs::metadata(located.source.path())
                    .and_then(|m| m.modified())
                    .ok(),
            );
            match found.get(&located.conversation_id) {
                Some((held, _, _)) if *held >= rank => {}
                _ => {
                    found.insert(
                        located.conversation_id.clone(),
                        (rank, meta.timestamp, located),
                    );
                }
            }
        }
        let mut found: Vec<_> = found.into_values().collect();
        found.sort_by(|a, b| (a.1, &a.2.conversation_id).cmp(&(b.1, &b.2.conversation_id)));
        Ok(found.into_iter().map(|(_, _, located)| located).collect())
    }

    /// The root threads of this repository that started in another of its
    /// worktrees, which a scan here leaves to that worktree.
    fn scan_notes(&self, layout: &RepositoryLayout) -> Result<Vec<String>, CodexIngestError> {
        let home = home()?;
        let mut places: HashMap<PathBuf, Place> = HashMap::new();
        let mut elsewhere: std::collections::BTreeSet<String> = Default::default();
        for rollout in home.list_rollouts() {
            let Ok(meta) = first_meta(&rollout) else {
                continue;
            };
            if !meta.kind.is_captured() || meta.parent().is_some() {
                continue;
            }
            let Some(cwd) = meta.cwd.as_deref() else {
                continue;
            };
            let near = *places
                .entry(cwd.to_path_buf())
                .or_insert_with(|| place(cwd, layout));
            if near == Place::OtherWorktree {
                elsewhere.insert(meta.thread_id.clone());
            }
        }
        Ok(match elsewhere.len() {
            0 => Vec::new(),
            1 => vec!["1 Codex session belongs to another worktree of this repository; run `cvc ingest codex --scan` there".to_owned()],
            n => vec![format!("{n} Codex sessions belong to another worktree of this repository; run `cvc ingest codex --scan` there")],
        })
    }

    /// The rollout was read when it was located.
    fn sniff(&self, _source: &Source) -> Sniff {
        Sniff::Ours
    }

    fn admit_file(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<Located<Source>, CodexIngestError> {
        self.locate_file(path, id)
    }

    fn initial_cursor(&self, located: &Located<Source>) -> JsonlCursor {
        JsonlCursor::start(located.source.rollout.path.to_string_lossy())
    }

    fn read(
        &self,
        source: &mut Source,
        from: &JsonlCursor,
        context: &ReadContext<'_>,
    ) -> Result<Read<Window, JsonlCursor>, CodexIngestError> {
        // The locator's check, again at every read.
        let home = home()?;
        let rollout = home
            .trusted(&source.rollout.path)
            .ok()
            .filter(|rollout| *rollout == source.rollout)
            .ok_or_else(|| CodexIngestError::NotASessionRecord(source.rollout.path.clone()))?;
        let mut body = Body::open(&rollout.path, rollout.compressed)?;
        let path = rollout.path.to_string_lossy().into_owned();
        let read =
            reader::read_window(&mut body, &path, from, context.limit.bytes, context.rescan)?;
        if read.window.meta.thread_id != source.thread {
            return Err(CodexIngestError::ThreadChanged(rollout.path));
        }
        let window_bytes = read.window.end - read.window.from.byte_offset;
        Ok(Read {
            own_history_start: read.window.meta.own_history_start(),
            limited: read.window.limited,
            window: Window {
                rollout: read.window,
                parent: source.parent.clone(),
            },
            trusted: read.trusted,
            replaced: read.replaced,
            record_len: Some(read.record_len),
            window_bytes: Some(window_bytes),
        })
    }

    /// The root's recorded subagents, recursively; the children Codex's
    /// index records for it; and the child a `SubagentStop` named.
    /// Undone responses are never linked: the spans a revert undid, from
    /// the family's cursors.
    fn undone(
        &self,
        store: &CvcStore,
        family: &Family,
        _deadline: Option<std::time::Instant>,
    ) -> Result<Vec<crate::harness::family::UndoneSpan>, CodexIngestError> {
        Ok(undone_spans(store, family)?)
    }

    fn family(
        &self,
        root: &Located<Source>,
        store: &CvcStore,
    ) -> Result<FamilyRead<Source>, CodexIngestError> {
        let mut family = Family::from_relations(store, HarnessId::Codex, &root.family_root)?;
        let Ok(home) = home() else {
            return Ok(FamilyRead {
                family,
                members: Vec::new(),
                unread: false,
            });
        };
        let index = Index::open(&home);
        if let (Some(index), Some(root_thread)) = (&index, thread_of(&root.family_root)) {
            let mut seen = std::collections::HashSet::from([root_thread.to_owned()]);
            let mut level = vec![root_thread.to_owned()];
            for _ in 0..MAX_RELATION_DEPTH {
                let mut next = Vec::new();
                for parent in &level {
                    for child in index.spawn_children(parent) {
                        if let Ok(id) = conversation(&child) {
                            if seen.insert(child.clone()) {
                                family.add_member(id);
                                next.push(child);
                            }
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                level = next;
            }
        }
        let mut hinted: HashMap<String, TrustedRollout> = HashMap::new();
        for (agent, rollout) in &root.source.hinted {
            let Ok(id) = conversation(agent) else {
                continue;
            };
            let related = family.contains(&id)
                || index
                    .as_ref()
                    .and_then(|index| index.spawn_parent(agent))
                    .and_then(|parent| conversation(&parent).ok())
                    .is_some_and(|parent| family.contains(&parent))
                || store.conversation_relation(&id)?.is_some_and(|relation| {
                    relation.kind == RelationKind::Subagent && family.contains(&relation.parent_id)
                });
            if related {
                family.add_member(id);
                hinted.insert(agent.clone(), rollout.clone());
            }
        }
        let root_thread = thread_of(&root.family_root).unwrap_or_default().to_owned();
        let mut members = Vec::new();
        for id in family.members() {
            if id == root.conversation_id {
                continue;
            }
            let Some(thread) = thread_of(id) else {
                continue;
            };
            let found = match hinted.get(thread) {
                Some(rollout) => first_meta(rollout)
                    .ok()
                    .filter(|meta| meta.thread_id == thread)
                    .map(|meta| (rollout.clone(), meta)),
                None => None,
            }
            .or_else(|| locate_thread(&home, index.as_ref(), thread));
            let Some((rollout, meta)) = found else {
                continue;
            };
            if !meta.kind.is_captured()
                || (meta.session_id != root_thread && meta.session_id != meta.thread_id)
            {
                continue;
            }
            let mut member = located(
                &meta,
                rollout,
                &home,
                index.as_ref(),
                Some(store),
                root.source.read_parents,
            )?;
            member.family_root = root.family_root.clone();
            member.role = ConversationRole::Subagent;
            members.push(member);
        }
        Ok(FamilyRead {
            family,
            members,
            unread: false,
        })
    }
}

/// The spans in which `family`'s threads had responses undone by a revert,
/// from their stored cursors.
fn undone_spans(
    store: &CvcStore,
    family: &Family,
) -> Result<Vec<crate::harness::family::UndoneSpan>, DbError> {
    let mut spans = Vec::new();
    for conversation_id in std::iter::once(family.root()).chain(family.members()) {
        let Some(stored) = store.harness_cursor(HarnessId::Codex, conversation_id)? else {
            continue;
        };
        let Ok(cursor) = JsonlCursor::decode_stored(&stored) else {
            continue;
        };
        for (from, to) in reader::undone_spans_of(&cursor) {
            spans.push(crate::harness::family::UndoneSpan {
                conversation_id: conversation_id.to_owned(),
                from,
                to,
            });
        }
    }
    Ok(spans)
}

impl Planner for Adapter {
    const DRIFT: DriftRule = super::DRIFT;
    const DEFAULT_TITLE: &'static str = super::DEFAULT_TITLE;

    /// The planner's plan, with the parent relation the locator found.
    fn plan(&self, window: &Window, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
        let mut plan = super::plan(&window.rollout, input);
        plan.parent = window.parent.clone();
        plan
    }
}

impl Adapter {
    fn hooks_file(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
    ) -> anyhow::Result<hooks::HooksFile> {
        match scope {
            InstallScope::Project => hooks::project_file(context.layout),
            InstallScope::User => Ok(hooks::user_file(
                &home().map_err(|error| anyhow::anyhow!(error))?,
            )),
            InstallScope::Checkout => {
                anyhow::bail!("Codex's hooks are installed for the project or for the user")
            }
        }
    }
}

/// What the person must do before Codex runs the hooks.
pub const APPROVAL_NOTE: &str = "Codex runs these hooks only once you approve them: open Codex and review them in /hooks (Settings > Hooks in the app). cvc never approves them for you.";
/// What the person must do when an install changed CVC's entries.
pub const UPDATED_NOTE: &str = "These hooks changed, so Codex treats them as new: it runs them only once you approve them again in /hooks (Settings > Hooks in the app). cvc never approves them for you.";
/// What a project uninstall leaves in the repository's `info/exclude`.
pub const UNINSTALL_EXCLUDE_NOTE: &str = "The /.codex/hooks.json line stays in the repository's info/exclude, so a file left with your own hooks stays out of Git as before; remove that line yourself if you want Git to see the file.";
/// What a project install also needs.
pub const PROJECT_TRUST_NOTE: &str =
    "Codex loads a project's hooks only when you trust the project in Codex.";
/// What a project install says of the worktrees created after it.
pub const NEW_WORKTREES_NOTE: &str = "Worktrees created from now on (git worktree add) get these hooks too, from Git's post-checkout hook, while capture is acknowledged for Codex. `cvc harness uninstall codex` stops this.";

/// The action of several installs taken together: created when any file was
/// created and none updated, updated when any was, else already present.
fn combined(actions: &[hooks::Action]) -> hooks::Action {
    if actions.contains(&hooks::Action::Updated) {
        hooks::Action::Updated
    } else if actions.contains(&hooks::Action::Created) {
        hooks::Action::Created
    } else {
        hooks::Action::AlreadyPresent
    }
}

fn action_words(action: hooks::Action) -> &'static str {
    match action {
        hooks::Action::Created => "installed",
        hooks::Action::Updated => "updated",
        hooks::Action::AlreadyPresent => "already present",
    }
}

/// Why a checkout is skipped, as the install and status say it.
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

/// The root of the checkout the command runs in, spelled as
/// [`hooks::checkout_roots`] spells roots.
fn this_checkout(layout: &crate::repository::RepositoryLayout) -> Option<PathBuf> {
    let root = layout.worktree_root().ok()?;
    Some(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

/// What `status` says of one checkout's project hooks file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CheckoutState {
    Installed,
    /// Git would not ignore the file there, so an install skips it.
    Skipped(String),
    Missing,
}

/// The project scope's status from each checkout's state: installed when at
/// least one checkout's file holds CVC's entries and every checkout an
/// install does not skip does, with one line per checkout (`this` marks the
/// one the command runs in). A skipped checkout is a note naming its cause,
/// never advice to reinstall, which would skip it again; a checkout an
/// install would write is a problem when its entries are missing.
fn project_status(checkouts: &[(PathBuf, CheckoutState, bool)], status: &mut HarnessStatus) {
    let any = checkouts
        .iter()
        .any(|(_, state, _)| *state == CheckoutState::Installed);
    if !any {
        return;
    }
    if checkouts
        .iter()
        .all(|(_, state, _)| *state != CheckoutState::Missing)
    {
        status.installed.push(InstallScope::Project);
    }
    for (root, state, this) in checkouts {
        let file = hooks::checkout_file(root).path;
        let this = if *this { " (this checkout)" } else { "" };
        match state {
            CheckoutState::Installed => status.notes.push(format!(
                "project hooks installed in {}{this}",
                file.display()
            )),
            CheckoutState::Skipped(why) => status.notes.push(format!(
                "skipped {}{this}: {why}, so CVC writes no hooks there and Codex sessions started there are not captured; once that rule ignores the file, `cvc harness install codex` adds them",
                root.display()
            )),
            CheckoutState::Missing => status.problems.push(format!(
                "no CVC hooks in {}{this}; run `cvc harness install codex` to add them",
                file.display()
            )),
        }
    }
}

impl Installer for Adapter {
    fn scopes(&self) -> &'static [InstallScope] {
        &[InstallScope::Project, InstallScope::User]
    }

    /// The project scope writes every checkout's `.codex/hooks.json`, since
    /// Codex reads a linked worktree's own, and records the install so that
    /// Git's `post-checkout` hook gives a worktree created later the same
    /// file (as for Claude Code).
    fn install(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
        binary: &Path,
    ) -> anyhow::Result<InstallOutcome> {
        let command = hooks::hook_command(binary)?;
        let mut warnings = Vec::new();
        let mut notes = Vec::new();
        let (location, action) = match scope {
            InstallScope::Project => {
                let roots = hooks::checkout_roots(context.layout)?;
                let here = this_checkout(context.layout);
                let skipped = hooks::prepare_project(context.layout, &roots)?;
                let mut actions = Vec::new();
                let mut location = None;
                for (n, (root, skip)) in roots.iter().zip(skipped).enumerate() {
                    let file = hooks::checkout_file(root);
                    if let Some(reason) = skip {
                        let why = skip_reason(&reason);
                        if here.as_ref() == Some(root) {
                            // Said first: the person ran this here, and the
                            // "already present" above is about another file.
                            warnings.insert(0, format!(
                                "this checkout ({}) is skipped: {why}; the file would hold a machine-specific path a commit could carry, so nothing was written here, and Codex sessions started here are not captured (fix the rule, then run `cvc harness install codex` again)",
                                root.display()
                            ));
                        } else {
                            warnings.push(format!(
                                "skipped {}: {why}; the file would hold a machine-specific path a commit could carry, so nothing was written there (fix the rule, then run `cvc harness install codex` again)",
                                root.display()
                            ));
                        }
                        continue;
                    }
                    let action = hooks::install(&file, &command)?;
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
                    HarnessId::Codex,
                    binary,
                ) {
                    Ok(()) => match crate::hooks::install_post_checkout(context.layout) {
                        Ok(outcome) if outcome.action == crate::hooks::HookAction::SkippedNotShell => {
                            warnings.push(format!(
                                "{} is not a shell script, so worktrees created from now on do not get these hooks; run `cvc harness install codex` again after creating one",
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
                let file = self.hooks_file(context, scope)?;
                if !fs::metadata(&file.dir).is_ok_and(|metadata| metadata.is_dir()) {
                    anyhow::bail!(
                        "{} does not exist; run Codex once, or set CODEX_HOME, first",
                        file.dir.display()
                    );
                }
                let action = hooks::install(&file, &command)?;
                (file.path, action)
            }
            InstallScope::Checkout => {
                anyhow::bail!("Codex's hooks are installed for the project or for the user")
            }
        };
        notes.push(
            match action {
                hooks::Action::Updated => UPDATED_NOTE,
                hooks::Action::Created | hooks::Action::AlreadyPresent => APPROVAL_NOTE,
            }
            .to_owned(),
        );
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

    /// The user's hooks file needs no repository.
    fn uninstall_without_repository(
        &self,
        scope: InstallScope,
    ) -> Option<anyhow::Result<UninstallOutcome>> {
        (scope == InstallScope::User).then(|| {
            let file = hooks::user_file(&home().map_err(|error| anyhow::anyhow!(error))?);
            let (removed, deleted_file) = hooks::uninstall(&file)?;
            Ok(UninstallOutcome {
                scope,
                location: file.path,
                removed,
                deleted_file,
                notes: Vec::new(),
            })
        })
    }

    /// The project scope removes CVC's entries from every checkout's file
    /// and the record that gives them to new worktrees.
    fn uninstall(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
    ) -> anyhow::Result<UninstallOutcome> {
        if scope != InstallScope::Project {
            let file = self.hooks_file(context, scope)?;
            let (removed, deleted_file) = hooks::uninstall(&file)?;
            return Ok(UninstallOutcome {
                scope,
                location: file.path,
                removed,
                deleted_file,
                notes: Vec::new(),
            });
        }
        let roots = hooks::checkout_roots(context.layout)?;
        let mut notes = Vec::new();
        let mut main = (0, false);
        let mut any = false;
        for (n, root) in roots.iter().enumerate() {
            let file = hooks::checkout_file(root);
            let (removed, deleted_file) = hooks::uninstall(&file)?;
            any |= removed > 0;
            if deleted_file {
                // The directory goes only when nothing else is in it.
                let _ = fs::remove_dir(&file.dir);
            }
            if n == 0 {
                main = (removed, deleted_file);
            } else if removed > 0 {
                notes.push(format!(
                    "removed {removed} CVC hook entr{} from the linked worktree's {}",
                    if removed == 1 { "y" } else { "ies" },
                    file.path.display()
                ));
            }
        }
        if crate::harness::record::clear_record(context.layout, HarnessId::Codex)? {
            notes.push("New worktrees will no longer get the Codex hooks.".to_owned());
            any = true;
        }
        // Kept on purpose, as for Claude Code: a file left with the person's
        // own entries stays as hidden from Git as it was while installed,
        // and a later install needs it again.
        if any {
            notes.push(UNINSTALL_EXCLUDE_NOTE.to_owned());
        }
        Ok(UninstallOutcome {
            scope,
            location: hooks::checkout_file(&roots[0]).path,
            removed: main.0,
            deleted_file: main.1,
            notes,
        })
    }

    /// The project scope counts as installed only when every checkout's file
    /// holds CVC's entries; each checkout is reported.
    fn status(&self, context: &InstallContext<'_>) -> anyhow::Result<HarnessStatus> {
        let mut status = HarnessStatus::default();
        match hooks::checkout_roots(context.layout) {
            Ok(roots) => {
                let here = this_checkout(context.layout);
                let checkouts: Vec<_> = roots
                    .into_iter()
                    .map(|root| {
                        let state = if hooks::installed(&hooks::checkout_file(&root)) {
                            CheckoutState::Installed
                        } else {
                            match crate::claude_code::settings::git_ignores(
                                &root,
                                hooks::PROJECT_HOOKS_RELATIVE_PATH,
                            ) {
                                Some(true) => CheckoutState::Missing,
                                Some(false) => CheckoutState::Skipped(skip_reason(
                                    &hooks::CreateRefused::NotIgnored,
                                )),
                                None => CheckoutState::Skipped(skip_reason(
                                    &hooks::CreateRefused::IgnoreUnknown,
                                )),
                            }
                        };
                        let this = here.as_ref() == Some(&root);
                        (root, state, this)
                    })
                    .collect();
                project_status(&checkouts, &mut status);
            }
            Err(error) => status.problems.push(error.to_string()),
        }
        match self.hooks_file(context, InstallScope::User) {
            Ok(file) if hooks::installed(&file) => status.installed.push(InstallScope::User),
            Ok(_) => {}
            Err(error) => status.problems.push(error.to_string()),
        }
        if !status.installed.is_empty() || !status.notes.is_empty() {
            status.notes.push(
                "Codex runs these hooks only once you approve them in /hooks; cvc cannot see whether you have"
                    .to_owned(),
            );
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests;
