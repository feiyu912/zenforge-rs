//! Review decisions and finding severities.

use serde::{Deserialize, Serialize};

use crate::error::{Result, ReviewError};

/// What a reviewer concluded about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Nothing must change.
    Approve,
    /// At least one problem is worth another turn.
    RequestChanges,
    /// Remarks only; nothing blocks.
    Comment,
}

impl Decision {
    /// The wire name, which is also the name a reviewer is asked to answer.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
            Self::Comment => "comment",
        }
    }

    /// Resolves a verdict name. Aliases mirror the reference's tolerance for
    /// terse reviewer answers.
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_lowercase().as_str() {
            "approve" | "approved" | "ok" | "lgtm" => Ok(Self::Approve),
            "request_changes" | "request-changes" | "changes" | "block" => Ok(Self::RequestChanges),
            "comment" | "comments" | "note" => Ok(Self::Comment),
            _ => Err(ReviewError::UnknownDecision(name.to_string())),
        }
    }
}

/// How much a finding matters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth mentioning, below even `low`.
    Info,
    /// Worth mentioning, not worth another turn.
    Low,
    /// A real but narrow problem; the default, matching an empty severity.
    #[default]
    Medium,
    /// Wrong behaviour on a normal path.
    High,
    /// Data loss, security, or a broken build.
    Critical,
}

impl Severity {
    /// The wire name, which is also what a rendered finding shows.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    /// Resolves a severity name. An empty name defaults to medium so a terse
    /// reviewer is still usable.
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_lowercase().as_str() {
            "" => Ok(Self::Medium),
            "info" | "note" => Ok(Self::Info),
            "low" | "minor" => Ok(Self::Low),
            "medium" | "moderate" => Ok(Self::Medium),
            "high" | "major" => Ok(Self::High),
            "critical" | "blocker" => Ok(Self::Critical),
            _ => Err(ReviewError::UnknownSeverity(name.to_string())),
        }
    }

    /// Whether this severity is worth another turn on its own.
    pub fn blocks(self) -> bool {
        matches!(self, Self::High | Self::Critical)
    }

    /// Ordering key used when sorting findings, worst first.
    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Medium => 2,
            Self::Low => 3,
            Self::Info => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_parses_the_reference_aliases() {
        for (name, want) in [
            ("approve", Decision::Approve),
            (" LGTM ", Decision::Approve),
            ("request-changes", Decision::RequestChanges),
            ("changes", Decision::RequestChanges),
            ("comment", Decision::Comment),
        ] {
            assert_eq!(Decision::parse(name).ok(), Some(want), "parsing {name:?}");
        }
        assert!(Decision::parse("shipit").is_err());
    }

    #[test]
    fn severity_parses_and_defaults_to_medium() {
        for (name, want) in [
            ("", Severity::Medium),
            ("info", Severity::Info),
            ("LOW", Severity::Low),
            ("moderate", Severity::Medium),
            ("major", Severity::High),
            ("blocker", Severity::Critical),
        ] {
            assert_eq!(Severity::parse(name).ok(), Some(want), "parsing {name:?}");
        }
        assert!(Severity::parse("cosmic").is_err());
    }

    #[test]
    fn only_high_and_critical_block() {
        assert!(Severity::Critical.blocks());
        assert!(Severity::High.blocks());
        assert!(!Severity::Medium.blocks());
        assert!(!Severity::Low.blocks());
        assert!(!Severity::Info.blocks());
        assert!(Severity::Critical.rank() < Severity::Info.rank());
    }

    #[test]
    fn wire_names_round_trip_through_serde() {
        let json = serde_json::to_string(&Decision::RequestChanges).unwrap();
        assert_eq!(json, "\"request_changes\"");
        let severity: Severity = serde_json::from_str("\"critical\"").unwrap();
        assert_eq!(severity.as_str(), "critical");
    }
}
