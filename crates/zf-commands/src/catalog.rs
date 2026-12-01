//! The command catalog: a name-keyed set with layered merging.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::command::Command;

/// A set of commands keyed by invocation name.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub(crate) commands: BTreeMap<String, Command>,
    pub(crate) shadowed: Vec<Command>,
    pub(crate) dir: PathBuf,
}

impl Catalog {
    /// Builds a catalog from already-parsed commands, last definition winning.
    pub fn from_commands(commands: impl IntoIterator<Item = Command>) -> Self {
        let mut catalog = Catalog::default();
        for command in commands {
            catalog.commands.insert(command.name.clone(), command);
        }
        catalog
    }

    /// Resolves a name, accepting an optional leading slash and `/` separators.
    pub fn get(&self, name: &str) -> Option<&Command> {
        let trimmed = name.trim().trim_start_matches('/');
        let key = trimmed.replace('/', ":");
        self.commands.get(&key)
    }

    /// Names in sorted order.
    pub fn names(&self) -> Vec<String> {
        self.commands.keys().cloned().collect()
    }

    /// Commands in name order.
    pub fn commands(&self) -> Vec<&Command> {
        self.commands.values().collect()
    }

    /// How many commands the catalog holds.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Whether the catalog holds no commands.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// The directory the catalog was loaded from, if any.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// User definitions a workspace definition replaced, in name order.
    pub fn shadowed(&self) -> &[Command] {
        &self.shadowed
    }

    /// Merges two layers: workspace definitions shadow user definitions.
    pub fn merge(workspace: Catalog, user: Catalog) -> Catalog {
        let mut merged = Catalog {
            dir: if workspace.dir.as_os_str().is_empty() {
                user.dir.clone()
            } else {
                workspace.dir.clone()
            },
            ..Catalog::default()
        };
        for (name, command) in user.commands {
            merged.commands.insert(name, command);
        }
        for (name, command) in workspace.commands {
            if let Some(existing) = merged.commands.get(&name) {
                let mut replaced = existing.clone();
                replaced.shadowed = true;
                merged.shadowed.push(replaced);
            }
            merged.commands.insert(name, command);
        }
        merged.shadowed.sort_by(|a, b| a.name.cmp(&b.name));
        merged
    }

    /// Renders the whole catalog, one command per line.
    pub fn list(&self) -> String {
        if self.commands.is_empty() {
            return String::new();
        }
        let mut lines: Vec<String> = Vec::with_capacity(self.commands.len() + self.shadowed.len());
        for command in self.commands.values() {
            lines.push(describe(command));
            if let Some(replaced) = self.shadowed.iter().find(|c| c.name == command.name) {
                lines.push(describe(replaced));
            }
        }
        lines.join("\n")
    }
}

/// Renders one listing line: `/name <hint> - description [source]`.
pub fn describe(command: &Command) -> String {
    let mut line = format!("/{}", command.name);
    if !command.argument_hint.is_empty() {
        line.push(' ');
        line.push_str(&command.argument_hint);
    }
    if !command.description.is_empty() {
        line.push_str(" - ");
        line.push_str(&command.description);
    }
    line.push_str(&format!(" [{}]", command.layer));
    if command.shadowed {
        line.push_str(" (workspace overrides user)");
    }
    line
}
