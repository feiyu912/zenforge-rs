//! Which runs a memory applies to.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};

/// Selects the reach of a memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Applies to one workspace, identified by the entry's project.
    Project,
    /// Applies to every run by this user.
    User,
}

impl Scope {
    /// The wire and storage name of the scope.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::User => "user",
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Resolves a scope name, defaulting to user scope for an empty name.
pub fn parse_scope(name: &str) -> Result<Scope> {
    let trimmed = name.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "project" => Ok(Scope::Project),
        "user" | "" => Ok(Scope::User),
        _ => Err(MemoryError::UnknownScope(trimmed.to_string())),
    }
}

impl FromStr for Scope {
    type Err = MemoryError;

    fn from_str(name: &str) -> Result<Self> {
        parse_scope(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_known_names_case_insensitively_and_defaults_to_user() {
        assert_eq!(parse_scope("project").unwrap(), Scope::Project);
        assert_eq!(parse_scope("  PROJECT ").unwrap(), Scope::Project);
        assert_eq!(parse_scope("User").unwrap(), Scope::User);
        assert_eq!(parse_scope("").unwrap(), Scope::User);
        assert_eq!("project".parse::<Scope>().unwrap().as_str(), "project");
    }

    #[test]
    fn parse_rejects_unknown_scopes() {
        let err = parse_scope("global").unwrap_err();
        assert!(matches!(err, MemoryError::UnknownScope(name) if name == "global"));
    }
}
