//! Where an agent's session started, relative to the worktree a run records
//! in: every adapter files a session by this one rule.
use crate::repository::RepositoryLayout;
use std::fs;
use std::path::Path;

/// Where a session started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// Inside this worktree.
    Here,
    /// In another worktree of the same repository.
    OtherWorktree,
    /// Anywhere else, or nowhere that can be named.
    Elsewhere,
}

/// `directory` as a path cvc looks at further, checked before any
/// filesystem call is made with it.
pub fn plain_directory(directory: &str) -> Option<&Path> {
    if directory.contains('\0') || directory.starts_with("\\\\") || directory.starts_with("//") {
        return None;
    }
    let path = Path::new(directory);
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    for component in path.components() {
        if let std::path::Component::Prefix(prefix) = component {
            if !matches!(prefix.kind(), std::path::Prefix::Disk(_)) {
                return None;
            }
        }
    }
    Some(path)
}

/// Where `directory` is relative to `layout`'s worktree.
pub fn place(directory: &Path, layout: &RepositoryLayout) -> Place {
    let Some(path) = directory.to_str().and_then(plain_directory) else {
        return Place::Elsewhere;
    };
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Place::Elsewhere;
    }
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(found) = RepositoryLayout::discover(path) else {
        return Place::Elsewhere;
    };
    if canonical(found.common_git_dir()) != canonical(layout.common_git_dir()) {
        return Place::Elsewhere;
    }
    let (Ok(here), Ok(there)) = (layout.worktree_root(), found.worktree_root()) else {
        return Place::Elsewhere;
    };
    let here = canonical(here);
    if canonical(there) == here && canonical(path).starts_with(&here) {
        Place::Here
    } else {
        Place::OtherWorktree
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_directories_are_checked_before_use() {
        for directory in [
            r"\\server\share\repo",
            "//server/share/repo",
            r"\\?\C:\repo",
            r"\\.\pipe\repo",
            "relative/repo",
            "/repo\0/x",
            "",
        ] {
            assert_eq!(plain_directory(directory), None, "{directory:?}");
        }
        let absolute = if cfg!(windows) { r"C:\repo" } else { "/repo" };
        assert!(plain_directory(absolute).is_some());
    }
}
