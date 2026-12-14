//! Recognising that a finished command was refused *by the sandbox*.
//!
//! A sandboxed command that trips a profile rule usually fails the same way
//! any other failing command does: a non-zero exit status with some text on
//! stderr. Distinguishing "the sandbox said no" from "the command itself
//! failed" lets a caller decide whether to offer the operator an escalation
//! approval instead of reporting a generic error.
//!
//! [`classify_denial`] is a conservative, side-effect free predicate modelled
//! on codex's `is_likely_sandbox_denied`
//! (`reference/codex/codex-rs/sandboxing/src/denial.rs`): a zero exit code is
//! never a denial, and the well-known "command not found" / usage-error exit
//! codes are treated as *not* a denial because the shell reports those before
//! any sandboxed program ever runs. Beyond codex's keyword scan we also match
//! the concrete macOS Seatbelt and Linux bubblewrap denial signatures, so the
//! runtime can route a recognised denial to an escalation approval.

/// Which backend produced a recognised sandbox denial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxDenial {
    /// macOS Seatbelt (`sandbox-exec`) refused the operation.
    Seatbelt,
    /// Linux bubblewrap (`bwrap`) refused the operation.
    Bubblewrap,
    /// A generic permission denial that matched the shared keyword set but
    /// named no specific backend.
    Generic,
}

impl SandboxDenial {
    /// Short stable name, for logs and approval reasons.
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxDenial::Seatbelt => "seatbelt",
            SandboxDenial::Bubblewrap => "bwrap",
            SandboxDenial::Generic => "sandbox",
        }
    }
}

/// Exit codes a shell uses for "this command never ran" (`2` misuse, `126`
/// not executable, `127` not found). They are not sandbox denials even when
/// the accompanying text happens to contain a matching word.
const QUICK_REJECT_EXIT_CODES: [i32; 3] = [2, 126, 127];

/// Lower-cased phrases that indicate the *system* refused an operation the
/// sandbox profile did not permit.
const SHARED_DENIAL_KEYWORDS: [&str; 5] = [
    "operation not permitted",
    "permission denied",
    "read-only file system",
    "sandbox-exec:",
    "sandbox_apply",
];

/// Phrases specific to bubblewrap refusing to set up or running a step.
const BWRAP_KEYWORDS: [&str; 4] = [
    "bwrap:",
    "bubblewrap",
    "setting up uid map",
    "creating new namespace failed",
];

/// Classify a finished command's outcome as a sandbox denial.
///
/// Returns `Some(kind)` when the exit status and stderr look like a sandbox
/// refusal, `None` otherwise. The check is intentionally narrow: a zero exit
/// code or a shell "command not found" code is never a denial, so a command
/// that succeeds (or never ran) cannot be escalated.
pub fn classify_denial(exit_code: i32, stderr: &str) -> Option<SandboxDenial> {
    if exit_code == 0 {
        return None;
    }
    if QUICK_REJECT_EXIT_CODES.contains(&exit_code) {
        return None;
    }

    let lower = stderr.to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }

    // Specific backend signatures win over the generic keyword scan so the
    // approval reason can name the backend that refused.
    if ["sandbox-exec:", "sandbox_apply", "seatbelt", "deny file-"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return Some(SandboxDenial::Seatbelt);
    }
    if BWRAP_KEYWORDS.iter().any(|needle| lower.contains(needle)) {
        return Some(SandboxDenial::Bubblewrap);
    }
    if SHARED_DENIAL_KEYWORDS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return Some(SandboxDenial::Generic);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_is_never_a_denial() {
        assert_eq!(classify_denial(0, "operation not permitted"), None);
        assert_eq!(classify_denial(0, "bwrap: error"), None);
    }

    #[test]
    fn seatbelt_signatures_are_recognised() {
        let stderr = "sandbox-exec: execvp() of 'foo' failed: Operation not permitted";
        assert_eq!(classify_denial(1, stderr), Some(SandboxDenial::Seatbelt));
        assert_eq!(
            classify_denial(1, "sandbox_apply: Operation not permitted"),
            Some(SandboxDenial::Seatbelt)
        );
        assert_eq!(
            classify_denial(1, "deny file-write-data /etc/hosts"),
            Some(SandboxDenial::Seatbelt)
        );
    }

    #[test]
    fn bubblewrap_signatures_are_recognised() {
        assert_eq!(
            classify_denial(1, "bwrap: setting up uid map: Permission denied"),
            Some(SandboxDenial::Bubblewrap)
        );
        assert_eq!(
            classify_denial(
                1,
                "bwrap: Creating new namespace failed: Operation not permitted"
            ),
            Some(SandboxDenial::Bubblewrap)
        );
    }

    #[test]
    fn generic_permission_denial_is_recognised() {
        assert_eq!(
            classify_denial(1, "sh: 1: cannot create /root/x: Permission denied"),
            Some(SandboxDenial::Generic)
        );
        assert_eq!(
            classify_denial(
                101,
                "cargo failed: Read-only file system when writing target"
            ),
            Some(SandboxDenial::Generic)
        );
    }

    #[test]
    fn quick_reject_codes_are_not_denials() {
        assert_eq!(classify_denial(127, "sh: 1: foo: not found"), None);
        assert_eq!(classify_denial(126, "permission denied"), None);
        assert_eq!(classify_denial(2, "operation not permitted"), None);
    }

    #[test]
    fn unrelated_failures_are_not_denials() {
        assert_eq!(classify_denial(1, "test failed: expected 2, got 3"), None);
        assert_eq!(classify_denial(1, ""), None);
    }
}
