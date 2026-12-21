use chrono::{Duration, Utc};
use cvc_core::db::CvcStore;
use cvc_core::linker;
use cvc_core::models::*;
use cvc_core::privacy::{McpCapture, PreparedPolicy};
use git2::{Repository, Signature, Status, Time};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn commit_files(repo: &Repository, files: &[(&str, &str)], message: &str) -> anyhow::Result<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow::anyhow!("missing workdir"))?;
    for (path, content) in files {
        let path = workdir.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }

    let mut index = repo.index()?;
    for (path, _) in files {
        index.add_path(Path::new(path))?;
    }
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    // Git commit timestamps are second-granular while interaction timestamps
    // are persisted as seconds. Keep the fixture parent safely before nodes.
    let signature = if repo.head().is_err() {
        Signature::new(
            "Commit Author",
            "author@example.com",
            &Time::new(Utc::now().timestamp() - 60, 0),
        )?
    } else {
        Signature::now("Commit Author", "author@example.com")?
    };
    let parents = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .into_iter()
        .collect::<Vec<_>>();
    let parent_refs = parents.iter().collect::<Vec<_>>();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        message,
        &tree,
        &parent_refs,
    )?;
    Ok(())
}

fn write_file(repo: &Repository, path: &str, content: &str) -> anyhow::Result<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow::anyhow!("missing workdir"))?;
    let path = workdir.join(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

fn add_interaction(
    repo: &Repository,
    store: &CvcStore,
    conversation_id: &str,
    timestamp: chrono::DateTime<Utc>,
    context_path: Option<&str>,
) -> anyhow::Result<InteractionId> {
    // Fixtures capture with the fixture repository's real origin so the linker
    // under test treats them as this worktree's own thoughts.
    let capture_worktree = cvc_core::repository::worktree_origin_fingerprint(
        repo.workdir()
            .ok_or_else(|| anyhow::anyhow!("missing workdir"))?,
    )?;
    let id = InteractionId::new();
    let interaction = Interaction {
        id: id.clone(),
        conversation_id: conversation_id.to_owned(),
        parent_id: None,
        timestamp,
        author: Author::Human,
        user_prompt: "Thinking about code".to_owned(),
        model_name: None,
        model_cot: None,
        model_response: None,
        source_request_id: None,
    };
    let context_items = context_path
        .map(|file_path| {
            vec![ContextItem {
                id: None,
                interaction_id: id.clone(),
                file_path: file_path.to_owned(),
                git_blob_sha: None,
                dirty_patch: None,
                start_line: None,
                end_line: None,
            }]
        })
        .unwrap_or_default();
    store.capture_mcp(McpCapture::new(
        Conversation {
            id: conversation_id.to_owned(),
            title: conversation_id.to_owned(),
            created_at: timestamp,
        },
        interaction,
        context_items,
        Vec::new(),
        PreparedPolicy::built_ins_only(),
        capture_worktree,
    ))?;
    Ok(id)
}

fn setup() -> anyhow::Result<(TempDir, Repository, CvcStore)> {
    let temp_dir = TempDir::new()?;
    let repo = Repository::init(temp_dir.path())?;
    let mut config = repo.config()?;
    config.set_str("user.name", "Configured Linker")?;
    config.set_str("user.email", "linker@example.com")?;
    commit_files(
        &repo,
        &[("committed.rs", "old"), ("other.rs", "old")],
        "initial",
    )?;
    let store = CvcStore::open(temp_dir.path().join("cvc.db"))?;
    store.init()?;
    Ok((temp_dir, repo, store))
}

#[test]
fn stale_unrelated_chat_is_not_linked() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let stale = add_interaction(
        &repo,
        &store,
        "stale",
        Utc::now() - Duration::hours(25),
        Some("other.rs"),
    )?;
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        0
    );
    assert!(store.get_artifact_links(&stale)?.is_empty());
    Ok(())
}

#[test]
fn interaction_at_parent_timestamp_is_excluded_by_strict_lower_bound() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let parent_time = repo.head()?.peel_to_commit()?.time().seconds();
    let at_parent = add_interaction(
        &repo,
        &store,
        "at-parent-boundary",
        chrono::DateTime::from_timestamp(parent_time, 0).unwrap(),
        Some("committed.rs"),
    )?;
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        0,
        "eligibility is strictly after, not equal to, the parent timestamp"
    );
    assert!(store.get_artifact_links(&at_parent)?.is_empty());
    Ok(())
}

#[test]
fn partial_commit_links_only_the_staged_files_conversation() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let committed = add_interaction(&repo, &store, "committed", Utc::now(), Some("committed.rs"))?;
    let disjoint = add_interaction(&repo, &store, "disjoint", Utc::now(), Some("other.rs"))?;
    // Deliberately leave this edit unstaged. The commit helper stages only the
    // requested file, so the diff used by the linker must exclude other.rs.
    write_file(&repo, "other.rs", "unstaged")?;
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    let statuses = repo.statuses(None)?;
    assert!(statuses.iter().any(|entry| {
        entry.path() == Some("other.rs") && entry.status().contains(Status::WT_MODIFIED)
    }));
    assert_eq!(
        fs::read_to_string(repo.workdir().unwrap().join("other.rs"))?,
        "unstaged"
    );

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        1
    );
    let links = store.get_artifact_links(&committed)?;
    assert_eq!(links[0].link_type, "generated");
    assert_eq!(links[0].linked_by.as_deref(), Some("linker@example.com"));
    assert!(store.get_artifact_links(&disjoint)?.is_empty());
    Ok(())
}

#[test]
fn no_context_node_uses_temporal_link() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let node = add_interaction(&repo, &store, "no-context", Utc::now(), None)?;
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        1
    );
    let links = store.get_artifact_links(&node)?;
    assert_eq!(links[0].link_type, "temporal");
    assert_eq!(links[0].linked_by.as_deref(), Some("linker@example.com"));
    Ok(())
}

#[test]
fn qualifying_conversation_links_all_its_in_window_nodes() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let overlapping = add_interaction(&repo, &store, "cohesive", Utc::now(), Some("committed.rs"))?;
    // This node has deliberately disjoint explicit context: cohesion, rather
    // than temporal fallback, must bind it after its conversation qualifies.
    let companion = add_interaction(&repo, &store, "cohesive", Utc::now(), Some("other.rs"))?;
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        2
    );
    assert_eq!(
        store.get_artifact_links(&overlapping)?[0].link_type,
        "generated"
    );
    assert_eq!(
        store.get_artifact_links(&companion)?[0].link_type,
        "generated"
    );
    Ok(())
}

#[test]
fn root_commit_links_overlapping_context() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let repo = Repository::init(temp_dir.path())?;
    let store = CvcStore::open(temp_dir.path().join("cvc.db"))?;
    store.init()?;
    let node = add_interaction(&repo, &store, "root", Utc::now(), Some("new.rs"))?;

    commit_files(&repo, &[("new.rs", "new")], "root commit")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        1
    );
    assert_eq!(store.get_artifact_links(&node)?[0].link_type, "generated");
    Ok(())
}

#[test]
fn link_window_uses_default_for_missing_or_invalid_configuration() -> anyhow::Result<()> {
    let (_temp_dir, repo, _store) = setup()?;
    assert_eq!(
        linker::LinkPolicy::from_repository(&repo).window_secs(),
        linker::DEFAULT_LINK_WINDOW_SECS
    );

    let mut config = repo.config()?;
    config.set_str("cvc.linkWindow", "90")?;
    assert_eq!(linker::LinkPolicy::from_repository(&repo).window_secs(), 90);

    for invalid in ["-1", "not-a-number", "18446744073709551615", "2592001"] {
        config.set_str("cvc.linkWindow", invalid)?;
        assert_eq!(
            linker::LinkPolicy::from_repository(&repo).window_secs(),
            linker::DEFAULT_LINK_WINDOW_SECS,
            "{invalid} must fall back rather than disabling linking"
        );
    }
    config.set_str("cvc.linkWindow", " 0 ")?;
    assert_eq!(linker::LinkPolicy::from_repository(&repo).window_secs(), 0);
    config.set_str("cvc.linkWindow", "2592000")?;
    assert_eq!(
        linker::LinkPolicy::from_repository(&repo).window_secs(),
        linker::MAX_LINK_WINDOW_SECS
    );
    Ok(())
}

#[test]
fn zero_window_disables_automatic_linking() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let node = add_interaction(&repo, &store, "disabled", Utc::now(), None)?;
    let mut config = repo.config()?;
    config.set_str("cvc.linkWindow", "0")?;
    commit_files(&repo, &[("committed.rs", "new")], "disabled")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        0
    );
    assert!(store.get_artifact_links(&node)?.is_empty());
    Ok(())
}

#[test]
fn future_interaction_beyond_clock_skew_is_not_linked() -> anyhow::Result<()> {
    let (_temp_dir, repo, store) = setup()?;
    let node = add_interaction(
        &repo,
        &store,
        "future",
        Utc::now() + Duration::minutes(6),
        None,
    )?;
    commit_files(&repo, &[("committed.rs", "new")], "future")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        0
    );
    assert!(store.get_artifact_links(&node)?.is_empty());
    Ok(())
}

/// Initializes a primary repository plus a linked worktree that share one
/// store, mirroring parallel agents working in sibling checkouts.
fn setup_with_linked_worktree() -> anyhow::Result<(TempDir, Repository, Repository, CvcStore)> {
    let temp_dir = TempDir::new()?;
    let main_path = temp_dir.path().join("main");
    fs::create_dir(&main_path)?;
    let repo = Repository::init(&main_path)?;
    let mut config = repo.config()?;
    config.set_str("user.name", "Configured Linker")?;
    config.set_str("user.email", "linker@example.com")?;
    commit_files(
        &repo,
        &[("committed.rs", "old"), ("other.rs", "old")],
        "initial",
    )?;
    let linked_path = temp_dir.path().join("linked");
    repo.worktree("linked", &linked_path, None)?;
    let linked_repo = Repository::open(&linked_path)?;
    let store = CvcStore::open(temp_dir.path().join("cvc.db"))?;
    store.init()?;
    Ok((temp_dir, repo, linked_repo, store))
}

#[test]
fn sibling_worktree_commit_cannot_claim_another_worktrees_thoughts() -> anyhow::Result<()> {
    let (_temp_dir, repo, linked_repo, store) = setup_with_linked_worktree()?;
    // Both captures belong to the primary worktree: one overlaps the changed
    // path (generated candidate), one has no context (temporal candidate).
    let overlapping =
        add_interaction(&repo, &store, "main-work", Utc::now(), Some("committed.rs"))?;
    let context_free = add_interaction(&repo, &store, "main-notes", Utc::now(), None)?;

    // The linked worktree commits an overlapping change inside the window.
    // Without origin scoping both nodes would be claimed here.
    commit_files(&linked_repo, &[("committed.rs", "linked change")], "linked")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&linked_repo, &store)?,
        0,
        "a sibling worktree must not claim another worktree's floating thoughts"
    );
    assert!(store.get_artifact_links(&overlapping)?.is_empty());
    assert!(store.get_artifact_links(&context_free)?.is_empty());

    // The capturing worktree's own commit still links both nodes.
    commit_files(&repo, &[("committed.rs", "main change")], "main")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        2
    );
    assert_eq!(
        store.get_artifact_links(&overlapping)?[0].link_type,
        "generated"
    );
    assert_eq!(
        store.get_artifact_links(&context_free)?[0].link_type,
        "temporal"
    );
    Ok(())
}

#[test]
fn shared_conversation_id_does_not_leak_generated_links_across_worktrees() -> anyhow::Result<()> {
    let (_temp_dir, repo, linked_repo, store) = setup_with_linked_worktree()?;
    // Both agents use the same conversation id (e.g. the MCP default session).
    // The linked worktree's own overlapping node must not qualify the primary
    // worktree's node in that conversation for a generated link.
    let linked_origin = cvc_core::repository::worktree_origin_fingerprint(
        linked_repo
            .workdir()
            .ok_or_else(|| anyhow::anyhow!("missing workdir"))?,
    )?;
    let main_node = add_interaction(&repo, &store, "agent-session-default", Utc::now(), None)?;
    let linked_node = add_interaction(
        &linked_repo,
        &store,
        "agent-session-default",
        Utc::now(),
        Some("committed.rs"),
    )?;
    commit_files(&linked_repo, &[("committed.rs", "linked change")], "linked")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&linked_repo, &store)?,
        1,
        "only the linked worktree's own node is eligible"
    );
    let links = store.get_artifact_links(&linked_node)?;
    assert_eq!(links[0].link_type, "generated");
    assert!(store.get_artifact_links(&main_node)?.is_empty());
    // Sanity: the two worktrees have distinct origins.
    let main_origin = cvc_core::repository::worktree_origin_fingerprint(
        repo.workdir()
            .ok_or_else(|| anyhow::anyhow!("missing workdir"))?,
    )?;
    assert_ne!(main_origin, linked_origin);
    Ok(())
}

#[test]
fn legacy_rows_without_an_origin_stay_linkable_from_any_worktree() -> anyhow::Result<()> {
    let (temp_dir, repo, linked_repo, store) = setup_with_linked_worktree()?;
    // A pre-upgrade row has no capture origin. Timestamp it slightly ahead so
    // second-granular commit times cannot tie with the strict lower bound.
    let legacy = add_interaction(
        &repo,
        &store,
        "legacy",
        Utc::now() + Duration::seconds(1),
        None,
    )?;
    rusqlite::Connection::open(temp_dir.path().join("cvc.db"))?.execute(
        "UPDATE interactions SET capture_worktree=NULL WHERE id=?1",
        [legacy.as_str()],
    )?;
    commit_files(&linked_repo, &[("committed.rs", "linked change")], "linked")?;
    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&linked_repo, &store)?,
        1,
        "legacy rows keep their historical any-worktree eligibility"
    );
    assert_eq!(store.get_artifact_links(&legacy)?[0].link_type, "temporal");
    let _ = repo;
    Ok(())
}

/// Stores `id` as captured by `source`, in `worktree` (`None`: no recorded
/// origin, as imported and legacy rows have), the way the capture path of
/// that source stores it.
fn relabel(
    temp_dir: &TempDir,
    id: &InteractionId,
    source: &str,
    worktree: Option<&str>,
) -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open(temp_dir.path().join("cvc.db"))?;
    let changed = conn.execute(
        "UPDATE interactions SET capture_source = ?1, capture_worktree = ?2 WHERE id = ?3",
        rusqlite::params![source, worktree, id.to_string()],
    )?;
    anyhow::ensure!(changed == 1, "no row {id}");
    Ok(())
}

fn origin(repo: &Repository) -> anyhow::Result<String> {
    Ok(cvc_core::repository::worktree_origin_fingerprint(
        repo.workdir()
            .ok_or_else(|| anyhow::anyhow!("missing workdir"))?,
    )?)
}

/// #259: a thought imported from someone else's history (`cvc pull`) arrives
/// with its own links or stays floating. The window never links it, whether
/// an agent harness or MCP recorded it, with file context or without.
#[test]
fn imported_thoughts_are_never_window_linked() -> anyhow::Result<()> {
    let (temp_dir, repo, store) = setup()?;
    let harness = add_interaction(&repo, &store, "imported-codex-thread", Utc::now(), None)?;
    let claude = add_interaction(&repo, &store, "remote-session", Utc::now(), None)?;
    let mcp = add_interaction(&repo, &store, "remote-mcp", Utc::now(), None)?;
    let overlapping = add_interaction(
        &repo,
        &store,
        "remote-mcp-edit",
        Utc::now(),
        Some("committed.rs"),
    )?;
    for id in [&harness, &claude, &mcp, &overlapping] {
        relabel(&temp_dir, id, "sync_import", None)?;
    }
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        0
    );
    for id in [&harness, &claude, &mcp, &overlapping] {
        assert!(store.get_artifact_links(id)?.is_empty(), "{id}");
    }
    Ok(())
}

/// The window is unchanged for what it still serves: VS Code (passive and
/// explicit), `cvc run`, MCP, and legacy rows (from before capture sources
/// were recorded, with no origin): `temporal` without context, `generated`
/// by path overlap.
#[test]
fn local_non_harness_sources_keep_the_window() -> anyhow::Result<()> {
    let (temp_dir, repo, store) = setup()?;
    let here = origin(&repo)?;
    let mut expected = Vec::new();
    for (source, worktree) in [
        ("vscode_passive", Some(here.as_str())),
        ("vscode_explicit", Some(here.as_str())),
        ("cli_run", Some(here.as_str())),
        ("mcp", Some(here.as_str())),
        ("legacy", None),
    ] {
        let temporal = add_interaction(&repo, &store, &format!("{source}-free"), Utc::now(), None)?;
        let generated = add_interaction(
            &repo,
            &store,
            &format!("{source}-edit"),
            Utc::now(),
            Some("committed.rs"),
        )?;
        relabel(&temp_dir, &temporal, source, worktree)?;
        relabel(&temp_dir, &generated, source, worktree)?;
        expected.push((source, temporal, "temporal"));
        expected.push((source, generated, "generated"));
    }
    commit_files(&repo, &[("committed.rs", "new")], "change committed")?;

    assert_eq!(
        linker::link_current_commit_to_floating_nodes(&repo, &store)?,
        expected.len()
    );
    for (source, id, link_type) in expected {
        let links = store.get_artifact_links(&id)?;
        assert_eq!(links.len(), 1, "{source}");
        assert_eq!(links[0].link_type, link_type, "{source}");
    }
    Ok(())
}
