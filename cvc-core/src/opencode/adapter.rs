//! OpenCode on the harness registry: what is particular to OpenCode, and
//! nothing else. The consent check, the lock, scrub-then-bound, the cursor
//! rules and the commit rescue are the shared ones
//! ([`crate::harness::engine`]).
//!
//! * **Trigger.** CVC's OpenCode plugin ([`super::plugin`]) runs
//!   `cvc ingest opencode --hook` when a session goes idle and after a shell
//!   command that ran `git commit`, handing it `{session_id,
//!   hook_event_name, cwd}` on stdin; CVC's post-commit hook does the same
//!   for a commit an OpenCode session made (its `OPENCODE_SESSION_ID`), as a
//!   fallback without the plugin. A run prints nothing and never exits with
//!   status 2.
//! * **Where a session started.** The session's own `directory`, read from
//!   OpenCode's database: the payload's `cwd` only chooses which repository
//!   the shell looks in, and a session whose root started elsewhere, or
//!   outside any Git repository (OpenCode's `global` project), is passed over.
//! * **The record.** OpenCode's database, read through [`super::store`] from
//!   a [`MessageCursor`]; the locator reads only that database
//!   ([`super::home`]).
//! * **The family.** A run always ingests the session's root (a child's hook
//!   climbs to it), then its child sessions, from the store's own `parent_id`
//!   rows ([`super::family`]), each child in the same repository.
//! * **Conversations** are `opencode:<session id>`.
//! * **Undone responses.** A revert deletes the messages it undid, and a
//!   pending revert hides them: a recorded response whose message is gone or
//!   hidden is never linked to a commit by the family's rescue.
use super::cursor::MessageCursor;
use super::family::parent_relation;
use super::home::{HomeError, OpenCodeHome, TrustedDatabase};
use super::model::Session;
use super::plugin;
use super::store::{MessageWindow, Store, StoreError};
use crate::db::{CvcStore, DbError};
use crate::harness::adapter::{
    json_type, Admission, CallerVerdict, FamilyRead, HarnessStatus, HookCaller, HookEnv,
    HookRequest, InstallAction, InstallContext, InstallOutcome, InstallScope, Installer, Located,
    OutputContract, PayloadError, Planner, ProcessEnv, Read, ReadContext, RecordSource, Sniff,
    StartLocation, UninstallOutcome,
};
use crate::harness::candidate::{ConversationRole, Finality, ParentRef, Plan, PlanInput};
use crate::harness::cursor::CursorCodec;
use crate::harness::drift::DriftRule;
use crate::harness::family::{Family, UndoneSpan};
use crate::harness::foreign_sqlite::ReadMode;
use crate::harness::place::{plain_directory, Place};
use crate::harness::HarnessId;
use crate::privacy::is_safe_identifier;
use crate::repository::RepositoryLayout;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a run may take. The plugin starts it detached and OpenCode does
/// not wait for it, so this is CVC's own bound.
const HOOK_BUDGET: Duration = Duration::from_secs(20);
/// What follows a `consent-required` message for OpenCode.
pub const STOP_HINT: &str = "(or stop the plugin: `cvc harness uninstall opencode`)";
/// The events a run is final for: the session went idle, so no step of it
/// is still being written.
const IDLE_EVENT: &str = "idle";

/// Why an OpenCode session could not be read. No message quotes a row.
#[derive(Debug, thiserror::Error)]
pub enum OpenCodeIngestError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Payload(#[from] PayloadError),
    #[error("OpenCode's database has no session with that id")]
    NotFound,
    #[error("an OpenCode session id is not one cvc can record")]
    InvalidSession,
    #[error("the OpenCode session did not start in this repository (or started outside any Git repository); nothing of it is recorded here")]
    OtherRepository,
    #[error("the OpenCode session started in another worktree of this repository; run this in that worktree")]
    OtherWorktree,
    #[error("the run's time ran out before it could tell which of the session's responses OpenCode undid; their commits are linked by a later run")]
    OutOfTime,
    #[error(
        "OpenCode closed its database while this run read it; the rest is read by a later run"
    )]
    ReadModeChanged,
    #[error("OpenCode's database changed place since the session was located")]
    DatabaseMoved,
    #[error("{0} is not supported for OpenCode; pass --session <id> or --scan")]
    Unsupported(&'static str),
}

/// The OpenCode adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct Adapter;

/// An OpenCode session to read.
#[derive(Debug)]
pub struct Source {
    database: TrustedDatabase,
    /// OpenCode's id for the session.
    session: String,
    /// The parent relation the run records for the session, if any.
    parent: Option<ParentRef>,
    /// The session whose own idle started the run, if one did: only its
    /// steps may be closed early ([`super::plan`]).
    idle_session: Option<String>,
    /// When a hook's run must be over: the family's members are located
    /// only until then.
    deadline: Option<Instant>,
}

/// One read of a session.
#[derive(Debug)]
pub struct Window {
    read: MessageWindow,
    from: MessageCursor,
    parent: Option<ParentRef>,
    /// The sessions whose own row names this one as their parent.
    children: BTreeSet<String>,
    /// This session's own idle started the run.
    went_idle: bool,
}

#[cfg(test)]
thread_local! {
    /// The data directory this crate's unit tests point the adapter at, on
    /// their own thread, instead of the process's.
    pub(crate) static TEST_HOME: std::cell::RefCell<Option<OpenCodeHome>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// The user's plugin directory this crate's unit tests use, on their own
    /// thread, instead of the user's own.
    pub(crate) static TEST_PLUGIN_DIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// How long each read of a session takes at the least in this crate's
    /// unit tests, on their own thread: a slow disk.
    pub(crate) static TEST_READ_DELAY: std::cell::Cell<Duration> =
        const { std::cell::Cell::new(Duration::ZERO) };
}

/// The user's plugin file.
fn user_plugin_file() -> anyhow::Result<plugin::PluginFile> {
    #[cfg(test)]
    if let Some(dir) = TEST_PLUGIN_DIR.with(|dir| dir.borrow().clone()) {
        return Ok(plugin::PluginFile {
            base: dir.clone(),
            path: dir.join(plugin::FILE_NAME),
            dir,
        });
    }
    plugin::user_file(&ProcessEnv)
}

fn home() -> Result<OpenCodeHome, OpenCodeIngestError> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return Ok(home);
    }
    OpenCodeHome::from_process_env().ok_or(OpenCodeIngestError::Home(HomeError::Unknown))
}

thread_local! {
    /// How this run has read OpenCode's database so far: once it has read
    /// OpenCode's write-ahead log, it does not go on reading the database
    /// file alone, which may hold less.
    static RUN_MODE: std::cell::Cell<Option<ReadMode>> = const { std::cell::Cell::new(None) };
}

/// A run starts: it has read nothing yet.
fn begin_run() {
    RUN_MODE.with(|mode| mode.set(None));
}

fn open() -> Result<(TrustedDatabase, Store), OpenCodeIngestError> {
    let database = home()?.database()?;
    let store = Store::open(&database)?;
    let mode = store.read_mode();
    RUN_MODE.with(|run| match (run.get(), mode) {
        (Some(ReadMode::Live), ReadMode::Snapshot) => Err(OpenCodeIngestError::ReadModeChanged),
        _ => {
            run.set(Some(mode));
            Ok(())
        }
    })?;
    Ok((database, store))
}

fn conversation(session: &str) -> Result<String, OpenCodeIngestError> {
    HarnessId::OpenCode
        .conversation_id(session)
        .map_err(|_| OpenCodeIngestError::InvalidSession)
}

/// OpenCode's session id in a conversation id or as given, when it is one.
fn session_id(id: &str) -> Option<&str> {
    let id = id
        .strip_prefix(HarnessId::OpenCode.reserved_prefix())
        .unwrap_or(id);
    (id.starts_with("ses") && is_safe_identifier(id)).then_some(id)
}

/// Where `directory` is relative to `layout`'s worktree.
fn place(directory: &str, layout: &RepositoryLayout) -> Place {
    match plain_directory(directory) {
        Some(path) => crate::harness::place::place(path, layout),
        None => Place::Elsewhere,
    }
}

/// The title a child session is given: OpenCode's own, with the agent that
/// ran it when the title does not name it.
fn agent_title(session: &Session) -> Option<String> {
    let agent = session
        .agent
        .as_deref()
        .filter(|agent| !agent.trim().is_empty())?;
    let title = session.title.as_deref().unwrap_or_default().trim();
    Some(if title.contains(&format!("@{agent}")) {
        title.to_owned()
    } else if title.is_empty() {
        format!("@{agent} subagent")
    } else {
        format!("{title} (@{agent})")
    })
}

/// The family root of `session`, located when its start is in this
/// worktree; otherwise where it started.
fn locate_root(
    store: &Store,
    database: TrustedDatabase,
    session: Session,
    layout: &RepositoryLayout,
) -> Result<Result<Located<Source>, Place>, OpenCodeIngestError> {
    let root = store.family_root(session)?;
    match place(&root.directory, layout) {
        Place::Here => {}
        other => return Ok(Err(other)),
    }
    let parent = parent_relation(store, &root)?;
    Ok(Ok(Located {
        conversation_id: conversation(&root.id)?,
        family_root: conversation(&root.id)?,
        // A child whose parent is gone is still a subagent: no person typed
        // into it.
        role: if root.parent_id.is_some() {
            ConversationRole::Subagent
        } else {
            ConversationRole::Root
        },
        title_seed: if root.parent_id.is_some() {
            agent_title(&root)
        } else {
            None
        },
        source: Source {
            database,
            session: root.id,
            parent,
            idle_session: None,
            deadline: None,
        },
    }))
}

/// Every family whose root started in this worktree, and how many roots of
/// this repository started in another of its worktrees.
fn survey(layout: &RepositoryLayout) -> Result<(Vec<Located<Source>>, usize), OpenCodeIngestError> {
    begin_run();
    let (database, store) = open()?;
    let mut places: HashMap<String, Place> = HashMap::new();
    let mut roots: BTreeSet<String> = BTreeSet::new();
    let mut elsewhere: BTreeSet<String> = BTreeSet::new();
    let mut found = Vec::new();
    for (id, directory) in store.session_directories()? {
        let near = *places
            .entry(directory.clone())
            .or_insert_with(|| place(&directory, layout));
        if near == Place::Elsewhere || session_id(&id).is_none() {
            continue;
        }
        let Some(session) = store.session(&id)? else {
            continue;
        };
        match locate_root(&store, database.clone(), session, layout)? {
            Ok(located) => {
                if roots.insert(located.source.session.clone()) {
                    found.push(located);
                }
            }
            Err(Place::OtherWorktree) => {
                elsewhere.insert(id);
            }
            Err(_) => {}
        }
    }
    Ok((found, elsewhere.len()))
}

impl Adapter {
    fn admit(
        &self,
        request: &HookRequest,
        layout: &RepositoryLayout,
    ) -> Result<Admission<Source>, OpenCodeIngestError> {
        begin_run();
        let id = request
            .session
            .as_deref()
            .ok_or(PayloadError::Missing("session_id"))?;
        let id = session_id(id).ok_or(OpenCodeIngestError::InvalidSession)?;
        let (database, store) = open()?;
        let session = store.session(id)?.ok_or(OpenCodeIngestError::NotFound)?;
        Ok(match locate_root(&store, database, session, layout)? {
            Ok(mut located) => {
                located.source.idle_session =
                    (request.event.as_deref() == Some(IDLE_EVENT)).then(|| id.to_owned());
                located.source.deadline = Some(Instant::now() + HOOK_BUDGET);
                Admission::Ingest(located)
            }
            Err(_) => Admission::PassOver,
        })
    }
}

/// The keys of the payload the plugin and the post-commit hook send, each a
/// string or null when present.
const HOOK_PAYLOAD_KEYS: [&str; 3] = ["session_id", "hook_event_name", "cwd"];

impl HookCaller for Adapter {
    /// Only CVC's own plugin and post-commit hook run this command.
    fn classify(&self, _payload: &Map<String, Value>, _env: &dyn HookEnv) -> CallerVerdict {
        CallerVerdict::Ours { foreign_env: None }
    }

    fn request(&self, mut payload: Map<String, Value>) -> Result<HookRequest, PayloadError> {
        let mut text = Vec::with_capacity(HOOK_PAYLOAD_KEYS.len());
        for key in HOOK_PAYLOAD_KEYS {
            text.push(match payload.remove(key) {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) if !text.is_empty() => Some(text),
                Some(Value::String(_)) => None,
                Some(other) => {
                    return Err(PayloadError::Malformed {
                        harness: "OpenCode",
                        detail: format!("`{key}` is {}, not a string", json_type(&other)),
                    })
                }
            });
        }
        let [session, event, cwd]: [Option<String>; 3] =
            text.try_into().expect("one value per key");
        Ok(HookRequest {
            event,
            session,
            record: None,
            cwd: cwd.map(PathBuf::from),
            subagent: None,
            roots: Vec::new(),
            extra: Map::new(),
        })
    }

    fn check_complete(&self, request: &HookRequest) -> Result<(), PayloadError> {
        match request.session {
            Some(_) => Ok(()),
            None => Err(PayloadError::Missing("session_id")),
        }
    }

    /// The directory OpenCode runs in, which the plugin passes: it chooses
    /// the repository to look in. The session's own start, in OpenCode's
    /// database, is checked against it before anything is read
    /// ([`RecordSource::admit_hook`]).
    fn start(&self, request: &HookRequest, _env: &dyn HookEnv) -> StartLocation {
        match &request.cwd {
            Some(cwd) if cwd.is_absolute() => StartLocation::Directory(cwd.clone()),
            _ => StartLocation::Unknown,
        }
    }

    fn wants(&self, _request: &HookRequest) -> bool {
        true
    }

    fn finality(&self, event: Option<&str>) -> Finality {
        match event {
            Some(IDLE_EVENT) => Finality::Final,
            _ => Finality::Incremental,
        }
    }

    fn budget(&self, _event: Option<&str>) -> Duration {
        HOOK_BUDGET
    }

    /// The plugin reads nothing back; nothing is printed.
    fn contract(&self, _event: Option<&str>) -> OutputContract {
        OutputContract::Silent
    }

    fn stop_hint(&self) -> &'static str {
        STOP_HINT
    }
}

impl RecordSource for Adapter {
    const ID: HarnessId = HarnessId::OpenCode;
    type Source = Source;
    type Cursor = MessageCursor;
    type Window = Window;
    type Error = OpenCodeIngestError;

    fn locate_hook(
        &self,
        request: &HookRequest,
        layout: &RepositoryLayout,
    ) -> Result<Located<Source>, OpenCodeIngestError> {
        match self.admit(request, layout)? {
            Admission::Ingest(located) => Ok(located),
            Admission::PassOver => Err(OpenCodeIngestError::OtherRepository),
        }
    }

    fn admit_hook(
        &self,
        request: &HookRequest,
        layout: &RepositoryLayout,
        _foreign_env: Option<HarnessId>,
    ) -> Result<Admission<Source>, OpenCodeIngestError> {
        self.admit(request, layout)
    }

    /// OpenCode's record is its database, not a file per session.
    fn locate_file(
        &self,
        _path: &Path,
        _id: Option<&str>,
    ) -> Result<Located<Source>, OpenCodeIngestError> {
        Err(OpenCodeIngestError::Unsupported("--transcript"))
    }

    fn admit_file(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<Located<Source>, OpenCodeIngestError> {
        self.locate_file(path, id)
    }

    /// The session's family, from its root, when the root started in this
    /// repository.
    fn locate_session(
        &self,
        id: &str,
        layout: &RepositoryLayout,
    ) -> Result<Located<Source>, OpenCodeIngestError> {
        begin_run();
        let id = session_id(id).ok_or(OpenCodeIngestError::InvalidSession)?;
        let (database, store) = open()?;
        let session = store.session(id)?.ok_or(OpenCodeIngestError::NotFound)?;
        locate_root(&store, database, session, layout)?.map_err(|place| match place {
            Place::OtherWorktree => OpenCodeIngestError::OtherWorktree,
            _ => OpenCodeIngestError::OtherRepository,
        })
    }

    /// Every family whose root started in this worktree.
    fn scan(&self, layout: &RepositoryLayout) -> Result<Vec<Located<Source>>, OpenCodeIngestError> {
        Ok(survey(layout)?.0)
    }

    /// The sessions of this repository a scan here leaves to another
    /// worktree.
    fn scan_notes(&self, layout: &RepositoryLayout) -> Result<Vec<String>, OpenCodeIngestError> {
        Ok(match survey(layout)?.1 {
            0 => Vec::new(),
            1 => vec!["1 OpenCode session belongs to another worktree of this repository; run `cvc ingest opencode --scan` there".to_owned()],
            n => vec![format!("{n} OpenCode sessions belong to another worktree of this repository; run `cvc ingest opencode --scan` there")],
        })
    }

    /// The database was opened when the session was located.
    fn sniff(&self, _source: &Source) -> Sniff {
        Sniff::Ours
    }

    fn initial_cursor(&self, _located: &Located<Source>) -> MessageCursor {
        MessageCursor::start()
    }

    fn read(
        &self,
        source: &mut Source,
        from: &MessageCursor,
        context: &ReadContext<'_>,
    ) -> Result<Read<Window, MessageCursor>, OpenCodeIngestError> {
        #[cfg(test)]
        std::thread::sleep(TEST_READ_DELAY.with(std::cell::Cell::get));
        // The locator's check, again at every read.
        let (database, store) = open()?;
        if database != source.database {
            return Err(OpenCodeIngestError::DatabaseMoved);
        }
        let start = if context.rescan {
            MessageCursor::start().with_carry(from.carry())
        } else {
            from.clone()
        };
        // The session's row, its window and its children from one state of
        // the database.
        let (read, children) = store.in_one_read(|store| {
            let session = store
                .session(&source.session)?
                .ok_or(OpenCodeIngestError::NotFound)?;
            let read = store.read_messages(&session, &start, context.limit.bytes)?;
            let children: BTreeSet<String> = store.children(&session.id)?.into_iter().collect();
            Ok::<_, OpenCodeIngestError>((read, children))
        })?;
        Ok(Read {
            limited: read.limited,
            window_bytes: Some(read.bytes),
            record_len: None,
            replaced: None,
            own_history_start: None,
            // A rescan reads from the start and never commits behind the
            // cursor it was given.
            trusted: from.clone(),
            window: Window {
                went_idle: source.idle_session.as_deref() == Some(source.session.as_str()),
                read,
                from: start,
                parent: source.parent.clone(),
                children,
            },
        })
    }

    /// The root's child sessions, from the store's own rows, each in this
    /// repository; and the subagents recorded for it before.
    fn family(
        &self,
        root: &Located<Source>,
        store: &CvcStore,
    ) -> Result<FamilyRead<Source>, OpenCodeIngestError> {
        let mut family = Family::from_relations(store, HarnessId::OpenCode, &root.family_root)?;
        let (database, opencode) = open()?;
        // The family's rows from one state of the database.
        opencode.in_one_read(|opencode| {
            let Some(root_session) = opencode.session(&root.source.session)? else {
                return Ok(FamilyRead {
                    family,
                    members: Vec::new(),
                    unread: false,
                });
            };
            let worktree = fs::canonicalize(&root_session.directory).ok();
            let mut members = Vec::new();
            let walk = opencode.family_until(&root_session, root.source.deadline)?;
            for member in walk.members {
                let session = member.session;
                // A child runs in its parent's directory; one that does not is
                // not this family's here.
                let same_place = session.directory == root_session.directory
                    || fs::canonicalize(&session.directory).ok() == worktree;
                if !same_place {
                    continue;
                }
                let Ok(conversation_id) = conversation(&session.id) else {
                    continue;
                };
                family.add_member(conversation_id.clone());
                members.push(Located {
                    conversation_id,
                    family_root: root.family_root.clone(),
                    role: ConversationRole::Subagent,
                    title_seed: agent_title(&session),
                    source: Source {
                        database: database.clone(),
                        parent: parent_relation(opencode, &session)?,
                        idle_session: root.source.idle_session.clone(),
                        deadline: root.source.deadline,
                        session: session.id,
                    },
                });
            }
            Ok(FamilyRead {
                family,
                members,
                unread: !walk.complete,
            })
        })
    }

    /// The recorded responses of the family that OpenCode has since undone:
    /// their message deleted (a revert, once the person prompted again, or
    /// the session deleted) or hidden by a pending revert. Fails, so that
    /// the rescue waits, when OpenCode's database cannot be read.
    fn undone(
        &self,
        store: &CvcStore,
        family: &Family,
        deadline: Option<Instant>,
    ) -> Result<Vec<UndoneSpan>, OpenCodeIngestError> {
        let mut spans = Vec::new();
        let mut opencode: Option<Store> = None;
        for conversation_id in std::iter::once(family.root()).chain(family.members()) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(OpenCodeIngestError::OutOfTime);
            }
            let Some(id) = session_id(conversation_id) else {
                continue;
            };
            let responses =
                store.floating_harness_responses(HarnessId::OpenCode, conversation_id)?;
            if responses.is_empty() {
                continue;
            }
            if opencode.is_none() {
                opencode = Some(open()?.1);
            }
            let opencode = opencode.as_ref().expect("opened above");
            // `None`: every response is undone (the session is gone, or too
            // large to tell). The row and its messages from one state of the
            // database.
            let live = opencode.in_one_read(|opencode| {
                Ok::<_, OpenCodeIngestError>(match opencode.session(id)? {
                    Some(session) => opencode.live_message_ids(&session)?,
                    None => None,
                })
            })?;
            for (key, at) in responses {
                let message = key.strip_prefix("msg:").unwrap_or_default();
                if !live.as_ref().is_some_and(|live| live.contains(message)) {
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

    /// The planner's plan, with the parent relation the locator found and
    /// only the children whose own row names this session.
    fn plan(&self, window: &Window, input: &PlanInput<'_>) -> Plan<MessageCursor> {
        let mut plan = super::plan(&window.read, &window.from, input, window.went_idle);
        plan.parent = window.parent.clone();
        plan.children
            .retain(|child| window.children.contains(&child.agent_id));
        plan
    }
}

/// What the person must do before the plugin runs.
pub const RESTART_NOTE: &str =
    "OpenCode loads plugins when it starts: restart OpenCode for the plugin to run.";

impl Adapter {
    fn plugin_file(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
    ) -> anyhow::Result<plugin::PluginFile> {
        match scope {
            InstallScope::Project => plugin::project_file(context.layout),
            InstallScope::User => user_plugin_file(),
            InstallScope::Checkout => {
                anyhow::bail!("OpenCode's plugin is installed for the project or for the user")
            }
        }
    }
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
        let file = self.plugin_file(context, scope)?;
        let mut warnings = Vec::new();
        if scope == InstallScope::Project && !plugin::prepare_project(context.layout)? {
            warnings.push(format!(
                "Git does not ignore {}; it holds a machine-specific path and must not be committed",
                plugin::PROJECT_RELATIVE_PATH
            ));
        }
        let action = plugin::install(&file, binary)?;
        let mut notes = vec![RESTART_NOTE.to_owned()];
        if scope == InstallScope::Project {
            notes.push(
                "OpenCode loads this checkout's plugin in this checkout only: install it in each worktree you use OpenCode in, or use `--scope user`.".to_owned(),
            );
        }
        Ok(InstallOutcome {
            scope,
            location: file.path,
            action: match action {
                plugin::Action::Created => InstallAction::Created,
                plugin::Action::Updated => InstallAction::Updated,
                plugin::Action::AlreadyPresent => InstallAction::AlreadyPresent,
            },
            warnings,
            notes,
        })
    }

    /// The user's plugin needs no repository.
    fn uninstall_without_repository(
        &self,
        scope: InstallScope,
    ) -> Option<anyhow::Result<UninstallOutcome>> {
        (scope == InstallScope::User).then(|| {
            let file = user_plugin_file()?;
            let removed = plugin::uninstall(&file)?;
            Ok(UninstallOutcome {
                scope,
                location: file.path,
                removed: usize::from(removed),
                deleted_file: removed,
                notes: Vec::new(),
            })
        })
    }

    fn uninstall(
        &self,
        context: &InstallContext<'_>,
        scope: InstallScope,
    ) -> anyhow::Result<UninstallOutcome> {
        let file = self.plugin_file(context, scope)?;
        let removed = plugin::uninstall(&file)?;
        Ok(UninstallOutcome {
            scope,
            location: file.path,
            removed: usize::from(removed),
            deleted_file: removed,
            notes: Vec::new(),
        })
    }

    fn status(&self, context: &InstallContext<'_>) -> anyhow::Result<HarnessStatus> {
        let mut status = HarnessStatus::default();
        for scope in self.scopes() {
            match self.plugin_file(context, *scope) {
                Ok(file) => {
                    if let Some(binary) = plugin::installed(&file) {
                        if let Some(problem) = crate::claude_code::settings::binary_problem(&binary)
                        {
                            status
                                .problems
                                .push(format!("the plugin's cvc binary {problem}"));
                        }
                        status.binary.get_or_insert(binary);
                        status.installed.push(*scope);
                    }
                }
                Err(error) => status.problems.push(error.to_string()),
            }
        }
        // OpenCode loads a checkout's plugin in that checkout only, so each
        // worktree is reported.
        let worktrees = worktree_plugins(context.layout);
        for (worktree, installed) in &worktrees {
            // A worktree nested inside another checkout also loads that
            // checkout's plugin.
            let nested_in = worktrees
                .iter()
                .find(|(other, other_installed)| {
                    *other_installed && other != worktree && worktree.starts_with(other)
                })
                .map(|(other, _)| other);
            status.notes.push(match (installed, nested_in) {
                (true, _) => format!("worktree {}: plugin installed", worktree.display()),
                (false, Some(other)) => format!(
                    "worktree {}: plugin not installed, but OpenCode also loads the plugin of {}, which it is inside",
                    worktree.display(),
                    other.display()
                ),
                (false, None) => format!("worktree {}: plugin not installed", worktree.display()),
            });
        }
        if !status.installed.is_empty() {
            status.notes.push(
                "CVC reads OpenCode's database read-only, its write-ahead log too while OpenCode runs; if a session looks incomplete after OpenCode closes, run `cvc ingest opencode --scan` to catch up".to_owned(),
            );
        }
        Ok(status)
    }
}

/// Each checkout of `layout`'s repository (the main one, then the linked
/// ones by name), with whether CVC's plugin is in it.
fn worktree_plugins(layout: &RepositoryLayout) -> Vec<(PathBuf, bool)> {
    let Ok(repository) = git2::Repository::open(layout.common_git_dir()) else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = repository
        .workdir()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    if let Ok(names) = repository.worktrees() {
        let mut names: Vec<&str> = names.iter().flatten().collect();
        names.sort_unstable();
        for name in names {
            if let Ok(worktree) = repository.find_worktree(name) {
                roots.push(worktree.path().to_path_buf());
            }
        }
    }
    roots
        .into_iter()
        .map(|root| {
            let root = fs::canonicalize(&root).unwrap_or(root);
            let file = plugin::PluginFile {
                base: root.join(".opencode"),
                dir: root.join(".opencode").join("plugins"),
                path: root.join(plugin::PROJECT_RELATIVE_PATH),
            };
            let installed = plugin::installed(&file).is_some();
            (root, installed)
        })
        .collect()
}

#[cfg(test)]
mod tests;
