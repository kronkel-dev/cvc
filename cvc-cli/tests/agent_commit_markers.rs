#![cfg(unix)]

//! Public issue 188: the post-commit hook names the commit when an agent's
//! marker is in the environment Git's hooks inherit (`CLAUDECODE=1`,
//! `CODEX_THREAD_ID`, `OPENCODE_SESSION_ID`, `CURSOR_AGENT=1`) in a
//! repository whose capture is acknowledged. The marker only decides whether
//! the line is printed; it never links a commit.
mod common;

use common::Fixture;
use std::fs;
use std::path::{Path, PathBuf};

/// Every marker this build recognises, with a value that sets it.
const MARKERS: [(&str, &str); 5] = [
    ("CLAUDECODE", "1"),
    ("CODEX_THREAD_ID", "019a0000-0000-7000-8000-00000000c0de"),
    ("OPENCODE_SESSION_ID", "ses_0000000000000000000000000a"),
    ("CURSOR_AGENT", "1"),
    ("ANTIGRAVITY_AGENT", "1"),
];

fn bin_dir(fixture: &Fixture) -> PathBuf {
    let bin = fixture.temp.path().join("bin");
    if !bin.exists() {
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cvc"), bin.join("cvc")).unwrap();
    }
    bin
}

/// `git commit -q --allow-empty` in `dir`, with `cvc` on `PATH` so the hooks
/// `cvc init` installed run, and `env` set. Returns stdout and stderr
/// together: Git gives a hook's stdout to its own stderr.
fn quiet_commit(fixture: &Fixture, dir: &Path, message: &str, env: &[(&str, &str)]) -> String {
    let mut paths = vec![bin_dir(fixture)];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = fixture.command("git");
    command
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .current_dir(dir)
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
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn head(dir: &Path) -> String {
    git2::Repository::open(dir)
        .unwrap()
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .id()
        .to_string()
}

fn names_head(output: &str, dir: &Path) -> bool {
    output.contains(&format!(
        "CVC: nothing linked here yet; an agent session's next ingest links its thoughts to commit {}.",
        &head(dir)[..12]
    ))
}

/// The acknowledgement this build's `cvc privacy acknowledge-capture`
/// records: every channel it has a notice for.
fn acknowledge_capture(fixture: &Fixture) {
    let channels: Vec<_> = cvc_core::harness::PassiveChannel::ALL
        .into_iter()
        .filter(|channel| channel.notice().is_some())
        .collect();
    cvc_core::privacy::acknowledge_capture_channels(&fixture.open_repo(), &channels).unwrap();
}

/// The markers of the agents whose channel the acknowledgement can cover in
/// this build, and of those it cannot (they have no adapter yet).
const COVERED: [(&str, &str); 3] = [MARKERS[0], MARKERS[1], MARKERS[2]];
const NOT_COVERABLE: [(&str, &str); 1] = [MARKERS[3]];

fn initialized() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    fixture
}

/// The number of links (and link events) and thoughts in the store.
fn links_and_thoughts(fixture: &Fixture) -> (i64, i64) {
    let db = rusqlite::Connection::open(fixture.index_db_path()).unwrap();
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    (
        count("SELECT COUNT(*) FROM artifact_links")
            + count("SELECT COUNT(*) FROM derivation_events"),
        count("SELECT COUNT(*) FROM interactions"),
    )
}

/// A marker names the commit only where the acknowledgement covers that
/// agent's own channel.
#[test]
fn every_marker_names_a_quiet_commit_where_capture_covers_its_agent() {
    let fixture = initialized();
    acknowledge_capture(&fixture);
    for (name, value) in COVERED {
        let output = quiet_commit(&fixture, &fixture.repo, name, &[(name, value)]);
        assert!(names_head(&output, &fixture.repo), "{name}: {output}");
    }
    for (name, value) in NOT_COVERABLE {
        let output = quiet_commit(&fixture, &fixture.repo, name, &[(name, value)]);
        assert!(!output.contains(" to commit "), "{name}: {output}");
    }
    // Nested agents (Codex started from a Claude Code shell) set several
    // markers; the line is printed once.
    let output = quiet_commit(&fixture, &fixture.repo, "nested", &MARKERS);
    assert!(names_head(&output, &fixture.repo), "{output}");
    assert_eq!(output.matches(" to commit ").count(), 1, "{output}");
}

#[test]
fn no_marker_names_a_commit_before_capture_is_acknowledged() {
    let fixture = initialized();
    for (name, value) in MARKERS {
        let output = quiet_commit(&fixture, &fixture.repo, name, &[(name, value)]);
        assert!(!output.contains(" to commit "), "{name}: {output}");
    }
}

#[test]
fn empty_unknown_and_unconfirmed_markers_name_nothing() {
    let fixture = initialized();
    acknowledge_capture(&fixture);
    for env in [
        vec![],
        vec![("CLAUDECODE", "0")],
        vec![("CLAUDECODE", "")],
        vec![("CURSOR_AGENT", "0")],
        vec![("CURSOR_AGENT", "true")],
        vec![("CURSOR_AGENT", "")],
        vec![("CODEX_THREAD_ID", "")],
        vec![("CODEX_THREAD_ID", "   ")],
        vec![("OPENCODE_SESSION_ID", "")],
        // OpenCode 1.x's process-wide flags, which its embedded terminal
        // inherits too, are not markers.
        vec![("OPENCODE", "1"), ("AGENT", "1")],
        // Codex's root-session id alone is not its marker.
        vec![("CODEX_SESSION_ID", "019a0000-0000-7000-8000-000000000001")],
        // Antigravity's flag set to anything but 1, and its ids alone
        // (a hook process has its conversation id and no flag).
        vec![("ANTIGRAVITY_AGENT", "0")],
        vec![("ANTIGRAVITY_CONVERSATION_ID", "c")],
    ] {
        let output = quiet_commit(&fixture, &fixture.repo, "unmarked", &env);
        assert!(!output.contains(" to commit "), "{env:?}: {output}");
    }
}

#[test]
fn a_marker_names_a_commit_made_in_a_linked_worktree() {
    let fixture = initialized();
    acknowledge_capture(&fixture);
    let worktree = fixture.temp.path().join("linked");
    fixture.git(&[
        "worktree",
        "add",
        "-q",
        worktree.to_str().unwrap(),
        "-b",
        "linked",
    ]);
    for (name, value) in COVERED {
        let output = quiet_commit(&fixture, &worktree, name, &[(name, value)]);
        assert!(names_head(&output, &worktree), "{name}: {output}");
    }
}

/// A person's terminal that inherited a marker (one opened from an agent's
/// session, or an agent's embedded terminal) gets one more line of output and
/// nothing else: the marker links nothing.
#[test]
fn a_marker_inherited_by_a_persons_terminal_links_nothing() {
    let fixture = initialized();
    acknowledge_capture(&fixture);
    assert_eq!(links_and_thoughts(&fixture), (0, 0));
    for (name, value) in COVERED {
        let output = quiet_commit(&fixture, &fixture.repo, "by hand", &[(name, value)]);
        assert!(names_head(&output, &fixture.repo), "{name}: {output}");
        assert_eq!(links_and_thoughts(&fixture), (0, 0), "{name}");
    }
}

/// An acknowledgement that does not cover Codex (one an older cvc gave)
/// names no commit for Codex's marker, and still does for Claude Code's.
#[test]
fn a_marker_names_nothing_where_the_acknowledgement_does_not_cover_its_agent() {
    let fixture = initialized();
    cvc_core::privacy::acknowledge_capture(&fixture.open_repo()).unwrap();
    let output = quiet_commit(&fixture, &fixture.repo, "codex", &[MARKERS[1]]);
    assert!(!output.contains(" to commit "), "{output}");
    let output = quiet_commit(&fixture, &fixture.repo, "claude", &[MARKERS[0]]);
    assert!(names_head(&output, &fixture.repo), "{output}");
}
