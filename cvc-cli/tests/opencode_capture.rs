#![cfg(unix)]

//! OpenCode capture through the `cvc` binary (public issues 194 and 196),
//! against a synthetic OpenCode database under the fixture's own `HOME`
//! (`~/.local/share/opencode/opencode.db`), never the developer's:
//! the plugin's install and uninstall round trip, the operator's runs, the
//! hook mode the plugin starts, and the post-commit fallback.
mod common;

use common::Fixture;
use rusqlite::{params, Connection};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

const SESSION: &str = "ses_0000000000000000000000000a";
const T: i64 = 1_786_000_000_000;

fn initialized() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    let channels: Vec<_> = cvc_core::harness::PassiveChannel::ALL
        .into_iter()
        .filter(|channel| channel.notice().is_some())
        .collect();
    cvc_core::privacy::acknowledge_capture_channels(&fixture.open_repo(), &channels).unwrap();
    fixture
}

fn database(fixture: &Fixture) -> PathBuf {
    fixture.home.join(".local/share/opencode/opencode.db")
}

/// An OpenCode 1.19.6 database with one session started in `directory`:
/// one closed step answering one prompt.
fn write_database(fixture: &Fixture, directory: &Path) {
    let path = database(fixture);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let schema = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cvc-core/tests/fixtures/opencode/v1.19.6/schema.sql");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(&fs::read_to_string(schema).unwrap())
        .unwrap();
    let directory = directory.to_str().unwrap();
    connection
        .execute(
            "INSERT INTO project(id, worktree, time_created, time_updated, sandboxes)
             VALUES ('prj_fixture', ?1, 0, 0, '[]')",
            params![directory],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session(id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES (?1, 'prj_fixture', 's', ?2, 'Fixture session', '1.19.6', ?3, ?3)",
            params![SESSION, directory, T],
        )
        .unwrap();
    add_turn(&connection, 1, "Say hello.", "Hello.");
}

/// A prompt and its answer, the `n`th turn of the session.
fn add_turn(connection: &Connection, n: i64, prompt: &str, answer: &str) {
    add_turn_at(connection, n, T + n * 10_000, prompt, answer);
}

/// [`add_turn`], at `at` milliseconds.
fn add_turn_at(connection: &Connection, n: i64, at: i64, prompt: &str, answer: &str) {
    let user = format!("msg_u{n:019}");
    let step = format!("msg_a{n:019}");
    let user_data = serde_json::json!({"role": "user", "time": {"created": at}, "agent": "build",
        "model": {"providerID": "p", "modelID": "m"}});
    let step_data = serde_json::json!({"role": "assistant", "parentID": user, "modelID": "m",
        "providerID": "p", "mode": "build", "agent": "build", "path": {"cwd": "/", "root": "/"}, "cost": 0,
        "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        "time": {"created": at + 1000, "completed": at + 2000}, "finish": "stop"});
    for (id, created, data) in [(&user, at, user_data), (&step, at + 1000, step_data)] {
        connection
            .execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                params![id, SESSION, created, data.to_string()],
            )
            .unwrap();
    }
    for (id, message, text) in [
        (format!("prt_u{n}"), &user, prompt),
        (format!("prt_a{n}"), &step, answer),
    ] {
        connection
            .execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                params![
                    id,
                    message,
                    SESSION,
                    at,
                    serde_json::json!({"type": "text", "text": text}).to_string()
                ],
            )
            .unwrap();
    }
}

fn recorded(fixture: &Fixture) -> i64 {
    Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM interactions WHERE capture_source = 'opencode' AND conversation_id = ?1",
            params![format!("opencode:{SESSION}")],
            |row| row.get(0),
        )
        .unwrap()
}

/// Every file Git would show in `git status`, untracked included.
fn status(fixture: &Fixture) -> String {
    let output = fixture
        .command("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

/// The plugin installs into this checkout out of Git's way, and uninstall
/// (project scope by default) leaves the checkout exactly as it was.
#[test]
fn the_plugin_installs_and_uninstalls_without_changing_anything_tracked() {
    let fixture = initialized();
    let before = status(&fixture);
    let installed = fixture.cvc_ok(&["harness", "install", "opencode"]);
    assert!(
        installed.contains(".opencode/plugins/cvc-capture.js"),
        "{installed}"
    );
    let plugin = fixture.repo.join(".opencode/plugins/cvc-capture.js");
    let text = fs::read_to_string(&plugin).unwrap();
    assert!(text.contains("ingest\", \"opencode\", \"--hook\""));
    assert!(!text.contains("__CVC_BINARY__"));
    assert_eq!(status(&fixture), before, "the plugin is ignored by Git");
    let shown = fixture.cvc_ok(&["harness", "status", "opencode"]);
    assert!(shown.contains("plugin installed"), "{shown}");
    fixture.cvc_ok(&["harness", "uninstall", "opencode"]);
    assert!(!fixture.repo.join(".opencode").exists());
    assert_eq!(status(&fixture), before);
    // A file of that name that is not CVC's is never overwritten.
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::write(&plugin, "export default {}\n").unwrap();
    assert!(!fixture
        .cvc(&["harness", "install", "opencode"])
        .status
        .success());
    fixture.cvc_ok(&["harness", "uninstall", "opencode"]);
    assert_eq!(fs::read_to_string(&plugin).unwrap(), "export default {}\n");
}

/// `--session` and `--scan` record the session once; the hook mode the
/// plugin starts records only what is new, prints nothing and exits 0.
#[test]
fn operator_runs_and_the_hook_record_each_response_once() {
    let fixture = initialized();
    write_database(&fixture, &fixture.repo);
    fixture.cvc_ok(&["ingest", "opencode", "--session", SESSION]);
    assert_eq!(recorded(&fixture), 1);
    fixture.cvc_ok(&["ingest", "opencode", "--scan"]);
    fixture.cvc_ok(&["ingest", "opencode", "--scan", "--rescan"]);
    assert_eq!(recorded(&fixture), 1);

    add_turn(
        &Connection::open(database(&fixture)).unwrap(),
        2,
        "Again.",
        "Hello again.",
    );
    let mut child = fixture
        .cvc_command(&["ingest", "opencode", "--hook"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            serde_json::json!({"session_id": SESSION, "hook_event_name": "idle", "cwd": fixture.repo})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert_eq!(recorded(&fixture), 2);
    // Nothing was written beside OpenCode's database.
    let entries: Vec<_> = fs::read_dir(database(&fixture).parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["opencode.db"]);
}

/// Without the plugin, a commit made from an OpenCode session (its
/// `OPENCODE_SESSION_ID`) starts the session's ingest in the background.
#[test]
fn a_commit_from_an_opencode_session_starts_its_ingest() {
    let fixture = initialized();
    write_database(&fixture, &fixture.repo);
    let bin = fixture.temp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cvc"), bin.join("cvc")).unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output = fixture
        .command("git")
        .args(["commit", "-q", "--allow-empty", "-m", "from opencode"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("OPENCODE_SESSION_ID", SESSION)
        .output()
        .unwrap();
    assert!(output.status.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    while recorded(&fixture) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(recorded(&fixture), 1);
}

/// Through the real post-commit hook, a commit nobody's OpenCode session
/// names links none of OpenCode's responses: not one with no context, not
/// one that touched the committed file, and not one a revert undid.
#[test]
fn a_commit_no_session_names_links_no_opencode_response() {
    let fixture = initialized();
    write_database(&fixture, &fixture.repo);
    let connection = Connection::open(database(&fixture)).unwrap();
    // After the repository's first commit and before the person's, so that
    // a time window would reach them.
    std::thread::sleep(Duration::from_millis(1_100));
    let now = chrono::Utc::now().timestamp_millis();
    connection
        .execute(
            "UPDATE session SET time_created = ?1, time_updated = ?1 WHERE id = ?2",
            params![now - 600_000, SESSION],
        )
        .unwrap();
    connection
        .execute_batch("DELETE FROM part; DELETE FROM message;")
        .unwrap();
    add_turn_at(&connection, 1, now + 1, "Say hello.", "Hello.");
    add_turn_at(&connection, 2, now + 2, "Write the notes.", "Writing them.");
    add_turn_at(&connection, 3, now + 3, "And then?", "Nothing more.");
    let notes = fixture.repo.join("notes.txt");
    let write = serde_json::json!({"type": "tool", "callID": "c1", "tool": "write", "state": {"status": "completed",
        "input": {"filePath": notes, "content": "n"}, "output": "Wrote file successfully.", "title": "t",
        "metadata": {}, "time": {"start": 0, "end": 0}}});
    connection
        .execute(
            "INSERT INTO part VALUES ('prt_w2', ?1, ?2, ?3, ?3, ?4)",
            params![
                format!("msg_a{:019}", 2),
                SESSION,
                now + 2,
                write.to_string()
            ],
        )
        .unwrap();
    fixture.cvc_ok(&["ingest", "opencode", "--session", SESSION]);
    assert_eq!(recorded(&fixture), 3);
    // The person reverts the third turn; OpenCode deletes it.
    connection
        .execute_batch(&format!(
            "DELETE FROM part WHERE message_id IN ('msg_u{n:019}', 'msg_a{n:019}');
             DELETE FROM message WHERE id IN ('msg_u{n:019}', 'msg_a{n:019}');",
            n = 3
        ))
        .unwrap();
    drop(connection);

    // A person's commit of the file a response touched, with CVC's hooks.
    std::thread::sleep(Duration::from_millis(1_100));
    fs::write(&notes, "by hand\n").unwrap();
    let bin = fixture.temp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cvc"), bin.join("cvc")).unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths).unwrap();
    for args in [
        vec!["add", "notes.txt"],
        vec!["commit", "-q", "-m", "by hand"],
    ] {
        let output = fixture
            .command("git")
            .args(&args)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let links: i64 = Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM artifact_links", [], |row| row.get(0))
        .unwrap();
    assert_eq!(links, 0);
    assert_eq!(
        recorded(&fixture),
        3,
        "the responses stay recorded, unlinked"
    );
}
