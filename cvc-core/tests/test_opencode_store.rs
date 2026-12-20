//! The OpenCode reader and planner (public issue 195), against synthetic
//! databases built from the fixtures in `fixtures/opencode/` (see its README
//! for where their shapes come from).
use cvc_core::db::{RelationEvidence, RelationKind};
use cvc_core::harness::candidate::{
    CaptureCandidate, ConversationRole, Finality, PartKind, Plan, PlanInput, ReasoningKind,
    SourcePosition,
};
use cvc_core::harness::cursor::CursorCodec;
use cvc_core::harness::foreign_sqlite::ReadMode;
use cvc_core::harness::HarnessId;
use cvc_core::models::{Author, ToolStatus};
use cvc_core::opencode::family::{confirm_children, parent_relation};
use cvc_core::opencode::home::{OpenCodeHome, DATABASE};
use cvc_core::opencode::model::Layout;
use cvc_core::opencode::store::{MessageWindow, Store, StoreError, ALLOW};
use cvc_core::opencode::{self, MessageCursor};
use rusqlite::{params_from_iter, Connection};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// The worktree the fixtures are planned against. The planner reads no file,
/// so it need not exist.
fn root() -> &'static str {
    if cfg!(windows) {
        "C:/fixture/worktree"
    } else {
        "/fixture/worktree"
    }
}

const T: i64 = 1_786_000_000_000;
const ROOT_SESSION: &str = "ses_fixture0000000000000001";
const REVERTED: &str = "ses_fixture0000000000000002";
const FORK: &str = "ses_fixture0000000000000003";
const V2_SESSION: &str = "ses_fixture0000000000000021";
const COPIED: &str = "ses_fixture0000000000000031";
const NOT_COPIED: &str = "ses_fixture0000000000000032";
/// What the tests put in OpenCode's account and credential tables, which the
/// reader must never read. Joined at run time.
fn credential_marker() -> String {
    format!("{}-{}", "fixture", "credential-marker")
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode")
}

/// An OpenCode data directory holding a database built from `version`'s
/// schema and `scenarios`' rows, in WAL mode as OpenCode keeps it.
struct Fixture {
    _temp: tempfile::TempDir,
    home: OpenCodeHome,
}

impl Fixture {
    fn new(version: &str, scenarios: &[&str]) -> Self {
        Self::with_sql(version, scenarios, "")
    }

    /// [`Fixture::new`], with `sql` run after the scenarios' rows.
    fn with_sql(version: &str, scenarios: &[&str], sql: &str) -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path().join("opencode");
        fs::create_dir_all(&dir).unwrap();
        let connection = Connection::open(dir.join(DATABASE)).unwrap();
        connection
            // Rows are inserted table by table, in no particular order.
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = OFF;")
            .unwrap();
        connection
            .execute_batch(
                &fs::read_to_string(fixtures().join(version).join("schema.sql")).unwrap(),
            )
            .unwrap();
        for scenario in scenarios {
            let text = fs::read_to_string(fixtures().join(version).join(scenario))
                .unwrap()
                .replace("__WORKTREE__", root());
            let document: Map<String, Value> = serde_json::from_str(&text).unwrap();
            for (table, rows) in &document {
                if table == "about" {
                    continue;
                }
                for row in rows.as_array().unwrap() {
                    insert(&connection, table, row.as_object().unwrap());
                }
            }
        }
        connection.execute_batch(sql).unwrap();
        let marker = credential_marker();
        for (table, row) in [
            (
                "account",
                format!("INSERT INTO account(id, email, url, access_token, refresh_token, time_created, time_updated)
                   VALUES ('acc', 'someone@example.invalid', 'https://example.invalid', '{marker}', '{marker}', 0, 0)"),
            ),
            (
                "credential",
                format!("INSERT INTO credential(id, label, value, time_created, time_updated) VALUES ('cred', 'l', '{marker}', 0, 0)"),
            ),
            (
                "session_share",
                format!("INSERT INTO session_share(session_id, id, secret, url, time_created, time_updated)
                   VALUES ('ses_fixture0000000000000001', 'sh', '{marker}', 'https://example.invalid/s', 0, 0)"),
            ),
        ] {
            let exists: bool = connection
                .query_row(
                    "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            if exists {
                connection.execute_batch(&row).unwrap();
            }
        }
        // Closed: the log is checkpointed, as when OpenCode exits.
        drop(connection);
        Self {
            home: OpenCodeHome::at(&dir),
            _temp: temp,
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.home.database().unwrap()).unwrap()
    }

    fn dir(&self) -> &Path {
        self.home.root()
    }
}

/// Inserts `row` into `table`, with the columns OpenCode requires that the
/// scenario leaves out.
fn insert(connection: &Connection, table: &str, row: &Map<String, Value>) {
    let mut row = row.clone();
    let defaults: &[(&str, Value)] = match table {
        "project" => &[
            ("time_created", Value::from(0)),
            ("time_updated", Value::from(0)),
            ("sandboxes", Value::from("[]")),
        ],
        "session" | "session_v2" => &[("slug", Value::from("fixture"))],
        _ => &[],
    };
    for (column, value) in defaults {
        row.entry(*column).or_insert_with(|| value.clone());
    }
    if let (Some(created), false) = (
        row.get("time_created").cloned(),
        row.contains_key("time_updated"),
    ) {
        if table != "project" {
            row.insert("time_updated".into(), created);
        }
    }
    if table == "kv" {
        row.entry("time_created").or_insert(Value::from(0));
        row.entry("time_updated").or_insert(Value::from(0));
    }
    let columns: Vec<&String> = row.keys().collect();
    let sql = format!(
        // Scenarios share their project row (and a database its `kv` row).
        "INSERT OR REPLACE INTO {table} ({}) VALUES ({})",
        columns
            .iter()
            .map(|column| column.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        (1..=columns.len())
            .map(|at| format!("?{at}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let values: Vec<rusqlite::types::Value> = row
        .values()
        .map(|value| match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Bool(flag) => rusqlite::types::Value::Integer(i64::from(*flag)),
            Value::Number(number) => match number.as_i64() {
                Some(integer) => rusqlite::types::Value::Integer(integer),
                None => rusqlite::types::Value::Real(number.as_f64().unwrap()),
            },
            Value::String(text) => rusqlite::types::Value::Text(text.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        })
        .collect();
    connection
        .execute(&sql, params_from_iter(values))
        .unwrap_or_else(|error| panic!("{table}: {error}"));
}

fn conversation(session: &str) -> String {
    HarnessId::OpenCode.conversation_id(session).unwrap()
}

fn plan(window: &MessageWindow, from: &MessageCursor, finality: Finality) -> Plan<MessageCursor> {
    plan_full(window, from, finality, ConversationRole::Root, true)
}

fn plan_as(
    window: &MessageWindow,
    from: &MessageCursor,
    finality: Finality,
    role: ConversationRole,
) -> Plan<MessageCursor> {
    plan_full(window, from, finality, role, true)
}

/// The plan of a run that `went_idle` (the session's own idle started it) or
/// not.
fn plan_with(
    window: &MessageWindow,
    from: &MessageCursor,
    finality: Finality,
    went_idle: bool,
) -> Plan<MessageCursor> {
    plan_full(window, from, finality, ConversationRole::Root, went_idle)
}

fn plan_full(
    window: &MessageWindow,
    from: &MessageCursor,
    finality: Finality,
    role: ConversationRole,
    went_idle: bool,
) -> Plan<MessageCursor> {
    let conversation_id = conversation(&window.session.id);
    opencode::plan(
        window,
        from,
        &PlanInput {
            harness: HarnessId::OpenCode,
            conversation_id: &conversation_id,
            worktree_root: Path::new(root()),
            finality,
            role,
            own_history_start: None,
        },
        went_idle,
    )
}

fn read(store: &Store, session: &str, from: &MessageCursor) -> MessageWindow {
    let session = store.session(session).unwrap().unwrap();
    store.read_messages(&session, from, None).unwrap()
}

fn keys(plan: &Plan<MessageCursor>) -> Vec<&str> {
    plan.candidates.iter().map(|c| c.key.as_str()).collect()
}

fn kinds(candidate: &CaptureCandidate) -> Vec<(PartKind, &str)> {
    candidate
        .stimulus
        .iter()
        .map(|part| (part.kind, part.text.as_str()))
        .collect()
}

fn context(candidate: &CaptureCandidate) -> Vec<&str> {
    candidate
        .context
        .iter()
        .map(|item| item.file_path.as_str())
        .collect()
}

/// Nothing a read keeps holds what the reader must drop, or what it must
/// never read.
fn assert_clean(plan: &Plan<MessageCursor>, window: &MessageWindow) {
    let rendered = format!("{plan:?}{window:?}");
    for dropped in [
        "ENCRYPTED-FIXTURE",
        "SIGNED-FIXTURE",
        "base64",
        "reasoningEncryptedContent",
        "signature",
        credential_marker().as_str(),
    ] {
        assert!(!rendered.contains(dropped), "{dropped} was kept");
    }
}

#[test]
fn a_1x_session_is_read_in_time_order_and_planned() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let store = fixture.store();
    assert_eq!(store.layouts(), [Layout::V1]);
    let window = read(&store, ROOT_SESSION, &MessageCursor::start());
    assert!(!window.limited && !window.reverted);
    // In time order, although the ids wrapped: `msg_0…` was created after
    // `msg_f…`.
    let ids: Vec<&str> = window.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids[..3],
        [
            "msg_f0000000001aUser",
            "msg_f0000000002bStep",
            "msg_00000000003cStep"
        ]
    );

    let plan = plan(&window, &MessageCursor::start(), Finality::Incremental);
    assert_clean(&plan, &window);
    assert_eq!(
        keys(&plan),
        [
            "msg:msg_f0000000002bStep",
            "msg:msg_00000000003cStep",
            "msg:msg_00000000004dStep",
            "msg:msg_00000000006fStep",
            "msg:msg_0000000000ajStep",
        ]
    );
    // The open step is pending and the cursor stays before it.
    assert_eq!(plan.pending, 1);
    assert_eq!(
        plan.resume,
        MessageCursor::after(T + 34_000, "msg_0000000000ajStep", None)
    );
    assert_eq!(plan.title.as_ref().unwrap().text, "Add a greeting");
    assert_eq!(
        plan.first_prompt.as_deref(),
        Some("Add a greeting to hello.txt and commit it.")
    );

    let [first, commit, done, aborted, after_compaction] = &plan.candidates[..] else {
        panic!("five responses")
    };
    // The first step: the person's prompt, OpenAI's reasoning summary, the
    // file it wrote (and not the one outside the worktree).
    assert_eq!(
        kinds(first),
        [(
            PartKind::Prompt,
            "Add a greeting to hello.txt and commit it."
        )]
    );
    assert_eq!(first.author, Author::Human);
    let reasoning = first.reasoning.as_ref().unwrap();
    assert_eq!(reasoning.kind, ReasoningKind::ProviderSummary);
    assert_eq!(first.response.as_deref(), Some("I will write the file."));
    assert_eq!(first.tools.len(), 2);
    assert_eq!(context(first), ["hello.txt"]);
    assert_eq!(first.model_name.as_deref(), Some("fixture-model"));
    assert_eq!(first.parent, None);
    assert_eq!(first.timestamp.timestamp_millis(), T + 2_000);
    assert_eq!(
        first.start,
        SourcePosition::Row {
            time_ms: T + 2_000,
            id: "msg_f0000000002bStep".into()
        }
    );
    // A later step: the previous step's tool results; the commit it named.
    assert_eq!(
        commit
            .stimulus
            .iter()
            .map(|p| (p.kind, p.name.as_deref()))
            .collect::<Vec<_>>(),
        [
            (PartKind::ToolResult, Some("write")),
            (PartKind::ToolResult, Some("read"))
        ]
    );
    assert_eq!(commit.author, Author::System);
    assert_eq!(commit.commit_candidates, ["abc1234def56"]);
    assert_eq!(commit.parent.as_ref(), Some(&first.id));
    assert_eq!(context(done), ["hello.txt"]);
    // An aborted step is closed; its tool call left running was interrupted.
    assert_eq!(
        kinds(aborted),
        [
            (PartKind::Prompt, "Now run the tests."),
            (PartKind::Meta, "Called the Read tool with notes.txt"),
            (PartKind::Meta, "@reviewer"),
            (PartKind::Meta, "[file: text/plain]"),
        ]
    );
    assert_eq!(aborted.tools[0].status, ToolStatus::Failure);
    // The compaction's summary is the next response's stimulus, and no
    // response itself; the unfamiliar part is a placeholder, counted.
    assert_eq!(
        kinds(after_compaction),
        [
            (
                PartKind::CompactionSummary,
                "Summary: a greeting was added and committed; the tests were interrupted."
            ),
            (PartKind::Meta, "Continue if you have next steps."),
        ]
    );
    assert_eq!(after_compaction.unrecorded, ["hologram"]);
    assert_eq!(after_compaction.parent.as_ref(), Some(&aborted.id));
    assert_eq!(plan.drift.placeholders.get("hologram"), Some(&1));
}

#[test]
fn a_read_resumes_after_its_cursor_with_the_cursors_message_as_context() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let store = fixture.store();
    let all = plan(
        &read(&store, ROOT_SESSION, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Incremental,
    );
    // From the end: nothing again, the open step still pending.
    let again = plan(
        &read(&store, ROOT_SESSION, &all.resume),
        &all.resume,
        Finality::Incremental,
    );
    assert!(again.candidates.is_empty());
    assert_eq!(again.pending, 1);
    assert_eq!(again.resume, all.resume);
    // A final read still leaves the last step open: nothing follows it.
    let last = plan(
        &read(&store, ROOT_SESSION, &all.resume),
        &all.resume,
        Finality::Final,
    );
    assert!(last.candidates.is_empty());
    // From the middle: the same responses, keyed and chained alike, the
    // first with the cursor's step's tool results.
    let middle = MessageCursor::after(T + 10_000, "msg_00000000003cStep", None);
    let rest = plan(
        &read(&store, ROOT_SESSION, &middle),
        &middle,
        Finality::Incremental,
    );
    assert_eq!(keys(&rest), keys(&all)[2..]);
    assert_eq!(rest.candidates[0].stimulus, all.candidates[2].stimulus);
    assert_eq!(rest.candidates[0].parent, all.candidates[2].parent);
}

#[test]
fn a_window_takes_whole_messages_up_to_its_limit() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let store = fixture.store();
    let session = store.session(ROOT_SESSION).unwrap().unwrap();
    let whole = store
        .read_messages(&session, &MessageCursor::start(), None)
        .unwrap();
    let half = store
        .read_messages(&session, &MessageCursor::start(), Some(whole.bytes / 2))
        .unwrap();
    assert!(half.limited);
    assert!(half.bytes <= whole.bytes / 2);
    assert_eq!(half.messages[..], whole.messages[..half.messages.len()]);
    let none = store
        .read_messages(&session, &MessageCursor::start(), Some(1))
        .unwrap();
    assert!(none.limited && none.messages.is_empty());
}

#[test]
fn a_pending_revert_ends_the_window_and_a_forks_copied_history_is_skipped() {
    let fixture = Fixture::new("v1.19.6", &["revert-and-fork.json"]);
    let store = fixture.store();
    let window = read(&store, REVERTED, &MessageCursor::start());
    assert!(window.reverted);
    let reverted = plan(&window, &MessageCursor::start(), Finality::Final);
    assert_eq!(keys(&reverted), ["msg:msg_r00000000002Step"]);
    let session = store.session(REVERTED).unwrap().unwrap();
    assert_eq!(session.revert_from.as_deref(), Some("msg_r00000000003User"));
    let live = store.live_message_ids(&session).unwrap().unwrap();
    assert_eq!(
        live.into_iter().collect::<Vec<_>>(),
        ["msg_r00000000001User", "msg_r00000000002Step"]
    );

    let fork = plan(
        &read(&store, FORK, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    assert_eq!(keys(&fork), ["msg:msg_k00000000004Step"]);
    assert_eq!(fork.drift.skipped.get("inherited"), Some(&2));
    assert_eq!(
        kinds(&fork.candidates[0]),
        [(PartKind::Prompt, "Take the plan another way.")]
    );
}

#[test]
fn a_2x_session_is_read_by_seq_with_its_parts_in_both_places() {
    let fixture = Fixture::new("v2.2.6", &["multi-step.json"]);
    let store = fixture.store();
    assert_eq!(store.layouts(), [Layout::V2, Layout::V1]);
    let window = read(&store, V2_SESSION, &MessageCursor::start());
    let plan = plan(&window, &MessageCursor::start(), Finality::Incremental);
    assert_clean(&plan, &window);
    assert_eq!(
        keys(&plan),
        [
            "msg:msg_v2000000000004",
            "msg:msg_v2000000000005",
            "msg:msg_v2000000000006",
            "msg:msg_v2000000000011",
        ]
    );
    assert_eq!(plan.pending, 1);
    assert_eq!(
        plan.resume,
        MessageCursor::after(T + 10_000, "msg_v2000000000011", Some(10))
    );
    let [wrote, commit, committed, after] = &plan.candidates[..] else {
        panic!("four responses")
    };
    // `system` is harness context and never recorded.
    assert_eq!(
        kinds(wrote),
        [
            (
                PartKind::Prompt,
                "Add a greeting to hello.txt and commit it."
            ),
            (PartKind::Meta, "[file: image/png]"),
        ]
    );
    assert_eq!(
        wrote.reasoning.as_ref().unwrap().kind,
        ReasoningKind::Exposed
    );
    assert_eq!(wrote.response.as_deref(), Some("Wrote it."));
    assert_eq!(context(wrote), ["hello.txt"]);
    assert_eq!(wrote.start, SourcePosition::Seq(3));
    assert_eq!(commit.stimulus[0].name.as_deref(), Some("write"));
    assert_eq!(commit.commit_candidates, ["abc1234def56"]);
    assert_eq!(committed.response.as_deref(), Some("Committed."));
    assert_eq!(
        kinds(after),
        [
            (
                PartKind::CompactionSummary,
                "Summary: a greeting was committed."
            ),
            (PartKind::Meta, "Continue if you have next steps."),
            (PartKind::Meta, "[future-thing]"),
        ]
    );
    assert_eq!(after.unrecorded, ["future-thing"]);
    assert_eq!(
        after.reasoning.as_ref().unwrap().kind,
        ReasoningKind::ProviderSummary
    );
    for skipped in ["system", "idle", "agent-switched"] {
        assert_eq!(plan.drift.skipped.get(skipped), Some(&1), "{skipped}");
    }
}

/// A database upgraded to 2.x reads each session from one layout: the 2.x
/// copy once OpenCode has made one, else the 1.x rows. Keys and cursors are
/// the same in both, so a session recorded under 1.x is not recorded again.
#[test]
fn an_upgraded_database_reads_each_session_once() {
    let fixture = Fixture::new("v2.2.6", &["upgraded.json"]);
    let store = fixture.store();
    let copied = store.session(COPIED).unwrap().unwrap();
    assert_eq!(copied.layout, Layout::V2);
    assert_eq!(
        store.session(NOT_COPIED).unwrap().unwrap().layout,
        Layout::V1
    );
    let mut listed: Vec<String> = store
        .session_directories()
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    listed.sort();
    listed.dedup();
    assert_eq!(listed, [COPIED, NOT_COPIED]);

    let v2 = plan(
        &read(&store, COPIED, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    assert_eq!(
        keys(&v2),
        ["msg:msg_m00000000002Step", "msg:msg_m00000000004Step"]
    );
    // The cursor a 1.x read left resumes in the 2.x copy.
    let left_by_1x = MessageCursor::after(T + 2_000, "msg_m00000000002Step", None);
    let resumed = plan(
        &read(&store, COPIED, &left_by_1x),
        &left_by_1x,
        Finality::Final,
    );
    assert_eq!(keys(&resumed), ["msg:msg_m00000000004Step"]);
    assert_eq!(resumed.candidates[0].id, v2.candidates[1].id);
    let not_copied = plan(
        &read(&store, NOT_COPIED, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    assert_eq!(keys(&not_copied), ["msg:msg_n00000000002Step"]);
}

#[test]
fn an_unknown_layout_or_major_version_fails_loudly() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join("opencode");
    fs::create_dir_all(&dir).unwrap();
    Connection::open(dir.join(DATABASE))
        .unwrap()
        .execute_batch("CREATE TABLE conversations(id TEXT);")
        .unwrap();
    let database = OpenCodeHome::at(&dir).database().unwrap();
    assert!(matches!(
        Store::open(&database),
        Err(StoreError::UnknownLayout)
    ));

    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let mut session = fixture.store().session(ROOT_SESSION).unwrap().unwrap();
    session.version = "3.0.0-future".into();
    let error = fixture
        .store()
        .read_messages(&session, &MessageCursor::start(), None)
        .unwrap_err();
    assert!(matches!(error, StoreError::UnsupportedVersion));
    assert!(!error.to_string().contains("3.0.0"), "{error}");
}

/// The allow-list names no account, credential, share or permission table,
/// and no column of the session tables beyond what the reader needs.
#[test]
fn the_allow_list_holds_no_credential_table() {
    for table in [
        "account",
        "account_state",
        "control_account",
        "credential",
        "session_share",
        "permission",
        "project",
        "blob",
        "event",
    ] {
        assert!(!ALLOW.allows_column(table, ""), "{table}");
    }
    for column in [
        "share_url",
        "permission",
        "metadata",
        "summary_diffs",
        "model",
        "project_id",
    ] {
        assert!(!ALLOW.allows_column("session", column), "{column}");
        assert!(!ALLOW.allows_column("session_v2", column), "{column}");
    }
    assert!(!ALLOW.allows_column("kv", ""));
}

/// Reading creates and changes nothing in OpenCode's data directory: no
/// `-wal` or `-shm` file appears beside the database, and its bytes stay as
/// they were.
#[test]
fn reading_writes_nothing_in_opencodes_data_directory() {
    let fixture = Fixture::new("v2.2.6", &["multi-step.json", "upgraded.json"]);
    let state = |dir: &Path| {
        let mut entries: Vec<(String, String)> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let digest = hex::encode(Sha256::digest(fs::read(&path).unwrap()));
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    digest,
                )
            })
            .collect();
        entries.sort();
        entries
    };
    let before = state(fixture.dir());
    let store = fixture.store();
    for session in [V2_SESSION, COPIED, NOT_COPIED] {
        let window = read(&store, session, &MessageCursor::start());
        let _ = plan(&window, &MessageCursor::start(), Finality::Final);
        let _ = store
            .live_message_ids(&store.session(session).unwrap().unwrap())
            .unwrap();
    }
    let _ = store.session_directories().unwrap();
    drop(store);
    assert_eq!(state(fixture.dir()), before);
    assert_eq!(before.len(), 1, "the database alone: {before:?}");
}

#[test]
fn the_cursor_kind_is_its_own() {
    assert_eq!(MessageCursor::KIND, "opencode-message");
}

// ---- child (subagent) sessions, public issue 197 ------------------------------------

const FAMILY_ROOT: &str = "ses_fixture0000000000000041";
const CHILD_ONE: &str = "ses_fixture0000000000000042";
const CHILD_TWO: &str = "ses_fixture0000000000000043";
const UNREFERENCED: &str = "ses_fixture0000000000000044";
const GRANDCHILD: &str = "ses_fixture0000000000000045";
const OTHERS_CHILD: &str = "ses_fixture0000000000000046";
const ORPHAN: &str = "ses_fixture0000000000000048";

/// A family is found from the store's own `parent_id` rows, level by level,
/// each level in creation order: parallel children, the child no task part
/// names and the grandchild, and nothing of another family's.
#[test]
fn a_family_is_its_rows_parent_ids_level_by_level() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let store = fixture.store();
    let root = store.session(FAMILY_ROOT).unwrap().unwrap();
    let members: Vec<(String, usize)> = store
        .family(&root)
        .unwrap()
        .into_iter()
        .map(|member| (member.session.id, member.depth))
        .collect();
    assert_eq!(
        members,
        [
            (CHILD_ONE.to_owned(), 1),
            (CHILD_TWO.to_owned(), 1),
            (UNREFERENCED.to_owned(), 1),
            (GRANDCHILD.to_owned(), 2),
        ]
    );
    // Every member's root is the family's, from any depth.
    for id in [CHILD_ONE, GRANDCHILD, UNREFERENCED] {
        let session = store.session(id).unwrap().unwrap();
        assert_eq!(store.family_root(session).unwrap().id, FAMILY_ROOT, "{id}");
    }
    // A grandchild keeps its own parent.
    let grandchild = store.session(GRANDCHILD).unwrap().unwrap();
    let relation = parent_relation(&store, &grandchild).unwrap().unwrap();
    assert_eq!(relation.agent_id, CHILD_ONE);
    assert_eq!(relation.kind, RelationKind::Subagent);
    assert_eq!(relation.evidence, RelationEvidence::StoreIndex);
}

/// A child whose parent's row is gone has no relation and is a family of
/// its own; a task part's claim alone never makes one.
#[test]
fn a_relation_is_taken_only_from_the_stores_own_rows() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let store = fixture.store();
    let orphan = store.session(ORPHAN).unwrap().unwrap();
    assert!(orphan.parent_id.is_some());
    assert_eq!(parent_relation(&store, &orphan).unwrap(), None);
    assert_eq!(store.family_root(orphan).unwrap().id, ORPHAN);

    // The root's task parts name both children, the first twice (it was
    // resumed), and another family's child: one reference each, and only
    // those whose own row names the root are kept.
    let root = store.session(FAMILY_ROOT).unwrap().unwrap();
    let plan = plan(
        &read(&store, FAMILY_ROOT, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    let named: Vec<&str> = plan.children.iter().map(|c| c.agent_id.as_str()).collect();
    assert_eq!(named, [CHILD_ONE, CHILD_TWO, OTHERS_CHILD]);
    assert_eq!(plan.children[0].spawn_call_id.as_deref(), Some("call_c1"));
    assert_eq!(
        plan.children[0].spawn_key,
        Some(plan.candidates[0].key.clone())
    );
    let confirmed: Vec<String> = confirm_children(&store, &root, plan.children)
        .unwrap()
        .into_iter()
        .map(|c| c.agent_id)
        .collect();
    assert_eq!(confirmed, [CHILD_ONE, CHILD_TWO]);
}

/// A child's first user message is its task, not a prompt; a resumed child
/// is one session, so one conversation, with each call's task.
#[test]
fn a_childs_user_text_is_its_task_and_a_resumed_child_stays_one_session() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let store = fixture.store();
    let plan = plan_as(
        &read(&store, CHILD_ONE, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
        ConversationRole::Subagent,
    );
    assert_eq!(plan.candidates.len(), 3);
    assert_eq!(
        kinds(&plan.candidates[0]),
        [(PartKind::Task, "Read the module and list its functions.")]
    );
    assert_eq!(plan.candidates[0].author, Author::Human);
    assert_eq!(
        kinds(&plan.candidates[2]),
        [(PartKind::Task, "Also count the lines.")]
    );
    assert_eq!(plan.first_prompt, None);
    assert_eq!(
        plan.children
            .iter()
            .map(|c| c.agent_id.as_str())
            .collect::<Vec<_>>(),
        [GRANDCHILD]
    );
}

/// 2.x: a subagent call names its child, and the child's task is given
/// without OpenCode's opening line.
#[test]
fn a_2x_subagent_session_is_its_parents_child() {
    let fixture = Fixture::new("v2.2.6", &["children.json"]);
    let store = fixture.store();
    let root = store
        .session("ses_fixture0000000000000051")
        .unwrap()
        .unwrap();
    let members = store.family(&root).unwrap();
    assert_eq!(members.len(), 1);
    let child = &members[0].session;
    assert_eq!(child.id, "ses_fixture0000000000000052");
    let root_plan = plan(
        &read(&store, &root.id, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    let confirmed = confirm_children(&store, &root, root_plan.children).unwrap();
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].agent_id, child.id);
    let child_plan = plan_as(
        &read(&store, &child.id, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
        ConversationRole::Subagent,
    );
    assert_eq!(
        kinds(&child_plan.candidates[0]),
        [(PartKind::Task, "Count the files.")]
    );
}

/// While OpenCode copies 1.x sessions, a parent already in the 2.x tables
/// still finds a child that is only in the 1.x ones.
#[test]
fn a_child_not_yet_copied_is_still_in_its_family() {
    let fixture = Fixture::with_sql(
        "v2.2.6",
        &["upgraded.json"],
        &format!(
            "INSERT INTO session(id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('ses_fixture0000000000000033', 'prj_fixture', 'ses_fixture0000000000000031', 's', '{}', 't', '1.19.6', 1786000007000, 1786000007000);",
            root()
        ),
    );
    let store = fixture.store();
    let parent = store.session(COPIED).unwrap().unwrap();
    assert_eq!(parent.layout, Layout::V2);
    let members = store.family(&parent).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].session.layout, Layout::V1);
}

// ---- review fixes ----------------------------------------------------------------------

/// A session row in both layouts is read from the one updated last: a 1.x
/// row OpenCode wrote after copying it is not missed.
#[test]
fn a_session_is_read_from_the_layout_updated_last() {
    let fixture = Fixture::with_sql(
        "v2.2.6",
        &["upgraded.json"],
        &format!(
            "UPDATE session SET time_updated = {} WHERE id = '{COPIED}';",
            T + 99_000
        ),
    );
    let store = fixture.store();
    assert_eq!(store.session(COPIED).unwrap().unwrap().layout, Layout::V1);
    let tie = Fixture::new("v2.2.6", &["upgraded.json"]);
    assert_eq!(
        tie.store().session(COPIED).unwrap().unwrap().layout,
        Layout::V2
    );
}

/// A 2.x fork's history up to its boundary is its source's, even when the
/// copies' times would not tell.
#[test]
fn a_2x_forks_copied_history_ends_at_its_boundary() {
    let fork = "ses_fixture0000000000000025";
    let user = |text: &str| format!("{{\"text\":\"{text}\",\"time\":{{\"created\":0}}}}");
    let step = |text: &str, at: i64| {
        format!("{{\"agent\":\"build\",\"model\":{{\"id\":\"m\",\"providerID\":\"p\"}},\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}],\"time\":{{\"created\":{at},\"completed\":{}}}}}", at + 1)
    };
    let at = T + 100_000;
    let fixture = Fixture::with_sql(
        "v2.2.6",
        &["multi-step.json"],
        &format!(
            "INSERT INTO session_v2(id, project_id, fork_session_id, fork_boundary, slug, directory, version, time_created, time_updated)
               VALUES ('{fork}', 'prj_fixture', '{V2_SESSION}', '{{\"type\":\"through\",\"messageID\":\"msg_v2000000000004\"}}', 's', '/w', '2.2.6', {T}, {at});
             INSERT INTO session_message VALUES ('msg_evt_2', '{fork}', 'user', 2, {at}, {at}, '{u0}');
             INSERT INTO session_message VALUES ('msg_evt_3', '{fork}', 'assistant', 3, {a1}, {a1}, '{s0}');
             INSERT INTO session_message VALUES ('msg_own_4', '{fork}', 'user', 4, {a2}, {a2}, '{u1}');
             INSERT INTO session_message VALUES ('msg_own_5', '{fork}', 'assistant', 5, {a3}, {a3}, '{s1}');",
            u0 = user("copied question"),
            s0 = step("copied answer", at + 1),
            u1 = user("own question"),
            s1 = step("own answer", at + 3),
            a1 = at + 1,
            a2 = at + 2,
            a3 = at + 3,
        ),
    );
    let store = fixture.store();
    let session = store.session(fork).unwrap().unwrap();
    assert_eq!(session.inherited_through_seq, Some(3));
    let plan = plan(
        &read(&store, fork, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    assert_eq!(keys(&plan), ["msg:msg_own_5"]);
    assert_eq!(
        kinds(&plan.candidates[0]),
        [(PartKind::Prompt, "own question")]
    );
}

/// A database from an early 1.x, whose session table lacks the columns
/// added later (`agent`), is read with those as absent.
#[test]
fn an_early_1x_schema_is_read_without_its_later_columns() {
    let session = "ses_fixture0000000000000061";
    let fixture = Fixture::with_sql(
        "v1.2.0",
        &[],
        &format!(
            "INSERT INTO project(id, worktree, time_created, time_updated, sandboxes) VALUES ('prj_fixture', '/w', 0, 0, '[]');
             INSERT INTO session(id, project_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('{session}', 'prj_fixture', 's', '/w', 'Early', '1.2.0', {T}, {T});
             INSERT INTO message VALUES ('msg_e1', '{session}', {a}, {a}, '{{\"role\":\"user\",\"time\":{{\"created\":{a}}},\"agent\":\"build\",\"model\":{{\"providerID\":\"p\",\"modelID\":\"m\"}}}}');
             INSERT INTO part VALUES ('prt_e1', 'msg_e1', '{session}', {a}, {a}, '{{\"type\":\"text\",\"text\":\"An early question.\"}}');
             INSERT INTO message VALUES ('msg_e2', '{session}', {b}, {b}, '{{\"role\":\"assistant\",\"parentID\":\"msg_e1\",\"modelID\":\"m\",\"providerID\":\"p\",\"mode\":\"build\",\"path\":{{\"cwd\":\"/w\",\"root\":\"/w\"}},\"cost\":0,\"tokens\":{{\"input\":0,\"output\":0,\"reasoning\":0,\"cache\":{{\"read\":0,\"write\":0}}}},\"time\":{{\"created\":{b},\"completed\":{c}}}}}');
             INSERT INTO part VALUES ('prt_e2', 'msg_e2', '{session}', {b}, {b}, '{{\"type\":\"text\",\"text\":\"An early answer.\"}}');",
            a = T + 1_000,
            b = T + 2_000,
            c = T + 3_000,
        ),
    );
    let store = fixture.store();
    let row = store.session(session).unwrap().unwrap();
    assert_eq!(row.agent, None);
    let plan = plan(
        &read(&store, session, &MessageCursor::start()),
        &MessageCursor::start(),
        Finality::Final,
    );
    assert_eq!(keys(&plan), ["msg:msg_e2"]);
}

/// A window over large rows takes whole messages up to its limit and reads
/// no content past it: the rows after the limit hold content that cannot
/// be read at all (not UTF-8), so a read that fetched any of it would fail.
#[test]
fn a_window_over_large_rows_stops_at_its_limit() {
    let session = ROOT_SESSION;
    let mut sql = String::new();
    for n in 10..13 {
        let at = T + 200_000 + n * 10;
        sql.push_str(&format!(
            "INSERT INTO message VALUES ('msg_big{n:02}', '{session}', {at}, {at}, CAST(x'ff' AS TEXT) || hex(zeroblob(1024)));
             INSERT INTO part VALUES ('prt_big{n:02}', 'msg_big{n:02}', '{session}', {at}, {at}, CAST(x'ff' AS TEXT) || hex(zeroblob(524288)));"
        ));
    }
    for n in 0..10 {
        let at = T + 200_000 + n * 10;
        sql.push_str(&format!(
            "INSERT INTO message VALUES ('msg_big{n:02}', '{session}', {at}, {at}, '{{\"role\":\"user\",\"time\":{{\"created\":{at}}},\"agent\":\"build\",\"model\":{{\"providerID\":\"p\",\"modelID\":\"m\"}}}}');
             INSERT INTO part VALUES ('prt_big{n:02}', 'msg_big{n:02}', '{session}', {at}, {at}, '{{\"type\":\"text\",\"text\":\"' || hex(zeroblob(524288)) || '\"}}');"
        ));
    }
    let fixture = Fixture::with_sql("v1.19.6", &["multi-step.json"], &sql);
    let store = fixture.store();
    let row = store.session(session).unwrap().unwrap();
    let from = MessageCursor::after(T + 41_000, "msg_0000000000clStep", None);
    let limit = 5 * 1024 * 1024 / 2;
    let window = store.read_messages(&row, &from, Some(limit)).unwrap();
    assert!(window.limited);
    assert!(window.bytes <= limit, "{}", window.bytes);
    // The cursor's message and two of the large ones fit; a third would not.
    assert_eq!(window.messages.len(), 3);
}

/// A revert to a point at or before the cursor leaves an empty window: the
/// cursor stays, and nothing the revert hides is read.
#[test]
fn a_revert_at_or_before_the_cursor_holds_the_cursor() {
    let fixture = Fixture::new("v1.19.6", &["revert-and-fork.json"]);
    let store = fixture.store();
    let after_reverted = MessageCursor::after(T + 5_000, "msg_r00000000004Step", None);
    let window = read(&store, REVERTED, &after_reverted);
    assert!(window.reverted);
    assert!(window.messages.is_empty());
    let plan = plan(&window, &after_reverted, Finality::Final);
    assert!(plan.candidates.is_empty());
    assert_eq!(plan.resume, after_reverted);
    let at_revert = MessageCursor::after(T + 4_000, "msg_r00000000003User", None);
    assert!(read(&store, REVERTED, &at_revert).messages.is_empty());
}

/// A final read closes a running step only for the session whose idle
/// started the run, and only when a later assistant step follows it: a
/// queued prompt alone leaves it open.
#[test]
fn a_running_step_with_only_a_queued_prompt_stays_pending() {
    let queued = format!(
        "INSERT INTO message VALUES ('msg_0000000000dmUser', '{ROOT_SESSION}', {at}, {at}, '{{\"role\":\"user\",\"time\":{{\"created\":{at}}},\"agent\":\"build\",\"model\":{{\"providerID\":\"p\",\"modelID\":\"m\"}}}}');",
        at = T + 50_000
    );
    let fixture = Fixture::with_sql("v1.19.6", &["multi-step.json"], &queued);
    let store = fixture.store();
    let from = MessageCursor::after(T + 34_000, "msg_0000000000ajStep", None);
    let window = read(&store, ROOT_SESSION, &from);
    let plan = plan(&window, &from, Finality::Final);
    assert!(plan.candidates.is_empty());
    assert_eq!(plan.pending, 1);

    let later = format!(
        "{queued} INSERT INTO message VALUES ('msg_0000000000enStep', '{ROOT_SESSION}', {at}, {at}, '{{\"role\":\"assistant\",\"parentID\":\"msg_0000000000dmUser\",\"modelID\":\"m\",\"providerID\":\"p\",\"mode\":\"build\",\"path\":{{\"cwd\":\"/w\",\"root\":\"/w\"}},\"cost\":0,\"tokens\":{{\"input\":0,\"output\":0,\"reasoning\":0,\"cache\":{{\"read\":0,\"write\":0}}}},\"time\":{{\"created\":{at}}}}}');",
        at = T + 51_000
    );
    let fixture = Fixture::with_sql("v1.19.6", &["multi-step.json"], &later);
    let store = fixture.store();
    let window = read(&store, ROOT_SESSION, &from);
    let idle = plan_with(&window, &from, Finality::Final, true);
    assert_eq!(keys(&idle), ["msg:msg_0000000000clStep"]);
    let other = plan_with(&window, &from, Finality::Final, false);
    assert!(other.candidates.is_empty());
}

/// A child's row is taken as its parent's child only when the two rows
/// agree: created no earlier than its parent, in the same directory, and
/// with no loop in the rows.
#[test]
fn a_family_holds_only_children_whose_rows_agree_with_their_parent() {
    let row = |id: &str, parent: &str, directory: &str, created: i64| {
        format!(
            "INSERT INTO session(id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('{id}', 'prj_fixture', '{parent}', 's', '{directory}', 't', '1.19.6', {created}, {created});"
        )
    };
    let sql = [
        row("ses_fixture0000000000000071", FAMILY_ROOT, root(), T - 1),
        row(
            "ses_fixture0000000000000072",
            FAMILY_ROOT,
            "/elsewhere",
            T + 3_000,
        ),
        row(
            "ses_fixture0000000000000073",
            "ses_fixture0000000000000074",
            root(),
            T,
        ),
        row(
            "ses_fixture0000000000000074",
            "ses_fixture0000000000000073",
            root(),
            T,
        ),
    ]
    .concat();
    let fixture = Fixture::with_sql("v1.19.6", &["children.json"], &sql);
    let store = fixture.store();
    let root_session = store.session(FAMILY_ROOT).unwrap().unwrap();
    let members: Vec<String> = store
        .family(&root_session)
        .unwrap()
        .into_iter()
        .map(|member| member.session.id)
        .collect();
    for id in ["ses_fixture0000000000000071", "ses_fixture0000000000000072"] {
        assert!(!members.contains(&id.to_owned()), "{id}");
        let session = store.session(id).unwrap().unwrap();
        assert_eq!(parent_relation(&store, &session).unwrap(), None, "{id}");
        assert_eq!(store.family_root(session).unwrap().id, id);
    }
    let looped = store
        .session("ses_fixture0000000000000073")
        .unwrap()
        .unwrap();
    assert_eq!(parent_relation(&store, &looped).unwrap(), None);
    assert_eq!(
        store.family_root(looped).unwrap().id,
        "ses_fixture0000000000000073"
    );
    // The children that agree are all still there.
    assert_eq!(members.len(), 4);
}

/// The children read of one session are capped.
#[test]
fn the_children_of_one_session_are_capped() {
    let mut sql = String::new();
    for n in 0..(cvc_core::opencode::family::MAX_MEMBERS + 5) {
        sql.push_str(&format!(
            "INSERT INTO session(id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('ses_cap{n:05}', 'prj_fixture', '{FAMILY_ROOT}', 's', '{}', 't', '1.19.6', {at}, {at});",
            root(),
            at = T + 10_000 + n as i64
        ));
    }
    let fixture = Fixture::with_sql("v1.19.6", &["children.json"], &sql);
    let store = fixture.store();
    let root_session = store.session(FAMILY_ROOT).unwrap().unwrap();
    assert_eq!(
        store.children(&root_session.id).unwrap().len(),
        cvc_core::opencode::family::MAX_MEMBERS
    );
    assert_eq!(
        store.family(&root_session).unwrap().len(),
        cvc_core::opencode::family::MAX_MEMBERS
    );
}

/// A family walk stops once its deadline has passed.
#[test]
fn a_family_walk_stops_at_its_deadline() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let store = fixture.store();
    let root_session = store.session(FAMILY_ROOT).unwrap().unwrap();
    let stopped = store
        .family_until(&root_session, Some(std::time::Instant::now()))
        .unwrap();
    assert!(stopped.members.is_empty());
    assert!(!stopped.complete);
    let whole = store.family_until(&root_session, None).unwrap();
    assert_eq!(whole.members.len(), 4);
    assert!(whole.complete);
}

/// Encrypted and opaque values in a tool call's arguments and in its
/// output are not recorded, also inside a larger text.
#[test]
fn encrypted_and_opaque_tool_values_are_not_recorded() {
    // Token-shaped, so joined at run time.
    let token = format!("{}{}", "gAAAAA", "B".repeat(120));
    let session = ROOT_SESSION;
    let at = T + 300_000;
    let step = |id: &str, parent: &str, at: i64, finish: &str| {
        format!("INSERT INTO message VALUES ('{id}', '{session}', {at}, {at}, '{{\"role\":\"assistant\",\"parentID\":\"{parent}\",\"modelID\":\"m\",\"providerID\":\"p\",\"mode\":\"build\",\"agent\":\"build\",\"path\":{{\"cwd\":\"/w\",\"root\":\"/w\"}},\"cost\":0,\"tokens\":{{\"input\":0,\"output\":0,\"reasoning\":0,\"cache\":{{\"read\":0,\"write\":0}}}},\"time\":{{\"created\":{at},\"completed\":{done}}},\"finish\":\"{finish}\"}}');", done = at + 1)
    };
    let tool = format!(
        "{{\"type\":\"tool\",\"callID\":\"c\",\"tool\":\"delegate\",\"state\":{{\"status\":\"completed\",\"input\":{{\"encrypted_content\":\"plain words\",\"message\":\"{token}\",\"note\":\"see {token} here\"}},\"output\":\"result {token} end\",\"title\":\"t\",\"metadata\":{{}},\"time\":{{\"start\":0,\"end\":0}}}}}}"
    );
    let sql = format!(
        "{} INSERT INTO part VALUES ('prt_enc1', 'msg_enc0000001Step', '{session}', {at}, {at}, '{tool}');
         {} INSERT INTO part VALUES ('prt_enc2', 'msg_enc0000002Step', '{session}', {b}, {b}, '{{\"type\":\"text\",\"text\":\"done\"}}');",
        step("msg_enc0000001Step", "msg_0000000000bkUser", at, "tool-calls"),
        step("msg_enc0000002Step", "msg_0000000000bkUser", at + 10, "stop"),
        b = at + 10,
    );
    let fixture = Fixture::with_sql("v1.19.6", &["multi-step.json"], &sql);
    let store = fixture.store();
    let from = MessageCursor::after(T + 34_000, "msg_0000000000ajStep", None);
    let plan = plan(&read(&store, session, &from), &from, Finality::Final);
    let rendered = format!("{plan:?}");
    assert!(!rendered.contains(&token), "an opaque token was kept");
    assert!(
        !rendered.contains("plain words"),
        "an encrypted field was kept"
    );
    let call = plan
        .candidates
        .iter()
        .flat_map(|candidate| candidate.tools.iter())
        .find(|tool| tool.name == "delegate")
        .unwrap();
    assert!(
        call.arguments.contains("[cvc: encrypted, not recorded]"),
        "{}",
        call.arguments
    );
    assert!(
        call.arguments
            .contains("see [cvc: encrypted, not recorded] here"),
        "{}",
        call.arguments
    );
    let result = plan
        .candidates
        .iter()
        .flat_map(|candidate| candidate.stimulus.iter())
        .find(|part| part.name.as_deref() == Some("delegate"))
        .unwrap();
    assert_eq!(result.text, "result [cvc: encrypted, not recorded] end");
}

/// A family walk reads no more of a session row than it needs until the
/// row passes the family check: rows that fail it hold a title that cannot
/// be read at all, so a walk that read their full row would fail.
#[test]
fn a_family_walk_reads_only_what_it_checks_of_rows_that_fail() {
    let row = |id: &str, parent: &str, directory: &str, created: i64| {
        format!(
            "INSERT INTO session(id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('{id}', 'prj_fixture', '{parent}', 's', '{directory}', CAST(x'ff' AS TEXT), '1.19.6', {created}, {created});"
        )
    };
    let sql = [
        // A child elsewhere, and one created before its parent.
        row(
            "ses_fixture0000000000000081",
            FAMILY_ROOT,
            "/elsewhere",
            T + 3_000,
        ),
        row("ses_fixture0000000000000082", FAMILY_ROOT, root(), T - 1),
        // A session whose named parent is elsewhere.
        row("ses_fixture0000000000000083", "", root(), T),
        row(
            "ses_fixture0000000000000084",
            "ses_fixture0000000000000083",
            root(),
            T + 1,
        ),
        "UPDATE session SET directory = '/elsewhere' WHERE id = 'ses_fixture0000000000000083';"
            .to_owned(),
    ]
    .concat();
    let fixture = Fixture::with_sql("v1.19.6", &["children.json"], &sql);
    let store = fixture.store();
    let root_session = store.session(FAMILY_ROOT).unwrap().unwrap();
    assert_eq!(store.family(&root_session).unwrap().len(), 4);
    // The child's own row is read; its parent's, elsewhere, only as far as
    // the check.
    let child = store.session(CHILD_ONE).unwrap().unwrap();
    assert_eq!(store.family_root(child).unwrap().id, FAMILY_ROOT);
    let orphaned = "ses_fixture0000000000000084";
    let session = cvc_core::opencode::model::Session {
        title: None,
        ..store.session(CHILD_ONE).unwrap().unwrap()
    };
    let session = cvc_core::opencode::model::Session {
        id: orphaned.into(),
        parent_id: Some("ses_fixture0000000000000083".into()),
        ..session
    };
    assert_eq!(store.family_root(session.clone()).unwrap().id, orphaned);
    assert_eq!(parent_relation(&store, &session).unwrap(), None);
}

/// While OpenCode has its database open, a step it has committed only to
/// its write-ahead log is read; nothing is created beside the database and
/// the database file is unchanged.
#[test]
fn a_step_only_in_opencodes_log_is_read_while_opencode_runs() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let path = fixture.dir().join(DATABASE);
    // OpenCode, running: its log not checkpointed.
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(&format!(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             UPDATE message SET data = json_set(data, '$.time.completed', {}) WHERE id = 'msg_0000000000clStep';",
            T + 42_000
        ))
        .unwrap();
    let digest = |path: &Path| hex::encode(Sha256::digest(fs::read(path).unwrap()));
    let names = |dir: &Path| {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = (digest(&path), names(fixture.dir()));
    let store = fixture.store();
    assert_eq!(store.read_mode(), ReadMode::Live);
    let from = MessageCursor::after(T + 34_000, "msg_0000000000ajStep", None);
    let live = plan(
        &read(&store, ROOT_SESSION, &from),
        &from,
        Finality::Incremental,
    );
    assert_eq!(keys(&live), ["msg:msg_0000000000clStep"]);
    drop(store);
    assert_eq!((digest(&path), names(fixture.dir())), before);
    drop(writer);
    // Closed: the log is checkpointed and gone, and the snapshot holds it.
    let store = fixture.store();
    assert_eq!(store.read_mode(), ReadMode::Snapshot);
    let snapshot = plan(
        &read(&store, ROOT_SESSION, &from),
        &from,
        Finality::Incremental,
    );
    assert_eq!(keys(&snapshot), ["msg:msg_0000000000clStep"]);
}
