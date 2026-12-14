//! Catalog layering.

/// Which catalog a definition came from.
///
/// The workspace layer is the project's own statement of what should happen, so
/// it outranks the user layer when both define the same name: a checked-in
/// `/review` means it, and a personal `/review` must not silently replace it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Layer {
    /// The workspace's own catalog.
    #[default]
    Workspace,
    /// The per-user catalog every workspace sees.
    User,
}

impl Layer {
    /// The stable lower-case name used in listings and errors.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::User => "user",
        }
    }

    /// Parse a layer name back, accepting only the canonical spellings.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "workspace" => Some(Self::Workspace),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

impl std::fmt::Display for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_str_round_trips() {
        for layer in [Layer::Workspace, Layer::User] {
            assert_eq!(Layer::parse(layer.as_str()), Some(layer));
            assert_eq!(layer.to_string(), layer.as_str());
        }
        assert_eq!(Layer::parse("team"), None);
    }

    #[test]
    fn display_and_default_agree() {
        assert_eq!(Layer::default(), Layer::Workspace);
        assert_eq!(format!("{}", Layer::User), "user");
    }
}
