//! High-confidence credential redaction for logs, traces and terminal output.
//!
//! The redactor replaces well-known secret shapes (provider API keys, bearer
//! tokens, JWTs, PEM private keys, URIs with embedded credentials) and the
//! values of secret-named object keys. It is deliberately conservative:
//! patterns require a recognised prefix or assignment syntax, so ordinary
//! prose and code snippets survive unchanged.
//!
//! Two entry points cover the common leak paths:
//!
//! - [`Redactor::redact_str`] cleans one string (a log line, an error, tool
//!   output).
//! - [`Redactor::redact_json`] walks a JSON value recursively, redacting
//!   strings and dropping the contents of secret-named fields. Event payloads
//!   and HTTP bodies can be passed through it without losing their shape.
//!
//! [`RedactedString`] is the wrapper for secrets that must round-trip through
//! configuration while formatting as `<redacted>` in every diagnostic path.

mod patterns;
mod secret;

pub use secret::RedactedString;

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use patterns::{Rule, build_rules};

/// What a redacted value is replaced with.
pub const PLACEHOLDER: &str = "[REDACTED]";

/// A configurable credential redactor.
///
/// The built-in rules are compiled once per process. A `Redactor` adds the
/// caller's placeholder, extra secret-named keys, and (optionally) extra
/// patterns. The default instance is what event logs and terminal output
/// should use.
#[derive(Clone, Debug)]
pub struct Redactor {
    placeholder: String,
    sensitive_keys: Vec<String>,
    rules: Vec<CompiledRule>,
}

#[derive(Clone, Debug)]
struct CompiledRule {
    pattern: Regex,
    replacement: String,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}

impl Redactor {
    /// Builds the default redactor with [`PLACEHOLDER`].
    pub fn new() -> Self {
        Self::with_placeholder(PLACEHOLDER)
    }

    /// Builds a redactor that substitutes `placeholder` instead of
    /// [`PLACEHOLDER`].
    ///
    /// An empty placeholder falls back to [`PLACEHOLDER`] so redaction can
    /// never be configured into a no-op.
    pub fn with_placeholder(placeholder: impl Into<String>) -> Self {
        let placeholder = placeholder.into();
        let placeholder = if placeholder.trim().is_empty() {
            PLACEHOLDER.to_string()
        } else {
            placeholder
        };
        let rules = build_rules(&placeholder)
            .into_iter()
            .filter_map(
                |Rule {
                     pattern,
                     replacement,
                 }| {
                    Regex::new(pattern).ok().map(|pattern| CompiledRule {
                        pattern,
                        replacement,
                    })
                },
            )
            .collect();
        Self {
            placeholder,
            sensitive_keys: default_sensitive_keys(),
            rules,
        }
    }

    /// Adds keys (already normalised or not) whose values are always
    /// redacted, on top of the defaults.
    pub fn with_sensitive_keys(mut self, keys: impl IntoIterator<Item = String>) -> Self {
        for key in keys {
            let normalized = normalize_key(&key);
            if !normalized.is_empty() && !self.sensitive_keys.contains(&normalized) {
                self.sensitive_keys.push(normalized);
            }
        }
        self
    }

    /// Returns the configured substitution text.
    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    /// Redacts every recognised secret in `input`.
    pub fn redact_str(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut output = input.to_string();
        for rule in &self.rules {
            if rule.pattern.is_match(&output) {
                output = rule
                    .pattern
                    .replace_all(&output, rule.replacement.as_str())
                    .into_owned();
            }
        }
        output
    }

    /// Returns a redacted deep copy of `value`.
    ///
    /// Objects whose key names a secret are replaced wholesale; all other
    /// strings are scrubbed. Numbers, booleans and null are preserved because
    /// they cannot carry a credential and their types matter downstream.
    pub fn redact_json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact_str(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.redact_json(item)).collect())
            }
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (key, item) in map {
                    if self.is_sensitive_key(key) {
                        if matches!(item, Value::Null) {
                            out.insert(key.clone(), Value::Null);
                        } else {
                            out.insert(key.clone(), Value::String(self.placeholder.clone()));
                        }
                    } else {
                        out.insert(key.clone(), self.redact_json(item));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    /// Reports whether a key name denotes a secret-bearing field.
    pub fn is_sensitive_key(&self, key: &str) -> bool {
        let normalized = normalize_key(key);
        if normalized.is_empty() {
            return false;
        }
        self.sensitive_keys
            .iter()
            .any(|candidate| normalized == *candidate || normalized.ends_with(candidate))
    }
}

fn default_sensitive_keys() -> Vec<String> {
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "apikey",
        "authorization",
        "credential",
        "credentials",
        "privatekey",
        "accesskey",
        "clientsecret",
        "cookie",
        "setcookie",
        "sessiontoken",
        "refreshtoken",
        "accesstoken",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// Normalises a key for comparison: lowercase and strip separators.
fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|ch| !matches!(ch, '_' | '-' | '.' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// A shared default redactor.
static DEFAULT: OnceLock<Redactor> = OnceLock::new();

/// Redacts `input` with the shared default redactor.
pub fn redact_str(input: &str) -> String {
    DEFAULT.get_or_init(Redactor::new).redact_str(input)
}

/// Redacts a JSON value with the shared default redactor.
pub fn redact_json(value: &Value) -> Value {
    DEFAULT.get_or_init(Redactor::new).redact_json(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_secret_gone(text: &str, secret: &str) {
        let redacted = Redactor::new().redact_str(text);
        assert!(
            !redacted.contains(secret),
            "secret leaked in {redacted:?} from {text:?}"
        );
        assert!(
            redacted.contains(PLACEHOLDER),
            "no placeholder in {redacted:?}"
        );
    }

    #[test]
    fn provider_api_keys_are_redacted() {
        let cases = [
            "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789",
            "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "AKIAIOSFODNN7EXAMPLE",
            "AIzaSyA1234567890abcdefghijklmnopqrstuv",
            concat!("xox", "b-123456789012-abcdefghijklmnop"),
            "glpat-abcdefghijklmnopqrst",
            "npm_abcdefghijklmnopqrstuvwxyz0123456789",
        ];
        for secret in cases {
            assert_secret_gone(&format!("before {secret} after"), secret);
        }
    }

    #[test]
    fn bearer_jwt_and_basic_tokens_are_redacted() {
        let bearer = "Bearer abcdefghijklmnop1234567890";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlLXZhbHVl";
        let basic = "Basic dXNlcjpwYXNzd29yZDEyMzQ1Ng==";

        let redacted = Redactor::new().redact_str(&format!(
            "Authorization: {bearer}\nX: {jwt}\nProxy: {basic}"
        ));
        for secret in [bearer, jwt, basic] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
        assert!(redacted.contains("Bearer [REDACTED]"), "{redacted}");
        assert!(redacted.contains("Basic [REDACTED]"), "{redacted}");
    }

    #[test]
    fn private_key_blocks_are_removed_whole() {
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
                   b3BlbnNzaC1rZXktdjEAAAAABG5vbmU\n\
                   -----END OPENSSH PRIVATE KEY-----";
        let text = format!("key follows:\n{pem}\ndone");
        let redacted = Redactor::new().redact_str(&text);
        assert!(!redacted.contains("b3BlbnNzaC1rZXktdjE"), "{redacted}");
        assert!(redacted.contains("key follows:"), "{redacted}");
        assert!(redacted.contains("done"), "{redacted}");
    }

    #[test]
    fn credentials_embedded_in_uris_are_redacted() {
        let text = "postgres://admin:s3cr3t-password@db.internal:5432/app";
        let redacted = Redactor::new().redact_str(text);
        assert!(!redacted.contains("s3cr3t-password"), "{redacted}");
        assert!(
            redacted.contains("admin:[REDACTED]@db.internal"),
            "{redacted}"
        );
    }

    #[test]
    fn assignment_syntax_and_sensitive_keys_are_redacted() {
        let text = r#"api_key = "abcd1234efgh"; password=hunter2; normal=value"#;
        let redacted = Redactor::new().redact_str(text);
        assert!(!redacted.contains("abcd1234efgh"), "{redacted}");
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(redacted.contains("normal=value"), "{redacted}");
    }

    #[test]
    fn ordinary_text_and_short_values_survive() {
        let text = "git status && echo token rotation is documented in the README";
        let redacted = Redactor::new().redact_str(text);
        assert_eq!(redacted, text);
    }

    #[test]
    fn json_redaction_is_recursive_and_preserves_types() {
        let value = serde_json::json!({
            "message": "auth used sk-proj-abcdefghijklmnopqrstuvwxyz0123456789",
            "nested": {
                "items": [
                    {"apiKey": "plain-value", "count": 3},
                    {"note": "ghp_abcdefghijklmnopqrstuvwxyz0123456789"}
                ],
                "password": "hunter2",
                "token": null
            },
            "ok": true
        });
        let redacted = Redactor::new().redact_json(&value);
        let text = serde_json::to_string(&redacted).unwrap();
        for secret in [
            "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789",
            "plain-value",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "hunter2",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        assert_eq!(redacted["nested"]["items"][0]["count"], 3);
        assert_eq!(redacted["nested"]["token"], Value::Null);
        assert_eq!(redacted["ok"], true);
    }

    #[test]
    fn custom_placeholder_and_extra_keys_work() {
        let redactor =
            Redactor::with_placeholder("***").with_sensitive_keys(["x_custom_secret".to_string()]);
        let redacted = redactor.redact_json(&serde_json::json!({
            "xCustomSecret": "value",
            "password": "also-hidden",
            "note": "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789",
        }));
        assert_eq!(redacted["xCustomSecret"], "***");
        assert_eq!(redacted["password"], "***");
        assert_eq!(redacted["note"], "***");
    }

    #[test]
    fn empty_placeholder_falls_back_to_the_default() {
        assert_eq!(Redactor::with_placeholder("   ").placeholder(), PLACEHOLDER);
    }

    #[test]
    fn public_helpers_share_the_default_redactor() {
        assert_eq!(
            redact_str("token sk-proj-abcdefghijklmnopqrstuvwxyz0123456789"),
            "token [REDACTED]"
        );
        assert_eq!(
            redact_json(&serde_json::json!({"password": "x"})),
            serde_json::json!({"password": PLACEHOLDER})
        );
    }
}
