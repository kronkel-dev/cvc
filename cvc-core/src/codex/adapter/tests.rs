//! The Codex adapter through the shared engine and store, against a
//! synthetic `CODEX_HOME` (public issues 190, 191 and 192).
//!
//! Every rollout is one of the synthetic fixtures of `tests/fixtures/codex/`,
//! written into a temporary Codex home's `sessions/` under the file name
//! Codex gives it, with `__WORKTREE__` and `__COMMIT__` filled in. Codex's
//! index, where a test needs one, is a synthetic `state_5.sqlite` with only
//! the columns the adapter reads. Nothing here reads the real `~/.codex`.
use super::*;
use crate::codex::index::write_test_index;
use crate::harness::adapter::{HookRequest, ReadLimit};
use crate::harness::engine::{self, EngineError, EngineOptions, EngineReport};
use crate::harness::{derived_interaction_id, HarnessId};
use crate::privacy::{self, PreparedPolicy};
use git2::{Repository, Signature, Time};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use tempfile::TempDir;

/// 2026-01-01T00:00:00Z, the clock of every fixture.
const T0: i64 = 1_767_225_600;
const ROOT_THREAD: &str = "00000000-0000-7000-8000-00000000c010";
const CHILD: &str = "00000000-0000-7000-8000-00000000c011";
const GRANDCHILD: &str = "00000000-0000-7000-8000-00000000c012";
const PAGINATED: &str = "00000000-0000-7000-8000-00000000c002";
const DAY: &str = "sessions/2026/01/01";

struct Fixture {
    _temp: TempDir,
    _codex_temp: TempDir,
    home: CodexHome,
    layout: RepositoryLayout,
    store: CvcStore,
    policy: PreparedPolicy,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        TEST_HOME.with(|home| *home.borrow_mut() = None);
    }
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        drop(Repository::init(temp.path()).unwrap());
        let layout = RepositoryLayout::discover(temp.path()).unwrap();
        let root = layout.worktree_root().unwrap().to_path_buf();
        let store = CvcStore::open(layout.db_path()).unwrap();
        let policy = PreparedPolicy::load(&root).unwrap();
        privacy::acknowledge_capture_channels(
            layout.repository(),
            &[crate::harness::PassiveChannel::Harness(HarnessId::Codex)],
        )
        .unwrap();
        let codex_temp = TempDir::new().unwrap();
        let home = CodexHome::at(codex_temp.path().join("codex"));
        fs::create_dir_all(home.root().join(DAY)).unwrap();
        fs::create_dir_all(home.root().join("archived_sessions")).unwrap();
        TEST_HOME.with(|test| *test.borrow_mut() = Some(home.clone()));
        Self {
            _temp: temp,
            _codex_temp: codex_temp,
            home,
            layout,
            store,
            policy,
            root,
        }
    }

    fn fixture_text(&self, scenario: &str, commit: &str) -> String {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/codex")
            .join(scenario);
        fs::read_to_string(source)
            .unwrap()
            .replace("__WORKTREE__", self.root.to_str().unwrap())
            .replace("__COMMIT__", commit)
    }

    /// The rollout file name Codex gives `thread`.
    fn name(thread: &str) -> String {
        format!("rollout-2026-01-01T00-00-00-{thread}.jsonl")
    }

    /// The fixture `scenario` as a live rollout in the Codex home.
    fn rollout(&self, scenario: &str, commit: &str) -> PathBuf {
        let text = self.fixture_text(scenario, commit);
        let (first, _) = super::super::rollout::first_line(text.as_bytes()).unwrap();
        let thread = ThreadMeta::from_first_line(first).unwrap().thread_id;
        let path = self.home.root().join(DAY).join(Self::name(&thread));
        fs::write(&path, text).unwrap();
        fs::canonicalize(path).unwrap()
    }

    fn ingest_located(
        &self,
        located: Located<Source>,
        rescan: bool,
    ) -> Result<EngineReport<JsonlCursor>, EngineError<CodexIngestError>> {
        engine::ingest(
            &Adapter,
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

    fn ingest(
        &self,
        path: &Path,
        rescan: bool,
    ) -> Result<EngineReport<JsonlCursor>, EngineError<CodexIngestError>> {
        let located = Adapter.admit_file(path, None).unwrap();
        self.ingest_located(located, rescan)
    }

    /// A hook run's admission and ingest for `payload`.
    fn hook(
        &self,
        payload: Value,
    ) -> Result<Option<EngineReport<JsonlCursor>>, EngineError<CodexIngestError>> {
        let Value::Object(payload) = payload else {
            unreachable!()
        };
        let request = crate::harness::adapter::hook_request(&Adapter, payload).unwrap();
        match Adapter.admit_hook(&request, &self.layout, None).unwrap() {
            Admission::Ingest(located) => self.ingest_located(located, false).map(Some),
            Admission::PassOver => Ok(None),
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(self.layout.db_path()).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn rows_of(&self, thread: &str) -> i64 {
        self.count(&format!(
            "SELECT COUNT(*) FROM interactions WHERE conversation_id='codex:{thread}'"
        ))
    }

    /// The relation recorded for `thread`, if any.
    fn parent_of(&self, thread: &str) -> Option<String> {
        self.relations()
            .into_iter()
            .find(|(child, _, _)| *child == format!("codex:{thread}"))
            .map(|(_, parent, _)| parent)
    }

    fn relations(&self) -> Vec<(String, String, String)> {
        self.conn()
            .prepare(
                "SELECT child_id, parent_id, evidence FROM conversation_relations ORDER BY child_id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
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
        self.links_of_id(&id.to_string())
    }

    fn links_of_id(&self, id: &str) -> Vec<String> {
        self.conn()
            .prepare("SELECT git_commit_hash FROM artifact_links WHERE interaction_id=?1")
            .unwrap()
            .query_map(params![id], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn epoch_of(&self, thread: &str) -> (u64, Option<String>) {
        let stored = self
            .store
            .harness_cursor(HarnessId::Codex, &format!("codex:{thread}"))
            .unwrap()
            .unwrap();
        (
            stored.epoch,
            stored
                .state
                .get("epoch_reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        )
    }
}

#[test]
fn reingest_with_an_unchanged_cursor_creates_no_duplicates() {
    let fixture = Fixture::new();
    let path = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let first = fixture.ingest(&path, false).unwrap();
    assert_eq!(first.root.inserted, 3);
    assert_eq!(first.root.conversation_id, format!("codex:{PAGINATED}"));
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
        &format!("codex:{PAGINATED}"),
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
    assert_eq!(
        fixture
            .relations()
            .into_iter()
            .map(|(child, parent, _)| (child, parent))
            .collect::<Vec<_>>(),
        [
            (format!("codex:{CHILD}"), format!("codex:{ROOT_THREAD}")),
            (format!("codex:{GRANDCHILD}"), format!("codex:{CHILD}")),
        ]
    );
    // The child's inherited prefix is not recorded under it.
    assert_eq!(fixture.rows_of(CHILD), 3);
    // The grandchild's commit links its own committing response.
    assert_eq!(fixture.links_of(GRANDCHILD, "resp:resp_b_1"), [commit]);
}

/// Codex's index finds the whole family in one run, through
/// `thread_spawn_edges`.
#[test]
fn the_index_finds_every_descendant_in_one_run() {
    let fixture = Fixture::new();
    let root = fixture.rollout("v0.160.1/family-root.jsonl", "");
    let child = fixture.rollout("v0.160.1/family-child.jsonl", "");
    let grandchild = fixture.rollout("v0.160.1/family-grandchild.jsonl", "");
    write_test_index(
        &fixture.home,
        &[
            (ROOT_THREAD, root.as_path(), fixture.root.as_path()),
            (CHILD, child.as_path(), fixture.root.as_path()),
            (GRANDCHILD, grandchild.as_path(), fixture.root.as_path()),
        ],
        &[(ROOT_THREAD, CHILD), (CHILD, GRANDCHILD)],
    );
    let report = fixture.ingest(&root, false).unwrap();
    assert_eq!(report.members.len(), 2);
    assert!(fixture.rows_of(GRANDCHILD) > 0);
    assert_eq!(fixture.relations().len(), 2);
}

/// A response larger than a batch: the engine grows the window until it
/// closes (the planner never closes a response early), and records what one
/// whole read records.
#[test]
fn batches_smaller_than_a_response_still_record_every_response() {
    let fixture = Fixture::new();
    let path = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let located = Adapter.admit_file(&path, None).unwrap();
    let report = engine::ingest(
        &Adapter,
        &fixture.layout,
        &fixture.store,
        &fixture.policy,
        located,
        EngineOptions {
            lock_wait: Duration::from_secs(5),
            batch: ReadLimit {
                bytes: Some(64),
                units: None,
            },
            ..EngineOptions::operator(Finality::Final, false)
        },
    )
    .unwrap();
    assert_eq!(report.root.inserted, 3);
    let whole = Fixture::new();
    let path = whole.rollout("v0.160.1/paginated.jsonl", "");
    assert_eq!(
        report.root.cursor.byte_offset,
        whole.ingest(&path, false).unwrap().root.cursor.byte_offset
    );
}

/// The locator reads only Codex's own session records.
#[test]
fn the_locator_reads_only_codexs_own_session_records() {
    let fixture = Fixture::new();
    let text = fixture.fixture_text("v0.160.1/paginated.jsonl", "");
    let other_dir = TempDir::new().unwrap();
    let elsewhere_file = other_dir.path().join(Fixture::name(PAGINATED));
    fs::write(&elsewhere_file, &text).unwrap();
    let beside = fixture.home.root().join(Fixture::name(PAGINATED));
    fs::write(&beside, &text).unwrap();
    for path in [&elsewhere_file, &beside] {
        assert!(matches!(
            Adapter.admit_file(path, None),
            Err(CodexIngestError::NotASessionRecord(_))
        ));
        let request = HookRequest {
            session: Some(PAGINATED.into()),
            record: Some(path.clone()),
            ..HookRequest::default()
        };
        assert!(matches!(
            Adapter.admit_hook(&request, &fixture.layout, None),
            Err(CodexIngestError::NotASessionRecord(_))
        ));
        // The hook's start is not read from it either.
        let env: HashMap<String, OsString> =
            [("CODEX_HOME".to_owned(), OsString::from(fixture.home.root()))].into();
        assert_eq!(Adapter.start(&request, &env), StartLocation::NotNameable);
    }
    assert_eq!(fixture.count("SELECT COUNT(*) FROM interactions"), 0);
}

#[cfg(unix)]
#[test]
fn the_locator_reads_only_codexs_own_session_records_through_links_too() {
    let fixture = Fixture::new();
    let other_dir = TempDir::new().unwrap();
    let elsewhere_file = other_dir.path().join(Fixture::name(PAGINATED));
    fs::write(
        &elsewhere_file,
        fixture.fixture_text("v0.160.1/paginated.jsonl", ""),
    )
    .unwrap();
    let link = fixture.home.root().join(DAY).join(Fixture::name(PAGINATED));
    std::os::unix::fs::symlink(&elsewhere_file, &link).unwrap();
    assert!(matches!(
        Adapter.admit_file(&link, None),
        Err(CodexIngestError::NotASessionRecord(_))
    ));
    // Checked again when it is read.
    fs::remove_file(&link).unwrap();
    let path = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let located = Adapter.admit_file(&path, None).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&elsewhere_file, &path).unwrap();
    assert!(matches!(
        fixture.ingest_located(located, false),
        Err(EngineError::Adapter(CodexIngestError::NotASessionRecord(_)))
    ));
    assert_eq!(fixture.count("SELECT COUNT(*) FROM interactions"), 0);
}

/// A subagent's parent relation comes from Codex's own session records.
#[test]
fn a_childs_parent_relation_comes_from_codexs_own_records() {
    let fixture = Fixture::new();
    let child = fixture.rollout("v0.160.1/family-child.jsonl", "");
    let located = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(located.family_root, located.conversation_id);
    assert_eq!(located.role, ConversationRole::Root);
    let report = fixture.ingest_located(located, false).unwrap();
    assert!(report.root.inserted > 0);
    assert_eq!(fixture.parent_of(CHILD), None);
    // Its text is still a delegated task, never a person's prompt.
    let prompts: Vec<String> = fixture
        .conn()
        .prepare("SELECT user_prompt FROM interactions")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(prompts
        .iter()
        .all(|prompt| !prompt.contains("[prompt ~cvc-")));

    let impostor = fixture
        .fixture_text("v0.160.1/paginated.jsonl", "")
        .replace(PAGINATED, ROOT_THREAD);
    fs::write(
        fixture
            .home
            .root()
            .join(DAY)
            .join(Fixture::name(ROOT_THREAD)),
        impostor,
    )
    .unwrap();
    let again = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(again.family_root, again.conversation_id);
    fixture.ingest_located(again, false).unwrap();
    assert_eq!(fixture.parent_of(CHILD), None);

    // With Codex's index.
    write_test_index(&fixture.home, &[], &[(ROOT_THREAD, CHILD)]);
    let indexed = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(indexed.family_root, format!("codex:{ROOT_THREAD}"));
    fixture.ingest_located(indexed, true).unwrap();
    assert_eq!(
        fixture.parent_of(CHILD),
        Some(format!("codex:{ROOT_THREAD}"))
    );
}

#[test]
fn a_relation_the_index_contradicts_is_not_recorded() {
    let fixture = Fixture::new();
    let child = fixture.rollout("v0.160.1/family-child.jsonl", "");
    write_test_index(&fixture.home, &[], &[(GRANDCHILD, CHILD)]);
    let located = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(located.family_root, located.conversation_id);
    fixture.ingest_located(located, false).unwrap();
    assert_eq!(fixture.parent_of(CHILD), None);
}

/// A thread Codex archived is followed through its index to
/// `archived_sessions/`, and compressed, and read on from its cursor.
#[test]
fn an_archived_and_compressed_rollout_is_followed_from_its_cursor() {
    let fixture = Fixture::new();
    let live = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let first = fixture.ingest(&live, false).unwrap();
    assert_eq!(first.root.inserted, 3);

    let archived = fixture
        .home
        .root()
        .join("archived_sessions")
        .join(format!("{}.zst", Fixture::name(PAGINATED)));
    let compressed = ruzstd::encoding::compress_to_vec(
        fs::read(&live).unwrap().as_slice(),
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    fs::write(&archived, compressed).unwrap();
    fs::remove_file(&live).unwrap();
    write_test_index(
        &fixture.home,
        &[(PAGINATED, archived.as_path(), fixture.root.as_path())],
        &[],
    );
    let located = Adapter
        .locate_session(&format!("codex:{PAGINATED}"), &fixture.layout)
        .unwrap();
    assert!(located.source.rollout.compressed);
    let moved = fixture.ingest_located(located, false).unwrap();
    assert_eq!(moved.root.inserted, 0);
    assert_eq!(moved.root.cursor.byte_offset, first.root.cursor.byte_offset);
    assert_eq!(moved.root.cursor.file_id, first.root.cursor.file_id);
    assert_eq!(fixture.epoch_of(PAGINATED), (0, None));
    assert_eq!(fixture.count("SELECT COUNT(*) FROM interactions"), 3);
}

/// A reverted thread's new rollout opens the next epoch and records only
/// its own history.
#[test]
fn a_reverted_rollout_opens_the_next_epoch() {
    let fixture = Fixture::new();
    let reverted = fixture.fixture_text("v0.160.1/reverted.jsonl", "");
    let (first, _) = super::super::rollout::first_line(reverted.as_bytes()).unwrap();
    let mut meta: Value = serde_json::from_slice(first).unwrap();
    let thread = meta["payload"]["id"].as_str().unwrap().to_owned();
    meta["payload"]
        .as_object_mut()
        .unwrap()
        .remove("history_base");
    let original = reverted.replacen(std::str::from_utf8(first).unwrap(), &meta.to_string(), 1);
    let path = fixture.home.root().join(DAY).join(Fixture::name(&thread));
    fs::write(&path, &original).unwrap();
    fixture.ingest(&path, false).unwrap();
    let before = fixture.rows_of(&thread);
    assert_eq!(fixture.epoch_of(&thread).0, 0);

    fs::write(&path, &reverted).unwrap();
    fixture.ingest(&path, false).unwrap();
    assert_eq!(fixture.epoch_of(&thread), (1, Some("reverted".to_owned())));
    // The inherited prefix was never the thread's own: nothing new comes of
    // it, and what the revert kept is not recorded twice.
    assert_eq!(fixture.rows_of(&thread), before);
}

/// A hook run ingests the session's root, from a child's rollout too, and
/// the child a `SubagentStop` names.
#[test]
fn a_hook_ingests_the_root_and_the_child_it_names() {
    let fixture = Fixture::new();
    let root = fixture.rollout("v0.160.1/family-root.jsonl", "");
    let child = fixture.rollout("v0.160.1/family-child.jsonl", "");
    let report = fixture
        .hook(json!({
            "session_id": ROOT_THREAD,
            "transcript_path": root,
            "cwd": fixture.root,
            "hook_event_name": "SubagentStop",
            "agent_id": CHILD,
            "agent_type": "worker",
            "agent_transcript_path": child,
        }))
        .unwrap()
        .unwrap();
    assert_eq!(report.root.conversation_id, format!("codex:{ROOT_THREAD}"));
    assert_eq!(fixture.rows_of(CHILD), 3);

    // From the child's own rollout: the run is still the root's.
    let again = fixture
        .hook(json!({
            "session_id": ROOT_THREAD,
            "transcript_path": child,
            "hook_event_name": "PostToolUse",
            "agent_id": CHILD,
        }))
        .unwrap()
        .unwrap();
    assert_eq!(again.root.conversation_id, format!("codex:{ROOT_THREAD}"));

    // Another session's rollout is refused.
    let request = HookRequest {
        session: Some("someone-else".into()),
        record: Some(root.clone()),
        ..HookRequest::default()
    };
    assert!(matches!(
        Adapter.admit_hook(&request, &fixture.layout, None),
        Err(CodexIngestError::OtherSession)
    ));
}

#[test]
fn a_subagent_stop_alone_adds_no_child_to_a_family() {
    let fixture = Fixture::new();
    let root = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let named = fixture
        .fixture_text("v0.160.1/family-child.jsonl", "")
        .replace(ROOT_THREAD, PAGINATED);
    let child = fixture.home.root().join(DAY).join(Fixture::name(CHILD));
    fs::write(&child, named).unwrap();
    fixture
        .hook(json!({
            "session_id": PAGINATED,
            "transcript_path": root,
            "hook_event_name": "SubagentStop",
            "agent_id": CHILD,
            "agent_transcript_path": child,
        }))
        .unwrap()
        .unwrap();
    assert_eq!(fixture.rows_of(CHILD), 0);
    assert!(fixture.relations().is_empty());
}

/// A scan finds the threads that started in this repository and that no
/// root's family reaches.
#[test]
fn a_scan_finds_the_threads_no_root_reaches() {
    let fixture = Fixture::new();
    fixture.rollout("v0.160.1/family-root.jsonl", "");
    fixture.rollout("v0.160.1/family-child.jsonl", "");
    fixture.rollout("v0.160.1/paginated.jsonl", "");
    fixture.rollout("v0.160.1/guardian-thread.jsonl", "");
    // Elsewhere: not this repository's.
    let other = TempDir::new().unwrap();
    let elsewhere = fixture
        .fixture_text("v0.160.1/review-thread.jsonl", "")
        .replace(
            fixture.root.to_str().unwrap(),
            other.path().to_str().unwrap(),
        );
    let (first, _) = super::super::rollout::first_line(elsewhere.as_bytes()).unwrap();
    let thread = ThreadMeta::from_first_line(first).unwrap().thread_id;
    fs::write(
        fixture.home.root().join(DAY).join(Fixture::name(&thread)),
        elsewhere,
    )
    .unwrap();

    let found: Vec<String> = Adapter
        .scan(&fixture.layout)
        .unwrap()
        .into_iter()
        .map(|located| located.conversation_id)
        .collect();
    let mut expected = vec![format!("codex:{ROOT_THREAD}"), format!("codex:{PAGINATED}")];
    expected.sort();
    let mut sorted = found.clone();
    sorted.sort();
    // The child is reached through its root.
    assert_eq!(sorted, expected);
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), OsString::from(value)))
        .collect()
}

fn payload(json: Value) -> Map<String, Value> {
    match json {
        Value::Object(map) => map,
        _ => unreachable!(),
    }
}

#[test]
fn the_hook_is_read_as_codex_sends_it() {
    let adapter = Adapter;
    let none = env(&[]);
    assert_eq!(
        adapter.classify(
            &payload(json!({"session_id": "s", "transcript_path": "/t", "turn_id": "u"})),
            &none
        ),
        CallerVerdict::Ours { foreign_env: None }
    );
    assert_eq!(
        adapter.classify(&payload(json!({"cursor_version": "1"})), &none),
        CallerVerdict::Foreign(Some(HarnessId::Cursor))
    );
    assert_eq!(
        adapter.classify(&payload(json!({"hookEventName": "x"})), &none),
        CallerVerdict::Foreign(Some(HarnessId::Antigravity))
    );
    let request = crate::harness::adapter::hook_request(
        &adapter,
        payload(json!({
            "session_id": "s", "transcript_path": null, "cwd": "/w", "hook_event_name": "SessionEnd",
            "agent_transcript_path": "/a", "user_email": "x", "stop_hook_active": true,
        })),
    )
    .unwrap();
    assert_eq!(request.record, None);
    assert_eq!(
        request.extra.keys().collect::<Vec<_>>(),
        [AGENT_TRANSCRIPT_KEY]
    );
    assert_eq!(
        adapter.check_complete(&request),
        Err(PayloadError::Missing("transcript_path"))
    );
    // An ephemeral run has no rollout: it started nowhere to record.
    assert_eq!(adapter.start(&request, &none), StartLocation::NotNameable);
    assert_eq!(adapter.finality(Some("Stop")), Finality::Final);
    assert_eq!(adapter.finality(Some("SessionEnd")), Finality::Final);
    assert_eq!(
        adapter.finality(Some("SubagentStop")),
        Finality::Incremental
    );
    assert_eq!(adapter.finality(Some("PostToolUse")), Finality::Incremental);
    assert!(
        adapter.budget(Some("SessionEnd")) < Duration::from_secs(hooks::SESSION_END_TIMEOUT_SECS)
    );
    assert!(adapter.budget(Some("Stop")) < Duration::from_secs(hooks::HOOK_TIMEOUT_SECS));
    for event in [None, Some("Stop"), Some("SubagentStop")] {
        assert_eq!(adapter.contract(event), OutputContract::Silent);
    }
    // A wrong type is named by key and type, never by value.
    let error = adapter
        .request(payload(json!({"agent_transcript_path": ["secret-marker"]})))
        .unwrap_err()
        .to_string();
    assert!(
        error.ends_with("`agent_transcript_path` is an array, not a string"),
        "{error}"
    );
    assert!(!error.contains("secret-marker"));
}

#[test]
fn the_start_is_the_rollouts_own_start_directory() {
    let adapter = Adapter;
    let line = |source: Value, cwd: &str| {
        json!({"timestamp": "2026-01-01T00:00:00Z", "type": "session_meta", "payload": {
            "id": "t", "cwd": cwd, "cli_version": "0.160.1", "source": source}})
        .to_string()
    };
    let cwd = if cfg!(windows) { r"C:\w" } else { "/w" };
    assert_eq!(
        adapter.start_from_first_entry(format!("{}\n", line(json!("cli"), cwd)).as_bytes()),
        StartLocation::Directory(PathBuf::from(cwd))
    );
    // Codex's housekeeping threads, a relative directory and a line that is
    // not a rollout's start record nothing.
    for first in [
        line(json!({"internal": "guardian"}), cwd),
        line(json!("cli"), "relative"),
        "{\"type\":\"response_item\"}".to_owned(),
    ] {
        assert_eq!(
            adapter.start_from_first_entry(first.as_bytes()),
            StartLocation::NotNameable,
            "{first}"
        );
    }
}

/// A paginated rollout line at `T0 + seconds`.
fn record(ordinal: u64, seconds: i64, kind: &str, payload: Value) -> String {
    let at = chrono::DateTime::from_timestamp(T0 + seconds, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({"timestamp": at, "ordinal": ordinal, "type": kind, "payload": payload}).to_string()
}

fn item(thread: &str, turn: &str, item: Value) -> Value {
    json!({"type": "item_completed", "thread_id": thread, "turn_id": turn, "item": item, "completed_at_ms": 0})
}

fn user(text: &str) -> Value {
    json!({"type": "UserMessage", "id": "u", "content": [{"type": "text", "text": text, "text_elements": []}]})
}

fn agent(text: &str) -> Value {
    json!({"type": "AgentMessage", "id": "a", "content": [{"type": "Text", "text": text}], "phase": "final_answer"})
}

/// A thread reverted after its first turn, whose new turn commits, in a
/// rollout without `token_usage_record`s: the new responses reuse the undone
/// ones' ordinals, and must not be taken for them.
#[test]
fn a_reverted_rollouts_new_responses_are_not_taken_for_the_undone_ones() {
    let fixture = Fixture::new();
    let thread = "00000000-0000-7000-8000-00000000c0a1";
    let worktree = fixture.root.to_str().unwrap().to_owned();
    let meta = |base: Option<Value>| {
        let mut payload = json!({"id": thread, "session_id": thread, "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": worktree, "cli_version": "0.160.1", "source": "cli", "history_mode": "paginated"});
        if let Some(base) = base {
            payload["history_base"] = base;
        }
        record(0, 0, "session_meta", payload)
    };
    let kept = vec![
        record(
            1,
            1,
            "event_msg",
            json!({"type": "task_started", "turn_id": "t1"}),
        ),
        record(
            2,
            1,
            "turn_context",
            json!({"turn_id": "t1", "cwd": worktree, "model": "m"}),
        ),
        record(3, 2, "event_msg", item(thread, "t1", user("first"))),
        record(4, 3, "event_msg", item(thread, "t1", agent("one"))),
        record(
            5,
            4,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "t1"}),
        ),
    ];
    let mut original = vec![meta(None)];
    original.extend(kept.iter().cloned());
    original.extend([
        record(
            6,
            5,
            "event_msg",
            json!({"type": "task_started", "turn_id": "t2"}),
        ),
        record(7, 6, "event_msg", item(thread, "t2", user("second"))),
        record(8, 7, "event_msg", item(thread, "t2", agent("two, undone"))),
        record(
            9,
            8,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "t2"}),
        ),
    ]);
    let path = fixture.home.root().join(DAY).join(Fixture::name(thread));
    fs::write(&path, original.join("\n") + "\n").unwrap();
    fixture.ingest(&path, false).unwrap();
    let before = fixture.rows_of(thread);
    let undone = derived_interaction_id(HarnessId::Codex, &format!("codex:{thread}"), "ord:8");
    let stored: i64 = fixture.count(&format!(
        "SELECT COUNT(*) FROM interactions WHERE id='{undone}'"
    ));
    assert_eq!(stored, 1, "the undone response is keyed by its ordinal");

    let commit = fixture.commit(30);
    let mut reverted = vec![meta(Some(
        json!({"thread_id": "r0", "end_ordinal_exclusive": 6, "end_byte_offset": 0}),
    ))];
    reverted.extend(kept);
    reverted.extend([
        record(6, 20, "event_msg", json!({"type": "task_started", "turn_id": "t3"})),
        record(7, 21, "event_msg", item(thread, "t3", user("again"))),
        record(8, 25, "response_item", json!({"type": "function_call", "name": "exec_command",
            "arguments": json!({"cmd": "git commit -q -m again"}).to_string(), "call_id": "c1"})),
        record(9, 31, "response_item", json!({"type": "function_call_output", "call_id": "c1",
            "output": format!("Process exited with code 0\nOutput:\nCVC: Linked 0 thought(s) to commit {commit}.\n")})),
        record(10, 32, "event_msg", item(thread, "t3", agent("committed"))),
        record(11, 33, "event_msg", json!({"type": "task_complete", "turn_id": "t3"})),
    ]);
    fs::write(&path, reverted.join("\n") + "\n").unwrap();
    fixture.ingest(&path, false).unwrap();
    assert!(
        fixture.rows_of(thread) > before,
        "the new responses are recorded"
    );
    // The committing response is a response of its own, linked to its
    // commit; the undone one is kept as it was.
    let digest = ThreadMeta::from_first_line(reverted[0].as_bytes())
        .unwrap()
        .file_id
        .sha256;
    let committing = derived_interaction_id(
        HarnessId::Codex,
        &format!("codex:{thread}"),
        &format!("ord:{}:8", &digest[..16]),
    );
    assert_ne!(committing, undone);
    assert_eq!(fixture.links_of_id(&committing.to_string()), [commit]);
    let text: String = fixture
        .conn()
        .query_row(
            "SELECT model_response FROM interactions WHERE id=?1",
            params![undone.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(text.contains("two, undone"), "{text}");
}

/// A thread's base rollout and its revert file side by side, with no index:
/// the revert file is the thread's rollout, and a scan reads it once.
#[test]
fn a_revert_file_is_the_threads_rollout_without_an_index() {
    let fixture = Fixture::new();
    let reverted = fixture.fixture_text("v0.160.1/reverted.jsonl", "");
    let (first, _) = super::super::rollout::first_line(reverted.as_bytes()).unwrap();
    let mut meta: Value = serde_json::from_slice(first).unwrap();
    let thread = meta["payload"]["id"].as_str().unwrap().to_owned();
    meta["payload"]
        .as_object_mut()
        .unwrap()
        .remove("history_base");
    let base = reverted.replacen(std::str::from_utf8(first).unwrap(), &meta.to_string(), 1);
    let day = fixture.home.root().join(DAY);
    fs::write(day.join(Fixture::name(&thread)), base).unwrap();
    let revert = day.join(format!(
        "rollout-2026-01-01T00-00-00-{thread}_00000000-0000-7000-8000-00000000c0ff.jsonl"
    ));
    fs::write(&revert, &reverted).unwrap();
    let found = fixture.home.find_rollout(&thread).unwrap();
    assert_eq!(found.path, fs::canonicalize(&revert).unwrap());
    let scanned: Vec<_> = Adapter
        .scan(&fixture.layout)
        .unwrap()
        .into_iter()
        .filter(|located| located.conversation_id == format!("codex:{thread}"))
        .collect();
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].source.path(), found.path);
}

/// A legacy rollout migrated to a new first line keeps no position that maps
/// into the old one: a rescan reads no further back than where its epoch
/// began, so nothing is recorded again under new keys.
#[test]
fn a_rescan_after_a_migration_records_nothing_again() {
    let fixture = Fixture::new();
    let legacy = fixture.fixture_text("v0.120.0/legacy.jsonl", "");
    let (first, _) = super::super::rollout::first_line(legacy.as_bytes()).unwrap();
    let mut meta: Value = serde_json::from_slice(first).unwrap();
    let thread = meta["payload"]["id"].as_str().unwrap().to_owned();
    let path = fixture.home.root().join(DAY).join(Fixture::name(&thread));
    fs::write(&path, &legacy).unwrap();
    fixture.ingest(&path, false).unwrap();
    let recorded = fixture.rows_of(&thread);
    assert!(recorded > 0);

    meta["payload"]["originator"] = json!("migrated-by-a-longer-originator");
    let migrated = legacy.replacen(std::str::from_utf8(first).unwrap(), &meta.to_string(), 1);
    fs::write(&path, migrated).unwrap();
    fixture.ingest(&path, false).unwrap();
    assert_eq!(fixture.epoch_of(&thread), (1, Some("migrated".to_owned())));
    assert_eq!(fixture.rows_of(&thread), recorded);
    fixture.ingest(&path, true).unwrap();
    assert_eq!(
        fixture.rows_of(&thread),
        recorded,
        "a rescan records nothing again"
    );
}

#[test]
fn a_childs_family_follows_its_parent() {
    let fixture = Fixture::new();
    fixture.rollout("v0.160.1/family-root.jsonl", "");
    let other = "00000000-0000-7000-8000-00000000c0b2";
    let text = fixture
        .fixture_text("v0.160.1/family-child.jsonl", "")
        .replacen(
            &format!("\"session_id\":\"{ROOT_THREAD}\""),
            &format!("\"session_id\":\"{other}\""),
            1,
        );
    let child = fixture.home.root().join(DAY).join(Fixture::name(CHILD));
    fs::write(&child, text).unwrap();
    write_test_index(&fixture.home, &[], &[(ROOT_THREAD, CHILD)]);
    let located = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(located.family_root, located.conversation_id);

    // The same child, of the root's own session: in the root's family.
    let child = fixture.rollout("v0.160.1/family-child.jsonl", "");
    let located = Adapter.admit_file(&child, None).unwrap();
    assert_eq!(located.family_root, format!("codex:{ROOT_THREAD}"));
}

/// Undone responses are never linked: a commit made after a revert links
/// the responses after the revert that led to it, and none of those the
/// revert undid, although they stay stored and floating.
#[test]
fn undone_responses_are_never_linked() {
    let fixture = Fixture::new();
    let thread = "00000000-0000-7000-8000-00000000c0a2";
    let worktree = fixture.root.to_str().unwrap().to_owned();
    let meta = |base: Option<Value>| {
        let mut payload = json!({"id": thread, "session_id": thread, "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": worktree, "cli_version": "0.160.1", "source": "cli", "history_mode": "paginated"});
        if let Some(base) = base {
            payload["history_base"] = base;
        }
        record(0, 0, "session_meta", payload)
    };
    let kept = vec![
        record(
            1,
            1,
            "event_msg",
            json!({"type": "task_started", "turn_id": "t1"}),
        ),
        record(
            2,
            1,
            "turn_context",
            json!({"turn_id": "t1", "cwd": worktree, "model": "m"}),
        ),
        record(3, 2, "event_msg", item(thread, "t1", user("first"))),
    ];
    let mut original = vec![meta(None)];
    original.extend(kept.iter().cloned());
    original.extend([
        record(4, 3, "event_msg", item(thread, "t1", agent("one, undone"))),
        record(
            5,
            4,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "t1"}),
        ),
    ]);
    let path = fixture.home.root().join(DAY).join(Fixture::name(thread));
    fs::write(&path, original.join("\n") + "\n").unwrap();
    fixture.ingest(&path, false).unwrap();
    let undone = derived_interaction_id(HarnessId::Codex, &format!("codex:{thread}"), "ord:4");
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM interactions WHERE id='{undone}'"
        )),
        1
    );

    let commit = fixture.commit(30);
    let mut reverted = vec![meta(Some(
        json!({"thread_id": "r0", "end_ordinal_exclusive": 4, "end_byte_offset": 0}),
    ))];
    reverted.extend(kept);
    reverted.extend([
        record(4, 20, "event_msg", json!({"type": "task_started", "turn_id": "t2"})),
        record(5, 21, "event_msg", item(thread, "t2", user("again"))),
        record(6, 25, "response_item", json!({"type": "function_call", "name": "exec_command",
            "arguments": json!({"cmd": "git commit -q -m again"}).to_string(), "call_id": "c1"})),
        record(7, 31, "response_item", json!({"type": "function_call_output", "call_id": "c1",
            "output": format!("Process exited with code 0\nOutput:\nCVC: Linked 0 thought(s) to commit {commit}.\n")})),
        record(8, 32, "event_msg", item(thread, "t2", agent("committed"))),
        record(9, 33, "event_msg", json!({"type": "task_complete", "turn_id": "t2"})),
    ]);
    fs::write(&path, reverted.join("\n") + "\n").unwrap();
    fixture.ingest(&path, false).unwrap();

    let digest = ThreadMeta::from_first_line(reverted[0].as_bytes())
        .unwrap()
        .file_id
        .sha256;
    let committing = derived_interaction_id(
        HarnessId::Codex,
        &format!("codex:{thread}"),
        &format!("ord:{}:6", &digest[..16]),
    );
    let linked: Vec<String> = fixture
        .conn()
        .prepare("SELECT interaction_id FROM artifact_links WHERE git_commit_hash=?1")
        .unwrap()
        .query_map(params![commit], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(linked, [committing.to_string()]);
    assert!(fixture.links_of_id(&undone.to_string()).is_empty());
    // Stored, and floating; and a later run links it to nothing either.
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM interactions WHERE id='{undone}'"
        )),
        1
    );
    fixture.ingest(&path, true).unwrap();
    assert!(fixture.links_of_id(&undone.to_string()).is_empty());
}

// ---- the first live run of Codex 0.177.4 (#190) ------------------------------------

/// A paginated rollout line at `at` (seconds since the epoch).
fn record_at(ordinal: u64, at: i64, kind: &str, payload: Value) -> String {
    let at = chrono::DateTime::from_timestamp(at, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({"timestamp": at, "ordinal": ordinal, "type": kind, "payload": payload}).to_string()
}

/// Codex 0.177.4's `session_meta` shape (structure only): paginated, its
/// own id as `session_id`, the time it was written.
fn meta_at(thread: &str, at: i64, worktree: &str) -> String {
    record_at(
        0,
        at,
        "session_meta",
        json!({"id": thread, "session_id": thread,
            "timestamp": chrono::DateTime::from_timestamp(at, 0).unwrap().to_rfc3339(),
            "cwd": worktree, "cli_version": "0.177.4", "source": "cli", "history_mode": "paginated"}),
    )
}

fn usage(thread: &str, turn: &str, response: &str) -> Value {
    json!({"thread_id": thread, "turn_id": turn, "response_id": response})
}

impl Fixture {
    /// A commit made now-ish at `at` on top of HEAD, as the person's or an
    /// agent's `git commit` would.
    fn commit_at(&self, at: i64) -> String {
        let repo = self.layout.repository();
        let signature =
            Signature::new("Fixture", "fixture@example.invalid", &Time::new(at, 0)).unwrap();
        let tree = repo.treebuilder(None).unwrap().write().unwrap();
        let tree = repo.find_tree(tree).unwrap();
        let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
        let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "work",
            &tree,
            &parents,
        )
        .unwrap()
        .to_string()
    }

    fn ids_of(&self, thread: &str) -> Vec<String> {
        self.conn()
            .prepare("SELECT id FROM interactions WHERE conversation_id=?1 ORDER BY timestamp, id")
            .unwrap()
            .query_map(params![format!("codex:{thread}")], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn linked_to(&self, commit: &str) -> Vec<String> {
        self.conn()
            .prepare("SELECT interaction_id FROM artifact_links WHERE git_commit_hash=?1 ORDER BY interaction_id")
            .unwrap()
            .query_map(params![commit], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

/// Two Codex sessions in one worktree, the second rewound to before its
/// first prompt (Codex 0.177.4 writes a new rollout, `…-<thread>_<rollout
/// id>.jsonl`, with no `history_base`) and committing afterwards. The
/// post-commit linker links no Codex thought: not session A's responses
/// written after A's own commit, not B's undone response, not B's own
/// responses (which ingest later). B's next ingest links B's own responses
/// after the revert, from B's own record, and nothing the revert undid; the
/// turn after the revert is recorded whole.
#[test]
fn a_post_commit_links_no_codex_thought_and_a_revert_loses_nothing() {
    let fixture = Fixture::new();
    let worktree = fixture.root.to_str().unwrap().to_owned();
    let base = chrono::Utc::now().timestamp() - 3600;
    let a = "00000000-0000-7000-8000-00000000c0c1";
    let b = "00000000-0000-7000-8000-00000000c0c2";
    let day = fixture.home.root().join(DAY);

    // Session A commits, then answers once more after its commit.
    let commit_a = fixture.commit_at(base + 30);
    let session_a = [
        meta_at(a, base, &worktree),
        record_at(
            1,
            base + 1,
            "event_msg",
            json!({"type": "task_started", "turn_id": "a1"}),
        ),
        record_at(
            2,
            base + 1,
            "turn_context",
            json!({"turn_id": "a1", "cwd": worktree, "model": "m"}),
        ),
        record_at(3, base + 2, "event_msg", item(a, "a1", user("commit it"))),
        record_at(
            4,
            base + 25,
            "response_item",
            json!({"type": "function_call", "name": "exec_command",
            "arguments": json!({"cmd": "git commit -q -m a"}).to_string(), "call_id": "ca"}),
        ),
        record_at(
            5,
            base + 25,
            "token_usage_record",
            usage(a, "a1", "resp_a1"),
        ),
        record_at(
            6,
            base + 31,
            "response_item",
            json!({"type": "function_call_output", "call_id": "ca",
            "output": format!("Process exited with code 0\nOutput:\nCVC: Linked 0 thought(s) to commit {commit_a}.\n")}),
        ),
        record_at(7, base + 32, "event_msg", item(a, "a1", agent("committed"))),
        record_at(
            8,
            base + 32,
            "token_usage_record",
            usage(a, "a1", "resp_a2"),
        ),
        record_at(
            9,
            base + 33,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "a1"}),
        ),
        record_at(
            10,
            base + 40,
            "event_msg",
            json!({"type": "task_started", "turn_id": "a2"}),
        ),
        record_at(
            11,
            base + 41,
            "event_msg",
            item(a, "a2", user("anything else?")),
        ),
        record_at(12, base + 42, "event_msg", item(a, "a2", agent("no, done"))),
        record_at(
            13,
            base + 42,
            "token_usage_record",
            usage(a, "a2", "resp_a3"),
        ),
        record_at(
            14,
            base + 43,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "a2"}),
        ),
    ];
    let path_a = day.join(Fixture::name(a));
    fs::write(&path_a, session_a.join("\n") + "\n").unwrap();
    fixture.ingest(&path_a, false).unwrap();
    let after_own_commit =
        derived_interaction_id(HarnessId::Codex, &format!("codex:{a}"), "resp:resp_a3");
    assert!(fixture
        .links_of_id(&after_own_commit.to_string())
        .is_empty());

    // Session B's first turn, which the person then rewinds.
    let original_b = [
        meta_at(b, base + 60, &worktree),
        record_at(
            1,
            base + 61,
            "event_msg",
            json!({"type": "task_started", "turn_id": "b1"}),
        ),
        record_at(
            2,
            base + 61,
            "turn_context",
            json!({"turn_id": "b1", "cwd": worktree, "model": "m"}),
        ),
        record_at(3, base + 62, "event_msg", item(b, "b1", user("try this"))),
        record_at(
            4,
            base + 63,
            "event_msg",
            item(b, "b1", agent("tried, undone")),
        ),
        record_at(
            5,
            base + 63,
            "token_usage_record",
            usage(b, "b1", "resp_b1"),
        ),
        record_at(
            6,
            base + 64,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "b1"}),
        ),
    ];
    fs::write(day.join(Fixture::name(b)), original_b.join("\n") + "\n").unwrap();
    fixture.ingest(&day.join(Fixture::name(b)), false).unwrap();
    let undone = derived_interaction_id(HarnessId::Codex, &format!("codex:{b}"), "resp:resp_b1");
    assert_eq!(fixture.rows_of(b), 1);

    // B, rewound and asked again, commits; Git's post-commit hook links.
    let commit_b = fixture.commit_at(base + 115);
    let linked = crate::linker::link_current_commit_with_policy(
        fixture.layout.repository(),
        &fixture.store,
        crate::linker::LinkPolicy::default(),
    )
    .unwrap();
    assert_eq!(linked, 0, "the post-commit linker links no Codex thought");
    assert!(fixture.linked_to(&commit_b).is_empty());

    // The revert file: the same thread, a new first line, no `history_base`.
    let reverted = [
        meta_at(b, base + 100, &worktree),
        record_at(
            1,
            base + 101,
            "event_msg",
            json!({"type": "task_started", "turn_id": "b2"}),
        ),
        record_at(
            2,
            base + 101,
            "turn_context",
            json!({"turn_id": "b2", "cwd": worktree, "model": "m"}),
        ),
        record_at(
            3,
            base + 102,
            "event_msg",
            item(b, "b2", user("try this, again")),
        ),
        record_at(4, base + 103, "event_msg", item(b, "b2", agent("looking"))),
        record_at(
            5,
            base + 104,
            "response_item",
            json!({"type": "function_call", "name": "exec_command",
            "arguments": json!({"cmd": "cat greet.py"}).to_string(), "call_id": "cb0"}),
        ),
        record_at(
            6,
            base + 104,
            "token_usage_record",
            usage(b, "b2", "resp_b2"),
        ),
        record_at(
            7,
            base + 105,
            "response_item",
            json!({"type": "function_call_output", "call_id": "cb0",
            "output": "Process exited with code 0\nOutput:\nprint(1)\n"}),
        ),
        record_at(
            8,
            base + 110,
            "response_item",
            json!({"type": "function_call", "name": "exec_command",
            "arguments": json!({"cmd": "git commit -q -m b"}).to_string(), "call_id": "cb1"}),
        ),
        record_at(
            9,
            base + 110,
            "token_usage_record",
            usage(b, "b2", "resp_b3"),
        ),
        record_at(
            10,
            base + 116,
            "response_item",
            json!({"type": "function_call_output", "call_id": "cb1",
            "output": format!("Process exited with code 0\nOutput:\nCVC: Linked 0 thought(s) to commit {commit_b}.\n")}),
        ),
        record_at(
            11,
            base + 117,
            "event_msg",
            item(b, "b2", agent("committed")),
        ),
        record_at(
            12,
            base + 117,
            "token_usage_record",
            usage(b, "b2", "resp_b4"),
        ),
        record_at(
            13,
            base + 118,
            "event_msg",
            json!({"type": "task_complete", "turn_id": "b2"}),
        ),
    ];
    let revert_path = day.join(format!(
        "rollout-2026-01-01T00-01-40-{b}_00000000-0000-7000-8000-00000000c0c3.jsonl"
    ));
    fs::write(&revert_path, reverted.join("\n") + "\n").unwrap();
    fixture.ingest(&revert_path, false).unwrap();

    assert_eq!(fixture.epoch_of(b), (1, Some("reverted".to_owned())));
    // The turn after the revert is recorded whole: its prompt opens it.
    let resubmitted =
        derived_interaction_id(HarnessId::Codex, &format!("codex:{b}"), "resp:resp_b2");
    let (author, prompt, parent): (String, String, Option<String>) = fixture
        .conn()
        .query_row(
            "SELECT author, user_prompt, parent_id FROM interactions WHERE id=?1",
            params![resubmitted.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(author, "human");
    assert!(prompt.contains("try this, again"), "{prompt}");
    assert_eq!(parent, None);
    assert_eq!(
        fixture.count(&format!(
            "SELECT COUNT(*) FROM tool_executions WHERE interaction_id='{resubmitted}'"
        )),
        1
    );
    assert_eq!(fixture.rows_of(b), 4);
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM interactions WHERE user_prompt LIKE '%unknown-tool%'"),
        0
    );

    // B's commit links B's own responses after the revert, from B's record.
    let mut expected: Vec<String> = ["resp:resp_b2", "resp:resp_b3"]
        .iter()
        .map(|key| derived_interaction_id(HarnessId::Codex, &format!("codex:{b}"), key).to_string())
        .collect();
    expected.sort();
    assert_eq!(fixture.linked_to(&commit_b), expected);
    // Nothing of A is linked to B's commit, and nothing undone is linked.
    for id in fixture.ids_of(a) {
        assert!(
            !fixture.links_of_id(&id).contains(&commit_b),
            "session A's {id} is linked to session B's commit"
        );
    }
    assert!(fixture.links_of_id(&undone.to_string()).is_empty());
    // A rescan finds nothing new and links nothing more.
    fixture.ingest(&revert_path, true).unwrap();
    assert_eq!(fixture.rows_of(b), 4);
    assert!(fixture.links_of_id(&undone.to_string()).is_empty());
}

/// A store whose cursor took an empty-prefix revert file for a migrated
/// rollout (cvc before this fix: the turn after the revert was partly lost)
/// recovers it with `--rescan`, which reads a revert file from its start.
#[test]
fn a_rescan_recovers_a_revert_taken_for_a_migration() {
    let fixture = Fixture::new();
    let worktree = fixture.root.to_str().unwrap().to_owned();
    let base = chrono::Utc::now().timestamp() - 3600;
    let thread = "00000000-0000-7000-8000-00000000c0c4";
    let day = fixture.home.root().join(DAY);
    let turn = |ordinal: u64, at: i64, turn: &str, prompt: &str, response: &str| {
        vec![
            record_at(
                ordinal,
                at,
                "event_msg",
                json!({"type": "task_started", "turn_id": turn}),
            ),
            record_at(
                ordinal + 1,
                at,
                "turn_context",
                json!({"turn_id": turn, "cwd": worktree, "model": "m"}),
            ),
            record_at(
                ordinal + 2,
                at + 1,
                "event_msg",
                item(thread, turn, user(prompt)),
            ),
            record_at(
                ordinal + 3,
                at + 2,
                "response_item",
                json!({"type": "function_call", "name": "exec_command",
                "arguments": json!({"cmd": "ls"}).to_string(), "call_id": format!("c-{turn}")}),
            ),
            record_at(
                ordinal + 4,
                at + 2,
                "token_usage_record",
                usage(thread, turn, &format!("{response}_call")),
            ),
            record_at(
                ordinal + 5,
                at + 3,
                "response_item",
                json!({"type": "function_call_output",
                "call_id": format!("c-{turn}"), "output": "Process exited with code 0\nOutput:\nx\n"}),
            ),
            record_at(
                ordinal + 6,
                at + 4,
                "event_msg",
                item(thread, turn, agent("ok")),
            ),
            record_at(
                ordinal + 7,
                at + 4,
                "token_usage_record",
                usage(thread, turn, &format!("{response}_end")),
            ),
            record_at(
                ordinal + 8,
                at + 5,
                "event_msg",
                json!({"type": "task_complete", "turn_id": turn}),
            ),
        ]
    };
    let mut original = vec![meta_at(thread, base, &worktree)];
    original.extend(turn(1, base + 1, "t1", "first", "resp_o1"));
    let plain = day.join(Fixture::name(thread));
    fs::write(&plain, original.join("\n") + "\n").unwrap();
    fixture.ingest(&plain, false).unwrap();
    assert_eq!(fixture.rows_of(thread), 2);

    // The revert file's content where the base file was, as a cvc that did
    // not know revert files read it: a migration, resumed by ordinal.
    let mut reverted = vec![meta_at(thread, base + 50, &worktree)];
    reverted.extend(turn(1, base + 51, "t2", "first, again", "resp_r1"));
    reverted.extend(turn(10, base + 60, "t3", "and more", "resp_r2"));
    fs::write(&plain, reverted.join("\n") + "\n").unwrap();
    fixture.ingest(&plain, false).unwrap();
    assert_eq!(fixture.epoch_of(thread), (1, Some("migrated".to_owned())));
    let lost = derived_interaction_id(
        HarnessId::Codex,
        &format!("codex:{thread}"),
        "resp:resp_r1_call",
    );
    assert!(fixture
        .ids_of(thread)
        .iter()
        .all(|id| *id != lost.to_string()));

    // Where Codex really keeps it: a revert file. A rescan reads it whole.
    let revert_path = day.join(format!(
        "rollout-2026-01-01T00-00-50-{thread}_00000000-0000-7000-8000-00000000c0c5.jsonl"
    ));
    fs::rename(&plain, &revert_path).unwrap();
    fixture.ingest(&revert_path, true).unwrap();
    assert!(
        fixture.ids_of(thread).contains(&lost.to_string()),
        "the rescan recorded the turn after the revert"
    );
}

/// Codex's index is read as Codex last checkpointed it, so a thread it has
/// only just written is missing from it: a scan is the union of the index
/// and the session directories, one rollout per thread.
#[test]
fn a_scan_finds_threads_the_index_has_not_seen_yet() {
    let fixture = Fixture::new();
    let indexed = fixture.rollout("v0.160.1/paginated.jsonl", "");
    let unseen = fixture.rollout("v0.160.1/review-without-parent.jsonl", "");
    let unseen_thread = ThreadMeta::from_first_line(&reader::first_line(&unseen, false).unwrap())
        .unwrap()
        .thread_id;
    write_test_index(
        &fixture.home,
        &[(PAGINATED, indexed.as_path(), fixture.root.as_path())],
        &[],
    );
    let scanned: Vec<String> = Adapter
        .scan(&fixture.layout)
        .unwrap()
        .into_iter()
        .map(|located| located.conversation_id)
        .collect();
    assert!(
        scanned.contains(&format!("codex:{PAGINATED}")),
        "{scanned:?}"
    );
    assert!(
        scanned.contains(&format!("codex:{unseen_thread}")),
        "{scanned:?}"
    );
    assert_eq!(scanned.len(), 2, "{scanned:?}");
}

/// Public issue 260: a checkout an install skips (Git would not ignore the
/// file there) is a note that names the cause, not a problem whose advice,
/// a reinstall, would skip it again; the project counts as installed when
/// every other checkout holds CVC's hooks; the checkout the command runs in
/// is marked.
#[test]
fn status_reports_each_checkout_and_a_skipped_one_by_its_cause() {
    let main = PathBuf::from("/repo");
    let skipped = PathBuf::from("/wt-unignored");
    let why = skip_reason(&hooks::CreateRefused::NotIgnored);
    let mut status = HarnessStatus::default();
    project_status(
        &[
            (main.clone(), CheckoutState::Installed, false),
            (skipped.clone(), CheckoutState::Skipped(why.clone()), true),
        ],
        &mut status,
    );
    assert_eq!(status.installed, [InstallScope::Project]);
    assert!(status.problems.is_empty(), "{:?}", status.problems);
    assert_eq!(status.notes.len(), 2);
    assert!(status.notes[1].starts_with(&format!(
        "skipped {} (this checkout): Git does not ignore .codex/hooks.json there (a .gitignore rule overrides CVC's info/exclude entry)",
        skipped.display()
    )));
    assert!(!status.notes[1].contains("run `cvc harness install codex` to add them"));

    // A checkout an install would write, without CVC's hooks, is a problem.
    let mut status = HarnessStatus::default();
    project_status(
        &[
            (main.clone(), CheckoutState::Installed, true),
            (skipped.clone(), CheckoutState::Missing, false),
        ],
        &mut status,
    );
    assert!(status.installed.is_empty());
    assert_eq!(status.problems.len(), 1);
    assert!(status.notes[0].ends_with("(this checkout)"));

    // Nothing installed anywhere: nothing per checkout to say.
    let mut status = HarnessStatus::default();
    project_status(
        &[
            (main, CheckoutState::Missing, true),
            (skipped, CheckoutState::Skipped(why), false),
        ],
        &mut status,
    );
    assert_eq!(status, HarnessStatus::default());
}

/// A thread is recorded by a scan where it started, and a scan says how
/// many it left to another place.
#[test]
fn a_thread_is_recorded_where_it_started() {
    let fixture = Fixture::new();
    fixture.commit(1);
    let linked = fixture._temp.path().join("linked");
    fixture
        .layout
        .repository()
        .worktree("linked", &linked, None)
        .unwrap();
    let linked = fs::canonicalize(&linked).unwrap();
    let text = fixture
        .fixture_text("v0.160.1/paginated.jsonl", "")
        .replace(fixture.root.to_str().unwrap(), linked.to_str().unwrap());
    fs::write(
        fixture.home.root().join(DAY).join(Fixture::name(PAGINATED)),
        text,
    )
    .unwrap();
    let scanned: Vec<String> = Adapter
        .scan(&fixture.layout)
        .unwrap()
        .into_iter()
        .map(|located| located.conversation_id)
        .collect();
    assert!(scanned.is_empty(), "{scanned:?}");
    assert_eq!(
        Adapter.scan_notes(&fixture.layout).unwrap(),
        ["1 Codex session belongs to another worktree of this repository; run `cvc ingest codex --scan` there"]
    );
    let there = RepositoryLayout::discover(&linked).unwrap();
    let scanned: Vec<String> = Adapter
        .scan(&there)
        .unwrap()
        .into_iter()
        .map(|located| located.conversation_id)
        .collect();
    assert_eq!(scanned, [format!("codex:{PAGINATED}")]);
    assert!(Adapter.scan_notes(&there).unwrap().is_empty());
}
