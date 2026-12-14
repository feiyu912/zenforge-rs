//! What an adverse verdict does to the run.

use crate::error::{Result, ReviewError};

/// What an adverse verdict does to the run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// The guardian never reviews.
    #[default]
    Off,
    /// Record the verdict and let the run finish. The default for a
    /// configured guardian: a reviewer that can block is opted into, never
    /// assumed.
    Report,
    /// Turn a `request_changes` verdict into another turn, with the findings
    /// as the agent's next instruction.
    Enforce,
}

impl Mode {
    /// The configured name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Report => "report",
            Self::Enforce => "enforce",
        }
    }

    /// Resolves a guardian mode; an empty name disables it.
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_lowercase().as_str() {
            "" | "off" | "false" => Ok(Self::Off),
            "report" | "on" | "true" | "advise" | "advisory" => Ok(Self::Report),
            "enforce" | "block" | "strict" => Ok(Self::Enforce),
            _ => Err(ReviewError::UnknownMode(name.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_reference_names_and_aliases() {
        for (name, want) in [
            ("", Mode::Off),
            ("off", Mode::Off),
            ("report", Mode::Report),
            ("ON", Mode::Report),
            ("advise", Mode::Report),
            ("enforce", Mode::Enforce),
            ("strict", Mode::Enforce),
        ] {
            assert_eq!(Mode::parse(name).ok(), Some(want), "parsing {name:?}");
        }
        assert!(Mode::parse("maybe").is_err());
        assert_eq!(Mode::Enforce.as_str(), "enforce");
    }
}
