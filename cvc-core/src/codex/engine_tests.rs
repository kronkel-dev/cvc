//! The Codex planner through the shared engine and store (public issues 191
//! and 192), before the Codex adapter exists (#190).
//!
//! `StandIn` is the least a reader can be: it reads a rollout file whole,
//! builds the window with [`RolloutWindow::from_record`] and plans it with
//! [`crate::codex::plan`]. It is registered for Codex on the test's own thread
//! ([`crate::harness::test_registry`], which exists in this crate's unit tests
//! only), as `port_tests` registers its fake. Codex cannot be acknowledged in
//! this build (it has no notice yet), so the fixture writes the channel into
//! `privacy.json`, as an acknowledgement given by a build that can capture
//! Codex would. The rollouts are the synthetic fixtures of
//! `tests/fixtures/codex/`.
use crate::codex::{self, CodexError, RolloutWindow, ThreadMeta};
use crate::db::{CvcStore, DbError};
use crate::harness::adapter::{
    CallerVerdict, FamilyRead, HarnessStatus, HookCaller, HookEnv, HookRequest, InstallContext,
    InstallOutcome, InstallScope, Installer, Located, OutputContract, PayloadError, Planner, Read,
    ReadContext, RecordSource, Sniff, StartLocation, UninstallOutcome,
};
use crate::harness::candidate::{ConversationRole, Finality, Plan, PlanInput};
use crate::harness::cursor::JsonlCursor;
use crate::harness::drift::DriftRule;
use crate::harness::engine::{self, EngineError, EngineOptions, EngineReport};
use crate::harness::family::Family;
use crate::harness::{derived_interaction_id, test_registry, HarnessId};
use crate::privacy::{self, PreparedPolicy};
use crate::repository::RepositoryLayout;
use git2::{Repository, Signature, Time};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

#[derive(Debug, Default, Clone, Copy)]
struct StandIn;

#[derive(Debug, thiserror::Error)]
enum StandInError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Codex(#[from] CodexError),
    #[error("not offered")]
    Unsupported,
}

impl HookCaller for StandIn {
    fn classify(&self, _payload: &Map<String, Value>, _env: &dyn HookEnv) -> CallerVerdict {
        CallerVerdict::Ours { foreign_env: None }
    }
    fn request(&self, _payload: Map<String, Value>) -> Result<HookRequest, PayloadError> {
        Ok(HookRequest::default())
    }
    fn start(&self, _request: &HookRequest, _env: &dyn HookEnv) -> StartLocation {
        StartLocation::Unknown
    }
    fn wants(&self, _request: &HookRequest) -> bool {
        true
    }
    fn finality(&self, _event: Option<&str>) -> Finality {
        Finality::Final
    }
    fn budget(&self, _event: Option<&str>) -> Duration {
        Duration::from_secs(20)
    }
    fn contract(&self, _event: Option<&str>) -> OutputContract {
        OutputContract::Silent
    }
    fn stop_hint(&self) -> &'static str {
        ""
    }
}

impl RecordSource for StandIn {
    const ID: HarnessId = HarnessId::Codex;
    type Source = PathBuf;
    type Cursor = JsonlCursor;
    type Window = RolloutWindow;
    type Error = StandInError;

    fn locate_hook(
        &self,
        _request: &HookRequest,
        _layout: &RepositoryLayout,
    ) -> Result<Located<PathBuf>, StandInError> {
        Err(StandInError::Unsupported)
    }
    /// The rollout at `path`, under its own thread's conversation, in the
    /// family of its root thread (`session_meta.session_id`).
    fn locate_file(
        &self,
        path: &Path,
        _id: Option<&str>,
    ) -> Result<Located<PathBuf>, StandInError> {
        let bytes = fs::read(path)?;
        let (first, _) = codex::rollout::first_line(&bytes).ok_or(CodexError::Incomplete)?;
        let meta = ThreadMeta::from_first_line(first)?;
        let conversation_id = meta
            .conversation_id()
            .map_err(|_| StandInError::Unsupported)?;
        let family_root = HarnessId::Codex
            .conversation_id(&meta.session_id)
            .map_err(|_| StandInError::Unsupported)?;
        Ok(Located {
            conversation_id,
            family_root,
            role: if meta.is_subagent() {
                ConversationRole::Subagent
            } else {
                ConversationRole::Root
            },
            source: path.to_path_buf(),
            title_seed: meta.title_seed(),
        })
    }
    fn locate_session(
        &self,
        _id: &str,
        _layout: &RepositoryLayout,
    ) -> Result<Located<PathBuf>, StandInError> {
        Err(StandInError::Unsupported)
    }
    fn scan(&self, _layout: &RepositoryLayout) -> Result<Vec<Located<PathBuf>>, StandInError> {
        Ok(Vec::new())
    }
    fn sniff(&self, _source: &PathBuf) -> Sniff {
        Sniff::Ours
    }
    fn initial_cursor(&self, located: &Located<PathBuf>) -> JsonlCursor {
        JsonlCursor::start(located.source.to_string_lossy())
    }
    /// The recorded family, with every member whose `<thread id>.jsonl` is
    /// beside the root's rollout to be read in this run.
    fn family(
        &self,
        root: &Located<PathBuf>,
        store: &CvcStore,
    ) -> Result<FamilyRead<PathBuf>, StandInError> {
        let family = Family::from_relations(store, Self::ID, &root.family_root)?;
        let directory = root.source.parent().unwrap();
        let members = family
            .members()
            .filter_map(|id| {
                let thread = id.strip_prefix("codex:")?;
                let path = directory.join(format!("{thread}.jsonl"));
                self.locate_file(&path, None).ok()
            })
            .collect();
        Ok(FamilyRead { family, members })
    }
    fn read(
        &self,
        source: &mut PathBuf,
        from: &JsonlCursor,
        context: &ReadContext<'_>,
    ) -> Result<Read<RolloutWindow, JsonlCursor>, StandInError> {
        let bytes = fs::read(source)?;
        let from = if context.rescan {
            from.at(0)
        } else {
            from.clone()
        };
        let window = RolloutWindow::from_record(&bytes, &from, context.limit.bytes)?;
        Ok(Read {
            trusted: from.clone(),
            replaced: None,
            record_len: Some(bytes.len() as u64),
            limited: window.limited,
            window_bytes: Some(window.end - from.byte_offset),
            own_history_start: window.meta.own_history_start(),
            window,
        })
    }
}

impl Planner for StandIn {
    const DRIFT: DriftRule = codex::DRIFT;
    const DEFAULT_TITLE: &'static str = codex::DEFAULT_TITLE;

    fn plan(&self, window: &RolloutWindow, input: &PlanInput<'_>) -> Plan<JsonlCursor> {
        codex::plan(window, input)
    }
}

impl Installer for StandIn {
    fn scopes(&self) -> &'static [InstallScope] {
        &[]
    }
    fn install(
        &self,
        _context: &InstallContext<'_>,
        _scope: InstallScope,
        _binary: &Path,
    ) -> anyhow::Result<InstallOutcome> {
        anyhow::bail!("not offered")
    }
    fn uninstall(
        &self,
        _context: &InstallContext<'_>,
        _scope: InstallScope,
    ) -> anyhow::Result<UninstallOutcome> {
        anyhow::bail!("not offered")
    }
    fn status(&self, _context: &InstallContext<'_>) -> anyhow::Result<HarnessStatus> {
        Ok(HarnessStatus::default())
    }
}

/// 2026-01-01T00:00:00Z, the clock of every fixture.
const T0: i64 = 1_767_225_600;
const ROOT_THREAD: &str = "00000000-0000-7000-8000-00000000c010";
const CHILD: &str = "00000000-0000-7000-8000-00000000c011";
const GRANDCHILD: &str = "00000000-0000-7000-8000-00000000c012";

struct Fixture {
    _temp: TempDir,
    layout: RepositoryLayout,
    store: CvcStore,
    policy: PreparedPolicy,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        test_registry::register::<StandIn>();
        let temp = TempDir::new().unwrap();
        drop(Repository::init(temp.path()).unwrap());
        let layout = RepositoryLayout::discover(temp.path()).unwrap();
        let root = layout.worktree_root().unwrap().to_path_buf();
        let store = CvcStore::open(layout.db_path()).unwrap();
        let policy = PreparedPolicy::load(&root).unwrap();
        privacy::acknowledge_capture(layout.repository()).unwrap();
        let path = layout.cvc_dir().join("privacy.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state["capture_acknowledged_channels"]
            .as_array_mut()
            .unwrap()
            .push(json!("codex"));
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        Self {
            _temp: temp,
            layout,
            store,
            policy,
            root,
        }
    }

    /// The fixture `scenario`, written beside the repository as
    /// `<thread id>.jsonl`, with `__WORKTREE__` and `__COMMIT__` filled in.
    fn rollout(&self, scenario: &str, commit: &str) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/codex")
            .join(scenario);
        let text = fs::read_to_string(source)
            .unwrap()
            .replace("__WORKTREE__", self.root.to_str().unwrap())
            .replace("__COMMIT__", commit);
        let (first, _) = codex::rollout::first_line(text.as_bytes()).unwrap();
        let thread = ThreadMeta::from_first_line(first).unwrap().thread_id;
        let directory = self.root.join("rollouts");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!("{thread}.jsonl"));
        fs::write(&path, text).unwrap();
        path
    }

    fn ingest(
        &self,
        path: &Path,
        rescan: bool,
    ) -> Result<EngineReport<JsonlCursor>, EngineError<StandInError>> {
        let located = StandIn.locate_file(path, None).unwrap();
        engine::ingest(
            &StandIn,
            &self.layout,
            &self.store,
            &self.policy,
            located,
            EngineOptions {
                lock_wait: Duration::from_secs(5),
                ..EngineOptions::operator(Finality::Final, rescan)
            },
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(self.layout.db_path()).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn commit(&self, seconds: i64) -> String {
        let repo = self.layout.repository();
        let signature = Signature::new(
            "Fixture",
            "fixture@example.invalid",
            &Time::new(T0 + seconds, 0),
        )
        .unwrap();
        let tree = repo.treebuilder(None).unwrap().write().unwrap();
        let tree = repo.find_tree(tree).unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "work", &tree, &[])
            .unwrap()
            .to_string()
    }

    fn links_of(&self, thread: &str, key: &str) -> Vec<String> {
        let id = derived_interaction_id(HarnessId::Codex, &format!("codex:{thread}"), key);
        self.conn()
            .prepare("SELECT git_commit_hash FROM artifact_links WHERE interaction_id=?1")
            .unwrap()
            .query_map(params![id.as_str()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

#[test]
fn reingest_with_an_unchanged_cursor_creates_no_duplicates() {
    let fixture = Fixture::new();
    let path = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let first = fixture.ingest(&path, false).unwrap();
    assert_eq!(first.root.inserted, 3);
    assert_eq!(
        first.root.conversation_id,
        "codex:00000000-0000-7000-8000-00000000c002"
    );
    assert_eq!(first.root.unrecorded, ["HologramItem"]);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM interactions"), 3);
    let sources = fixture.count(
        "SELECT COUNT(*) FROM interactions WHERE capture_source='codex' AND conversation_id LIKE 'codex:%'",
    );
    assert_eq!(sources, 3);

    // Again from the stored cursor: the last response is read again and is
    // already there; nothing new, and the cursor does not move.
    let again = fixture.ingest(&path, false).unwrap();
    assert_eq!(again.root.inserted, 0);
    assert_eq!(again.root.cursor, first.root.cursor);
    // From the start: every response is already there.
    let rescanned = fixture.ingest(&path, true).unwrap();
    assert_eq!(
        (rescanned.root.inserted, rescanned.root.already_present),
        (0, 3)
    );
    assert_eq!(rescanned.root.cursor, first.root.cursor);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM interactions"), 3);

    // The reasoning is stored as a provider summary, behind its marker.
    let id = derived_interaction_id(
        HarnessId::Codex,
        "codex:00000000-0000-7000-8000-00000000c002",
        "resp:resp_fixture_2",
    );
    let cot: String = fixture
        .conn()
        .query_row(
            "SELECT model_cot FROM interactions WHERE id=?1",
            params![id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(matches!(
        crate::reasoning::read(&id, &cot),
        crate::reasoning::ReasoningView::Verified {
            kind: crate::reasoning::ReasoningKind::ProviderSummary,
            ..
        }
    ));
}

/// #192: the children are related to their own parents, a nested child to
/// its parent and not the root, and a commit a child made is linked to the
/// child's response from the child's own record.
#[test]
fn a_family_is_related_and_a_commit_made_by_a_child_is_linked() {
    let fixture = Fixture::new();
    let commit = fixture.commit(30);
    let root = fixture.rollout("v0.160.1/family-root.jsonl", &commit);
    fixture.rollout("v0.160.1/family-child.jsonl", &commit);
    fixture.rollout("v0.160.1/family-grandchild.jsonl", &commit);

    // The first run knows the child from the root's record; reading the
    // child names the grandchild, which the next run reads.
    fixture.ingest(&root, false).unwrap();
    let report = fixture.ingest(&root, false).unwrap();
    assert!(!report.rescue_skipped);

    let relations: Vec<(String, String, String)> = fixture
        .conn()
        .prepare("SELECT child_id, parent_id, kind FROM conversation_relations ORDER BY child_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        relations,
        [
            (
                format!("codex:{CHILD}"),
                format!("codex:{ROOT_THREAD}"),
                "subagent".into()
            ),
            (
                format!("codex:{GRANDCHILD}"),
                format!("codex:{CHILD}"),
                "subagent".into()
            ),
        ]
    );
    // The child's inherited prefix is not recorded under it.
    let child_rows = fixture.count(&format!(
        "SELECT COUNT(*) FROM interactions WHERE conversation_id='codex:{CHILD}'"
    ));
    assert_eq!(child_rows, 3);
    // The grandchild's commit links its own committing response.
    assert_eq!(fixture.links_of(GRANDCHILD, "resp:resp_b_1"), [commit]);
}

/// A response larger than a batch: the engine grows the window until it
/// closes (the planner never closes a response early), and records what one
/// whole read records.
#[test]
fn batches_smaller_than_a_response_still_record_every_response() {
    let fixture = Fixture::new();
    let path = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let located = StandIn.locate_file(&path, None).unwrap();
    let report = engine::ingest(
        &StandIn,
        &fixture.layout,
        &fixture.store,
        &fixture.policy,
        located,
        EngineOptions {
            lock_wait: Duration::from_secs(5),
            batch: crate::harness::adapter::ReadLimit {
                bytes: Some(64),
                units: None,
            },
            ..EngineOptions::operator(Finality::Final, false)
        },
    )
    .unwrap();
    assert_eq!(report.root.inserted, 3);
    assert_eq!(report.root.cursor.byte_offset, {
        let whole = Fixture::new();
        let path = whole.rollout("v0.160.1/paginated.jsonl", "");
        whole.ingest(&path, false).unwrap().root.cursor.byte_offset
    });
}
