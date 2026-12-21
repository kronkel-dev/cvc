#![cfg(unix)]

//! Cursor (Grok Build) capture end to end (public issue 198): `cvc ingest
//! cursor --hook` as the grok CLI and Cursor's desktop app run it, which
//! keeps each event in the conversation's spool and, after a turn's stop,
//! starts the ingest detached; the operator's runs; and `cvc harness
//! install|uninstall cursor` for the project and the user.
//!
//! The CLI's home is `$HOME/.grok` of the fixture's own home directory, so
//! nothing reads or writes the developer's. The hook runs are the synthetic
//! fixtures of `cvc-core/tests/fixtures/cursor/`.
mod common;

use common::Fixture;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

const PARENT: &str = "00000000-0000-4000-8000-000000000305";
const CHILD: &str = "00000000-0000-4000-8000-000000000318";
const SLUG: &str = "fixture-slug";

fn grok_home(fixture: &Fixture) -> PathBuf {
    fixture.home.join(".grok")
}

fn initialized() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    fs::create_dir_all(grok_home(&fixture).join("agent-host/projects")).unwrap();
    fs::create_dir_all(fixture.home.join(".cursor")).unwrap();
    fixture
}

fn acknowledged() -> Fixture {
    let fixture = initialized();
    cvc_core::privacy::acknowledge_capture_channels(
        &fixture.open_repo(),
        &[cvc_core::harness::HarnessId::Cursor.channel()],
    )
    .unwrap();
    fixture
}

fn fixture_text(fixture: &Fixture, file: &str, commit: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../cvc-core/tests/fixtures/cursor")
            .join(file),
    )
    .unwrap()
    .replace("__WORKTREE__", fixture.repo.to_str().unwrap())
    .replace("__GROK_HOME__", grok_home(fixture).to_str().unwrap())
    .replace("__PROJECT_SLUG__", SLUG)
    .replace("__COMMIT_SHORT__", commit)
}

/// The hook runs of a `<scenario>.hooks.jsonl`: each run's payload and the
/// variables the agent set for it. The events' own times are dropped, so
/// that they are taken as received now, in the order the test runs them.
fn runs(fixture: &Fixture, file: &str, commit: &str) -> Vec<(Value, Vec<(String, String)>)> {
    fixture_text(fixture, file, commit)
        .lines()
        .map(|line| {
            let run: Value = serde_json::from_str(line).unwrap();
            let mut payload = run["stdin"].clone();
            let object = payload.as_object_mut().unwrap();
            object.remove("timestamp");
            let env = run["hook_env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
                .collect();
            (payload, env)
        })
        .collect()
}

/// Writes the parent's transcript where the payloads name it.
fn transcript(fixture: &Fixture) {
    let dir = grok_home(fixture)
        .join("agent-host/projects")
        .join(SLUG)
        .join("agent-transcripts")
        .join(PARENT);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{PARENT}.jsonl")),
        fixture_text(
            fixture,
            "v2.0.25/commit-subagent-compact.transcript.jsonl",
            "",
        ),
    )
    .unwrap();
}

fn hook(fixture: &Fixture, payload: &Value, env: &[(String, String)]) -> Output {
    let mut command = fixture.cvc_command(&["ingest", "cursor", "--hook"]);
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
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

fn query(fixture: &Fixture, sql: &str) -> i64 {
    let Ok(connection) = rusqlite::Connection::open(fixture.index_db_path()) else {
        return 0;
    };
    connection.query_row(sql, [], |row| row.get(0)).unwrap_or(0)
}

fn thoughts(fixture: &Fixture) -> i64 {
    query(
        fixture,
        "SELECT COUNT(*) FROM interactions WHERE capture_source='cursor'",
    )
}

/// Waits for the detached ingest to record `count` thoughts.
fn wait_for(fixture: &Fixture, count: i64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while thoughts(fixture) < count {
        assert!(
            Instant::now() < deadline,
            "the detached ingest recorded {} thoughts, not {count}",
            thoughts(fixture)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // And the run has let go of the session's lock.
    std::thread::sleep(Duration::from_millis(500));
}

fn spool_bytes(fixture: &Fixture) -> String {
    let dir = fixture.repo.join(".git/cvc/spool/cursor");
    let Ok(entries) = fs::read_dir(dir) else {
        return String::new();
    };
    entries
        .flatten()
        .map(|entry| fs::read_to_string(entry.path()).unwrap_or_default())
        .collect()
}

/// A session replayed through the hooks: every hook prints `{}`, nothing
/// on stderr, exits 0; each turn is recorded once its stop arrives, with
/// the commit its own shell output named linked to it; a second replay and
/// an operator's scan record nothing twice.
#[test]
fn a_session_through_the_hooks_is_recorded_once_and_its_commit_linked() {
    let fixture = acknowledged();
    transcript(&fixture);
    let all = runs(
        &fixture,
        "v2.0.25/commit-subagent-compact.hooks.jsonl",
        "COMMIT",
    );
    let commit_at = all
        .iter()
        .position(|(payload, _)| {
            payload["tool_input"]["command"]
                .as_str()
                .is_some_and(|command| command.contains("git commit"))
        })
        .unwrap();
    let mut commit = String::new();
    for (n, (payload, env)) in all.iter().enumerate() {
        if n == commit_at {
            fs::write(fixture.repo.join("greeting.txt"), "hi\n").unwrap();
            fixture.git(&["add", "greeting.txt"]);
            fixture.git(&["commit", "-q", "-m", "add greeting"]);
            commit = fixture
                .open_repo()
                .head()
                .unwrap()
                .target()
                .unwrap()
                .to_string()[..7]
                .to_owned();
            // The next turn starts after the commit, as it would.
            std::thread::sleep(Duration::from_millis(1100));
        }
        let payload: Value = if n >= commit_at {
            serde_json::from_str(&payload.to_string().replace("COMMIT", &commit)).unwrap()
        } else {
            payload.clone()
        };
        let output = hook(&fixture, &payload, env);
        assert_eq!(output.status.code(), Some(0), "run {n}: {output:?}");
        assert_eq!(output.stdout, b"{}", "run {n}");
        assert!(output.stderr.is_empty(), "run {n}: {output:?}");
    }
    // The two turns, and the subagent's, recorded at the parent's stop.
    wait_for(&fixture, 3);
    let conversations = fixture.cvc_ok(&["conversations"]);
    assert!(
        conversations.contains(&format!("cursor:{PARENT}")),
        "{conversations}"
    );
    let parent_of = rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT parent_id || ' ' || evidence FROM conversation_relations WHERE child_id = ?1",
            [format!("cursor:{CHILD}")],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    assert_eq!(parent_of, format!("cursor:{PARENT} parent_record"));
    assert_eq!(
        query(
            &fixture,
            &format!("SELECT COUNT(*) FROM interactions WHERE conversation_id = 'cursor:{CHILD}'")
        ),
        1
    );
    // The commit is linked to the turn that made it, and only to it.
    let linked = query(
        &fixture,
        "SELECT COUNT(*) FROM artifact_links WHERE interaction_id IN (SELECT id FROM interactions WHERE capture_source='cursor')",
    );
    if linked != 1 {
        let connection = rusqlite::Connection::open(fixture.index_db_path()).unwrap();
        let mut statement = connection
            .prepare("SELECT l.interaction_id, l.git_commit_hash, i.source_request_id, i.timestamp FROM artifact_links l JOIN interactions i ON i.id = l.interaction_id")
            .unwrap();
        let rows: Vec<(String, String, String, i64)> = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        panic!("{rows:#?}");
    }
    // What the reader never reads is never kept.
    let spool = spool_bytes(&fixture);
    assert!(!spool.contains("user_email"));
    assert!(!spool.contains("permission"));

    let before = thoughts(&fixture);
    fixture.cvc_ok(&["ingest", "cursor", "--scan"]);
    fixture.cvc_ok(&["ingest", "cursor", "--scan", "--rescan"]);
    assert_eq!(thoughts(&fixture), before);
    // Everything of the session is recorded, so its spool is gone. The
    // subagent's own events, which this build does not record yet (#200),
    // are the only ones left, and the status counts them.
    let spool = spool_bytes(&fixture);
    assert!(
        !spool.contains(&format!("\"conversation\":\"{PARENT}\"")),
        "{spool}"
    );
    assert_eq!(spool_files(&fixture).len(), 1);
    let status = fixture.cvc_ok(&["harness", "status", "cursor"]);
    assert!(
        status.contains("1 Cursor spool(s), 1 of them subagents'"),
        "{status}"
    );
}

fn spool_files(fixture: &Fixture) -> Vec<PathBuf> {
    fs::read_dir(fixture.repo.join(".git/cvc/spool/cursor"))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// `cvc delete-local` takes with it what the session's spool still holds
/// of recorded turns, and the whole spool once the conversation holds
/// nothing more.
#[test]
fn delete_local_purges_the_spooled_text_of_what_it_deletes() {
    let fixture = acknowledged();
    let all = runs(&fixture, "v2.0.25/headless-shell.hooks.jsonl", "");
    // The turn, up to its stop: recorded by the detached ingest.
    for (payload, env) in &all[..4] {
        let output = hook(&fixture, payload, env);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }
    wait_for(&fixture, 1);
    // A spool written after the record (as a crash between a commit and its
    // compaction would leave), holding the recorded turn's text again.
    let recorded = spool_files(&fixture);
    let id: String = rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT id FROM interactions WHERE capture_source='cursor'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let (payload, env) = &all[1];
    hook(&fixture, payload, env);
    assert!(spool_bytes(&fixture).contains("Print the current branch"));
    fixture.cvc_ok(&["delete-local", &id]);
    assert!(
        !spool_bytes(&fixture).contains("Print the current branch"),
        "{recorded:?}"
    );
    assert!(spool_files(&fixture).is_empty());
}

/// Where nothing may be recorded, the hook still prints `{}` and never
/// exits 2: capture not acknowledged (a visible failure), a payload of
/// another agent (silent).
#[test]
fn a_hook_that_records_nothing_prints_its_contract() {
    let fixture = initialized();
    let all = runs(&fixture, "v2.0.25/headless-shell.hooks.jsonl", "");
    let (payload, env) = &all[1];
    let output = hook(&fixture, payload, env);
    assert_eq!(output.stdout, b"{}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cvc harness uninstall cursor"),
        "{output:?}"
    );
    assert!(spool_bytes(&fixture).is_empty());

    let fixture = acknowledged();
    let antigravity = serde_json::json!({"conversationId": "c", "workspacePaths": [fixture.repo]});
    let output = hook(&fixture, &antigravity, &[]);
    assert_eq!(output.stdout, b"{}");
    assert_eq!(output.status.code(), Some(0));
    assert!(spool_bytes(&fixture).is_empty());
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

/// A project install writes both files into every checkout, kept out of
/// Git; a worktree created later gets them from Git's post-checkout hook;
/// uninstall (the project scope by default) removes them all and leaves
/// nothing Git sees changed, and the person's own Cursor hooks as they
/// were. The user scope is written only when it is asked for.
#[test]
fn project_install_covers_every_worktree_and_uninstall_removes_exactly_cvcs() {
    let fixture = acknowledged();
    let own =
        serde_json::json!({"version": 1, "hooks": {"stop": [{"command": "notify-send done"}]}});
    fs::create_dir_all(fixture.repo.join(".cursor")).unwrap();
    fs::write(
        fixture.repo.join(".cursor/hooks.json"),
        serde_json::to_string_pretty(&own).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(fixture.repo.join(".git/info")).unwrap();
    fs::write(fixture.repo.join(".git/info/exclude"), "/.cursor/\n").unwrap();
    let before = tracked_state(&fixture);
    let existing = linked_worktree(&fixture, "wt");
    let binary = env!("CARGO_BIN_EXE_cvc");
    let installed = fixture.cvc_ok(&["harness", "install", "cursor", "--binary", binary]);
    assert!(installed.contains("for this project"), "{installed}");
    assert!(installed.contains("trust"), "{installed}");
    let command = format!("'{binary}' ingest cursor --hook");
    for root in [fixture.repo.clone(), existing.clone()] {
        let cli: Value =
            serde_json::from_slice(&fs::read(root.join(".grok/hooks/cvc.json")).unwrap()).unwrap();
        assert_eq!(
            cli["hooks"]["Stop"],
            serde_json::json!([{"hooks": [{"type": "command", "command": command, "timeout": 30}]}])
        );
        let desktop: Value =
            serde_json::from_slice(&fs::read(root.join(".cursor/hooks.json")).unwrap()).unwrap();
        assert_eq!(
            desktop["hooks"]["sessionEnd"],
            serde_json::json!([{"command": command, "timeout": 30}])
        );
    }
    assert!(!fixture.home.join(".cursor/hooks.json").exists());
    assert!(!grok_home(&fixture).join("hooks").exists());
    assert_eq!(tracked_state(&fixture), before, "Git sees no change");
    let status = fixture.cvc_ok(&["harness", "status", "cursor"]);
    assert!(status.contains("project_hooks_installed: yes"), "{status}");
    assert!(status.contains("capture_covered: true"), "{status}");

    let later = linked_worktree(&fixture, "later");
    assert!(later.join(".grok/hooks/cvc.json").is_file());
    assert!(later.join(".cursor/hooks.json").is_file());

    fixture.cvc_ok(&[
        "harness", "install", "cursor", "--scope", "user", "--binary", binary,
    ]);
    assert!(fixture.home.join(".cursor/hooks.json").is_file());
    assert!(grok_home(&fixture).join("hooks/cvc.json").is_file());

    fixture.cvc_ok(&["harness", "uninstall", "cursor"]);
    let left: Value =
        serde_json::from_slice(&fs::read(fixture.repo.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(left, own);
    for root in [&existing, &later] {
        assert!(!root.join(".cursor").exists(), "{root:?}");
        assert!(!root.join(".grok").exists(), "{root:?}");
    }
    assert!(!fixture.repo.join(".grok").exists());
    // The user's hooks stay until they are asked for.
    assert!(fixture.home.join(".cursor/hooks.json").is_file());
    fixture.cvc_ok(&["harness", "uninstall", "cursor", "--scope", "user"]);
    assert!(!fixture.home.join(".cursor/hooks.json").exists());
    assert!(!grok_home(&fixture).join("hooks/cvc.json").exists());
    assert_eq!(tracked_state(&fixture), before);
}

/// A worktree a product creates for a parallel agent inside its own
/// directory gets nothing from Git's post-checkout hook.
#[test]
fn a_worktree_inside_cursors_directory_gets_nothing() {
    let fixture = acknowledged();
    let binary = env!("CARGO_BIN_EXE_cvc");
    fixture.cvc_ok(&["harness", "install", "cursor", "--binary", binary]);
    let inside = fixture.home.join(".cursor/worktrees/repo/agent-1");
    fs::create_dir_all(inside.parent().unwrap()).unwrap();
    fixture.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "agent-1",
        inside.to_str().unwrap(),
    ]);
    assert!(!inside.join(".cursor").exists());
    assert!(!inside.join(".grok").exists());
    let elsewhere = linked_worktree(&fixture, "elsewhere");
    assert!(elsewhere.join(".grok/hooks/cvc.json").is_file());
    // An uninstall leaves the product's own worktree alone too, even where
    // it holds CVC's exact file.
    fs::create_dir_all(inside.join(".grok/hooks")).unwrap();
    fs::copy(
        elsewhere.join(".grok/hooks/cvc.json"),
        inside.join(".grok/hooks/cvc.json"),
    )
    .unwrap();
    fixture.cvc_ok(&["harness", "uninstall", "cursor"]);
    assert!(!elsewhere.join(".grok").exists());
    assert!(inside.join(".grok/hooks/cvc.json").is_file());
}
