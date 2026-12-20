//! Installing CVC's OpenCode plugin: one file, `cvc-capture.js`, in the
//! plugin directory OpenCode loads at start-up, for this checkout
//! (`.opencode/plugins/`, kept out of Git through `info/exclude`) or for the
//! user (`$XDG_CONFIG_HOME/opencode/plugins/`, default
//! `~/.config/opencode/plugins/`).
//!
//! The file is [`TEMPLATE`] with the absolute path of the cvc binary in it
//! and nothing else, so CVC recognises its own file exactly
//! ([`binary_of`]): a file of that name with any other content is the
//! person's, and is never overwritten or removed. Nothing else in OpenCode's
//! configuration is read or written, and the plugin itself reads no session
//! data (see the template's own header).
use crate::claude_code::settings::{binary_problem, ensure_exclude_entry};
use crate::harness::adapter::HookEnv;
use crate::repository::RepositoryLayout;
use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The plugin, with `__CVC_BINARY__` where the binary's path goes, as a
/// JavaScript string literal.
pub const TEMPLATE: &str = include_str!("plugin/cvc-capture.js");
const PLACEHOLDER: &str = "__CVC_BINARY__";
/// The plugin's file name.
pub const FILE_NAME: &str = "cvc-capture.js";
/// The checkout's plugin file, from the checkout's root.
pub const PROJECT_RELATIVE_PATH: &str = ".opencode/plugins/cvc-capture.js";
const EXCLUDE_LINE: &str = "/.opencode/plugins/cvc-capture.js";

/// A plugin file and the directories it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFile {
    /// The directory CVC may create, and removes again when it is empty:
    /// `.opencode` for a checkout, the `plugins` directory for the user.
    pub base: PathBuf,
    pub dir: PathBuf,
    pub path: PathBuf,
}

/// What an install did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    AlreadyPresent,
}

/// The plugin as written for `binary`.
pub fn render(binary: &Path) -> Result<String> {
    if let Some(problem) = binary_problem(binary) {
        bail!("plugin binary {problem}");
    }
    let text = binary
        .to_str()
        .ok_or_else(|| anyhow!("plugin binary path is not valid UTF-8"))?;
    Ok(TEMPLATE.replacen(PLACEHOLDER, &serde_json::to_string(text)?, 1))
}

/// The binary `content` runs, when `content` is exactly CVC's plugin: the
/// template with an absolute path as its one JSON string literal, and
/// nothing changed or added around it. `None` for anything else.
pub fn binary_of(content: &str) -> Option<PathBuf> {
    let (before, after) = TEMPLATE.split_once(PLACEHOLDER)?;
    let literal = content.strip_prefix(before)?.strip_suffix(after)?;
    if !literal.starts_with('"') || !literal.ends_with('"') {
        return None;
    }
    let path: String = serde_json::from_str(literal).ok()?;
    // The literal is exactly what `render` writes for that path.
    if serde_json::to_string(&path).ok()? != literal {
        return None;
    }
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

/// The checkout's plugin file: OpenCode loads `.opencode/plugins/` from the
/// directories between where it starts and the checkout's root.
pub fn project_file(layout: &RepositoryLayout) -> Result<PluginFile> {
    let root = layout.worktree_root()?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Ok(PluginFile {
        base: root.join(".opencode"),
        dir: root.join(".opencode").join("plugins"),
        path: root.join(PROJECT_RELATIVE_PATH),
    })
}

/// The user's plugin file: `$XDG_CONFIG_HOME/opencode/plugins/`, else
/// `.config/opencode/plugins/` in the user's home.
pub fn user_file(env: &dyn HookEnv) -> Result<PluginFile> {
    let non_empty = |name: &str| env.var_os(name).filter(|value| !value.is_empty());
    let config = match non_empty("XDG_CONFIG_HOME").map(PathBuf::from) {
        Some(config) if config.is_absolute() => config,
        _ => {
            let home = if cfg!(windows) {
                non_empty("USERPROFILE").or_else(|| non_empty("HOME"))
            } else {
                non_empty("HOME")
            }
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or_else(|| anyhow!("cannot tell where OpenCode keeps its configuration: set XDG_CONFIG_HOME or HOME"))?;
            home.join(".config")
        }
    };
    let dir = config.join("opencode").join("plugins");
    Ok(PluginFile {
        base: dir.clone(),
        path: dir.join(FILE_NAME),
        dir,
    })
}

/// Whether `path` may be written through: a real directory, or nothing yet.
fn check_dir(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing to write through symlinked {}", path.display())
        }
        Ok(metadata) if !metadata.is_dir() => bail!("{} is not a directory", path.display()),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// The plugin file's content, when there is a regular file; `None` when
/// there is none. A link or anything else is refused.
fn read_file(file: &PluginFile) -> Result<Option<String>> {
    match fs::symlink_metadata(&file.path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => bail!(
            "refusing to touch {}: it is a link or not a regular file",
            file.path.display()
        ),
        Ok(metadata) if metadata.len() > 4 * TEMPLATE.len() as u64 => Ok(Some(String::new())),
        Ok(_) => Ok(Some(fs::read_to_string(&file.path).unwrap_or_default())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("failed to inspect {}", file.path.display()))
        }
    }
}

/// Prepares a checkout: refuses a plugin file Git tracks, adds it to
/// `info/exclude`, and says whether Git ignores it (`false`: a `.gitignore`
/// rule overrides the entry).
pub fn prepare_project(layout: &RepositoryLayout) -> Result<bool> {
    let repository = layout.repository();
    let index = repository.index().context("failed to read the Git index")?;
    if index
        .get_path(Path::new(PROJECT_RELATIVE_PATH), 0)
        .is_some()
    {
        bail!(
            "refusing to install: Git tracks {PROJECT_RELATIVE_PATH}, and CVC's plugin holds a machine-specific path that must not be committed; use `--scope user`"
        );
    }
    drop(index);
    ensure_exclude_entry(
        layout,
        EXCLUDE_LINE,
        "# CVC: machine-specific OpenCode plugin path, never committed",
    )?;
    // Opened again, so that the entry just added is read.
    let reopened =
        git2::Repository::open(layout.worktree_root()?).context("failed to open the checkout")?;
    Ok(reopened
        .is_path_ignored(PROJECT_RELATIVE_PATH)
        .unwrap_or(false))
}

/// Writes the plugin for `binary` into `file`. A file there that is not
/// CVC's is refused and left as it is.
pub fn install(file: &PluginFile, binary: &Path) -> Result<Action> {
    let content = render(binary)?;
    for dir in [&file.base, &file.dir] {
        check_dir(dir)?;
    }
    let action = match read_file(file)? {
        Some(existing) if existing == content => return Ok(Action::AlreadyPresent),
        Some(existing) if binary_of(&existing).is_some() => Action::Updated,
        Some(_) => bail!(
            "refusing to overwrite {}: it is not CVC's plugin (remove or rename it first)",
            file.path.display()
        ),
        None => Action::Created,
    };
    fs::create_dir_all(&file.dir)
        .with_context(|| format!("failed to create {}", file.dir.display()))?;
    for dir in [&file.base, &file.dir] {
        check_dir(dir)?;
    }
    write_atomically(&file.dir, &file.path, content.as_bytes())?;
    Ok(action)
}

/// Writes `bytes` to `path` through a new file beside it, renamed over it.
fn write_atomically(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = dir.join(format!(".{FILE_NAME}.{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("failed to create {}", temp.display()))?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp, path).with_context(|| format!("failed to write {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Removes the plugin from `file` when it is CVC's, and the directories CVC
/// would have created when they are left empty. Returns whether a file was
/// removed.
pub fn uninstall(file: &PluginFile) -> Result<bool> {
    if !check_dir(&file.base)? || !check_dir(&file.dir)? {
        return Ok(false);
    }
    match read_file(file)? {
        Some(existing) if binary_of(&existing).is_some() => {
            fs::remove_file(&file.path)
                .with_context(|| format!("failed to remove {}", file.path.display()))?;
        }
        _ => return Ok(false),
    }
    // Only when nothing else is in them.
    let _ = fs::remove_dir(&file.dir);
    if file.base != file.dir {
        let _ = fs::remove_dir(&file.base);
    }
    Ok(true)
}

/// The binary CVC's plugin in `file` runs, when the plugin is there.
pub fn installed(file: &PluginFile) -> Option<PathBuf> {
    let content = read_file(file).ok()??;
    binary_of(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(temp: &tempfile::TempDir) -> PathBuf {
        let path = temp
            .path()
            .join(if cfg!(windows) { "cvc.exe" } else { "cvc" });
        fs::write(&path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::canonicalize(path).unwrap()
    }

    fn file(temp: &tempfile::TempDir) -> PluginFile {
        let base = temp.path().join("checkout/.opencode");
        PluginFile {
            dir: base.join("plugins"),
            path: base.join("plugins").join(FILE_NAME),
            base,
        }
    }

    #[test]
    fn cvcs_plugin_is_recognised_exactly() {
        let temp = tempfile::TempDir::new().unwrap();
        let binary = binary(&temp);
        let content = render(&binary).unwrap();
        assert_eq!(binary_of(&content), Some(binary.clone()));
        assert!(!content.contains(PLACEHOLDER));
        for changed in [
            content.replacen(
                "const IDLE_DEBOUNCE_MS",
                "const X = 1;\nconst IDLE_DEBOUNCE_MS",
                1,
            ),
            format!("{content}\nconsole.log(1)\n"),
            format!("// mine\n{content}"),
            TEMPLATE.replacen(PLACEHOLDER, "\"relative/cvc\"", 1),
            TEMPLATE.replacen(PLACEHOLDER, "process.env.CVC", 1),
            TEMPLATE.replacen(PLACEHOLDER, "\"/bin/cvc\" + \"x\"", 1),
            String::new(),
        ] {
            assert_eq!(
                binary_of(&changed),
                None,
                "{}",
                &changed[..changed.len().min(80)]
            );
        }
        assert!(render(Path::new("relative/cvc")).is_err());
    }

    #[test]
    fn install_writes_only_its_own_file_and_uninstall_removes_only_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let binary = binary(&temp);
        let file = file(&temp);
        assert_eq!(install(&file, &binary).unwrap(), Action::Created);
        assert_eq!(installed(&file), Some(binary.clone()));
        assert_eq!(install(&file, &binary).unwrap(), Action::AlreadyPresent);
        let elsewhere = tempfile::TempDir::new().unwrap();
        let other = super::tests::binary(&elsewhere);
        assert_eq!(install(&file, &other).unwrap(), Action::Updated);
        // Nothing but the plugin was written.
        assert_eq!(fs::read_dir(&file.dir).unwrap().count(), 1);
        assert!(uninstall(&file).unwrap());
        assert!(!file.base.exists(), "empty directories it made go too");
        assert!(!uninstall(&file).unwrap());

        // A file of the same name that is not CVC's stays exactly as it was.
        fs::create_dir_all(&file.dir).unwrap();
        fs::write(&file.path, "export default {}\n").unwrap();
        assert!(install(&file, &binary).is_err());
        assert!(!uninstall(&file).unwrap());
        assert_eq!(
            fs::read_to_string(&file.path).unwrap(),
            "export default {}\n"
        );
        assert_eq!(installed(&file), None);
        // Another plugin beside CVC's keeps its directory.
        fs::remove_file(&file.path).unwrap();
        fs::write(file.dir.join("mine.js"), "export default {}\n").unwrap();
        install(&file, &binary).unwrap();
        assert!(uninstall(&file).unwrap());
        assert!(file.dir.join("mine.js").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_or_file_is_refused() {
        let temp = tempfile::TempDir::new().unwrap();
        let binary = binary(&temp);
        let file = file(&temp);
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(file.base.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file.base).unwrap();
        assert!(install(&file, &binary).is_err());
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
        fs::remove_file(&file.base).unwrap();
        fs::create_dir_all(&file.dir).unwrap();
        let target = elsewhere.join("target.js");
        fs::write(&target, render(&binary).unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &file.path).unwrap();
        assert!(install(&file, &binary).is_err());
        assert!(uninstall(&file).is_err());
        assert!(target.exists());
    }

    #[test]
    fn the_user_scope_follows_xdg_config_home_then_the_users_home() {
        let env =
            |pairs: &[(&str, &str)]| -> std::collections::HashMap<String, std::ffi::OsString> {
                pairs
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).into()))
                    .collect()
            };
        let (config, user) = if cfg!(windows) {
            (r"C:\c", r"C:\u")
        } else {
            ("/c", "/u")
        };
        let user_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        assert_eq!(
            user_file(&env(&[("XDG_CONFIG_HOME", config), (user_key, user)]))
                .unwrap()
                .path,
            Path::new(config).join("opencode/plugins").join(FILE_NAME)
        );
        assert_eq!(
            user_file(&env(&[(user_key, user)])).unwrap().path,
            Path::new(user)
                .join(".config/opencode/plugins")
                .join(FILE_NAME)
        );
        assert!(user_file(&env(&[])).is_err());
    }
}
