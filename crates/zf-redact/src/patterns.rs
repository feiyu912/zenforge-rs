//! Built-in redaction rules, ordered from most specific to most generic.

/// One redaction rule: a regex and the replacement template applied to it.
pub(crate) struct Rule {
    pub(crate) pattern: &'static str,
    pub(crate) replacement: String,
}

/// Builds the ordered rule list for `placeholder`.
///
/// Specific credential shapes run before the generic assignment rule so a
/// provider key is removed whole instead of leaving an `api_key=` prefix.
pub(crate) fn build_rules(placeholder: &str) -> Vec<Rule> {
    let plain = placeholder.to_string();
    let keep_first = format!("${{1}}{placeholder}");
    let keep_outer = format!("${{1}}{placeholder}${{3}}");
    let assignment = format!("${{1}}${{2}}${{3}}{placeholder}");

    vec![
        // Multi-line private-key blocks first: they contain arbitrary bytes.
        Rule {
            pattern: r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"(?s)-----BEGIN PGP PRIVATE KEY BLOCK-----.*?-----END PGP PRIVATE KEY BLOCK-----",
            replacement: plain.clone(),
        },
        // Credentials embedded in a URI: scheme://user:secret@host.
        Rule {
            pattern: r"(?i)\b([a-z][a-z0-9+.-]*://[^/\s:@]+:)([^@\s/]+)(@)",
            replacement: keep_outer,
        },
        // Authentication schemes keep their scheme name.
        Rule {
            pattern: r"(?i)\b(bearer\s+)([A-Za-z0-9._~+/=-]{10,})",
            replacement: keep_first.clone(),
        },
        Rule {
            pattern: r"(?i)\b(basic\s+)([A-Za-z0-9+/=]{16,})",
            replacement: keep_first,
        },
        // Provider-specific key shapes.
        Rule {
            pattern: r"\b(?:sk|rk)-(?:ant-|proj-|live-|test-)?[A-Za-z0-9][A-Za-z0-9_-]{15,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\b(?:AKIA|ASIA|AIDA|AROA)[0-9A-Z]{16}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bAIza[0-9A-Za-z_-]{35}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bglpat-[A-Za-z0-9_-]{20,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bnpm_[A-Za-z0-9]{36}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bSG\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bhf_[A-Za-z0-9]{30,}\b",
            replacement: plain.clone(),
        },
        Rule {
            pattern: r"\bSK[0-9a-fA-F]{32}\b",
            replacement: plain.clone(),
        },
        // JSON Web Tokens.
        Rule {
            pattern: r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b",
            replacement: plain,
        },
        // Last resort: an assignment of a secret-named field.
        Rule {
            pattern: r#"(?i)\b(api[_-]?key|apikey|secret|token|password|passwd|passphrase|access[_-]?key|private[_-]?key|client[_-]?secret)\b(\s*[:=]\s*)(["']?)([^\s"',;}]{6,})"#,
            replacement: assignment,
        },
    ]
}
