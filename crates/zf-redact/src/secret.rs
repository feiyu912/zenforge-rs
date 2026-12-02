//! A secret string that redacts itself on every formatting path.

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::PLACEHOLDER;

/// A secret that formats as [`PLACEHOLDER`] but serialises transparently.
///
/// Configuration files must round-trip byte-for-byte, so [`Serialize`] writes
/// the real value. Every diagnostic path — `Display`, `Debug`, `{:?}` inside
/// a container — shows the placeholder instead. Reading the value requires an
/// explicit [`RedactedString::reveal`].
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct RedactedString(String);

impl RedactedString {
    /// Wraps a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the underlying value. Keep the result out of logs and events.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the secret.
    pub fn into_inner(self) -> String {
        self.0
    }

    /// Reports whether the secret is unset.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Renders presence only: `"set"` or `"unset"`, never the length.
    pub fn describe(&self) -> &'static str {
        if self.is_empty() { "unset" } else { "set" }
    }
}

impl From<String> for RedactedString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RedactedString {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl fmt::Display for RedactedString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(PLACEHOLDER)
    }
}

impl fmt::Debug for RedactedString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "RedactedString({PLACEHOLDER:?})")
    }
}

impl Serialize for RedactedString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RedactedString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(RedactedStringVisitor)
    }
}

struct RedactedStringVisitor;

impl<'de> Visitor<'de> for RedactedStringVisitor {
    type Value = RedactedString;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a string or null")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RedactedString::new(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RedactedString::new(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RedactedString::default())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(RedactedString::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "sk-live-do-not-log";

    #[test]
    fn formatting_never_leaks_the_value() {
        let secret = RedactedString::new(RAW);
        let rendered = [
            format!("{secret}"),
            format!("{secret:?}"),
            format!("{:?}", vec![secret.clone()]),
            format!(
                "{:?}",
                std::collections::BTreeMap::from([("k", secret.clone())])
            ),
            secret.to_string(),
        ];
        for text in rendered {
            assert!(!text.contains(RAW), "leaked through {text:?}");
            assert!(
                text.contains(PLACEHOLDER),
                "missing placeholder in {text:?}"
            );
        }
        assert_eq!(secret.reveal(), RAW);
        assert_eq!(secret.into_inner(), RAW);
    }

    #[test]
    fn json_round_trips_transparently() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Document {
            #[serde(rename = "apiKey")]
            api_key: RedactedString,
        }

        let encoded = serde_json::to_string(&Document {
            api_key: RedactedString::new(RAW),
        })
        .unwrap();
        assert!(encoded.contains(RAW), "config must round-trip: {encoded}");

        let decoded: Document = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.api_key.reveal(), RAW);

        let null: Document = serde_json::from_str(r#"{"apiKey":null}"#).unwrap();
        assert!(null.api_key.is_empty());
        assert!(
            serde_json::from_str::<Document>(r#"{"apiKey":42}"#).is_err(),
            "a numeric secret must be rejected"
        );
    }

    #[test]
    fn describe_reports_presence_only() {
        assert_eq!(RedactedString::default().describe(), "unset");
        assert_eq!(RedactedString::new("x").describe(), "set");
    }
}
