//! Discovery: walking a directory of markdown files into a catalog.

use std::path::{Path, PathBuf};

use crate::catalog::Catalog;
use crate::command::{Command, name_from_path, parse};
use crate::error::{CommandError, Result};
use crate::layer::Layer;

/// Bounds one command file.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 << 10;

/// Reads every `*.md` file under `dir` into a catalog stamped with `layer`.
///
/// A missing directory is an empty catalog, not an error: most repositories
/// have no commands.
pub fn load(dir: impl AsRef<Path>, layer: Layer) -> Result<Catalog> {
    let dir = dir.as_ref();
    let mut catalog = Catalog {
        dir: dir.to_path_buf(),
        ..Catalog::default()
    };
    if dir.as_os_str().is_empty() {
        return Ok(catalog);
    }
    let metadata = match std::fs::metadata(dir) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(catalog),
        Err(err) => {
            return Err(wrap_layer_error(
                Some(layer),
                dir,
                CommandError::io(dir, err),
            ));
        }
    };
    if !metadata.is_dir() {
        return Err(wrap_layer_error(
            Some(layer),
            dir,
            CommandError::parse(dir, "commands path is not a directory"),
        ));
    }
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    for path in files {
        let command = read_command(dir, &path, layer)?;
        if let Some(existing) = catalog.commands.get(&command.name) {
            return Err(CommandError::parse(
                &path,
                format!(
                    "command {:?} is defined twice: {} and {}",
                    command.name,
                    existing.path.display(),
                    path.display()
                ),
            ));
        }
        catalog.commands.insert(command.name.clone(), command);
    }
    Ok(catalog)
}

/// Wraps a failure with the layer and directory it happened in.
pub fn wrap_layer_error(layer: Option<Layer>, root: &Path, err: CommandError) -> CommandError {
    match layer {
        Some(layer) => CommandError::parse(
            root,
            format!("{layer} commands directory {}: {err}", root.display()),
        ),
        None => err,
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|err| CommandError::io(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| CommandError::io(dir, err))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|err| CommandError::io(&path, err))?;
        if file_type.is_dir() {
            walk(&path, out)?;
            continue;
        }
        if name.to_ascii_lowercase().ends_with(".md") {
            out.push(path);
        }
    }
    Ok(())
}

fn read_command(root: &Path, path: &Path, layer: Layer) -> Result<Command> {
    let metadata = std::fs::metadata(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => CommandError::MissingFile {
            path: path.to_path_buf(),
        },
        _ => CommandError::io(path, err),
    })?;
    if metadata.len() > DEFAULT_MAX_FILE_BYTES {
        return Err(CommandError::parse(
            path,
            format!(
                "command is {} bytes, over the {DEFAULT_MAX_FILE_BYTES} byte limit",
                metadata.len()
            ),
        ));
    }
    let raw = std::fs::read_to_string(path).map_err(|err| CommandError::io(path, err))?;
    let relative = path.strip_prefix(root).unwrap_or(path);
    let name = name_from_path(relative);
    if name.is_empty() {
        return Err(CommandError::parse(path, "command has no usable name"));
    }
    let mut command = parse(&name, &raw)?;
    command.path = path.to_path_buf();
    command.layer = layer;
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("dir");
        }
        fs::write(path, body).expect("write");
    }

    #[test]
    fn loads_nested_markdown_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            &dir.path().join("review.md"),
            "---\ndescription: Review\n---\nbody\n",
        );
        write(&dir.path().join("git/commit.md"), "commit body\n");
        let catalog = load(dir.path(), Layer::Workspace).expect("load");
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog.names(), vec!["git:commit", "review"]);
        let commit = catalog.get("/git/commit").expect("resolves slash form");
        assert_eq!(commit.body, "commit body");
        assert_eq!(commit.layer, Layer::Workspace);
    }

    #[test]
    fn missing_directory_is_empty_catalog() {
        let catalog = load("/nonexistent/zenforge-commands", Layer::User).expect("load");
        assert!(catalog.is_empty());
        assert_eq!(catalog.list(), "");
    }

    #[test]
    fn workspace_shadows_user_and_list_marks_it() {
        let workspace = tempfile::tempdir().expect("workspace");
        let user = tempfile::tempdir().expect("user");
        write(&workspace.path().join("review.md"), "workspace review\n");
        write(&workspace.path().join("ship.md"), "ship body\n");
        write(
            &user.path().join("review.md"),
            "---\ndescription: Mine\n---\nuser review\n",
        );
        write(&user.path().join("notes.md"), "notes body\n");

        let merged = crate::load::load_layers(workspace.path(), user.path()).expect("layers");
        assert_eq!(merged.len(), 3);
        let review = merged.get("review").expect("review");
        assert_eq!(review.body, "workspace review");
        assert_eq!(review.layer, Layer::Workspace);
        assert_eq!(merged.shadowed().len(), 1);
        assert_eq!(merged.shadowed()[0].name, "review");

        let listing = merged.list();
        assert!(listing.contains("/review"), "{listing}");
        assert!(listing.contains("(workspace overrides user)"), "{listing}");
        assert!(listing.contains("[user]"), "{listing}");
    }
}
