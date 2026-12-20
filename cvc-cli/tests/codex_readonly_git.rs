#![cfg(unix)]

//! Public issue 193: commit linking when an agent's sandbox (Codex's default
//! `workspace-write`) leaves the CVC store read-only.
//!
//! The post-commit hook then writes nothing, warns of nothing, exits 0 and,
//! for a commit made from an agent's session, still names the commit. The
//! session's own ingest, which runs outside the sandbox, finds that line (or
//! git's own summary) in the agent's record and links the commit then, after
//! verifying it against the repository. The read-only store is made with
//! file permissions, which a sandbox's read-only mount refuses the same way
//! (`EACCES` here, `EROFS` or `EPERM` there).
mod common;

use common::Fixture;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const THREAD: &str = "00000000-0000-7000-8000-00000000c193";

/// Whether permissions bind this process: they do not for root, which the
/// read-only cases need.
fn permissions_bind() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() != 0 }
}

fn bin_dir(fixture: &Fixture) -> PathBuf {
    let bin = fixture.temp.path().join("bin");
    if !bin.exists() {
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cvc"), bin.join("cvc")).unwrap();
    }
    bin
}

/// `git commit --allow-empty` with `args`, with `cvc` on `PATH` for the
/// hooks `cvc init` installed and `env` set: the commit's id and everything
/// it printed (Git gives a hook's stdout to its own stderr).
fn commit(fixture: &Fixture, args: &[&str], env: &[(&str, &str)]) -> (String, String) {
    let mut paths = vec![bin_dir(fixture)];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = fixture.command("git");
    command
        .args(["commit", "--allow-empty"])
        .args(args)
        .env("PATH", std::env::join_paths(paths).unwrap());
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let repo = fixture.open_repo();
    let head = repo.head().unwrap().peel_to_commit().unwrap().id();
    (
        head.to_string(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// Every file of the CVC directory with its content.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    files.sort();
    files
}

/// The CVC directory and the files in it made read-only (their write bits
/// cleared, every other bit as it was, as a read-only mount keeps them), and
/// made writable again when dropped.
struct ReadOnly {
    modes: Vec<(PathBuf, u32)>,
}

impl ReadOnly {
    fn new(dir: &Path) -> Self {
        let mut paths: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .collect();
        paths.push(dir.to_path_buf());
        let modes: Vec<(PathBuf, u32)> = paths
            .into_iter()
            .map(|path| {
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                (path, mode)
            })
            .collect();
        for (path, mode) in &modes {
            fs::set_permissions(path, fs::Permissions::from_mode(mode & !0o222)).unwrap();
        }
        Self { modes }
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        for (path, mode) in self.modes.iter().rev() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

/// A repository whose capture is acknowledged for Codex.
fn acknowledged() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    cvc_core::privacy::acknowledge_capture_channels(
        &fixture.open_repo(),
        &[cvc_core::harness::HarnessId::Codex.channel()],
    )
    .unwrap();
    fixture
}

fn cvc_dir(fixture: &Fixture) -> PathBuf {
    fixture.repo.join(".git").join("cvc")
}

#[test]
fn a_read_only_store_names_an_agents_commit_and_writes_nothing() {
    if !permissions_bind() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    let fixture = acknowledged();
    let dir = cvc_dir(&fixture);
    let read_only = ReadOnly::new(&dir);
    let before = snapshot(&dir);

    let (id, output) = commit(
        &fixture,
        &["-q", "-m", "agent"],
        &[("CODEX_THREAD_ID", THREAD)],
    );
    assert!(
        output.contains(&format!(
            "CVC: the CVC store is read-only here; nothing linked yet to commit {}.",
            &id[..12]
        )),
        "{output}"
    );
    assert!(!output.contains("Warning"), "{output}");

    // A person's commit: no evidence line, one quiet note, no warning.
    let (_, person) = commit(&fixture, &["-q", "-m", "person"], &[]);
    assert!(!person.contains("to commit"), "{person}");
    assert!(!person.contains("Warning"), "{person}");
    assert!(person.contains("this commit was not linked"), "{person}");

    assert_eq!(snapshot(&dir), before, "the store is unchanged");
    drop(read_only);
}

/// The commit a sandboxed session made is linked by the session's next
/// ingest, from the line the hook printed into the agent's own record or
/// from git's own summary, once the store can be written.
#[test]
fn the_sessions_next_ingest_links_the_commit_the_hook_could_not() {
    if !permissions_bind() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    for quiet in [true, false] {
        let fixture = acknowledged();
        let read_only = ReadOnly::new(&cvc_dir(&fixture));
        let args: &[&str] = if quiet {
            &["-q", "-m", "agent"]
        } else {
            &["-m", "agent"]
        };
        let (id, printed) = commit(&fixture, args, &[("CODEX_THREAD_ID", THREAD)]);
        drop(read_only);
        // Without `-q`, git's own summary alone is the evidence.
        let output: String = if quiet {
            printed
        } else {
            printed
                .lines()
                .filter(|line| !line.starts_with("CVC:"))
                .map(|line| format!("{line}\n"))
                .collect()
        };
        assert!(output.contains(&id[..7]), "{output}");
        assert_eq!(links_to(&fixture, &id), 0);

        // The rollout records the committing command and what it printed.
        let rollout = write_rollout(&fixture, &id, &output);
        let payload = json!({
            "session_id": THREAD,
            "transcript_path": rollout,
            "cwd": fixture.repo,
            "hook_event_name": "Stop",
        });
        let mut child = fixture
            .cvc_command(&["ingest", "codex", "--hook"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let ingested = child.wait_with_output().unwrap();
        assert_eq!(ingested.status.code(), Some(0), "{ingested:?}");
        assert!(ingested.stdout.is_empty());
        let committing = cvc_core::harness::derived_interaction_id(
            cvc_core::harness::HarnessId::Codex,
            &format!("codex:{THREAD}"),
            "resp:resp_commit",
        );
        assert_eq!(
            links_of(&fixture, &committing.to_string()),
            [id.as_str()],
            "quiet: {quiet}; output: {output}"
        );
    }
}

/// The links to commit `id`.
fn links_to(fixture: &Fixture, id: &str) -> i64 {
    rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM artifact_links WHERE git_commit_hash = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

fn links_of(fixture: &Fixture, interaction: &str) -> Vec<String> {
    let db = rusqlite::Connection::open(fixture.index_db_path()).unwrap();
    let mut statement = db
        .prepare("SELECT git_commit_hash FROM artifact_links WHERE interaction_id = ?1")
        .unwrap();
    let rows = statement
        .query_map([interaction], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows
}

/// A synthetic paginated rollout, in the fixture's Codex home, of a session
/// whose one shell command made commit `id` and printed `output`.
fn write_rollout(fixture: &Fixture, id: &str, output: &str) -> PathBuf {
    let repo = fixture.open_repo();
    let at = repo
        .find_commit(git2::Oid::from_str(id).unwrap())
        .unwrap()
        .time()
        .seconds();
    let time = |offset: i64| {
        chrono::DateTime::from_timestamp(at + offset, 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let worktree = fixture.repo.to_str().unwrap();
    let usage = |response: &str| {
        json!({"thread_id": THREAD, "turn_id": "turn-1", "session_id": THREAD, "root_turn_id": "turn-1", "response_id": response,
            "usage": {"input_tokens": 1, "cached_input_tokens": 0, "output_tokens": 1, "reasoning_output_tokens": 0, "total_tokens": 2}})
    };
    let lines = [
        json!({"timestamp": time(-5), "ordinal": 0, "type": "session_meta", "payload": {"id": THREAD, "session_id": THREAD, "timestamp": time(-5), "cwd": worktree, "originator": "codex_cli_rs", "cli_version": "0.160.1", "source": "cli", "history_mode": "paginated"}}),
        json!({"timestamp": time(-5), "ordinal": 1, "type": "event_msg", "payload": {"type": "task_started", "turn_id": "turn-1"}}),
        json!({"timestamp": time(-5), "ordinal": 2, "type": "turn_context", "payload": {"turn_id": "turn-1", "cwd": worktree, "model": "gpt-fixture"}}),
        json!({"timestamp": time(-4), "ordinal": 3, "type": "event_msg", "payload": {"type": "item_completed", "thread_id": THREAD, "turn_id": "turn-1", "item": {"type": "UserMessage", "id": "item-user", "content": [{"type": "text", "text": "Commit it.", "text_elements": []}]}, "completed_at_ms": 0}}),
        json!({"timestamp": time(-3), "ordinal": 4, "type": "response_item", "payload": {"type": "function_call", "name": "exec_command", "arguments": json!({"cmd": "git commit -m agent"}).to_string(), "call_id": "call_commit"}}),
        json!({"timestamp": time(-3), "ordinal": 5, "type": "token_usage_record", "payload": usage("resp_commit")}),
        json!({"timestamp": time(1), "ordinal": 6, "type": "response_item", "payload": {"type": "function_call_output", "call_id": "call_commit", "output": format!("Process exited with code 0\nOutput:\n{output}")}}),
        json!({"timestamp": time(2), "ordinal": 7, "type": "event_msg", "payload": {"type": "item_completed", "thread_id": THREAD, "turn_id": "turn-1", "item": {"type": "AgentMessage", "id": "item-agent", "content": [{"type": "Text", "text": "Committed."}], "phase": "final_answer"}, "completed_at_ms": 0}}),
        json!({"timestamp": time(2), "ordinal": 8, "type": "token_usage_record", "payload": usage("resp_done")}),
        json!({"timestamp": time(3), "ordinal": 9, "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "turn-1"}}),
    ];
    let day = fixture.home.join(".codex/sessions/2026/01/01");
    fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-01-01T00-00-00-{THREAD}.jsonl"));
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(&path, text).unwrap();
    path
}

/// Ingests the rollout of a session whose one shell command made commit `id`
/// and printed `output`, as a `Stop` hook does.
fn ingest_session(fixture: &Fixture, id: &str, output: &str) {
    let rollout = write_rollout(fixture, id, output);
    let payload = json!({
        "session_id": THREAD,
        "transcript_path": rollout,
        "cwd": fixture.repo,
        "hook_event_name": "Stop",
    });
    let mut child = fixture
        .cvc_command(&["ingest", "codex", "--hook"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let ingested = child.wait_with_output().unwrap();
    assert_eq!(ingested.status.code(), Some(0), "{ingested:?}");
}

/// A commit amended away before the session's ingest runs is no longer
/// reached: the deferred link attaches nothing to it.
#[test]
fn a_commit_amended_away_before_the_ingest_links_nothing() {
    if !permissions_bind() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    let fixture = acknowledged();
    let read_only = ReadOnly::new(&cvc_dir(&fixture));
    let (before, output) = commit(
        &fixture,
        &["-q", "-m", "agent"],
        &[("CODEX_THREAD_ID", THREAD)],
    );
    let (after, amended) = commit(
        &fixture,
        &["-q", "--amend", "-m", "amended"],
        &[("CODEX_THREAD_ID", THREAD)],
    );
    assert_ne!(before, after);
    assert!(!amended.contains("Warning"), "{amended}");
    drop(read_only);
    ingest_session(&fixture, &before, &output);
    assert_eq!(links_to(&fixture, &before), 0);
}

/// Rewriting history while the store is read-only (an amend runs the
/// post-rewrite hook) writes nothing and warns of nothing.
#[test]
fn an_amend_under_a_read_only_store_writes_nothing() {
    if !permissions_bind() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    let fixture = acknowledged();
    commit(&fixture, &["-q", "-m", "first"], &[]);
    let dir = cvc_dir(&fixture);
    let read_only = ReadOnly::new(&dir);
    let before = snapshot(&dir);
    let (_, output) = commit(&fixture, &["-q", "--amend", "-m", "again"], &[]);
    assert!(!output.contains("Warning"), "{output}");
    assert!(!output.contains("skipped"), "{output}");
    assert_eq!(snapshot(&dir), before);
    drop(read_only);
}

/// A store whose file can be written but whose directory cannot (where
/// SQLite keeps its journal and CVC its locks) is read-only too.
#[test]
fn a_store_in_a_read_only_directory_is_read_only() {
    if !permissions_bind() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    let fixture = acknowledged();
    let dir = cvc_dir(&fixture);
    let mode = fs::metadata(&dir).unwrap().permissions().mode();
    fs::set_permissions(&dir, fs::Permissions::from_mode(mode & !0o222)).unwrap();
    let (id, output) = commit(
        &fixture,
        &["-q", "-m", "agent"],
        &[("CODEX_THREAD_ID", THREAD)],
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
    assert!(
        output.contains(&format!("nothing linked yet to commit {}.", &id[..12])),
        "{output}"
    );
    assert!(!output.contains("Warning"), "{output}");
}
