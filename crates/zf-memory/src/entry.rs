//! One distilled learning and the visibility rule that scopes it.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::scope::Scope;

/// The placeholder timestamp carried by an entry whose block omitted `created`.
pub fn zero_time() -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH
}

fn default_scope() -> Scope {
    Scope::User
}

/// One distilled learning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Stable identity derived from scope, project and text.
    pub id: String,
    /// Which runs may see the entry.
    #[serde(default = "default_scope")]
    pub scope: Scope,
    /// Workspace the entry belongs to, for project scope.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// The run the entry came from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    /// The learning itself, one self-contained statement.
    pub text: String,
    /// When the entry was written.
    #[serde(default = "zero_time")]
    pub created_at: DateTime<Utc>,
    /// Names the distiller that produced the entry.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// Free-form labels for filtering and diagnostics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Run artifacts that support the learning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<String>,
}

impl Entry {
    /// Builds an entry with the given scope and text; the caller fills in the
    /// identity once the text is final.
    pub fn new(scope: Scope, text: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            scope,
            project: String::new(),
            run_id: String::new(),
            text: text.into(),
            created_at: zero_time(),
            source: String::new(),
            tags: Vec::new(),
            citations: Vec::new(),
        }
    }

    /// Reports whether the entry applies to a view of `project`. A global view
    /// shows user memories only; a project view adds that project's memories.
    pub fn visible(&self, scope: Scope, project: &str) -> bool {
        match self.scope {
            Scope::User => true,
            // A project memory without a project name cannot be attributed, so
            // it is shown nowhere.
            Scope::Project => {
                scope == Scope::Project && !project.is_empty() && self.project == project
            }
        }
    }

    /// Reports whether the entry still needs a creation timestamp.
    pub fn needs_created_at(&self) -> bool {
        self.created_at == zero_time()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(scope: Scope, project: &str, text: &str) -> Entry {
        Entry {
            project: project.to_string(),
            ..Entry::new(scope, text)
        }
    }

    #[test]
    fn visibility_matches_the_go_scope_rules() {
        let user = entry(Scope::User, "", "user fact");
        assert!(user.visible(Scope::Project, "/repo/a"));
        assert!(user.visible(Scope::User, ""));

        let project = entry(Scope::Project, "/repo/a", "a fact");
        assert!(project.visible(Scope::Project, "/repo/a"));
        assert!(!project.visible(Scope::Project, "/repo/b"));
        assert!(!project.visible(Scope::User, "/repo/a"));

        let orphan = entry(Scope::Project, "", "unattributed");
        assert!(!orphan.visible(Scope::Project, "/repo/a"));
    }
}
