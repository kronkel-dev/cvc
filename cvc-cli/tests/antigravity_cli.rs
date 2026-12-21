#![cfg(unix)]

//! Antigravity capture end to end (public issue 202): `cvc ingest
//! antigravity --hook` as Antigravity runs it, which starts the ingest
//! detached and returns, the operator's runs, and `cvc harness
//! install|uninstall antigravity` for the project and the user.
//!
//! Antigravity's home is `$HOME/.gemini` of the fixture's own home
//! directory, so nothing reads or writes the developer's. The transcripts
//! are the synthetic fixtures of `cvc-core/tests/fixtures/antigravity/`.
mod common;

use common::Fixture;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

const ROOT_ID: &str = "00000000-0000-4000-8000-000000000101";

fn data_dir(fixture: &Fixture) -> PathBuf {
    fixture.home.join(".gemini/antigravity-cli")
}

fn initialized() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    fs::create_dir_all(data_dir(&fixture).join("brain")).unwrap();
    fs::create_dir_all(fixture.home.join(".gemini/config")).unwrap();
    fixture
}

fn acknowledged() -> Fixture {
    let fixture = initialized();
    cvc_core::privacy::acknowledge_capture_channels(
        &fixture.open_repo(),
        &[cvc_core::harness::HarnessId::Antigravity.channel()],
    )
    .unwrap();
    fixture
}

/// The fixture `scenario` as the transcript of `conversation`.
fn transcript(fixture: &Fixture, scenario: &str, conversation: &str) -> PathBuf {
    let data = fs::canonicalize(data_dir(fixture)).unwrap();
    let text = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../cvc-core/tests/fixtures/antigravity")
            .join(scenario),
    )
    .unwrap()
    .replace("__WORKTREE__", fixture.repo.to_str().unwrap())
    .replace("__AGY_DATA__", data.to_str().unwrap())
    .replace("__COMMIT_SHORT__", "");
    let logs = data
        .join("brain")
        .join(conversation)
        .join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript_full.jsonl");
    fs::write(&path, text).unwrap();
    path
}

fn payload(fixture: &Fixture, transcript: &Path, event: &str) -> serde_json::Value {
    serde_json::json!({
        "artifactDirectoryPath": transcript.parent().unwrap(),
        "conversationId": ROOT_ID,
        "cwd": fixture.repo,
        "fullyIdle": true,
        "hookEventName": event,
        "lastUserInput": "the person's whole prompt",
        "modelName": "gemini-4-hydrogen-low",
        "rootConversationId": ROOT_ID,
        "transcriptPath": transcript,
        "workspacePaths": [fixture.repo],
        "continuationActive": false,
        "error": "",
        "executionNum": 0,
        "terminationReason": "NO_TOOL_CALL",
    })
}

fn hook(fixture: &Fixture, payload: &serde_json::Value) -> Output {
    let mut child = fixture
        .cvc_command(&["ingest", "antigravity", "--hook"])
        .current_dir(fixture.repo.join(".git"))
        .env("ANTIGRAVITY_CONVERSATION_ID", ROOT_ID)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    child.wait_with_output().unwrap()
}

fn thoughts(fixture: &Fixture) -> i64 {
    let Ok(connection) = rusqlite::Connection::open(fixture.index_db_path()) else {
        return 0;
    };
    connection
        .query_row(
            "SELECT COUNT(*) FROM interactions WHERE capture_source='antigravity'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0)
}

/// Waits for the detached ingest to record `count` thoughts.
fn wait_for(fixture: &Fixture, count: i64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while thoughts(fixture) < count {
        assert!(
            Instant::now() < deadline,
            "the detached ingest recorded nothing"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // And the run has let go of the session's lock.
    std::thread::sleep(Duration::from_millis(300));
}

/// A `Stop` hook prints the decision that lets the agent stop, nothing on
/// stderr, exits 0 at once, and the detached ingest records the
/// conversation; the next hook records nothing twice.
#[test]
fn a_stop_hook_returns_at_once_and_the_detached_ingest_records() {
    let fixture = acknowledged();
    let path = transcript(
        &fixture,
        "v1.6.1/tool-commit.transcript_full.jsonl",
        ROOT_ID,
    );
    let payload = payload(&fixture, &path, "Stop");
    let output = hook(&fixture, &payload);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"{}");
    assert!(output.stderr.is_empty(), "{output:?}");
    wait_for(&fixture, 5);
    let conversations = fixture.cvc_ok(&["conversations"]);
    assert!(
        conversations.contains(&format!("antigravity:{ROOT_ID}")),
        "{conversations}"
    );
    // The person's prompt in the payload is never stored.
    let stored: String = rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT group_concat(user_prompt, '') FROM interactions",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!stored.contains("the person's whole prompt"));

    let again = hook(&fixture, &payload);
    assert_eq!(again.status.code(), Some(0));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(thoughts(&fixture), 5);

    // Another event prints `{}`.
    let other = hook(&fixture, &self::payload(&fixture, &path, "PostToolUse"));
    assert_eq!(other.stdout, b"{}");
    assert!(other.stderr.is_empty());
}

/// Where nothing may be recorded, the hook still prints its contract,
/// writes nothing on stderr (which Antigravity copies into its log) and
/// exits 0: capture not acknowledged, a transcript outside Antigravity's
/// data directory, a payload of another shape.
#[test]
fn a_hook_that_records_nothing_is_silent() {
    let fixture = initialized();
    let path = transcript(&fixture, "v1.6.1/simple.transcript_full.jsonl", ROOT_ID);
    let output = hook(&fixture, &payload(&fixture, &path, "Stop"));
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"{}");
    assert!(output.stderr.is_empty(), "{output:?}");

    let fixture = acknowledged();
    let outside = fixture.temp.path().join("transcript_full.jsonl");
    fs::write(&outside, "{}\n").unwrap();
    let mut bad = payload(&fixture, &outside, "Stop");
    let output = hook(&fixture, &bad);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty(), "{output:?}");
    // A payload that cannot be read names no event: `{}`, which lets a
    // `Stop` stop too.
    bad["conversationId"] = serde_json::json!(7);
    let output = hook(&fixture, &bad);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"{}");
    assert!(output.stderr.is_empty(), "{output:?}");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(thoughts(&fixture), 0);
}

/// An operator's run records a transcript, and again records nothing new.
#[test]
fn an_operator_run_records_once() {
    let fixture = acknowledged();
    let path = transcript(
        &fixture,
        "v1.6.1/tool-commit.transcript_full.jsonl",
        ROOT_ID,
    );
    let path = path.to_str().unwrap();
    fixture.cvc_ok(&["ingest", "antigravity", "--transcript", path]);
    assert_eq!(thoughts(&fixture), 5);
    fixture.cvc_ok(&["ingest", "antigravity", "--transcript", path, "--rescan"]);
    fixture.cvc_ok(&["ingest", "antigravity", "--session", ROOT_ID]);
    assert_eq!(thoughts(&fixture), 5);
}

/// What Git tracks, and what it would show, in the main checkout.
fn tracked_state(fixture: &Fixture) -> String {
    let status = fixture
        .command("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&status.stdout).into_owned()
}

fn linked_worktree(fixture: &Fixture, name: &str) -> PathBuf {
    let path = fixture.temp.path().join(name);
    fixture.git(&["worktree", "add", "-q", "-b", name, path.to_str().unwrap()]);
    fs::canonicalize(path).unwrap()
}

/// A project install writes `.agents/hooks.json` into every checkout, kept
/// out of Git; a worktree created later gets it from Git's post-checkout
/// hook; uninstall (the project scope by default) removes them all and
/// leaves nothing Git sees changed. The user scope is written only when it
/// is asked for.
#[test]
fn project_install_covers_every_worktree_and_uninstall_removes_them_all() {
    let fixture = acknowledged();
    let before = tracked_state(&fixture);
    let existing = linked_worktree(&fixture, "wt");
    let binary = env!("CARGO_BIN_EXE_cvc");
    let installed = fixture.cvc_ok(&["harness", "install", "antigravity", "--binary", binary]);
    assert!(installed.contains("for this project"), "{installed}");
    assert!(installed.contains("trust"), "{installed}");
    let command = format!("'{binary}' ingest antigravity --hook");
    for root in [fixture.repo.clone(), existing.clone()] {
        let hooks: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(".agents/hooks.json")).unwrap()).unwrap();
        assert_eq!(
            hooks,
            serde_json::json!({"cvc": {"Stop": [{"type": "command", "command": command, "timeout": 10}]}})
        );
    }
    assert!(!fixture.home.join(".gemini/config/hooks.json").exists());
    assert_eq!(tracked_state(&fixture), before, "Git sees no change");
    let status = fixture.cvc_ok(&["harness", "status", "antigravity"]);
    assert!(status.contains("project_hooks_installed: yes"), "{status}");
    assert!(status.contains("capture_covered: true"), "{status}");

    let later = linked_worktree(&fixture, "later");
    assert!(later.join(".agents/hooks.json").is_file());

    fixture.cvc_ok(&[
        "harness",
        "install",
        "antigravity",
        "--scope",
        "user",
        "--binary",
        binary,
    ]);
    assert!(fixture.home.join(".gemini/config/hooks.json").is_file());

    let removed = fixture.cvc_ok(&["harness", "uninstall", "antigravity"]);
    assert!(removed.contains("user"), "{removed}");
    for root in [&fixture.repo, &existing, &later] {
        assert!(!root.join(".agents/hooks.json").exists(), "{root:?}");
    }
    // The user's hooks stay until they are asked for.
    assert!(fixture.home.join(".gemini/config/hooks.json").is_file());
    fixture.cvc_ok(&["harness", "uninstall", "antigravity", "--scope", "user"]);
    assert!(!fixture.home.join(".gemini/config/hooks.json").exists());
    assert_eq!(tracked_state(&fixture), before);
}

/// A worktree Antigravity creates for a branch-mode subagent, inside its
/// own data directory, gets no hooks file from Git's post-checkout hook:
/// CVC writes nothing into Antigravity's directories.
#[test]
fn a_worktree_inside_antigravitys_data_directory_gets_nothing() {
    let fixture = acknowledged();
    let binary = env!("CARGO_BIN_EXE_cvc");
    fixture.cvc_ok(&["harness", "install", "antigravity", "--binary", binary]);
    let inside = data_dir(&fixture).join("worktrees/root-1/subagent-Helper-self-0000abcd");
    fs::create_dir_all(inside.parent().unwrap()).unwrap();
    fixture.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "subagent-Helper-self-0000abcd",
        inside.to_str().unwrap(),
    ]);
    assert!(inside.join("README.md").exists() || inside.is_dir());
    assert!(!inside.join(".agents").exists());
    assert!(!inside.join(".claude").exists());
    // A worktree elsewhere still gets it.
    let elsewhere = linked_worktree(&fixture, "elsewhere");
    assert!(elsewhere.join(".agents/hooks.json").is_file());
}
