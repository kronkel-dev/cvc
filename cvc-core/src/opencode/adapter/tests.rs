//! The OpenCode adapter through the shared engine and store, against a
//! synthetic OpenCode data directory (public issues 194, 196 and 197).
//!
//! Every database is built from the synthetic fixtures of
//! `tests/fixtures/opencode/`, with `__WORKTREE__` filled in, in a temporary
//! data directory the adapter is pointed at ([`TEST_HOME`]). Nothing here
//! reads the real `~/.local/share/opencode`.
use super::*;
use crate::harness::engine::{self, EngineError, EngineOptions, EngineReport};
use crate::harness::{derived_interaction_id, PassiveChannel};
use crate::privacy::{self, PreparedPolicy};
use git2::{Repository, Signature, Time};
use rusqlite::{params, params_from_iter, Connection};
use serde_json::json;
use tempfile::TempDir;

const T: i64 = 1_786_000_000_000;
const ROOT_SESSION: &str = "ses_fixture0000000000000001";
const REVERTED: &str = "ses_fixture0000000000000002";
const FAMILY_ROOT: &str = "ses_fixture0000000000000041";
const CHILD_ONE: &str = "ses_fixture0000000000000042";
const GRANDCHILD: &str = "ses_fixture0000000000000045";

struct Fixture {
    _temp: TempDir,
    _data: TempDir,
    home: OpenCodeHome,
    layout: RepositoryLayout,
    store: CvcStore,
    policy: PreparedPolicy,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        TEST_HOME.with(|home| *home.borrow_mut() = None);
        TEST_PLUGIN_DIR.with(|dir| *dir.borrow_mut() = None);
        TEST_READ_DELAY.with(|delay| delay.set(Duration::ZERO));
    }
}

impl Fixture {
    /// A CVC repository whose acknowledgement covers OpenCode, and an
    /// OpenCode data directory with `version`'s `scenarios`.
    fn new(version: &str, scenarios: &[&str]) -> Self {
        let temp = TempDir::new().unwrap();
        drop(Repository::init(temp.path()).unwrap());
        let layout = RepositoryLayout::discover(temp.path()).unwrap();
        let root = layout.worktree_root().unwrap().to_path_buf();
        let store = CvcStore::open(layout.db_path()).unwrap();
        let policy = PreparedPolicy::load(&root).unwrap();
        privacy::acknowledge_capture_channels(
            layout.repository(),
            &[PassiveChannel::Harness(HarnessId::OpenCode)],
        )
        .unwrap();
        let data = TempDir::new().unwrap();
        let home = OpenCodeHome::at(data.path().join("opencode"));
        fs::create_dir_all(home.root()).unwrap();
        let fixture = Self {
            _temp: temp,
            _data: data,
            home,
            layout,
            store,
            policy,
            root,
        };
        fixture.build(version, scenarios, &[]);
        TEST_HOME.with(|test| *test.borrow_mut() = Some(fixture.home.clone()));
        TEST_PLUGIN_DIR.with(|dir| {
            *dir.borrow_mut() = Some(fixture._data.path().join("config/opencode/plugins"))
        });
        fixture
    }

    fn database(&self) -> PathBuf {
        self.home.root().join(super::super::home::DATABASE)
    }

    /// Builds the database afresh, with `replace` applied to the fixtures'
    /// text.
    fn build(&self, version: &str, scenarios: &[&str], replace: &[(&str, &str)]) {
        let _ = fs::remove_file(self.database());
        let connection = Connection::open(self.database()).unwrap();
        connection
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = OFF;")
            .unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode");
        connection
            .execute_batch(&fs::read_to_string(fixtures.join(version).join("schema.sql")).unwrap())
            .unwrap();
        for scenario in scenarios {
            let mut text = fs::read_to_string(fixtures.join(version).join(scenario))
                .unwrap()
                .replace("__WORKTREE__", self.root.to_str().unwrap());
            for (from, to) in replace {
                text = text.replace(from, to);
            }
            let document: Map<String, Value> = serde_json::from_str(&text).unwrap();
            for (table, rows) in &document {
                if table != "about" {
                    for row in rows.as_array().unwrap() {
                        insert(&connection, table, row.as_object().unwrap());
                    }
                }
            }
        }
    }

    /// Runs `sql` against the database, as OpenCode would write it.
    fn write(&self, sql: &str) {
        Connection::open(self.database())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn ingest(
        &self,
        located: Located<Source>,
        finality: Finality,
        rescan: bool,
    ) -> Result<EngineReport<MessageCursor>, EngineError<OpenCodeIngestError>> {
        engine::ingest(
            &Adapter,
            &self.layout,
            &self.store,
            &self.policy,
            located,
            EngineOptions {
                lock_wait: Duration::from_secs(5),
                ..EngineOptions::operator(finality, rescan)
            },
        )
    }

    /// A hook run for `payload`: its admission, then the engine in batches.
    fn hook(&self, payload: Value) -> Option<EngineReport<MessageCursor>> {
        let Value::Object(payload) = payload else {
            unreachable!()
        };
        let request = crate::harness::adapter::hook_request(&Adapter, payload).unwrap();
        let finality = Adapter.finality(request.event.as_deref());
        match Adapter.admit_hook(&request, &self.layout, None).unwrap() {
            Admission::Ingest(located) => Some(
                engine::ingest(
                    &Adapter,
                    &self.layout,
                    &self.store,
                    &self.policy,
                    located,
                    EngineOptions::hook(finality, std::time::Instant::now() + HOOK_BUDGET),
                )
                .unwrap(),
            ),
            Admission::PassOver => None,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(self.layout.db_path()).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn rows_of(&self, session: &str) -> i64 {
        self.count(&format!(
            "SELECT COUNT(*) FROM interactions WHERE conversation_id='opencode:{session}' AND capture_source='opencode'"
        ))
    }

    fn relations(&self) -> Vec<(String, String, String)> {
        self.conn()
            .prepare("SELECT child_id, parent_id, evidence FROM conversation_relations ORDER BY child_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// A commit at `seconds` after the fixtures' clock.
    fn commit(&self, seconds: i64) -> String {
        let repo = self.layout.repository();
        let signature = Signature::new(
            "Fixture",
            "fixture@example.invalid",
            &Time::new(T / 1000 + seconds, 0),
        )
        .unwrap();
        let tree = repo.treebuilder(None).unwrap().write().unwrap();
        let tree = repo.find_tree(tree).unwrap();
        let parents: Vec<git2::Commit> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parents: Vec<&git2::Commit> = parents.iter().collect();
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

    fn links_of(&self, session: &str, message: &str) -> Vec<String> {
        let id = derived_interaction_id(
            HarnessId::OpenCode,
            &format!("opencode:{session}"),
            &format!("msg:{message}"),
        );
        self.conn()
            .prepare("SELECT git_commit_hash FROM artifact_links WHERE interaction_id=?1")
            .unwrap()
            .query_map(params![id.to_string()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

/// Inserts `row` into `table`, with the columns OpenCode requires that a
/// scenario leaves out.
fn insert(connection: &Connection, table: &str, row: &Map<String, Value>) {
    let mut row = row.clone();
    match table {
        "project" => {
            row.entry("time_created").or_insert(json!(0));
            row.entry("time_updated").or_insert(json!(0));
            row.entry("sandboxes").or_insert(json!("[]"));
        }
        "session" | "session_v2" => {
            row.entry("slug").or_insert(json!("fixture"));
        }
        "kv" => {
            row.entry("time_created").or_insert(json!(0));
        }
        _ => {}
    }
    if let (Some(created), false) = (
        row.get("time_created").cloned(),
        row.contains_key("time_updated"),
    ) {
        row.insert("time_updated".into(), created);
    }
    let columns: Vec<String> = row.keys().cloned().collect();
    let sql = format!(
        "INSERT OR REPLACE INTO {table} ({}) VALUES ({})",
        columns.join(", "),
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
    connection.execute(&sql, params_from_iter(values)).unwrap();
}

fn idle(session: &str, cwd: &Path) -> Value {
    json!({"session_id": session, "hook_event_name": "idle", "cwd": cwd.to_str().unwrap()})
}

/// A hook run records each closed step once; a second run, and a rescan,
/// record nothing again and never move the cursor back.
#[test]
fn a_hook_run_records_each_step_once_and_rescans_are_idempotent() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let report = fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    assert_eq!(report.root.inserted, 5);
    // A final read closes no step that nothing follows.
    assert_eq!(report.root.pending, 1);
    assert_eq!(fixture.rows_of(ROOT_SESSION), 5);
    let cursor = report.root.cursor.clone();
    assert_eq!(cursor.message_id.as_deref(), Some("msg_0000000000ajStep"));

    let again = fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    assert_eq!(again.root.inserted, 0);
    let located = Adapter
        .locate_session(&format!("opencode:{ROOT_SESSION}"), &fixture.layout)
        .unwrap();
    let rescan = fixture.ingest(located, Finality::Final, true).unwrap();
    assert_eq!(rescan.root.inserted, 0);
    assert_eq!(rescan.root.already_present, 5);
    assert_eq!(fixture.rows_of(ROOT_SESSION), 5);
    let stored = fixture
        .store
        .harness_cursor(HarnessId::OpenCode, &format!("opencode:{ROOT_SESSION}"))
        .unwrap()
        .unwrap();
    assert_eq!(
        MessageCursor::decode_stored(&stored).unwrap().place(),
        cursor.place()
    );

    // The open step closes; the next run records it alone.
    fixture.write(&format!(
        "UPDATE message SET data = json_set(data, '$.time.completed', {}) WHERE id = 'msg_0000000000clStep'",
        T + 42_000
    ));
    let closed = fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    assert_eq!(closed.root.inserted, 1);
    assert_eq!(fixture.rows_of(ROOT_SESSION), 6);
}

/// A hook for a child session ingests its whole family from the root, in
/// one run: each child a conversation of its own, related to its own parent
/// from the store's rows, and no other family's session.
#[test]
fn a_childs_hook_ingests_its_whole_family_from_the_root() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let report = fixture.hook(idle(GRANDCHILD, &fixture.root)).unwrap();
    assert_eq!(
        report.root.conversation_id,
        format!("opencode:{FAMILY_ROOT}")
    );
    let members: Vec<&str> = report
        .members
        .iter()
        .map(|member| member.conversation_id.as_str())
        .collect();
    assert_eq!(
        members,
        [
            "opencode:ses_fixture0000000000000042",
            "opencode:ses_fixture0000000000000043",
            "opencode:ses_fixture0000000000000044",
            "opencode:ses_fixture0000000000000045",
        ]
    );
    let relations = fixture.relations();
    let parent_of = |child: &str| {
        relations
            .iter()
            .find(|(id, _, _)| id == &format!("opencode:{child}"))
            .map(|(_, parent, _)| parent.clone())
    };
    assert_eq!(
        parent_of(CHILD_ONE),
        Some(format!("opencode:{FAMILY_ROOT}"))
    );
    assert_eq!(parent_of(GRANDCHILD), Some(format!("opencode:{CHILD_ONE}")));
    assert_eq!(parent_of("ses_fixture0000000000000046"), None);
    assert_eq!(fixture.rows_of("ses_fixture0000000000000046"), 0);
    // The resumed child is one conversation, with both of its turns.
    assert_eq!(fixture.rows_of(CHILD_ONE), 3);
    // A child's text is its task.
    let prompt: String = fixture
        .conn()
        .query_row(
            "SELECT user_prompt FROM interactions WHERE conversation_id = ?1 ORDER BY timestamp LIMIT 1",
            params![format!("opencode:{CHILD_ONE}")],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        prompt.contains("Read the module and list its functions."),
        "{prompt}"
    );
    let again = fixture.hook(idle(CHILD_ONE, &fixture.root)).unwrap();
    assert_eq!(
        again.root.inserted + again.members.iter().map(|m| m.inserted).sum::<usize>(),
        0
    );
}

/// Public issue 268: after a subagent's turn, recorded by the child's own
/// idle run while the root's step was still running, the root's final idle
/// run records that step and reads every child, which has nothing new, so
/// it leaves no backlog flag and no pending rescue, even on a slow disk
/// where reading the root's one step takes most of a second.
#[test]
fn a_childs_idle_run_then_the_roots_final_run_leave_no_backlog() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    let last_step = "msg_410000004000A";
    fixture.write(&format!(
        "UPDATE message SET data = json_remove(data, '$.time.completed') WHERE id = '{last_step}'"
    ));
    let child = fixture.hook(idle(CHILD_ONE, &fixture.root)).unwrap();
    assert_eq!(child.root.pending, 1, "{child:?}");
    assert!(!child.backlog && !child.rescue_pending, "{child:?}");
    // The root's step closes, and its own idle starts its final run.
    fixture.write(&format!(
        "UPDATE message SET data = json_set(data, '$.time.completed', {}) WHERE id = '{last_step}'",
        T + 4_500
    ));
    TEST_READ_DELAY.with(|delay| delay.set(Duration::from_millis(400)));
    let root = fixture.hook(idle(FAMILY_ROOT, &fixture.root)).unwrap();
    assert_eq!(root.root.inserted, 1, "{root:?}");
    assert_eq!(root.members.len(), 4, "{root:?}");
    assert!(
        root.members.iter().all(|member| member.inserted == 0),
        "{root:?}"
    );
    assert!(
        !root.cut_short && !root.backlog && !root.rescue_pending,
        "{root:?}"
    );
    let stored = fixture
        .store
        .harness_cursor(HarnessId::OpenCode, &format!("opencode:{FAMILY_ROOT}"))
        .unwrap()
        .unwrap();
    let carry = MessageCursor::decode_stored(&stored).unwrap().carry;
    assert!(!carry.backlog && !carry.rescue_pending, "{carry:?}");
    assert!(engine::backlog::<Adapter>(&fixture.store)
        .unwrap()
        .is_empty());
}

/// A session that started in another directory (another repository, or no
/// repository at all) is passed over, whatever directory the payload names.
#[test]
fn a_session_started_elsewhere_is_passed_over() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let elsewhere = TempDir::new().unwrap();
    fixture.write(&format!(
        "UPDATE session SET directory = '{}' WHERE id = '{ROOT_SESSION}'",
        elsewhere.path().to_str().unwrap()
    ));
    assert!(fixture.hook(idle(ROOT_SESSION, &fixture.root)).is_none());
    assert_eq!(fixture.rows_of(ROOT_SESSION), 0);
    assert!(matches!(
        Adapter.locate_session(ROOT_SESSION, &fixture.layout),
        Err(OpenCodeIngestError::OtherRepository)
    ));
    assert!(Adapter.scan(&fixture.layout).unwrap().is_empty());
}

#[test]
fn a_scan_finds_each_family_of_this_repository_once() {
    let fixture = Fixture::new("v1.19.6", &["children.json", "multi-step.json"]);
    let found: Vec<String> = Adapter
        .scan(&fixture.layout)
        .unwrap()
        .into_iter()
        .map(|located| located.conversation_id)
        .collect();
    // The two roots, the other family's root and the orphan (a family of
    // its own); never a child on its own.
    assert_eq!(found.len(), 4, "{found:?}");
    for id in [
        FAMILY_ROOT,
        ROOT_SESSION,
        "ses_fixture0000000000000047",
        "ses_fixture0000000000000048",
    ] {
        assert!(found.contains(&format!("opencode:{id}")), "{id}");
    }
}

/// The commit a step's shell output names is linked, with the reasoning
/// before it, once the step is recorded.
#[test]
fn a_commit_the_session_made_is_linked() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let commit = fixture.commit(11);
    fixture.build(
        "v1.19.6",
        &["multi-step.json"],
        &[("abc1234def56", &commit[..12])],
    );
    fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    assert_eq!(
        fixture.links_of(ROOT_SESSION, "msg_00000000003cStep"),
        std::slice::from_ref(&commit)
    );
    assert_eq!(
        fixture.links_of(ROOT_SESSION, "msg_f0000000002bStep"),
        [commit]
    );
    assert!(fixture
        .links_of(ROOT_SESSION, "msg_00000000004dStep")
        .is_empty());
}

/// Responses a revert undid are never linked to a later commit, though they
/// stay recorded: neither while the revert is pending nor once OpenCode has
/// deleted them.
#[test]
fn undone_responses_are_never_linked() {
    let fixture = Fixture::new("v1.19.6", &["revert-and-fork.json"]);
    fixture.write(&format!(
        "UPDATE session SET revert = NULL WHERE id = '{REVERTED}'"
    ));
    fixture.hook(idle(REVERTED, &fixture.root)).unwrap();
    assert_eq!(fixture.rows_of(REVERTED), 2);

    // The person reverts the second turn, then prompts again: OpenCode
    // deletes it, and the new turn commits.
    fixture.write(&format!(
        "UPDATE session SET revert = '{{\"messageID\":\"msg_r00000000003User\"}}' WHERE id = '{REVERTED}'"
    ));
    let family = Family::new(HarnessId::OpenCode, format!("opencode:{REVERTED}"));
    let undone = Adapter.undone(&fixture.store, &family, None).unwrap();
    assert_eq!(undone.len(), 1);
    assert_eq!(undone[0].from, (T + 5_000) / 1000);

    let commit = fixture.commit(30);
    let step = |id: &str, parent: &str, created: i64, finish: &str| {
        json!({"role": "assistant", "parentID": parent, "modelID": "m", "providerID": "p", "mode": "build",
            "agent": "build", "path": {"cwd": fixture.root, "root": fixture.root}, "cost": 0,
            "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": created, "completed": created + 500}, "finish": finish, "id": id})
    };
    let bash = json!({"type": "tool", "callID": "c", "tool": "bash", "state": {"status": "completed",
        "input": {"command": "git commit -qm again"}, "title": "t", "metadata": {"exit": 0},
        "output": format!("CVC: Linked 0 thought(s) to commit {}.\n", &commit[..12]), "time": {"start": 0, "end": 0}}});
    fixture.write(&format!(
        "DELETE FROM part WHERE message_id IN ('msg_r00000000003User', 'msg_r00000000004Step');
         DELETE FROM message WHERE id IN ('msg_r00000000003User', 'msg_r00000000004Step');
         UPDATE session SET revert = NULL WHERE id = '{REVERTED}';
         INSERT INTO message VALUES ('msg_r00000000005User', '{REVERTED}', {t5}, {t5}, '{{\"role\":\"user\",\"time\":{{\"created\":{t5}}},\"agent\":\"build\",\"model\":{{\"providerID\":\"p\",\"modelID\":\"m\"}}}}');
         INSERT INTO part VALUES ('prt_r0000000051', 'msg_r00000000005User', '{REVERTED}', {t5}, {t5}, '{{\"type\":\"text\",\"text\":\"Commit the plan instead.\"}}');
         INSERT INTO message VALUES ('msg_r00000000006Step', '{REVERTED}', {t6}, {t6}, '{step6}');
         INSERT INTO part VALUES ('prt_r0000000061', 'msg_r00000000006Step', '{REVERTED}', {t6}, {t6}, '{bash}');",
        t5 = T + 20_000,
        t6 = T + 25_000,
        step6 = step("msg_r00000000006Step", "msg_r00000000005User", T + 25_000, "tool-calls"),
        bash = bash,
    ));
    fixture.hook(idle(REVERTED, &fixture.root)).unwrap();
    assert_eq!(
        fixture.links_of(REVERTED, "msg_r00000000006Step"),
        std::slice::from_ref(&commit)
    );
    assert_eq!(fixture.links_of(REVERTED, "msg_r00000000002Step"), [commit]);
    assert!(fixture
        .links_of(REVERTED, "msg_r00000000004Step")
        .is_empty());
    assert_eq!(
        fixture.rows_of(REVERTED),
        3,
        "the undone response stays recorded"
    );
}

#[test]
fn a_payload_value_is_never_quoted_and_a_bad_session_id_records_nothing() {
    let mut payload = Map::new();
    payload.insert("session_id".into(), json!(41));
    let error = crate::harness::adapter::hook_request(&Adapter, payload).unwrap_err();
    assert!(!error.to_string().contains("41"), "{error}");
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    for session in ["not-a-session", "ses_x/../y", "ses_absent0000000000000000"] {
        let request = crate::harness::adapter::hook_request(
            &Adapter,
            json!({"session_id": session}).as_object().unwrap().clone(),
        )
        .unwrap();
        let error = match Adapter.admit_hook(&request, &fixture.layout, None) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("{session} was admitted"),
        };
        assert!(!error.contains(session), "{error}");
    }
}

/// Public issue 268: OpenCode 1.19.6 loads only the plugin of the checkout
/// it runs in, even in a worktree nested inside the main checkout. A project
/// install writes the plugin, out of Git's way, into every checkout, nested
/// and not; status reports each, records the binary for new worktrees, and
/// calls the project installed only while every checkout holds it; uninstall
/// removes only CVC's own files, from every checkout, and the record.
#[test]
fn the_plugin_installs_into_every_checkout_and_out_of_git() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let binary = fixture.root.join("bin-cvc");
    fs::write(&binary, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let context = InstallContext {
        layout: &fixture.layout,
    };
    // A worktree nested inside the main checkout, and one beside it.
    let nested = linked_worktree(&fixture);
    let outside = TempDir::new().unwrap();
    let apart = outside.path().join("apart");
    fixture
        .layout
        .repository()
        .worktree("apart", &apart, None)
        .unwrap();
    let apart = fs::canonicalize(&apart).unwrap();
    let root = fs::canonicalize(&fixture.root).unwrap();
    assert!(nested.starts_with(&root));

    let outcome = Adapter
        .install(&context, InstallScope::Project, &binary)
        .unwrap();
    assert_eq!(outcome.action, InstallAction::Created);
    assert_eq!(outcome.location, root.join(plugin::PROJECT_RELATIVE_PATH));
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    for checkout in [&root, &nested, &apart] {
        let file = plugin::checkout_file(checkout);
        assert_eq!(
            plugin::installed(&file),
            Some(binary.clone()),
            "{checkout:?}"
        );
        let repo = Repository::open(checkout).unwrap();
        assert!(repo.is_path_ignored(plugin::PROJECT_RELATIVE_PATH).unwrap());
    }
    assert!(
        outcome.notes.contains(&format!(
            "installed in {}",
            nested.join(plugin::PROJECT_RELATIVE_PATH).display()
        )),
        "{:?}",
        outcome.notes
    );
    assert_eq!(
        crate::harness::record::read_record(&fixture.layout, HarnessId::OpenCode).unwrap(),
        Some(binary.clone())
    );

    let status = Adapter.status(&context).unwrap();
    assert_eq!(status.installed, [InstallScope::Project]);
    assert_eq!(status.binary.as_deref(), Some(binary.as_path()));
    assert!(status.problems.is_empty(), "{:?}", status.problems);
    assert!(
        status.notes.contains(&format!(
            "plugin installed in {} (this checkout)",
            root.join(plugin::PROJECT_RELATIVE_PATH).display()
        )),
        "{:?}",
        status.notes
    );
    // A nested worktree without its own plugin is reported as missing:
    // OpenCode does not load the main checkout's there.
    fs::remove_file(nested.join(plugin::PROJECT_RELATIVE_PATH)).unwrap();
    let status = Adapter.status(&context).unwrap();
    assert!(status.installed.is_empty(), "{status:?}");
    assert!(
        status.problems.contains(&format!(
            "no CVC plugin in {}; run `cvc harness install opencode` to add it",
            nested.join(plugin::PROJECT_RELATIVE_PATH).display()
        )),
        "{:?}",
        status.problems
    );
    // Installing again from the nested worktree restores it.
    let there = RepositoryLayout::discover(&nested).unwrap();
    let outcome = Adapter
        .install(
            &InstallContext { layout: &there },
            InstallScope::Project,
            &binary,
        )
        .unwrap();
    assert_eq!(outcome.location, nested.join(plugin::PROJECT_RELATIVE_PATH));
    assert_eq!(
        Adapter.status(&context).unwrap().installed,
        [InstallScope::Project]
    );

    let removed = Adapter.uninstall(&context, InstallScope::Project).unwrap();
    assert_eq!((removed.removed, removed.deleted_file), (1, true));
    assert!(
        removed
            .notes
            .contains(&"New worktrees will no longer get the OpenCode plugin.".to_owned()),
        "{:?}",
        removed.notes
    );
    for checkout in [&root, &nested, &apart] {
        assert!(!checkout.join(".opencode").exists(), "{checkout:?}");
    }
    assert_eq!(
        crate::harness::record::read_record(&fixture.layout, HarnessId::OpenCode).unwrap(),
        None
    );
    assert!(Adapter.status(&context).unwrap().installed.is_empty());
}

/// A file of the plugin's name that is not CVC's, in any checkout, stops a
/// project install before anything is written; a checkout where Git does
/// not ignore the file is skipped, with a warning, and the rest installed.
#[test]
fn a_project_install_refuses_a_foreign_file_and_skips_an_unignored_checkout() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let binary = fixture.root.join("bin-cvc");
    fs::write(&binary, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let context = InstallContext {
        layout: &fixture.layout,
    };
    let nested = linked_worktree(&fixture);
    let foreign = nested.join(plugin::PROJECT_RELATIVE_PATH);
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, "export default {}\n").unwrap();
    assert!(Adapter
        .install(&context, InstallScope::Project, &binary)
        .is_err());
    assert!(!fixture.root.join(".opencode").exists());
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "export default {}\n");

    fs::remove_file(&foreign).unwrap();
    fs::write(
        nested.join(".gitignore"),
        "!/.opencode/plugins/cvc-capture.js\n",
    )
    .unwrap();
    let outcome = Adapter
        .install(&context, InstallScope::Project, &binary)
        .unwrap();
    assert!(!foreign.exists());
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.starts_with(&format!(
                "skipped {}: Git does not ignore .opencode/plugins/cvc-capture.js there",
                nested.display()
            ))),
        "{:?}",
        outcome.warnings
    );
    assert!(plugin::installed(&plugin::checkout_file(
        &fs::canonicalize(&fixture.root).unwrap()
    ))
    .is_some());
    // Every checkout it could write holds it: installed, with a note.
    let status = Adapter.status(&context).unwrap();
    assert_eq!(status.installed, [InstallScope::Project]);
    assert!(status.problems.is_empty(), "{:?}", status.problems);
}

// ---- review fixes ----------------------------------------------------------------------

/// A linked worktree of the fixture's repository, with one commit so that
/// it can be made.
fn linked_worktree(fixture: &Fixture) -> PathBuf {
    let repo = fixture.layout.repository();
    if repo.head().is_err() {
        let tree = repo.treebuilder(None).unwrap().write().unwrap();
        let tree = repo.find_tree(tree).unwrap();
        let signature = Signature::now("Fixture", "fixture@example.invalid").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
    }
    let path = fixture._temp.path().join("linked");
    repo.worktree("linked", &path, None).unwrap();
    fs::canonicalize(path).unwrap()
}

/// A session is recorded by a run where it started, and a scan says how
/// many sessions it left to another place.
#[test]
fn a_session_is_recorded_where_it_started() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let linked = linked_worktree(&fixture);
    fixture.write(&format!(
        "UPDATE session SET directory = '{}' WHERE id = '{ROOT_SESSION}'",
        linked.to_str().unwrap()
    ));
    assert!(fixture.hook(idle(ROOT_SESSION, &fixture.root)).is_none());
    assert_eq!(fixture.rows_of(ROOT_SESSION), 0);
    assert!(matches!(
        Adapter.locate_session(ROOT_SESSION, &fixture.layout),
        Err(OpenCodeIngestError::OtherWorktree)
    ));
    assert!(Adapter.scan(&fixture.layout).unwrap().is_empty());
    assert_eq!(
        Adapter.scan_notes(&fixture.layout).unwrap(),
        ["1 OpenCode session belongs to another worktree of this repository; run `cvc ingest opencode --scan` there"]
    );
    // From the linked worktree, it is that worktree's.
    let there = RepositoryLayout::discover(&linked).unwrap();
    assert!(Adapter.locate_session(ROOT_SESSION, &there).is_ok());
}

/// An operator's final read leaves a running step open even when a later
/// step follows it; the session's own idle closes it.
#[test]
fn only_the_sessions_own_idle_closes_a_superseded_step() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let later = |id: &str, parent: &str, at: i64| {
        format!(
            "INSERT INTO message VALUES ('{id}', '{ROOT_SESSION}', {at}, {at}, '{{\"role\":\"assistant\",\"parentID\":\"{parent}\",\"modelID\":\"m\",\"providerID\":\"p\",\"mode\":\"build\",\"agent\":\"build\",\"path\":{{\"cwd\":\"/\",\"root\":\"/\"}},\"cost\":0,\"tokens\":{{\"input\":0,\"output\":0,\"reasoning\":0,\"cache\":{{\"read\":0,\"write\":0}}}},\"time\":{{\"created\":{at}}}}}');"
        )
    };
    fixture.write(&later(
        "msg_0000000000enStep",
        "msg_0000000000bkUser",
        T + 45_000,
    ));
    let located = Adapter
        .locate_session(ROOT_SESSION, &fixture.layout)
        .unwrap();
    let operator = fixture.ingest(located, Finality::Final, false).unwrap();
    assert_eq!(operator.root.inserted, 5);
    let idle_run = fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    assert_eq!(idle_run.root.inserted, 1, "the superseded step closes");
}

/// A child conversation's title names the agent that ran it.
#[test]
fn a_child_conversations_title_names_its_agent() {
    let fixture = Fixture::new("v1.19.6", &["children.json"]);
    fixture.write("UPDATE session SET title = 'Helper' WHERE id = 'ses_fixture0000000000000044'");
    fixture.hook(idle(FAMILY_ROOT, &fixture.root)).unwrap();
    let title = |id: &str| -> String {
        fixture
            .conn()
            .query_row(
                "SELECT title FROM conversations WHERE id = ?1",
                params![format!("opencode:{id}")],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(title("ses_fixture0000000000000044"), "Helper (@general)");
    assert!(
        title(CHILD_ONE).contains("@explore"),
        "{}",
        title(CHILD_ONE)
    );
}

/// The consent notice says exactly what is read of sessions other than the
/// ones recorded.
#[test]
fn the_notice_says_what_is_read_of_other_sessions() {
    let notice = HarnessId::OpenCode.channel().notice().unwrap();
    assert!(
        notice.contains("Of every other session only its id and start directory are read"),
        "{notice}"
    );
    assert!(!notice.contains("kv"), "{notice}");
}

/// A family the run could not find whole in time is left unread: the
/// commit rescue waits for a run that reads it all, and that run links.
#[test]
fn a_family_not_found_in_time_leaves_its_rescue_to_a_later_run() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    let commit = fixture.commit(11);
    fixture.build(
        "v1.19.6",
        &["multi-step.json"],
        &[("abc1234def56", &commit[..12])],
    );
    let mut located = Adapter
        .locate_session(ROOT_SESSION, &fixture.layout)
        .unwrap();
    located.source.deadline = Some(std::time::Instant::now());
    let report = fixture.ingest(located, Finality::Final, false).unwrap();
    assert!(report.cut_short);
    assert!(report.rescue_skipped);
    assert!(report.rescue_pending);
    assert!(fixture
        .links_of(ROOT_SESSION, "msg_00000000003cStep")
        .is_empty());

    let located = Adapter
        .locate_session(ROOT_SESSION, &fixture.layout)
        .unwrap();
    let report = fixture.ingest(located, Finality::Final, false).unwrap();
    assert!(!report.rescue_pending);
    assert_eq!(
        fixture.links_of(ROOT_SESSION, "msg_00000000003cStep"),
        std::slice::from_ref(&commit)
    );
}

/// Telling undone responses gets no time past the run's deadline: it fails,
/// so that the rescue waits.
#[test]
fn undone_responses_are_told_only_within_the_deadline() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    let family = Family::new(HarnessId::OpenCode, format!("opencode:{ROOT_SESSION}"));
    assert!(matches!(
        Adapter.undone(&fixture.store, &family, Some(std::time::Instant::now())),
        Err(OpenCodeIngestError::OutOfTime)
    ));
    assert!(Adapter
        .undone(&fixture.store, &family, None)
        .unwrap()
        .is_empty());
}

/// A run that read OpenCode's write-ahead log does not go on to judge its
/// responses from the database file alone, which may hold less: telling
/// undone responses fails, and the rescue waits.
#[test]
fn a_run_that_read_the_log_does_not_judge_from_the_file_alone() {
    let fixture = Fixture::new("v1.19.6", &["multi-step.json"]);
    fixture.hook(idle(ROOT_SESSION, &fixture.root)).unwrap();
    let family = Family::new(HarnessId::OpenCode, format!("opencode:{ROOT_SESSION}"));
    // As if this run had read the log, and OpenCode then closed it.
    RUN_MODE.with(|mode| mode.set(Some(ReadMode::Live)));
    assert!(matches!(
        Adapter.undone(&fixture.store, &family, None),
        Err(OpenCodeIngestError::ReadModeChanged)
    ));
    // A new run starts afresh.
    begin_run();
    assert!(Adapter
        .undone(&fixture.store, &family, None)
        .unwrap()
        .is_empty());
}
