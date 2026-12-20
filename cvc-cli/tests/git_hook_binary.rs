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

    // Running init again leaves the record and the blocks as they are.
    ok(run(env!("CARGO_BIN_EXE_cvc"), &repo, &home, &path)
        .arg("init")
        .output()?);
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
        vec!["hook", "post-checkout", "a", "b", "1"],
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
