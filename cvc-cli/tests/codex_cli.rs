#![cfg(unix)]

//! Codex capture end to end (public issue 190): `cvc ingest codex --hook`
//! as Codex runs it, the operator's runs, and `cvc harness install|uninstall
//! codex` for the project and the user.
//!
//! Codex's home is `$HOME/.codex` of the fixture's own home directory, so
//! nothing reads or writes the developer's. The rollouts are the synthetic
//! fixtures of `cvc-core/tests/fixtures/codex/`.
mod common;

use common::Fixture;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const ROOT_THREAD: &str = "00000000-0000-7000-8000-00000000c010";
const CHILD: &str = "00000000-0000-7000-8000-00000000c011";
const PAGINATED: &str = "00000000-0000-7000-8000-00000000c002";

fn codex_home(fixture: &Fixture) -> PathBuf {
    fixture.home.join(".codex")
}

fn initialized() -> Fixture {
    let fixture = Fixture::new();
    fixture.cvc_ok(&["init"]);
    fs::create_dir_all(codex_home(&fixture).join("sessions/2026/01/01")).unwrap();
    fixture
}

/// Capture acknowledged as this build's `cvc privacy acknowledge-capture`
/// records it: covering Codex.
fn acknowledged() -> Fixture {
    let fixture = initialized();
    cvc_core::privacy::acknowledge_capture_channels(
        &fixture.open_repo(),
        &[cvc_core::harness::HarnessId::Codex.channel()],
    )
    .unwrap();
    fixture
}

/// The fixture `scenario` as a live rollout in the fixture's Codex home.
fn rollout(fixture: &Fixture, scenario: &str, thread: &str) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cvc-core/tests/fixtures/codex")
        .join(scenario);
    let text = fs::read_to_string(source)
        .unwrap()
        .replace("__WORKTREE__", fixture.repo.to_str().unwrap())
        .replace("__COMMIT__", "");
    let path = codex_home(fixture)
        .join("sessions/2026/01/01")
        .join(format!("rollout-2026-01-01T00-00-00-{thread}.jsonl"));
    fs::write(&path, text).unwrap();
    path
}

fn hook(fixture: &Fixture, payload: serde_json::Value) -> Output {
    let mut child = fixture
        .cvc_command(&["ingest", "codex", "--hook"])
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
    rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM interactions WHERE capture_source='codex'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// A `Stop` hook records the session's root and its subagents, prints
/// nothing and exits 0; a second one records nothing new.
#[test]
fn a_stop_hook_records_the_session_silently_and_once() {
    let fixture = acknowledged();
    let root = rollout(&fixture, "v0.160.1/family-root.jsonl", ROOT_THREAD);
    rollout(&fixture, "v0.160.1/family-child.jsonl", CHILD);
    let payload = serde_json::json!({
        "session_id": ROOT_THREAD,
        "transcript_path": root,
        "cwd": fixture.repo,
        "hook_event_name": "Stop",
        "model": "m",
        "turn_id": "u",
        "permission_mode": "default",
        "stop_hook_active": false,
        "last_assistant_message": null,
    });
    let output = hook(&fixture, payload.clone());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty(), "{output:?}");
    let recorded = thoughts(&fixture);
    assert!(recorded > 0);
    let conversations = fixture.cvc_ok(&["conversations"]);
    assert!(
        conversations.contains(&format!("codex:{ROOT_THREAD}")),
        "{conversations}"
    );
    assert!(
        conversations.contains(&format!("codex:{CHILD}")),
        "{conversations}"
    );

    let again = hook(&fixture, payload);
    assert_eq!(again.status.code(), Some(0));
    assert!(again.stdout.is_empty() && again.stderr.is_empty());
    assert_eq!(thoughts(&fixture), recorded);
}

/// Where nothing is to be recorded, a hook is silent: a rollout that is not
/// one of Codex's own session records, and an ephemeral run without one.
#[test]
fn a_hook_with_nothing_of_this_repository_is_silent() {
    let fixture = acknowledged();
    let copied = fixture
        .temp
        .path()
        .join(format!("rollout-2026-01-01T00-00-00-{PAGINATED}.jsonl"));
    let inside = rollout(&fixture, "v0.160.1/paginated.jsonl", PAGINATED);
    fs::copy(&inside, &copied).unwrap();
    fs::remove_file(&inside).unwrap();
    for record in [serde_json::json!(copied), serde_json::Value::Null] {
        let output = hook(
            &fixture,
            serde_json::json!({"session_id": PAGINATED, "transcript_path": record, "cwd": fixture.repo, "hook_event_name": "Stop"}),
        );
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
    assert_eq!(thoughts(&fixture), 0);
}

/// An acknowledgement that does not cover Codex stops the hook visibly, with
/// exit status 1 (never 2) and nothing on stdout.
#[test]
fn an_acknowledgement_without_codex_stops_the_hook_visibly() {
    let fixture = initialized();
    cvc_core::privacy::acknowledge_capture(&fixture.open_repo()).unwrap();
    let root = rollout(&fixture, "v0.160.1/paginated.jsonl", PAGINATED);
    let output = hook(
        &fixture,
        serde_json::json!({"session_id": PAGINATED, "transcript_path": root, "cwd": fixture.repo, "hook_event_name": "Stop"}),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("consent-required"), "{stderr}");
    assert!(stderr.contains("cvc harness uninstall codex"), "{stderr}");
    assert_eq!(thoughts(&fixture), 0);
}

/// The operator's runs: a rollout file, a thread by id and a scan.
#[test]
fn the_operators_runs_record_what_a_hook_would() {
    let fixture = acknowledged();
    let path = rollout(&fixture, "v0.160.1/paginated.jsonl", PAGINATED);
    let report = fixture.cvc_ok(&["ingest", "codex", "--transcript", path.to_str().unwrap()]);
    assert!(report.contains(&format!("codex:{PAGINATED}")), "{report}");
    let recorded = thoughts(&fixture);
    assert_eq!(recorded, 3);
    fixture.cvc_ok(&["ingest", "codex", "--session", PAGINATED]);
    fixture.cvc_ok(&["ingest", "codex", "--scan"]);
    assert_eq!(thoughts(&fixture), recorded);
    // Only Codex's own session records are read.
    let copied = fixture.temp.path().join("copy.jsonl");
    fs::copy(&path, &copied).unwrap();
    let refused = fixture.cvc(&["ingest", "codex", "--transcript", copied.to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Codex's own session records"),
        "{refused:?}"
    );
}

/// What Git tracks, and every tracked file's content.
fn tracked_state(fixture: &Fixture) -> (String, Vec<(String, Vec<u8>)>) {
    let status = fixture
        .command("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    let listed = fixture.command("git").args(["ls-files"]).output().unwrap();
    let files = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(|name| (name.to_owned(), fs::read(fixture.repo.join(name)).unwrap()))
        .collect();
    (String::from_utf8_lossy(&status.stdout).into_owned(), files)
}

/// Project scope: the hooks go into `.codex/hooks.json`, which Git ignores
/// through `info/exclude`; nothing Git tracks changes, the approval step is
/// printed, and uninstalling leaves the checkout as it was.
#[test]
fn project_hooks_install_and_uninstall_leave_nothing_tracked_changed() {
    let fixture = acknowledged();
    let before = tracked_state(&fixture);
    let binary = env!("CARGO_BIN_EXE_cvc");
    let installed = fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    assert!(
        installed.contains("Codex hooks installed for this project"),
        "{installed}"
    );
    assert!(installed.contains("/hooks"), "{installed}");
    let file = fixture.repo.join(".codex/hooks.json");
    let hooks: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for event in ["PostToolUse", "Stop", "SubagentStop", "SessionEnd"] {
        let command = hooks["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            command,
            format!("'{binary}' ingest codex --hook"),
            "{event}"
        );
    }
    assert_eq!(hooks["hooks"]["PostToolUse"][0]["matcher"], "Bash");
    assert_eq!(tracked_state(&fixture), before, "Git sees no change");
    let exclude = fs::read_to_string(fixture.repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.lines().any(|line| line == "/.codex/hooks.json"));

    let status = fixture.cvc_ok(&["harness", "status", "codex"]);
    assert!(
        status.contains("project_hooks_installed: yes\nuser_hooks_installed: no\n"),
        "{status}"
    );
    assert!(status.contains("capture_covered: true"), "{status}");
    assert!(
        status.contains("note: Codex runs these hooks only once you approve them"),
        "{status}"
    );
    // Installing again changes nothing.
    let again = fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    assert!(again.contains("already present"), "{again}");

    let removed = fixture.cvc_ok(&["harness", "uninstall", "codex"]);
    assert!(removed.contains("Removed 4 CVC hook entries"), "{removed}");
    assert!(!file.exists());
    assert!(!fixture.repo.join(".codex").exists());
    assert_eq!(tracked_state(&fixture), before);
    assert!(fixture
        .cvc_ok(&["harness", "status", "codex"])
        .contains("project_hooks_installed: no\n"));
}

/// User scope writes `$CODEX_HOME/hooks.json` only: Codex's own
/// configuration is never touched, and the person's own hooks are kept.
#[test]
fn user_hooks_touch_only_the_hooks_file() {
    let fixture = acknowledged();
    let home = codex_home(&fixture);
    let config = home.join("config.toml");
    fs::write(&config, "# the person's own configuration\n").unwrap();
    let own = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}});
    fs::write(home.join("hooks.json"), own.to_string()).unwrap();
    let binary = env!("CARGO_BIN_EXE_cvc");
    let installed = fixture.cvc_ok(&[
        "harness", "install", "codex", "--scope", "user", "--binary", binary,
    ]);
    assert!(installed.contains("for this user"), "{installed}");
    assert!(
        installed.contains("every repository you open with Codex"),
        "{installed}"
    );
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "# the person's own configuration\n"
    );
    assert!(fixture
        .cvc_ok(&["harness", "status", "codex"])
        .contains("user_hooks_installed: yes"));
    fixture.cvc_ok(&["harness", "uninstall", "codex", "--scope", "user"]);
    let left: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(left, own);
    // A scope Codex has no place for is refused.
    let refused = fixture.cvc(&["harness", "install", "codex", "--scope", "checkout"]);
    assert_eq!(refused.status.code(), Some(1));
}

/// `uninstall` without `--scope` removes the project's hooks only, and
/// says that the user's stay; `--scope user` works outside any repository.
/// A changed entry is said to need Codex's approval again.
#[test]
fn uninstall_defaults_to_the_project_and_reaches_the_user_from_anywhere() {
    let fixture = acknowledged();
    let binary = env!("CARGO_BIN_EXE_cvc");
    fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    fixture.cvc_ok(&[
        "harness", "install", "codex", "--scope", "user", "--binary", binary,
    ]);
    let other = fixture.temp.path().join("other-cvc");
    fs::copy(binary, &other).unwrap();
    let updated = fixture.cvc_ok(&[
        "harness",
        "install",
        "codex",
        "--binary",
        other.to_str().unwrap(),
    ]);
    assert!(updated.contains("hooks updated"), "{updated}");
    assert!(
        updated.contains("approve them again in /hooks"),
        "{updated}"
    );

    let removed = fixture.cvc_ok(&["harness", "uninstall", "codex"]);
    assert!(removed.contains(".codex/hooks.json"), "{removed}");
    assert!(removed.contains("--scope user"), "{removed}");
    let user_file = codex_home(&fixture).join("hooks.json");
    assert!(user_file.exists());

    let outside = fixture.home.join("not-a-repository");
    fs::create_dir_all(&outside).unwrap();
    let output = fixture
        .cvc_command(&["harness", "uninstall", "codex", "--scope", "user"])
        .current_dir(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!user_file.exists());
}

fn linked_worktree(fixture: &Fixture, name: &str) -> PathBuf {
    let path = fixture.temp.path().join(name);
    fixture.git(&["worktree", "add", "-q", "-b", name, path.to_str().unwrap()]);
    fs::canonicalize(path).unwrap()
}

/// What Git tracks in the checkout at `root`, and every tracked file's
/// content.
fn tracked_state_of(fixture: &Fixture, root: &Path) -> (String, Vec<(String, Vec<u8>)>) {
    let git = |args: &[&str]| {
        fixture
            .command("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap()
    };
    let status = git(&["status", "--porcelain", "--untracked-files=all"]);
    let listed = git(&["ls-files"]);
    let files = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(|name| (name.to_owned(), fs::read(root.join(name)).unwrap()))
        .collect();
    (String::from_utf8_lossy(&status.stdout).into_owned(), files)
}

/// Codex 0.177.4 reads a linked worktree's project hooks from the
/// worktree's own `.codex/hooks.json`, not the main checkout's. A project
/// install, from any checkout, writes the main checkout's file and every
/// linked worktree's, all kept out of Git by the shared `info/exclude`; a
/// worktree created afterwards gets the file from Git's `post-checkout`
/// hook; status reports every checkout; uninstall removes them all, and a
/// worktree created after it gets none. Nothing Git tracks changes.
#[test]
fn a_project_install_covers_every_worktree_and_uninstall_removes_them_all() {
    let fixture = acknowledged();
    let existing = linked_worktree(&fixture, "wt");
    let before_main = tracked_state_of(&fixture, &fixture.repo);
    let before_linked = tracked_state_of(&fixture, &existing);
    let binary = env!("CARGO_BIN_EXE_cvc");
    let output = fixture
        .cvc_command(&["harness", "install", "codex", "--binary", binary])
        .current_dir(&existing)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed = String::from_utf8_lossy(&output.stdout);
    for root in [&fixture.repo, &existing] {
        let file = root.join(".codex/hooks.json");
        assert!(file.is_file(), "{}: {printed}", file.display());
        let hooks: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            hooks["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!("'{binary}' ingest codex --hook")
        );
    }
    assert!(
        printed.contains(&existing.join(".codex/hooks.json").display().to_string()),
        "{printed}"
    );
    assert_eq!(tracked_state_of(&fixture, &fixture.repo), before_main);
    assert_eq!(tracked_state_of(&fixture, &existing), before_linked);

    // A worktree created now gets the hooks from Git's post-checkout hook.
    let created = linked_worktree(&fixture, "wt-new");
    assert!(created.join(".codex/hooks.json").is_file());
    assert_eq!(
        tracked_state_of(&fixture, &created),
        tracked_state_of(&fixture, &fixture.repo)
    );

    let status = fixture.cvc_ok(&["harness", "status", "codex"]);
    assert!(
        status.contains("project_hooks_installed: yes\n"),
        "{status}"
    );
    for root in [&fixture.repo, &existing, &created] {
        assert!(
            status.contains(&format!(
                "note: project hooks installed in {}",
                root.join(".codex/hooks.json").display()
            )),
            "{status}"
        );
    }
    // A worktree that lost its file is reported, and the project is not
    // called installed.
    fs::remove_file(existing.join(".codex/hooks.json")).unwrap();
    let status = fixture.cvc_ok(&["harness", "status", "codex"]);
    assert!(status.contains("project_hooks_installed: no\n"), "{status}");
    assert!(
        status.contains(&format!(
            "problem: no CVC hooks in {}",
            existing.join(".codex/hooks.json").display()
        )),
        "{status}"
    );

    let removed = fixture.cvc_ok(&["harness", "uninstall", "codex"]);
    for root in [&fixture.repo, &created] {
        assert!(!root.join(".codex").exists(), "{removed}");
    }
    let later = linked_worktree(&fixture, "wt-later");
    assert!(!later.join(".codex").exists());
    assert_eq!(tracked_state_of(&fixture, &fixture.repo), before_main);
}

/// A session started in the main checkout whose hook runs in a linked
/// worktree is recorded in the repository and attributed to that worktree.
#[test]
fn a_hook_in_a_linked_worktree_is_attributed_to_it() {
    let fixture = acknowledged();
    let worktree = linked_worktree(&fixture, "wt");
    let root = rollout(&fixture, "v0.160.1/paginated.jsonl", PAGINATED);
    let output = hook(
        &fixture,
        serde_json::json!({"session_id": PAGINATED, "transcript_path": root, "cwd": worktree, "hook_event_name": "Stop"}),
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let expected = cvc_core::repository::worktree_origin_fingerprint(&worktree).unwrap();
    let origins: Vec<Option<String>> = rusqlite::Connection::open(fixture.index_db_path())
        .unwrap()
        .prepare("SELECT capture_worktree FROM interactions WHERE capture_source='codex'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!origins.is_empty());
    assert!(
        origins
            .iter()
            .all(|origin| origin.as_deref() == Some(expected.as_str())),
        "{origins:?}"
    );
}

/// A thread that started in a worktree since removed is passed over by a
/// scan, which still succeeds.
#[test]
fn a_scan_passes_over_a_removed_worktrees_thread() {
    let fixture = acknowledged();
    let worktree = linked_worktree(&fixture, "gone");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cvc-core/tests/fixtures/codex/v0.160.1/paginated.jsonl");
    let text = fs::read_to_string(source)
        .unwrap()
        .replace("__WORKTREE__", worktree.to_str().unwrap())
        .replace("__COMMIT__", "");
    fs::write(
        codex_home(&fixture)
            .join("sessions/2026/01/01")
            .join(format!("rollout-2026-01-01T00-00-00-{PAGINATED}.jsonl")),
        text,
    )
    .unwrap();
    fixture.git(&["worktree", "remove", "--force", worktree.to_str().unwrap()]);
    fixture.cvc_ok(&["ingest", "codex", "--scan"]);
    assert_eq!(thoughts(&fixture), 0);
}

/// A repository whose main checkout is bare has no project hooks file: the
/// install says so, exits 1 and writes nothing.
#[test]
fn a_project_install_where_the_main_checkout_is_bare_fails_cleanly() {
    let fixture = Fixture::new();
    let bare = fixture.temp.path().join("bare.git");
    fixture.git(&[
        "clone",
        "-q",
        "--bare",
        fixture.repo.to_str().unwrap(),
        bare.to_str().unwrap(),
    ]);
    let worktree = fixture.temp.path().join("bare-wt");
    let output = fixture
        .command("git")
        .args([
            "-C",
            bare.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            worktree.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let ok = fixture
        .cvc_command(&["init"])
        .current_dir(&worktree)
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    cvc_core::privacy::acknowledge_capture_channels(
        &git2::Repository::open(&worktree).unwrap(),
        &[cvc_core::harness::HarnessId::Codex.channel()],
    )
    .unwrap();
    let output = fixture
        .cvc_command(&[
            "harness",
            "install",
            "codex",
            "--binary",
            env!("CARGO_BIN_EXE_cvc"),
        ])
        .current_dir(&worktree)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no main checkout"),
        "{output:?}"
    );
    assert!(!worktree.join(".codex").exists());
    assert!(!bare.join(".codex").exists());
}

/// A scan that finds nothing says so, instead of printing nothing.
#[test]
fn a_scan_that_finds_nothing_says_so() {
    let fixture = acknowledged();
    let printed = fixture.cvc_ok(&["ingest", "codex", "--scan"]);
    assert_eq!(
        printed.trim(),
        "CVC: no Codex session of this repository was found to record."
    );
}

/// `cvc log` lists thoughts by time, newest first, not by id.
#[test]
fn the_log_is_in_time_order() {
    let fixture = acknowledged();
    const SPAWN_ROOT: &str = "00000000-0000-7000-8000-00000000c020";
    const SPAWN_CHILD: &str = "00000000-0000-7000-8000-00000000c021";
    rollout(&fixture, "v0.177.4/spawn-child.jsonl", SPAWN_CHILD);
    let root = rollout(&fixture, "v0.177.4/spawn-root.jsonl", SPAWN_ROOT);
    fixture.cvc_ok(&["ingest", "codex", "--transcript", root.to_str().unwrap()]);
    assert!(thoughts(&fixture) >= 5);
    let log = fixture.cvc_ok(&["log"]);
    let times: Vec<&str> = log
        .lines()
        .filter_map(|line| line.strip_prefix("Time: "))
        .collect();
    assert_eq!(times.len() as i64, thoughts(&fixture), "{log}");
    let mut sorted = times.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(times, sorted, "{log}");
}

/// A checkout whose own `.gitignore` stops Git ignoring `.codex/hooks.json`
/// (here a linked worktree's branch un-ignores it) gets no hooks from a
/// project install: its file, the person's own, is left exactly as it was,
/// so the absolute binary path cannot end up committed there, and the
/// install says which checkout it skipped. The other checkouts get theirs.
#[test]
fn a_project_install_skips_a_checkout_where_git_does_not_ignore_the_file() {
    let fixture = acknowledged();
    let unignoring = linked_worktree(&fixture, "wt-unignored");
    fs::write(unignoring.join(".gitignore"), "!/.codex/hooks.json\n").unwrap();
    let git = |args: &[&str]| {
        let output = fixture
            .command("git")
            .arg("-C")
            .arg(&unignoring)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["add", ".gitignore"]);
    git(&["commit", "-q", "-m", "un-ignore the Codex hooks"]);
    fs::create_dir_all(unignoring.join(".codex")).unwrap();
    let own = "{\"hooks\": {}}\n";
    fs::write(unignoring.join(".codex/hooks.json"), own).unwrap();

    let binary = env!("CARGO_BIN_EXE_cvc");
    let output = fixture
        .cvc_command(&["harness", "install", "codex", "--binary", binary])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(unignoring.join(".codex/hooks.json")).unwrap(),
        own,
        "{printed}"
    );
    assert!(
        printed.contains(&format!(
            "skipped {}: Git does not ignore .codex/hooks.json there",
            unignoring.display()
        )),
        "{printed}"
    );
    assert!(
        fixture.repo.join(".codex/hooks.json").is_file(),
        "{printed}"
    );
    // Public issue 260: status, from any checkout, reports each checkout on
    // its own and names the cause of the skip, calls the project installed
    // since every checkout it could write holds CVC's hooks, and does not
    // advise a reinstall that would skip the checkout again.
    let status = fixture.cvc_ok(&["harness", "status", "codex"]);
    assert!(
        status.contains("project_hooks_installed: yes\n"),
        "{status}"
    );
    assert!(
        status.contains(&format!(
            "note: skipped {}: Git does not ignore .codex/hooks.json there (a .gitignore rule overrides CVC's info/exclude entry)",
            unignoring.display()
        )),
        "{status}"
    );
    assert!(!status.contains("problem:"), "{status}");
    let here = fixture
        .cvc_command(&["harness", "status", "codex"])
        .current_dir(&unignoring)
        .output()
        .unwrap();
    let here = String::from_utf8_lossy(&here.stdout);
    assert!(
        here.contains(&format!(
            "note: skipped {} (this checkout): ",
            unignoring.display()
        )),
        "{here}"
    );

    // An install run from the skipped checkout says, first, that this
    // checkout is skipped and why.
    let output = fixture
        .cvc_command(&["harness", "install", "codex", "--binary", binary])
        .current_dir(&unignoring)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .lines()
            .next()
            .is_some_and(|line| line.starts_with(&format!(
            "  warning: this checkout ({}) is skipped: Git does not ignore .codex/hooks.json there",
            unignoring.display()
        ))),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(unignoring.join(".codex/hooks.json")).unwrap(),
        own
    );
}

/// The checkout of `branch` in `root`, through Git and its hooks; returns
/// what Git printed (a hook's output goes to Git's stderr).
fn switch(fixture: &Fixture, root: &Path, branch: &str) -> String {
    let output = fixture
        .command("git")
        .arg("-C")
        .arg(root)
        .args(["switch", "-q", branch])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Public issue 260: checking out, in an installed checkout, a branch whose
/// `.gitignore` un-ignores `.codex/hooks.json` would leave the file, with the
/// absolute path of `cvc`, where `git add` takes it. Git's post-checkout hook
/// removes it (CVC's entries only, when the file holds the person's too) and
/// says so in one line. Branches that ignore it change nothing.
#[test]
fn checking_out_a_branch_that_un_ignores_the_hooks_file_removes_cvcs_entries() {
    let fixture = acknowledged();
    let start = String::from_utf8(
        fixture
            .command("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    fixture.git(&["switch", "-q", "-c", "unignoring"]);
    fs::write(fixture.repo.join(".gitignore"), "!/.codex/hooks.json\n").unwrap();
    fixture.git(&["add", ".gitignore"]);
    fixture.git(&["commit", "-q", "-m", "un-ignore the Codex hooks"]);
    fixture.git(&["switch", "-q", "-c", "ignoring", &start]);
    fixture.git(&["switch", "-q", &start]);

    let binary = env!("CARGO_BIN_EXE_cvc");
    fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    let file = fixture.repo.join(".codex/hooks.json");
    assert!(file.is_file());

    // A branch that ignores the file: nothing happens, nothing is printed.
    let printed = switch(&fixture, &fixture.repo, "ignoring");
    assert!(file.is_file() && !printed.contains("CVC"), "{printed}");

    // A branch that un-ignores it: the CVC-only file goes, with one line.
    let printed = switch(&fixture, &fixture.repo, "unignoring");
    // The file goes; its directory stays (it may be the person's).
    assert!(
        !file.exists() && fixture.repo.join(".codex").is_dir(),
        "{printed}"
    );
    let lines: Vec<_> = printed
        .lines()
        .filter(|line| line.contains("CVC"))
        .collect();
    assert_eq!(lines.len(), 1, "{printed}");
    assert!(
        lines[0].starts_with("CVC: removed .codex/hooks.json from this worktree: Git does not ignore the file on this branch"),
        "{printed}"
    );
    let status = fixture
        .command("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).is_empty());

    // With the person's own hooks in it, only CVC's entries go.
    switch(&fixture, &fixture.repo, &start);
    fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    let mut hooks: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    hooks["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"hooks": [{"type": "command", "command": "notify-send done"}]}));
    fs::write(&file, serde_json::to_vec_pretty(&hooks).unwrap()).unwrap();
    let printed = switch(&fixture, &fixture.repo, "unignoring");
    assert!(
        printed.contains("CVC: removed CVC's 4 Codex hook entries from .codex/hooks.json in this worktree: Git does not ignore the file on this branch; your own entries in it stay"),
        "{printed}"
    );
    let left: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        left,
        serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify-send done"}]}]}})
    );

    // Leaving an unborn branch looks to Git like a new worktree (a null
    // previous ref); the file is checked against the branch it lands on too.
    switch(&fixture, &fixture.repo, &start);
    fs::remove_file(&file).unwrap();
    fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    let output = fixture
        .command("git")
        .args(["switch", "-q", "--orphan", "unborn"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(file.is_file());
    let printed = switch(&fixture, &fixture.repo, "unignoring");
    assert!(!file.exists(), "{printed}");
    assert!(
        printed.contains("CVC: removed .codex/hooks.json from this worktree"),
        "{printed}"
    );
}

/// Public issue 260: a project uninstall keeps the `info/exclude` line, on
/// purpose, and says so.
#[test]
fn a_project_uninstall_keeps_the_exclude_line_and_says_so() {
    let fixture = acknowledged();
    let binary = env!("CARGO_BIN_EXE_cvc");
    fixture.cvc_ok(&["harness", "install", "codex", "--binary", binary]);
    let removed = fixture.cvc_ok(&["harness", "uninstall", "codex"]);
    assert!(
        removed.contains("The /.codex/hooks.json line stays in the repository's info/exclude"),
        "{removed}"
    );
    let exclude = fs::read_to_string(fixture.repo.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.lines().any(|line| line == "/.codex/hooks.json"),
        "{exclude}"
    );
}
