//! The Cursor adapter's own decisions, and its spool on disk.
use super::*;
use crate::cursor::event::Kind;
use crate::harness::adapter::hook_request;
use crate::harness::cursor::{CursorCodec, EpochReason};
use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsString;

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => unreachable!(),
    }
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect()
}

fn grok(event: &str) -> Value {
    json!({
        "hookEventName": event.to_ascii_lowercase(),
        "hook_event_name": event,
        "session_id": "s1",
        "sessionId": "s1",
        "cwd": "/w/sub",
        "workspaceRoot": "/w",
        "prompt": "a person's prompt",
        "promptId": "g1",
        "permission_mode": "default",
    })
}

#[test]
fn both_formats_are_cursors_and_antigravitys_is_not() {
    let adapter = Adapter;
    let none = env(&[]);
    let ours = CallerVerdict::Ours { foreign_env: None };
    assert_eq!(adapter.classify(&object(grok("Stop")), &none), ours);
    assert_eq!(
        adapter.classify(
            &object(json!({"cursor_version": "3.35.11", "hook_event_name": "stop"})),
            &none
        ),
        ours
    );
    assert_eq!(
        adapter.classify(
            &object(json!({"conversationId": "c", "workspacePaths": ["/w"]})),
            &none
        ),
        CallerVerdict::Foreign(Some(HarnessId::Antigravity))
    );
}

#[test]
fn a_request_names_the_session_its_start_and_its_worktree() {
    let adapter = Adapter;
    let request = hook_request(&adapter, object(grok("UserPromptSubmit"))).unwrap();
    assert_eq!(request.session.as_deref(), Some("s1"));
    assert_eq!(request.cwd, Some(PathBuf::from("/w/sub")));
    assert_eq!(request.roots, [PathBuf::from("/w")]);
    assert_eq!(
        adapter.start(&request, &env(&[])),
        StartLocation::Directory(PathBuf::from("/w"))
    );
    // Only allow-listed keys reach the adapter.
    assert!(request.extra.contains_key("prompt"));
    assert!(!request.extra.contains_key("permission_mode"));

    let cursor = hook_request(
        &adapter,
        object(json!({
            "cursor_version": "3.35.11", "hook_event_name": "stop",
            "conversation_id": "c1", "generation_id": "g1",
            "workspace_roots": ["/a", "/b"], "user_email": "someone@example.invalid"
        })),
    )
    .unwrap();
    assert_eq!(cursor.session.as_deref(), Some("c1"));
    // A window of several roots starts in the first.
    assert_eq!(cursor.cwd, Some(PathBuf::from("/a")));
    assert!(!cursor.extra.contains_key("user_email"));

    let error = adapter
        .request(object(
            json!({"cursor_version": "1", "workspace_roots": "/a"}),
        ))
        .unwrap_err();
    assert!(error.to_string().contains("`workspace_roots` is a string"));
    let bare = hook_request(&adapter, object(json!({"hook_event_name": "Stop"}))).unwrap();
    assert_eq!(
        adapter.start(&bare, &env(&[("GROK_WORKSPACE_ROOT", "/g")])),
        StartLocation::Directory(PathBuf::from("/g"))
    );
    assert_eq!(adapter.start(&bare, &env(&[])), StartLocation::Unknown);
    assert!(adapter.check_complete(&bare).is_err());
}

/// A stop ingests, and only a session's end is final; a tool call's hook
/// only keeps its event; a subagent's events are left to its parent.
#[test]
fn only_a_turns_end_ingests_and_only_a_sessions_end_is_final() {
    let adapter = Adapter;
    let request = |payload: Value| hook_request(&adapter, object(payload)).unwrap();
    assert!(adapter.ingests(&request(grok("Stop"))));
    assert!(adapter.ingests(&request(grok("SessionEnd"))));
    assert!(!adapter.ingests(&request(grok("PostToolUse"))));
    assert!(!adapter.ingests(&request(grok("UserPromptSubmit"))));
    let mut child = grok("SubagentStop");
    child["agent_type"] = json!("general-purpose");
    child["agent_id"] = json!("s1");
    assert!(!adapter.ingests(&request(child)));
    // A session's end ingests in the hook itself, briefly: the CLI ends its
    // hooks' processes when it exits.
    assert!(adapter
        .detached_payload(&request(grok("SessionEnd")))
        .is_none());
    assert!(adapter.detached_payload(&request(grok("Stop"))).is_some());
    assert!(adapter.budget(Some("SessionEnd")) < adapter.budget(Some("Stop")));
    assert_eq!(adapter.finality(Some("Stop")), Finality::Incremental);
    assert_eq!(adapter.finality(Some("sessionEnd")), Finality::Final);
    assert_eq!(
        adapter.contract(Some("PostToolUse")),
        OutputContract::EmptyObject
    );
}

/// The detached run gets the ids and paths it needs, never what was said,
/// and its own run reads it as an ingest that keeps no event.
#[test]
fn the_detached_payload_carries_no_text() {
    let adapter = Adapter;
    let mut payload = grok("Stop");
    payload["last_assistant_message"] = json!("the response");
    payload["transcript_path"] = json!("/h/t.jsonl");
    let request = hook_request(&adapter, object(payload)).unwrap();
    let detached = adapter.detached_payload(&request).unwrap();
    let text = Value::Object(detached.clone()).to_string();
    assert!(!text.contains("a person's prompt"));
    assert!(!text.contains("the response"));
    let again = hook_request(&adapter, detached).unwrap();
    assert_eq!(again.session.as_deref(), Some("s1"));
    assert_eq!(again.event.as_deref(), Some("Stop"));
    assert_eq!(again.record, Some(PathBuf::from("/h/t.jsonl")));
    assert!(adapter.ingests(&again));
}

/// What the spool keeps: the event's texts with credential values replaced
/// and scrubbed.
#[test]
fn a_spooled_event_is_sealed() {
    let temp = tempfile::TempDir::new().unwrap();
    let policy = crate::privacy::PreparedPolicy::load(temp.path()).unwrap();
    let value = "fixture-value-0123456789";
    let event = event::read(&object(json!({
        "hook_event_name": "PostToolUse", "hookEventName": "post_tool_use",
        "session_id": "s1", "tool_name": "run_terminal_command", "tool_use_id": "t1",
        "tool_input": {"command": format!("echo {value}")},
        "tool_response": {"type": "Bash", "exit_code": 0,
            "output_for_prompt": json!({"exitCode": 0, "output": format!("DEPLOY_API_TOKEN={value}\n")}).to_string()},
    })))
    .unwrap();
    let sealed = sealed(event, &policy);
    let stored = serde_json::to_string(&sealed).unwrap();
    assert!(!stored.contains(value), "{stored}");
    let Kind::Tool(tool) = sealed.kind else {
        panic!("a tool event");
    };
    // The value printed alone is replaced because it was learned from the
    // assignment; the assignment itself is then redacted by the scrub.
    assert_eq!(
        tool.input.unwrap()["command"],
        json!(format!("echo {}", redact::WITHHELD))
    );
    let output = tool.output.unwrap();
    assert!(
        output.contains(redact::WITHHELD)
            || !crate::privacy::redaction_marker_spans(&output).is_empty(),
        "{output}"
    );
}

fn line(conversation: &str, n: i64) -> SpoolLine {
    SpoolLine {
        v: SPOOL_VERSION,
        received_ms: n,
        root: Some("/w".to_owned()),
        subagent: false,
        event: event::Event {
            format: event::Format::Grok,
            name: "SessionStart".to_owned(),
            conversation: conversation.to_owned(),
            generation: None,
            at_ms: None,
            model: None,
            kind: Kind::SessionStart,
        },
    }
}

/// A read drops what the committed cursor says is recorded, the cursor that
/// commits next opens a new epoch, and nothing unrecorded is lost; a spool
/// left with nothing is deleted.
#[test]
fn the_spool_keeps_only_what_is_not_recorded() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path();
    for n in 0..3 {
        spool::append(cvc, &line("c1", n)).unwrap();
    }
    let path = spool::path(cvc, "c1");
    let first =
        spool::open_for_read(cvc, "c1", &JsonlCursor::start(path.to_string_lossy()), None).unwrap();
    assert_eq!(first.replaced, None);
    let len = first.len;
    let one_line = spool::render(&line("c1", 0)).len() as u64;
    let recorded = first.trusted.at(one_line);
    let second = spool::open_for_read(cvc, "c1", &recorded, None).unwrap();
    assert_eq!(second.replaced, Some(EpochReason::Recreated));
    assert_eq!(second.trusted.byte_offset, 0);
    assert_eq!(second.len, len - one_line);
    let window_bytes = fs::read(&path).unwrap();
    let window = Window::parse(&window_bytes, 0, &second.trusted).unwrap();
    assert_eq!(window.lines.len(), 2);
    // The old cursor no longer fits: the next read starts the new epoch's
    // spool from its start, which holds only what was not recorded.
    let again = spool::open_for_read(cvc, "c1", &recorded, None).unwrap();
    assert_eq!(again.trusted.byte_offset, 0);
    assert_eq!(again.replaced, Some(EpochReason::Recreated));
    let done = again.trusted.at(again.len);
    let empty = spool::open_for_read(cvc, "c1", &done, None).unwrap();
    assert!(empty.file.is_none());
    assert!(!path.exists());
    assert_eq!(empty.trusted.byte_offset, 0);
    assert_eq!(empty.trusted.epoch(), done.epoch());
    // The conversation's own name is the spool's, and a scan lists it.
    spool::append(cvc, &line("c2", 9)).unwrap();
    let listed = spool::conversations(cvc);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conversation, "c2");
}

#[cfg(unix)]
#[test]
fn a_spool_is_its_owners_only_and_never_a_link() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path();
    spool::append(cvc, &line("c1", 0)).unwrap();
    let path = spool::path(cvc, "c1");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(spool::dir(cvc)).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let elsewhere = temp.path().join("elsewhere.jsonl");
    fs::write(&elsewhere, "").unwrap();
    let linked = spool::path(cvc, "c3");
    std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
    assert!(spool::append(cvc, &line("c3", 0)).is_err());
    assert_eq!(fs::read(&elsewhere).unwrap(), b"");
}

/// A file an interrupted compaction left beside a spool is counted, and the
/// next read of that spool, under its lock, removes it.
#[test]
fn a_killed_compactions_file_is_swept_under_the_lock() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path();
    spool::append(cvc, &line("c1", 0)).unwrap();
    let path = spool::path(cvc, "c1");
    let stale = path.with_extension("tmp-999999");
    fs::write(&stale, "recorded text").unwrap();
    assert_eq!(spool::usage(cvc).2, 1);
    spool::open_for_read(cvc, "c1", &JsonlCursor::start(path.to_string_lossy()), None).unwrap();
    assert!(!stale.exists());
    assert_eq!(
        spool::usage(cvc),
        (1, fs::metadata(&path).unwrap().len(), 0)
    );
    spool::remove(cvc, "c1").unwrap();
    assert_eq!(spool::usage(cvc), (0, 0, 0));
}

/// With too little time left to read the session's transcript, a read
/// plans nothing and leaves the window for a later run.
#[test]
fn a_read_short_of_time_leaves_the_window_for_later() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path().to_path_buf();
    spool::append(&cvc, &line("c1", 0)).unwrap();
    let transcript = temp.path().join("t.jsonl");
    fs::write(&transcript, "").unwrap();
    let mut source = Source {
        cvc_dir: cvc.clone(),
        conversation: "c1".to_owned(),
        transcript: Some(TrustedTranscript {
            path: transcript,
            conversation: "c1".to_owned(),
            owner: Owner::Conversation,
        }),
        parsed: None,
    };
    let from = JsonlCursor::start(spool::path(&cvc, "c1").to_string_lossy());
    let read = |source: &mut Source, deadline| {
        Adapter
            .read(
                source,
                &from,
                &ReadContext {
                    worktree_root: temp.path(),
                    rescan: false,
                    limit: crate::harness::adapter::ReadLimit::WHOLE,
                    deadline,
                },
            )
            .unwrap()
    };
    let short = read(&mut source, Some(Instant::now()));
    assert!(short.limited);
    assert!(short.window.lines.is_empty());
    assert!(source.parsed.is_none());
    let whole = read(&mut source, None);
    assert_eq!(whole.window.lines.len(), 1);
    // Read once a run: an unreadable transcript is remembered as such.
    assert!(source.parsed.is_some());
}

fn copy_for(child: &str, parent: &str) -> SpoolLine {
    let mut copy = line(child, 1);
    copy.subagent = true;
    copy.event.kind = Kind::SubagentStart(event::Subagent {
        child: child.to_owned(),
        parent: Some(parent.to_owned()),
        task: Some("a task".to_owned()),
        ..event::Subagent::default()
    });
    copy
}

fn root_located(cvc: &Path, agent: &str) -> Located<Source> {
    located(cvc, agent, None).unwrap()
}

/// Once the root is finished (a final run that leaves its spool empty), the
/// spools of its subagents that no relation confirms are removed with their
/// marks; a subagent of another session stays, and nothing goes while the
/// root still has events to record.
#[test]
fn a_finished_roots_unconfirmed_subagent_spools_are_removed() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path().join("cvc");
    fs::create_dir_all(&cvc).unwrap();
    let store = crate::db::CvcStore::open(cvc.join("index.db")).unwrap();
    spool::append(&cvc, &copy_for("k1", "r1")).unwrap();
    spool::mark_subagent(&cvc, "k1", Some("r1")).unwrap();
    spool::append(&cvc, &copy_for("k2", "other")).unwrap();
    spool::mark_subagent(&cvc, "k2", Some("other")).unwrap();
    spool::append(&cvc, &line("r1", 0)).unwrap();
    let root = root_located(&cvc, "r1");
    // The root still holds events: nothing of its subagents goes.
    Adapter
        .settle(&root, &[], &store, &settled(Finality::Final, true))
        .unwrap();
    assert!(spool::path(&cvc, "k1").exists());
    spool::remove(&cvc, "r1").unwrap();
    // An incremental run leaves them too.
    Adapter
        .settle(&root, &[], &store, &settled(Finality::Incremental, true))
        .unwrap();
    assert!(spool::path(&cvc, "k1").exists());
    // A run that did not read the whole family leaves them too.
    Adapter
        .settle(&root, &[], &store, &settled(Finality::Final, false))
        .unwrap();
    assert!(spool::path(&cvc, "k1").exists());
    Adapter
        .settle(&root, &[], &store, &settled(Finality::Final, true))
        .unwrap();
    assert!(!spool::path(&cvc, "k1").exists());
    assert_eq!(spool::subagent_mark(&cvc, "k1"), None);
    assert!(spool::path(&cvc, "k2").exists());
    assert_eq!(
        spool::subagent_mark(&cvc, "k2"),
        Some(Some("other".to_owned()))
    );
}

/// A subagent's spool is a subagent's by its mark, whatever its first line:
/// a scan never takes it for a session, and a hook naming it ingests the
/// session at the top of its family.
#[test]
fn a_marked_subagent_is_never_taken_for_a_root() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path().to_path_buf();
    // Its own event first, unmarked, as a Cursor-format tool event would be.
    spool::append(&cvc, &line("k1", 0)).unwrap();
    spool::append(&cvc, &copy_for("k1", "r1")).unwrap();
    spool::mark_subagent(&cvc, "k1", Some("r1")).unwrap();
    spool::append(&cvc, &copy_for("g1", "k1")).unwrap();
    spool::mark_subagent(&cvc, "g1", Some("k1")).unwrap();
    let listed = spool::conversations(&cvc);
    assert!(listed.iter().all(|spooled| spooled.subagent), "{listed:?}");
    assert_eq!(root_of(&cvc, "g1"), Some("r1".to_owned()));
    assert_eq!(root_of(&cvc, "r1"), Some("r1".to_owned()));
    spool::mark_subagent(&cvc, "u1", None).unwrap();
    assert_eq!(root_of(&cvc, "u1"), None);
}

/// A hook naming a subagent locates the session at the top of its family,
/// and one naming a subagent whose parent is not known yet locates it as a
/// subagent, never as a session.
#[test]
fn a_hook_of_a_subagent_locates_its_family_root() {
    let temp = tempfile::TempDir::new().unwrap();
    git2::Repository::init(temp.path()).unwrap();
    let layout = RepositoryLayout::discover(temp.path()).unwrap();
    let cvc = layout.cvc_dir();
    fs::create_dir_all(&cvc).unwrap();
    spool::mark_subagent(&cvc, "k1", Some("r1")).unwrap();
    spool::mark_subagent(&cvc, "u1", None).unwrap();
    let request = |session: &str| HookRequest {
        session: Some(session.to_owned()),
        ..HookRequest::default()
    };
    let child = Adapter.locate_hook(&request("k1"), &layout).unwrap();
    assert_eq!(child.conversation_id, "cursor:r1");
    assert_eq!(child.role, ConversationRole::Root);
    let unknown = Adapter.locate_hook(&request("u1"), &layout).unwrap();
    assert_eq!(unknown.conversation_id, "cursor:u1");
    assert_eq!(unknown.role, ConversationRole::Subagent);
    let root = Adapter.locate_hook(&request("r1"), &layout).unwrap();
    assert_eq!(root.role, ConversationRole::Root);
}

/// Writes `cursor` as the committed cursor of `conversation_id`, as a batch
/// would.
fn commit_cursor(db: &Path, conversation_id: &str, cursor: &JsonlCursor) {
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO harness_cursors(harness, cursor_key, kind, version, epoch, state, updated_at) VALUES ('cursor', ?1, ?2, ?3, ?4, ?5, 0)",
            rusqlite::params![
                conversation_id,
                <JsonlCursor as CursorCodec>::KIND,
                <JsonlCursor as CursorCodec>::VERSION,
                cursor.epoch(),
                cursor.encode().to_string()
            ],
        )
        .unwrap();
}

/// A spool of two lines, the first recorded: its committed cursor rests
/// after it.
fn half_recorded(cvc: &Path, db: &Path, agent: &str) -> (PathBuf, u64) {
    spool::append(cvc, &line(agent, 0)).unwrap();
    spool::append(cvc, &line(agent, 1)).unwrap();
    let path = spool::path(cvc, agent);
    let opened = spool::open_for_read(
        cvc,
        agent,
        &JsonlCursor::start(path.to_string_lossy()),
        None,
    )
    .unwrap();
    let one = spool::render(&line(agent, 0)).len() as u64;
    commit_cursor(db, &format!("cursor:{agent}"), &opened.trusted.at(one));
    (path, one)
}

/// `cvc delete-local` takes the recorded bytes out of the spool and leaves
/// the rest (an open turn of a live session) to the normal flow, even when
/// the conversation holds no thought any more.
#[test]
fn delete_local_purges_only_what_is_recorded() {
    let temp = tempfile::TempDir::new().unwrap();
    git2::Repository::init(temp.path()).unwrap();
    let layout = RepositoryLayout::discover(temp.path()).unwrap();
    let cvc = layout.cvc_dir();
    fs::create_dir_all(&cvc).unwrap();
    let store = crate::db::CvcStore::open(layout.db_path()).unwrap();
    let (path, one) = half_recorded(&cvc, &layout.db_path(), "c1");
    let before = fs::metadata(&path).unwrap().len();
    assert_eq!(
        store.conversation_interaction_count("cursor:c1").unwrap(),
        0
    );
    purge_after_delete(&store, &layout, "cursor:c1").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), before - one);
    // Another agent's conversation is left alone.
    purge_after_delete(&store, &layout, "codex:c1").unwrap();
}

/// `settle` compacts only while the run's deadline allows: past it, the
/// spool is left for the next run.
#[test]
fn settle_past_the_deadline_leaves_compaction_to_the_next_run() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path().join("cvc");
    fs::create_dir_all(&cvc).unwrap();
    let db = cvc.join("index.db");
    let store = crate::db::CvcStore::open(&db).unwrap();
    let (path, one) = half_recorded(&cvc, &db, "r1");
    let before = fs::metadata(&path).unwrap().len();
    let root = located(&cvc, "r1", None).unwrap();
    let run = |deadline| crate::harness::adapter::SettleRun {
        finality: Finality::Incremental,
        complete: true,
        deadline,
    };
    Adapter
        .settle(&root, &[], &store, &run(Some(Instant::now())))
        .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), before);
    Adapter.settle(&root, &[], &store, &run(None)).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), before - one);
}

fn settled(finality: Finality, complete: bool) -> crate::harness::adapter::SettleRun {
    crate::harness::adapter::SettleRun {
        finality,
        complete,
        deadline: None,
    }
}

/// A subagent the family's relations confirm keeps its spool on the root's
/// final run whether or not that run read it (its read failed, or the
/// deadline came first): nothing of its events is lost.
#[test]
fn a_confirmed_subagent_this_run_did_not_read_keeps_its_spool() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path().join("cvc");
    fs::create_dir_all(&cvc).unwrap();
    let db = cvc.join("index.db");
    let store = crate::db::CvcStore::open(&db).unwrap();
    spool::append(&cvc, &copy_for("k1", "r1")).unwrap();
    spool::append(&cvc, &line("k1", 2)).unwrap();
    spool::mark_subagent(&cvc, "k1", Some("r1")).unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO conversation_relations(child_id, parent_id, kind, harness, evidence, recorded_at) VALUES ('cursor:k1', 'cursor:r1', 'subagent', 'cursor', 'parent_record', 0)",
            [],
        )
        .unwrap();
    let root = root_located(&cvc, "r1");
    let before = fs::read(spool::path(&cvc, "k1")).unwrap();
    // The member list is empty: the child's read failed or never came.
    for complete in [true, false] {
        Adapter
            .settle(&root, &[], &store, &settled(Finality::Final, complete))
            .unwrap();
        assert_eq!(fs::read(spool::path(&cvc, "k1")).unwrap(), before);
        assert_eq!(
            spool::subagent_mark(&cvc, "k1"),
            Some(Some("r1".to_owned()))
        );
    }
}

/// A mark file an interrupted write left beside a spool is swept under the
/// spool's lock, and counted meanwhile.
#[test]
fn a_killed_marks_file_is_swept_under_the_lock() {
    let temp = tempfile::TempDir::new().unwrap();
    let cvc = temp.path();
    spool::append(cvc, &line("k1", 0)).unwrap();
    let stale = spool::path(cvc, "k1").with_extension("subagent-tmp-999999");
    fs::write(&stale, "k1\nr1\n").unwrap();
    assert_eq!(spool::usage(cvc).2, 1);
    spool::mark_subagent(cvc, "k1", Some("r1")).unwrap();
    assert!(!stale.exists());
    fs::write(&stale, "k1\nr1\n").unwrap();
    spool::remove(cvc, "k1").unwrap();
    assert!(!stale.exists());
    assert_eq!(spool::usage(cvc), (0, 0, 0));
}
