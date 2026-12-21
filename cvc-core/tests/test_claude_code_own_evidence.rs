#![allow(deprecated)]
//! Public issues 256 and 251: how a Claude Code session's thoughts reach a
//! commit.
//!
//! * #256: the post-commit linker's time window and path overlap must not
//!   give a Claude Code thought to a commit its own session did not report
//!   (a finished session's context-free responses, a turn undone with
//!   `/rewind`). MCP thoughts keep the window.
//! * #251: a commit that the session's own output names, but that an amend
//!   or a reset has since left behind, claims nothing.
//!
//! What still links: the session's own commit, through the evidence in its
//! transcript, together with the reasoning before it.
use chrono::{DateTime, Utc};
use cvc_core::claude_code::transcript::derived_interaction_id;
use cvc_core::claude_code::{ingest, IngestMode, IngestReport};
use cvc_core::db::CvcStore;
use cvc_core::linker;
use cvc_core::models::{Author, Conversation, Interaction, InteractionId};
use cvc_core::privacy::{McpCapture, PreparedPolicy};
use cvc_core::repository::RepositoryLayout;
use git2::{Repository, Signature, Time};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const SESSION: &str = "3c9e1a7f-5b2d-4e8a-9f1c-6d0b2a4e8c71";

struct Fixture {
    _temp: TempDir,
    layout: RepositoryLayout,
    root: PathBuf,
}

impl Fixture {
    /// A repository whose first commit is an hour old, so that everything
    /// the tests capture afterwards is inside the linker's window.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Fixture").unwrap();
        config
            .set_str("user.email", "fixture@example.invalid")
            .unwrap();
        let layout = RepositoryLayout::discover(temp.path()).unwrap();
        let root = layout.worktree_root().unwrap().to_path_buf();
        let fixture = Self {
            _temp: temp,
            layout,
            root,
        };
        fixture.commit_at("base.rs", now() - 3600);
        fixture
    }

    fn repo(&self) -> &Repository {
        self.layout.repository()
    }

    fn store(&self) -> CvcStore {
        CvcStore::open(self.layout.db_path()).unwrap()
    }

    fn root(&self) -> &str {
        self.root.to_str().unwrap()
    }

    /// Commits `file` at `secs` on the current branch and returns the SHA.
    fn commit_at(&self, file: &str, secs: i64) -> String {
        fs::write(self.root.join(file), format!("// {file} at {secs}\n")).unwrap();
        let repo = self.repo();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(file)).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let signature =
            Signature::new("Fixture", "fixture@example.invalid", &Time::new(secs, 0)).unwrap();
        let parents: Vec<git2::Commit> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parents: Vec<&git2::Commit> = parents.iter().collect();
        repo.commit(Some("HEAD"), &signature, &signature, file, &tree, &parents)
            .unwrap()
            .to_string()
    }

    /// Replaces the branch tip with a new commit of the same tree at `secs`,
    /// as `git commit --amend` does: the old tip is reached by nothing.
    fn amend(&self, secs: i64) -> String {
        let repo = self.repo();
        let head = repo.head().unwrap();
        let old = head.peel_to_commit().unwrap();
        let signature =
            Signature::new("Fixture", "fixture@example.invalid", &Time::new(secs, 0)).unwrap();
        let parents: Vec<git2::Commit> = old.parents().collect();
        let parents: Vec<&git2::Commit> = parents.iter().collect();
        let new = repo
            .commit(
                None,
                &signature,
                &signature,
                "amended",
                &old.tree().unwrap(),
                &parents,
            )
            .unwrap();
        repo.reference(head.name().unwrap(), new, true, "amend")
            .unwrap();
        new.to_string()
    }

    fn write_transcript(&self, lines: &[Value]) -> PathBuf {
        let dir = self.root.join(".transcripts");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{SESSION}.jsonl"));
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(&path, text).unwrap();
        path
    }

    fn ingest(&self, store: &CvcStore, path: &Path) -> IngestReport {
        ingest(
            &self.layout,
            store,
            &PreparedPolicy::built_ins_only(),
            path,
            Some(SESSION),
            IngestMode::Final,
        )
        .unwrap()
    }

    /// What Git's post-commit hook runs.
    fn post_commit(&self, store: &CvcStore) -> usize {
        linker::link_current_commit_to_floating_nodes(self.repo(), store).unwrap()
    }

    /// A context-free MCP thought of this worktree at `secs`.
    fn mcp_thought(&self, store: &CvcStore, secs: i64) -> InteractionId {
        let timestamp = time(secs);
        let id = InteractionId::new();
        store
            .capture_mcp(McpCapture::new(
                Conversation {
                    id: "mcp-conversation".to_owned(),
                    title: "MCP".to_owned(),
                    created_at: timestamp,
                },
                Interaction {
                    id: id.clone(),
                    conversation_id: "mcp-conversation".to_owned(),
                    parent_id: None,
                    timestamp,
                    author: Author::Agent,
                    user_prompt: "a thought".to_owned(),
                    model_name: None,
                    model_cot: None,
                    model_response: None,
                    source_request_id: None,
                },
                Vec::new(),
                Vec::new(),
                PreparedPolicy::built_ins_only(),
                cvc_core::repository::worktree_origin_fingerprint(&self.root).unwrap(),
            ))
            .unwrap();
        id
    }
}

fn now() -> i64 {
    Utc::now().timestamp()
}

fn time(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).unwrap()
}

fn at(secs: i64) -> String {
    time(secs).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Transcript lines of one session, chained by `parentUuid`.
struct Script {
    cwd: String,
    lines: Vec<Value>,
    next: usize,
}

impl Script {
    fn new(cwd: &str) -> Self {
        Self {
            cwd: cwd.to_owned(),
            lines: Vec::new(),
            next: 0,
        }
    }

    fn entry(&mut self, parent: Option<&str>, kind: &str, secs: i64, extra: Value) -> String {
        self.next += 1;
        let uuid = format!("e{}", self.next);
        let mut line = json!({
            "parentUuid": parent,
            "isSidechain": false,
            "type": kind,
            "uuid": uuid,
            "timestamp": at(secs),
            "sessionId": SESSION,
            "version": "2.1.260",
            "cwd": self.cwd,
        });
        for (key, value) in extra.as_object().unwrap() {
            line[key] = value.clone();
        }
        self.lines.push(line);
        uuid
    }

    fn prompt(&mut self, parent: Option<&str>, secs: i64, text: &str) -> String {
        self.entry(
            parent,
            "user",
            secs,
            json!({"message": {"role": "user", "content": text}}),
        )
    }

    fn respond(
        &mut self,
        parent: &str,
        request: &str,
        secs: i64,
        content: Value,
        stop: &str,
    ) -> String {
        self.entry(
            Some(parent),
            "assistant",
            secs,
            json!({
                "requestId": request,
                "message": {
                    "model": "m", "id": request, "type": "message", "role": "assistant",
                    "content": content, "stop_reason": stop, "stop_sequence": null,
                    "usage": {"input_tokens": 1, "output_tokens": 1},
                },
            }),
        )
    }

    fn say(&mut self, parent: &str, request: &str, secs: i64, text: &str) -> String {
        self.respond(
            parent,
            request,
            secs,
            json!([{"type": "text", "text": text}]),
            "end_turn",
        )
    }

    /// A response calling one tool, and the tool's result a second later.
    fn call(
        &mut self,
        parent: &str,
        request: &str,
        secs: i64,
        tool: &str,
        input: Value,
        result: &str,
    ) -> String {
        let tool_id = format!("toolu_{request}");
        let response = self.respond(
            parent,
            request,
            secs,
            json!([{"type": "tool_use", "id": tool_id, "name": tool, "input": input}]),
            "tool_use",
        );
        self.entry(
            Some(&response),
            "user",
            secs + 1,
            json!({"message": {"role": "user", "content": [
                {"tool_use_id": tool_id, "type": "tool_result", "content": result, "is_error": false}
            ]}}),
        )
    }
}

fn links(store: &CvcStore, id: &InteractionId) -> Vec<(String, String)> {
    let mut links: Vec<(String, String)> = store
        .get_artifact_links(id)
        .unwrap()
        .into_iter()
        .map(|link| (link.git_commit_hash.as_str().to_owned(), link.link_type))
        .collect();
    links.sort();
    links
}

fn response(request: &str) -> InteractionId {
    derived_interaction_id(SESSION, request)
}

/// #256: a finished session's context-free responses, and a commit someone
/// else makes in the same worktree afterwards. Until 0.8.0 the post-commit
/// linker gave that commit every one of them, as `temporal` links. Now it
/// gives them nothing; an MCP thought keeps the time window.
#[test]
fn a_finished_sessions_context_free_responses_and_anothers_commit() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let t = now();
    let mut script = Script::new(fixture.root());
    let prompt = script.prompt(None, t - 600, "Explain the module");
    let first = script.say(&prompt, "req_A", t - 590, "It parses the input.");
    script.say(&first, "req_B", t - 580, "Then it plans the captures.");
    let path = fixture.write_transcript(&script.lines);
    assert_eq!(fixture.ingest(&store, &path).inserted, 2);
    let mcp = fixture.mcp_thought(&store, t - 500);

    // Someone else's commit, which the session never reported.
    let sha = fixture.commit_at("other.rs", t);
    assert_eq!(fixture.post_commit(&store), 1, "the MCP thought only");
    for request in ["req_A", "req_B"] {
        assert!(links(&store, &response(request)).is_empty(), "{request}");
    }
    assert_eq!(links(&store, &mcp), [(sha, "temporal".to_owned())]);
}

/// #256: a turn that edited a file and was then undone with `/rewind` (the
/// transcript keeps it, and the conversation goes on from before it). The
/// person later writes that file and commits. Until 0.8.0 the undone turn's
/// context path overlapped the commit, so the linker linked it, and with it
/// every other response of the session, as `generated`. Now nothing is.
#[test]
fn a_rewound_turn_and_a_later_commit_of_the_file_it_touched() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let t = now();
    let feature = fixture.root.join("feature.rs");
    let mut script = Script::new(fixture.root());
    let prompt = script.prompt(None, t - 600, "Add a greeting");
    let result = script.call(
        &prompt,
        "req_A",
        t - 590,
        "Edit",
        json!({"file_path": feature, "old_string": "", "new_string": "fn greet() {}"}),
        "The file has been updated.",
    );
    script.say(&result, "req_B", t - 580, "Added the greeting.");
    // `/rewind` to before the first prompt: the next prompt starts afresh.
    let again = script.prompt(None, t - 300, "Never mind, just explain the module");
    script.say(&again, "req_C", t - 290, "It parses the input.");
    let path = fixture.write_transcript(&script.lines);
    assert_eq!(fixture.ingest(&store, &path).inserted, 3);

    fixture.commit_at("feature.rs", t);
    assert_eq!(fixture.post_commit(&store), 0);
    for request in ["req_A", "req_B", "req_C"] {
        assert!(links(&store, &response(request)).is_empty(), "{request}");
    }
    // The session's next ingest finds no commit of its own: still nothing.
    let report = fixture.ingest(&store, &path);
    assert_eq!(report.linked_from_commits, 0, "{report:?}");
}

/// The session's own commit. The post-commit hook runs before the
/// committing response is in the store and now links none of the session's
/// thoughts; the session's next ingest reads the commit in its own output
/// and links the committing response and the reasoning before it. Until
/// 0.8.0 the hook linked that reasoning by path and the ingest only the
/// committing response: the links end the same.
#[test]
fn the_sessions_own_commit_links_its_reasoning() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let t = now();
    let feature = fixture.root.join("feature.rs");
    let mut script = Script::new(fixture.root());
    let prompt = script.prompt(None, t - 300, "Add a greeting and commit it");
    let edited = script.call(
        &prompt,
        "req_A",
        t - 290,
        "Edit",
        json!({"file_path": feature, "old_string": "", "new_string": "fn greet() {}"}),
        "The file has been updated.",
    );
    // What a hook read before the commit.
    let path = fixture.write_transcript(&script.lines);
    assert_eq!(fixture.ingest(&store, &path).inserted, 1);

    let sha = fixture.commit_at("feature.rs", t);
    assert_eq!(fixture.post_commit(&store), 0);

    let committed = script.call(
        &edited,
        "req_B",
        t - 2,
        "Bash",
        json!({"command": "git commit -am greeting"}),
        &format!("[main {}] greeting\n 1 file changed", &sha[..7]),
    );
    script.say(&committed, "req_C", t + 5, "Committed.");
    fixture.write_transcript(&script.lines);
    let report = fixture.ingest(&store, &path);
    assert_eq!(report.inserted, 2, "{report:?}");
    assert_eq!(report.linked_from_commits, 2, "req_A and req_B");

    for request in ["req_A", "req_B"] {
        assert_eq!(
            links(&store, &response(request)),
            [(sha.clone(), "generated".to_owned())],
            "{request}"
        );
    }
    assert!(links(&store, &response("req_C")).is_empty());
}

/// #251: the session committed, then amended the commit before its next
/// ingest. The transcript still names the first commit, which no branch,
/// tag or HEAD reaches any more. Until 0.8.0 the rescue of Claude Code's
/// 0.7.x-compatible entry points linked to it anyway. Now that commit claims
/// nothing, and still bounds: the amended commit, which the amend's own
/// output names, claims only what came after the first.
#[test]
fn a_commit_amended_away_before_the_ingest() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let t = now() - 100;
    let sha = fixture.commit_at("feature.rs", t);
    let mut script = Script::new(fixture.root());
    let prompt = script.prompt(None, t - 30, "Commit the greeting");
    let thought = script.say(&prompt, "req_A", t - 20, "I will commit it.");
    let committed = script.call(
        &thought,
        "req_B",
        t - 2,
        "Bash",
        json!({"command": "git commit -am greeting"}),
        &format!("[main {}] greeting\n 1 file changed", &sha[..7]),
    );
    let fix = script.say(&committed, "req_C", t + 5, "The message needs fixing.");
    let amended = fixture.amend(t + 10);
    assert_ne!(amended, sha);
    let amending = script.call(
        &fix,
        "req_D",
        t + 8,
        "Bash",
        json!({"command": "git commit --amend -m 'greeting: add'"}),
        &format!("[main {}] greeting: add\n 1 file changed", &amended[..7]),
    );
    script.say(&amending, "req_E", t + 20, "Amended.");

    let path = fixture.write_transcript(&script.lines);
    let report = fixture.ingest(&store, &path);
    assert_eq!(report.inserted, 5, "{report:?}");
    assert_eq!(report.linked_from_commits, 2, "req_C and req_D");
    for request in ["req_A", "req_B", "req_E"] {
        assert!(links(&store, &response(request)).is_empty(), "{request}");
    }
    for request in ["req_C", "req_D"] {
        assert_eq!(
            links(&store, &response(request)),
            [(amended.clone(), "generated".to_owned())],
            "{request}"
        );
    }
}
