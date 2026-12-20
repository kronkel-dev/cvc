//! The managed Git hooks run the cvc binary `cvc init` recorded, never the
//! first `cvc` on `PATH` (public issue 92).
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(
    program: impl AsRef<std::ffi::OsStr>,
    cwd: &Path,
    home: &Path,
    path: &std::ffi::OsStr,
) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("empty.gitconfig"))
        .env("PATH", path)
        .env_remove(cvc_core::hooks::HOOK_BLOCK_ENV)
        .stdin(Stdio::null());
    command
}

fn ok(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[cfg(unix)]
#[test]
fn init_records_its_binary_and_an_older_cvc_on_path_never_runs() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::TempDir::new()?;
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&home)?;
    std::fs::write(home.join("empty.gitconfig"), "")?;
    git2::Repository::init(&repo)?;
    // An older cvc first on PATH that leaves a trace if anything runs it.
    let old_bin = temp.path().join("old-bin");
    std::fs::create_dir(&old_bin)?;
    let trace = temp.path().join("old-cvc-ran");
    std::fs::write(
        old_bin.join("cvc"),
        format!("#!/bin/sh\necho \"$*\" >> \"{}\"\n", trace.display()),
    )?;
    std::fs::set_permissions(old_bin.join("cvc"), std::fs::Permissions::from_mode(0o755))?;
    let mut paths = vec![old_bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths)?;

    let init = ok(run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
        .arg("init")
        .output()?);
    let stdout = String::from_utf8(init.stdout)?;
    assert!(stdout.contains("Git hooks run "), "{stdout}");
    // Public issue 209: every hook init installs is named, post-rewrite too.
    for name in [
        "post-commit",
        "pre-push",
        "post-merge",
        "post-rewrite",
        "post-checkout",
    ] {
        assert!(
            stdout.contains(&format!("Created new {name} hook at ")),
            "{stdout}"
        );
    }

    let layout = cvc_core::repository::RepositoryLayout::discover(&repo)?;
    let recorded = cvc_core::hooks::read_binary_record(&layout)?.expect("init records a binary");
    assert_eq!(
        recorded.canonicalize()?,
        Path::new(env!("CARGO_BIN_EXE_cvc")).canonicalize()?
    );

    let commit = ok(run("git", &repo, &home, &path)
        .args([
            "-c",
            "user.name=CVC Test",
            "-c",
            "user.email=cvc@example.invalid",
        ])
        .args(["commit", "-q", "--allow-empty", "-m", "first"])
        .output()?);
    let stderr = String::from_utf8(commit.stderr)?;
    assert!(!stderr.contains("skipped"), "{stderr}");
    assert!(!trace.exists(), "the cvc on PATH ran a hook");

    // Running init again (security review M3) finds its own blocks current,
    // not newer, and records the binary again.
    let again = ok(run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
        .arg("init")
        .output()?);
    let again_out = String::from_utf8(again.stdout)?;
    let again_err = String::from_utf8(again.stderr)?;
    assert!(again_out.contains("Git hooks run "), "{again_out}");
    assert!(!again_err.contains("newer cvc"), "{again_err}");
    for name in [
        "post-commit",
        "pre-push",
        "post-merge",
        "post-rewrite",
        "post-checkout",
    ] {
        assert!(
            again_out.contains(&format!("CVC hook already present in {name}")),
            "{again_out}"
        );
    }
    assert_eq!(
        cvc_core::hooks::read_binary_record(&layout)?,
        Some(recorded)
    );
    let hook = std::fs::read_to_string(repo.join(".git/hooks/post-commit"))?;
    assert_eq!(hook.matches("# CVC Hook: post-commit begin").count(), 1);
    Ok(())
}

#[test]
fn a_hook_block_newer_than_the_binary_is_declined_with_a_note() -> anyhow::Result<()> {
    let temp = tempfile::TempDir::new()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for args in [
        vec!["hook", "post-commit"],
        vec!["hook", "post-merge", "0"],
        vec!["hook", "post-rewrite", "amend"],
    ] {
        let output = ok(
            run(env!("CARGO_BIN_EXE_cvc"), temp.path(), temp.path(), &path)
                .args(&args)
                .env(cvc_core::hooks::HOOK_BLOCK_ENV, "999")
                .output()?,
        );
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stderr)?,
            format!(
                "CVC: hook skipped: this Git hook was installed by a newer cvc than the recorded {}; run \"cvc init\" here with the cvc you use\n",
                env!("CARGO_PKG_VERSION")
            ),
            "{args:?}"
        );
    }
    // Only the four core hooks read it (security review F3): post-checkout,
    // whose block sets no version, runs whatever the variable says.
    let output = ok(
        run(env!("CARGO_BIN_EXE_cvc"), temp.path(), temp.path(), &path)
            .args(["hook", "post-checkout", "a", "b", "1"])
            .env(cvc_core::hooks::HOOK_BLOCK_ENV, "999")
            .output()?,
    );
    assert!(output.stderr.is_empty(), "{output:?}");

    // The block's own version runs as before (here: outside a repository,
    // which the post-commit hook reports and survives).
    let output = ok(
        run(env!("CARGO_BIN_EXE_cvc"), temp.path(), temp.path(), &path)
            .args(["hook", "post-commit"])
            .env(
                cvc_core::hooks::HOOK_BLOCK_ENV,
                cvc_core::hooks::CORE_BLOCK_VERSION.to_string(),
            )
            .output()?,
    );
    assert!(!String::from_utf8(output.stderr)?.contains("newer cvc"));
    Ok(())
}

/// Security review F3: the variable a hook block sets for cvc does not reach
/// the programs cvc starts.
#[cfg(unix)]
#[test]
fn the_hook_block_variable_does_not_reach_what_cvc_starts() -> anyhow::Result<()> {
    let temp = tempfile::TempDir::new()?;
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&home)?;
    std::fs::write(home.join("empty.gitconfig"), "")?;
    git2::Repository::init(&repo)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    ok(run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
        .arg("init")
        .output()?);
    let output = run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "echo \"block=${CVC_HOOK_BLOCK-unset}\"",
        ])
        .env(cvc_core::hooks::HOOK_BLOCK_ENV, "1")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("block=unset"), "{output:?}");
    Ok(())
}

/// A stub that reports `version` the way cvc does, at `at`.
#[cfg(unix)]
fn version_stub(at: &Path, version: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, format!("#!/bin/sh\necho 'cvc {version}'\n")).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
    at.to_path_buf()
}

/// Security review F2: `cvc init` does not point the Git hooks away from a
/// newer cvc that is recorded, unless told to with `--force`; an older one
/// is replaced.
#[cfg(unix)]
#[test]
fn init_keeps_a_newer_recorded_binary_unless_forced() -> anyhow::Result<()> {
    let temp = tempfile::TempDir::new()?;
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&home)?;
    std::fs::write(home.join("empty.gitconfig"), "")?;
    git2::Repository::init(&repo)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let cvc = |args: &[&str]| {
        run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
            .args(args)
            .output()
            .unwrap()
    };
    ok(cvc(&["init"]));
    let layout = cvc_core::repository::RepositoryLayout::discover(&repo)?;
    let newer = version_stub(&temp.path().join("newer/cvc"), "999.0.0");
    cvc_core::hooks::write_binary_record(&layout, &newer)?;

    let kept = ok(cvc(&["init"]));
    let stderr = String::from_utf8(kept.stderr)?;
    assert!(
        stderr.contains(&format!(
            "kept {} as the cvc the Git hooks run: it reports 999.0.0, newer than this cvc {}",
            newer.display(),
            env!("CARGO_PKG_VERSION")
        )),
        "{stderr}"
    );
    assert_eq!(
        cvc_core::hooks::read_binary_record(&layout)?,
        Some(newer.clone())
    );

    ok(cvc(&["init", "--force"]));
    let forced = cvc_core::hooks::read_binary_record(&layout)?.unwrap();
    assert_ne!(forced, newer);

    // An older recorded cvc is replaced without asking.
    let older = version_stub(&temp.path().join("older/cvc"), "0.1.0");
    cvc_core::hooks::write_binary_record(&layout, &older)?;
    ok(cvc(&["init"]));
    assert_ne!(cvc_core::hooks::read_binary_record(&layout)?, Some(older));
    Ok(())
}
