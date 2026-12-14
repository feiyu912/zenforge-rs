//! Shared path resolution for workspace-scoped tools.
//!
//! Every tool path is joined onto a canonicalized workspace root and, after
//! canonicalization, must still start with that root. Canonicalization
//! resolves `..` segments and symlinks before the prefix check, so neither
//! can be used to escape the workspace.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zf_core::{Result, ZfError};

/// Canonicalize a workspace root so later prefix checks compare like with like.
pub fn canonical_root(root: impl AsRef<Path>) -> Result<PathBuf> {
    root.as_ref().canonicalize().map_err(ZfError::Io)
}

fn ensure_inside(root: &Path, candidate: &Path, requested: &str) -> Result<PathBuf> {
    if !candidate.starts_with(root) {
        return Err(ZfError::Tool(format!(
            "path escapes workspace: {requested}"
        )));
    }
    Ok(candidate.to_path_buf())
}

/// Resolve an existing `path` inside `root`.
pub fn resolve_in_root(root: &Path, path: &str) -> Result<PathBuf> {
    let candidate = root.join(path).canonicalize().map_err(ZfError::Io)?;
    ensure_inside(root, &candidate, path)
}

/// Resolve `path` inside `root` when the final component may not exist yet.
///
/// The parent directory must already exist (tools do not create parents). The
/// parent is canonicalized and checked against the root before the file name
/// is re-attached, so a symlinked parent cannot redirect a write outside the
/// workspace.
pub fn resolve_in_root_allow_missing(root: &Path, path: &str) -> Result<PathBuf> {
    let candidate = root.join(path);
    match candidate.canonicalize() {
        Ok(canonical) => ensure_inside(root, &canonical, path),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let parent = candidate
                .parent()
                .ok_or_else(|| ZfError::Tool(format!("path has no parent directory: {path}")))?;
            let file_name = candidate
                .file_name()
                .ok_or_else(|| ZfError::Tool(format!("path has no file name: {path}")))?;
            let canonical_parent = parent.canonicalize().map_err(ZfError::Io)?;
            ensure_inside(root, &canonical_parent, path)?;
            Ok(canonical_parent.join(file_name))
        }
        Err(err) => Err(ZfError::Io(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_existing_file_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hi").unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let resolved = resolve_in_root(&root, "note.txt").unwrap();
        assert_eq!(resolved, root.join("note.txt"));
    }

    #[test]
    fn rejects_traversal_out_of_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let err = resolve_in_root(&root, "../").unwrap_err();
        assert!(err.to_string().contains("escapes workspace"));
    }

    #[test]
    fn allows_missing_file_with_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let resolved = resolve_in_root_allow_missing(&root, "sub/new.txt").unwrap();
        assert_eq!(resolved, root.join("sub").join("new.txt"));
    }

    #[test]
    fn rejects_missing_file_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let requested = outside.path().join("new.txt");
        let err = resolve_in_root_allow_missing(&root, requested.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("escapes workspace"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_write_through_symlinked_parent() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let err = resolve_in_root_allow_missing(&root, "link/new.txt").unwrap_err();
        assert!(err.to_string().contains("escapes workspace"));
    }

    #[test]
    fn rejects_missing_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = canonical_root(dir.path()).unwrap();
        let err = resolve_in_root_allow_missing(&root, "missing/new.txt").unwrap_err();
        assert!(matches!(err, ZfError::Io(_)));
    }
}
