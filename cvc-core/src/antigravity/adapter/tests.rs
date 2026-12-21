//! The Antigravity adapter through the shared engine and store, against a
//! synthetic `~/.gemini` (public issue 202). Every transcript is one of the
//! synthetic fixtures of `tests/fixtures/antigravity/`, written where
//! Antigravity CLI keeps it, with its placeholders filled in. Nothing here
//! reads the real `~/.gemini`.
use super::*;
use crate::harness::adapter::{hook_request, Admission, ReadLimit};
use crate::harness::engine::{self, EngineError, EngineOptions, EngineReport};
use crate::harness::{derived_interaction_id, HarnessId};
use crate::privacy::{self, PreparedPolicy};
use chrono::{DateTime, Utc};
use git2::{Repository, Signature, Time};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;

const ROOT_ID: &str = "00000000-0000-4000-8000-000000000201";

struct Fixture {
    _temp: TempDir,
    _home_temp: TempDir,
    home: AntigravityHome,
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
        let root = fs::canonicalize(layout.worktree_root().unwrap()).unwrap();
        let store = CvcStore::open(layout.db_path()).unwrap();
        let policy = PreparedPolicy::load(&root).unwrap();
        privacy::acknowledge_capture_channels(
            layout.repository(),
            &[HarnessId::Antigravity.channel()],
        )
        .unwrap();
        let home_temp = TempDir::new().unwrap();
        let home = AntigravityHome::at(home_temp.path().join(".gemini"));
        fs::create_dir_all(home.root().join("antigravity-cli/brain")).unwrap();
        fs::create_dir_all(home.config_dir()).unwrap();
        TEST_HOME.with(|test| *test.borrow_mut() = Some(home.clone()));
        Self {
            _temp: temp,
            _home_temp: home_temp,
            home,
            layout,
            store,
            policy,
            root,
        }
    }

    fn data_dir(&self) -> PathBuf {
        fs::canonicalize(self.home.root().join("antigravity-cli")).unwrap()
    }

    /// `text` as the transcript of `conversation`.
    fn write(&self, conversation: &str, text: &str) -> PathBuf {
        let logs = self
            .data_dir()
            .join("brain")
            .join(conversation)
            .join(".system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript_full.jsonl");
        fs::write(&path, text).unwrap();
        path
    }

    fn fixture(&self, scenario: &str, commit: &str) -> String {
        fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/antigravity")
                .join(scenario),
        )
        .unwrap()
        .replace("__WORKTREE__", self.root.to_str().unwrap())
        .replace("__AGY_DATA__", self.data_dir().to_str().unwrap())
        .replace("__COMMIT_SHORT__", commit)
    }

    fn ingest(
        &self,
        path: &Path,
        rescan: bool,
    ) -> Result<EngineReport<JsonlCursor>, EngineError<AntigravityIngestError>> {
        let located = Adapter
            .locate_checked(path, None, Some(&self.layout))
            .unwrap();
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

    fn conn(&self) -> Connection {
        Connection::open(self.layout.db_path()).unwrap()
    }

    fn rows(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT COUNT(*) FROM interactions WHERE capture_source='antigravity'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A commit at `at`.
    fn commit(&self, at: &str) -> String {
        let at: DateTime<Utc> = at.parse().unwrap();
        let repo = self.layout.repository();
        let signature = Signature::new(
            "Fixture",
            "fixture@example.invalid",
            &Time::new(at.timestamp(), 0),
        )
        .unwrap();
        let tree = repo.treebuilder(None).unwrap().write().unwrap();
        let tree = repo.find_tree(tree).unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "work", &tree, &[])
            .unwrap()
            .to_string()
    }

    fn links_of(&self, conversation: &str, key: &str) -> Vec<String> {
        let id = derived_interaction_id(
            HarnessId::Antigravity,
            &format!("antigravity:{conversation}"),
            key,
        );
        self.conn()
            .prepare("SELECT git_commit_hash FROM artifact_links WHERE interaction_id=?1")
            .unwrap()
            .query_map(params![id.to_string()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn keys(&self, conversation: &str) -> Vec<String> {
        self.conn()
            .prepare(
                "SELECT source_request_id FROM interactions WHERE conversation_id=?1 ORDER BY timestamp, source_request_id",
            )
            .unwrap()
            .query_map(params![format!("antigravity:{conversation}")], |row| {
                row.get(0)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn payload(fixture: &Fixture, transcript: &Path, event: &str, idle: bool) -> Map<String, Value> {
    let Value::Object(payload) = json!({
        "artifactDirectoryPath": transcript.parent().unwrap(),
        "conversationId": ROOT_ID,
        "cwd": fixture.root,
        "fullyIdle": idle,
        "hookEventName": event,
        "lastUserInput": "the person's whole prompt",
        "modelName": "m",
        "rootConversationId": ROOT_ID,
        "transcriptPath": transcript,
        "workspacePaths": [fixture.root],
        "toolCall": {"args": {"CommandLine": "secret command"}, "id": "call_1", "name": "run_command"},
        "result": "secret output",
    }) else {
        unreachable!()
    };
    payload
}

/// The hook keeps only what it needs: never the person's prompt
/// (`lastUserInput`), a tool's arguments or its result, neither in the
/// request nor in the payload the detached run is started with.
#[test]
fn a_hook_payload_keeps_only_what_the_run_needs() {
    let fixture = Fixture::new();
    let transcript = fixture.write(ROOT_ID, "");
    for (event, idle, finality, contract) in [
        ("Stop", true, Finality::Final, OutputContract::EmptyObject),
        (
            "Stop",
            false,
            Finality::Incremental,
            OutputContract::EmptyObject,
        ),
        (
            "PostToolUse",
            false,
            Finality::Incremental,
            OutputContract::EmptyObject,
        ),
    ] {
        let request = hook_request(&Adapter, payload(&fixture, &transcript, event, idle)).unwrap();
        assert_eq!(Adapter.finality(request.event.as_deref()), finality);
        assert_eq!(Adapter.contract(request.event.as_deref()), contract);
        let detached = Adapter.detached_payload(&request).unwrap();
        let text = Value::Object(detached.clone()).to_string();
        for secret in [
            "the person's whole prompt",
            "secret command",
            "secret output",
            "call_1",
        ] {
            assert!(!format!("{request:?}").contains(secret), "{request:?}");
            assert!(!text.contains(secret), "{text}");
        }
        // The detached run reads the same request from it.
        let again = hook_request(&Adapter, detached).unwrap();
        assert_eq!(again, request);
    }
    assert_eq!(
        Adapter.contract(None),
        HarnessId::Antigravity.hook_contract()
    );
}

#[test]
fn a_payload_of_another_shape_is_refused_by_its_key_and_type_only() {
    let Value::Object(bad) = json!({"conversationId": ["secret-value"], "hookEventName": "Stop"})
    else {
        unreachable!()
    };
    let error = Adapter.request(bad).unwrap_err().to_string();
    assert!(error.contains("`conversationId` is an array"), "{error}");
    assert!(!error.contains("secret-value"));
    let Value::Object(claude) = json!({"session_id": "s", "hook_event_name": "Stop"}) else {
        unreachable!()
    };
    assert_eq!(
        Adapter.classify(&claude, &std::collections::HashMap::new()),
        CallerVerdict::Foreign(None)
    );
}

/// A subagent's own events are left to its root's run.
#[test]
fn a_subagents_own_event_records_nothing_itself() {
    let fixture = Fixture::new();
    let transcript = fixture.write(ROOT_ID, "");
    let mut child = payload(&fixture, &transcript, "Stop", true);
    child.insert("conversationId".into(), json!("child-1"));
    let request = hook_request(&Adapter, child).unwrap();
    assert!(!Adapter.wants(&request));
}

#[test]
fn a_transcript_elsewhere_or_of_another_conversation_is_refused() {
    let fixture = Fixture::new();
    let transcript = fixture.write(ROOT_ID, "{}\n");
    let outside = fixture.root.join("transcript_full.jsonl");
    fs::write(&outside, "{}\n").unwrap();
    let request = hook_request(&Adapter, payload(&fixture, &outside, "Stop", true)).unwrap();
    assert!(matches!(
        Adapter.locate_hook(&request, &fixture.layout),
        Err(AntigravityIngestError::NotATranscript(_))
    ));
    let other = fixture.write("00000000-0000-4000-8000-000000000999", "{}\n");
    let request = hook_request(&Adapter, payload(&fixture, &other, "Stop", true)).unwrap();
    assert!(matches!(
        Adapter.locate_hook(&request, &fixture.layout),
        Err(AntigravityIngestError::OtherConversation)
    ));
    let request = hook_request(&Adapter, payload(&fixture, &transcript, "Stop", true)).unwrap();
    assert!(matches!(
        Adapter.admit_hook(&request, &fixture.layout, None).unwrap(),
        Admission::Ingest(_)
    ));
}

/// A second ingest, and a rescan, record nothing new; the agent's commit is
/// linked to the response that made it, from its own output.
#[test]
fn a_conversation_is_recorded_once_and_its_commit_linked() {
    let fixture = Fixture::new();
    let commit = fixture.commit("2026-12-01T10:05:34Z");
    let transcript = fixture.write(
        ROOT_ID,
        &fixture.fixture("v1.6.1/tool-commit.transcript_full.jsonl", &commit[..7]),
    );
    let first = fixture.ingest(&transcript, false).unwrap();
    assert_eq!(first.root.inserted, 5);
    assert_eq!(fixture.rows(), 5);
    let again = fixture.ingest(&transcript, false).unwrap();
    assert_eq!(again.root.inserted, 0);
    let rescanned = fixture.ingest(&transcript, true).unwrap();
    assert_eq!(rescanned.root.inserted, 0);
    assert_eq!(fixture.rows(), 5);

    let keys = fixture.keys(ROOT_ID);
    let committing = keys.iter().find(|key| key.starts_with("step:9:")).unwrap();
    assert_eq!(
        fixture.links_of(ROOT_ID, committing),
        std::slice::from_ref(&commit)
    );
    // The responses before it in the same segment are linked too; the one
    // after it is not.
    let after = keys.iter().find(|key| key.starts_with("step:11:")).unwrap();
    assert!(fixture.links_of(ROOT_ID, after).is_empty());
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

/// A response a rewind took out of the transcript is never linked.
#[test]
fn an_undone_response_is_never_linked() {
    let fixture = Fixture::new();
    let prompt = line(
        json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T11:00:00Z","content":"Go."}),
    );
    let before = [
        prompt.clone(),
        line(json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T11:00:01Z","content":"A first try."})),
    ]
    .concat();
    let transcript = fixture.write(ROOT_ID, &before);
    fixture.ingest(&transcript, false).unwrap();
    let undone = fixture.keys(ROOT_ID)[0].clone();

    let commit = fixture.commit("2026-12-01T11:00:10Z");
    let after = [
        prompt,
        line(json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T11:00:05Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"git commit -m x"}}]})),
        line(json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":0,"created_at":"2026-12-01T11:00:10Z","content":format!("Command output:\n[main {}] x\n", &commit[..7])})),
        line(json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T11:00:12Z","content":"Committed."})),
    ]
    .concat();
    fs::write(&transcript, after).unwrap();
    let report = fixture.ingest(&transcript, false).unwrap();
    assert_eq!(report.root.inserted, 2);
    assert!(fixture.links_of(ROOT_ID, &undone).is_empty());
    let committing = fixture
        .keys(ROOT_ID)
        .into_iter()
        .find(|key| key.starts_with("step:1:") && *key != undone)
        .unwrap();
    assert_eq!(fixture.links_of(ROOT_ID, &committing), [commit]);
}

/// Read in small batches, the transcript records what one read records.
#[test]
fn small_batches_record_every_response() {
    let fixture = Fixture::new();
    let transcript = fixture.write(
        ROOT_ID,
        &fixture.fixture(
            "v1.6.1/subagent-background.parent.transcript_full.jsonl",
            "",
        ),
    );
    let located = Adapter.admit_file(&transcript, None).unwrap();
    let mut source = located.source;
    let mut cursor = Adapter.initial_cursor(&Adapter.admit_file(&transcript, None).unwrap());
    let mut recorded = Vec::new();
    let mut limit = 600;
    for _ in 0..64 {
        let read = Adapter
            .read(
                &mut source,
                &cursor,
                &ReadContext {
                    worktree_root: &fixture.root,
                    rescan: false,
                    deadline: None,
                    limit: ReadLimit {
                        bytes: Some(limit),
                        units: None,
                    },
                },
            )
            .unwrap();
        let plan = Adapter.plan(
            &read.window,
            &PlanInput {
                harness: HarnessId::Antigravity,
                conversation_id: "antigravity:x",
                worktree_root: &fixture.root,
                finality: if read.limited {
                    Finality::Incremental
                } else {
                    Finality::Final
                },
                role: ConversationRole::Root,
                own_history_start: None,
            },
        );
        recorded.extend(plan.candidates.iter().map(|c| c.key.clone()));
        let moved = plan.resume.byte_offset != cursor.byte_offset;
        cursor = plan.resume;
        if !read.limited && !moved {
            break;
        }
        // As the engine does: a window in which nothing closed is read
        // again twice as large.
        if !moved {
            limit *= 2;
        }
    }
    assert_eq!(recorded.len(), 4, "{recorded:?}");
}

/// A scan records the root conversations Antigravity's index says started
/// in this worktree, and none other.
#[test]
fn a_scan_finds_this_worktrees_conversations_only() {
    let fixture = Fixture::new();
    let elsewhere = TempDir::new().unwrap();
    fixture.write(
        ROOT_ID,
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    fixture.write(
        "other-1",
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    fixture.write(
        "child-1",
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    let schema = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/antigravity/v1.6.1/conversation-summaries.schema.sql"),
    )
    .unwrap();
    let db = Connection::open(fixture.data_dir().join("conversation_summaries.db")).unwrap();
    db.execute_batch(&schema).unwrap();
    let uri = |path: &Path| url::Url::from_file_path(path).unwrap().to_string();
    for (id, workspace, parent) in [
        (ROOT_ID, uri(&fixture.root), ""),
        ("other-1", uri(elsewhere.path()), ""),
        ("child-1", uri(&fixture.root), ROOT_ID),
    ] {
        db.execute(
            "INSERT INTO conversation_summaries (conversation_id, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time) VALUES (?1, 0, ?2, ?3, 0)",
            params![id, json!([workspace]).to_string(), parent],
        )
        .unwrap();
    }
    drop(db);
    let found = Adapter.scan(&fixture.layout).unwrap();
    let ids: Vec<_> = found.iter().map(|l| l.conversation_id.clone()).collect();
    assert_eq!(ids, [format!("antigravity:{ROOT_ID}")]);
}

impl Fixture {
    /// `scenario`'s parent subagent file as the subagent file of `parent`.
    fn subagent_file(&self, parent: &str, scenario: &str, child: &str) {
        let dir = self
            .data_dir()
            .join("brain")
            .join(parent)
            .join(".system_generated/subagents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{child}.json")),
            self.fixture(scenario, ""),
        )
        .unwrap();
    }

    fn relations(&self) -> Vec<(String, String, String, bool)> {
        self.conn()
            .prepare(
                "SELECT child_id, parent_id, evidence, spawn_interaction_id IS NOT NULL FROM conversation_relations ORDER BY child_id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn title_of(&self, conversation: &str) -> String {
        self.conn()
            .query_row(
                "SELECT title FROM conversations WHERE id=?1",
                params![format!("antigravity:{conversation}")],
                |row| row.get(0),
            )
            .unwrap()
    }
}

const PARENT: &str = "00000000-0000-4000-8000-000000000401";
const BRANCH_CHILD: &str = "00000000-0000-4000-8000-000000000402";

/// A subagent is its own conversation, related to its parent and to the
/// response that started it, when the parent's subagent file and its
/// transcript agree; a branch-mode subagent's title names its branch, and
/// its commit is linked to the response that made it.
#[test]
fn a_subagent_is_recorded_with_its_parent() {
    let fixture = Fixture::new();
    let commit = fixture.commit("2026-12-01T10:20:34Z");
    let parent = fixture.write(
        PARENT,
        &fixture.fixture(
            "v1.6.1/branch-subagent-commit.parent.transcript_full.jsonl",
            &commit[..7],
        ),
    );
    fixture.write(
        BRANCH_CHILD,
        &fixture.fixture(
            "v1.6.1/branch-subagent-commit.child.transcript_full.jsonl",
            &commit[..7],
        ),
    );
    fixture.subagent_file(
        PARENT,
        "v1.6.1/branch-subagent-commit.parent.subagent.json",
        BRANCH_CHILD,
    );
    let report = fixture.ingest(&parent, false).unwrap();
    assert_eq!(report.root.inserted, 3);
    assert_eq!(fixture.keys(BRANCH_CHILD).len(), 6);
    assert_eq!(
        fixture.relations(),
        [(
            format!("antigravity:{BRANCH_CHILD}"),
            format!("antigravity:{PARENT}"),
            "parent_record".to_owned(),
            true
        )]
    );
    assert_eq!(
        fixture.title_of(BRANCH_CHILD),
        "Helper (self subagent) on branch subagent-Helper-self-0000abcd"
    );
    let committing = fixture
        .keys(BRANCH_CHILD)
        .into_iter()
        .find(|key| key.starts_with("step:7:"))
        .unwrap();
    assert_eq!(fixture.links_of(BRANCH_CHILD, &committing), [commit]);
    // Again: nothing new, and the relation is the same one.
    let again = fixture.ingest(&parent, false).unwrap();
    assert_eq!(again.root.inserted, 0);
    assert_eq!(fixture.relations().len(), 1);
}

/// A subagent file that names another step than the transcript's, or a
/// child the transcript never started, relates nothing.
#[test]
fn a_subagent_file_alone_relates_nothing() {
    let fixture = Fixture::new();
    let parent = fixture.write(
        PARENT,
        &fixture.fixture(
            "v1.6.1/branch-subagent-commit.parent.transcript_full.jsonl",
            "",
        ),
    );
    fixture.write(
        BRANCH_CHILD,
        &fixture.fixture(
            "v1.6.1/branch-subagent-commit.child.transcript_full.jsonl",
            "",
        ),
    );
    let dir = fixture
        .data_dir()
        .join("brain")
        .join(PARENT)
        .join(".system_generated/subagents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{BRANCH_CHILD}.json")),
        json!({"conversationId": BRANCH_CHILD, "spawnStepIndex": 5}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("stranger-1.json"),
        json!({"conversationId": "stranger-1", "spawnStepIndex": 2}).to_string(),
    )
    .unwrap();
    fixture.write(
        "stranger-1",
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    fixture.ingest(&parent, false).unwrap();
    assert!(fixture.relations().is_empty());
    assert!(fixture.keys(BRANCH_CHILD).is_empty());
    assert!(fixture.keys("stranger-1").is_empty());
}

impl Fixture {
    /// Antigravity's index, listing each `(id, workspace, parent)`.
    fn index(&self, rows: &[(&str, &Path, &str)]) {
        let schema = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/antigravity/v1.6.1/conversation-summaries.schema.sql"),
        )
        .unwrap();
        let path = self.data_dir().join("conversation_summaries.db");
        let _ = fs::remove_file(&path);
        let db = Connection::open(path).unwrap();
        db.execute_batch(&schema).unwrap();
        for (id, workspace, parent) in rows {
            let uri = url::Url::from_file_path(workspace).unwrap().to_string();
            db.execute(
                "INSERT INTO conversation_summaries (conversation_id, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time) VALUES (?1, 0, ?2, ?3, 0)",
                params![id, json!([uri]).to_string(), parent],
            )
            .unwrap();
        }
    }
}

/// An operator's `--transcript` or `--session` is refused for a
/// conversation Antigravity's index says started elsewhere, or that is a
/// subagent's; one the index does not list yet is read.
#[test]
fn an_operator_run_is_refused_for_another_projects_conversation_or_a_subagent() {
    let fixture = Fixture::new();
    let elsewhere = TempDir::new().unwrap();
    let transcript = fixture.write(
        ROOT_ID,
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    let check = || {
        let by_file = Adapter.locate_checked(&transcript, None, Some(&fixture.layout));
        let by_id = Adapter.locate_session(ROOT_ID, &fixture.layout);
        (by_file.map(|_| ()), by_id.map(|_| ()))
    };
    assert!(matches!(check(), (Ok(()), Ok(()))));
    fixture.index(&[(ROOT_ID, elsewhere.path(), "")]);
    assert!(matches!(
        check(),
        (
            Err(AntigravityIngestError::OtherProject),
            Err(AntigravityIngestError::OtherProject)
        )
    ));
    fixture.index(&[(ROOT_ID, &fixture.root, "parent-1")]);
    assert!(matches!(
        check(),
        (
            Err(AntigravityIngestError::SubagentConversation),
            Err(AntigravityIngestError::SubagentConversation)
        )
    ));
    fixture.index(&[(ROOT_ID, &fixture.root, "")]);
    assert!(matches!(check(), (Ok(()), Ok(()))));
}

/// A hook whose `workspacePaths` disagree with Antigravity's index records
/// nothing.
#[test]
fn a_hook_whose_workspace_the_index_contradicts_is_refused() {
    let fixture = Fixture::new();
    let elsewhere = TempDir::new().unwrap();
    let transcript = fixture.write(
        ROOT_ID,
        &fixture.fixture("v1.6.1/simple.transcript_full.jsonl", ""),
    );
    let request = hook_request(&Adapter, payload(&fixture, &transcript, "Stop", true)).unwrap();
    assert!(Adapter.locate_hook(&request, &fixture.layout).is_ok());
    fixture.index(&[(ROOT_ID, elsewhere.path(), "")]);
    assert!(matches!(
        Adapter.locate_hook(&request, &fixture.layout),
        Err(AntigravityIngestError::OtherProject)
    ));
}

/// A child Antigravity's index lists as a root, or as another
/// conversation's subagent, is not related to the parent that names it.
#[test]
fn a_child_the_index_contradicts_is_not_related() {
    for (listed_parent, related) in [("", false), ("someone-else", false), (PARENT, true)] {
        let fixture = Fixture::new();
        let parent = fixture.write(
            PARENT,
            &fixture.fixture(
                "v1.6.1/branch-subagent-commit.parent.transcript_full.jsonl",
                "",
            ),
        );
        fixture.write(
            BRANCH_CHILD,
            &fixture.fixture(
                "v1.6.1/branch-subagent-commit.child.transcript_full.jsonl",
                "",
            ),
        );
        fixture.subagent_file(
            PARENT,
            "v1.6.1/branch-subagent-commit.parent.subagent.json",
            BRANCH_CHILD,
        );
        fixture.index(&[
            (PARENT, &fixture.root, ""),
            (BRANCH_CHILD, &fixture.root, listed_parent),
        ]);
        fixture.ingest(&parent, false).unwrap();
        assert_eq!(
            !fixture.relations().is_empty(),
            related,
            "{listed_parent:?}"
        );
        assert_eq!(
            !fixture.keys(BRANCH_CHILD).is_empty(),
            related,
            "{listed_parent:?}"
        );
    }
}
