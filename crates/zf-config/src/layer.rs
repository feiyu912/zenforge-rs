//! Composition of configuration documents from ordered layers.
//!
//! Every layer keeps its source, higher precedence wins per leaf key, and
//! a managed requirements layer ([`crate::requirements`]) can enforce or
//! restrict values.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::{ConfigError, Result};

/// Where a configuration layer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The host-wide configuration file.
    System,
    /// The user configuration file.
    User,
    /// The selected profile's overrides.
    Profile,
    /// The repository-local configuration file.
    Project,
    /// The file named by `--config`.
    File,
    /// The session's command-line overrides.
    Flags,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::System => "system",
            Kind::User => "user",
            Kind::Profile => "profile",
            Kind::Project => "project",
            Kind::File => "file",
            Kind::Flags => "flags",
        }
    }

    /// A higher number overrides a lower one.
    pub fn precedence(&self) -> i32 {
        match self {
            Kind::System => 10,
            Kind::User => 20,
            Kind::Profile => 21,
            Kind::Project => 25,
            Kind::File => 27,
            Kind::Flags => 30,
        }
    }
}

/// Identifies one layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub kind: Kind,
    pub path: String,
    pub profile: String,
    /// Overrides [`Kind::precedence`] when non-zero. Profiles use it to sort
    /// immediately above the layer that defined them.
    pub rank: i32,
}

impl Source {
    pub fn new(kind: Kind, path: impl Into<String>) -> Self {
        Self {
            kind,
            path: path.into(),
            profile: String::new(),
            rank: 0,
        }
    }

    pub fn profile(kind: Kind, path: impl Into<String>, profile: impl Into<String>) -> Self {
        Self {
            kind,
            path: path.into(),
            profile: profile.into(),
            rank: 0,
        }
    }

    pub fn with_rank(mut self, rank: i32) -> Self {
        self.rank = rank;
        self
    }

    pub fn precedence(&self) -> i32 {
        if self.rank != 0 {
            self.rank
        } else {
            self.kind.precedence()
        }
    }

    /// Renders the source the way error messages name it.
    pub fn label(&self) -> String {
        match (
            self.kind == Kind::Profile,
            self.profile.is_empty(),
            self.path.is_empty(),
        ) {
            (true, false, false) => format!(
                "profile \"{}\" ({}: {})",
                self.profile,
                self.kind.as_str(),
                self.path
            ),
            (true, false, true) => format!("profile \"{}\"", self.profile),
            (_, _, false) => format!("{} ({})", self.kind.as_str(), self.path),
            _ => self.kind.as_str().to_string(),
        }
    }
}

impl Default for Source {
    fn default() -> Self {
        Self::new(Kind::System, "")
    }
}

/// One configuration document with its provenance.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub source: Source,
    pub data: Map<String, Value>,
    /// Why a discovered layer was skipped, for diagnostics only.
    pub disabled: Option<String>,
}

/// The merged document plus the winning source of every leaf key path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Merged {
    pub document: Map<String, Value>,
    pub provenance: BTreeMap<String, Source>,
}

/// Accumulates layers.
#[derive(Debug, Clone, Default)]
pub struct Stack {
    layers: Vec<Layer>,
}

impl Stack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a layer. An empty document is recorded but contributes
    /// nothing.
    pub fn add(&mut self, source: Source, data: Map<String, Value>) {
        self.layers.push(Layer {
            source,
            data,
            disabled: None,
        });
    }

    /// Reads a JSON object layer. A missing file is skipped unless
    /// `required`; a file that is not a JSON object is an error.
    pub fn add_file(&mut self, kind: Kind, path: impl AsRef<Path>, required: bool) -> Result<()> {
        let path = path.as_ref();
        let path_text = path.to_string_lossy().to_string();
        if path_text.trim().is_empty() {
            return Ok(());
        }
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => {
                self.layers.push(Layer {
                    source: Source::new(kind, path_text),
                    data: Map::new(),
                    disabled: Some("file not found".into()),
                });
                return Ok(());
            }
            Err(error) => {
                return Err(ConfigError::Invalid(format!(
                    "read config {path_text} ({} layer): {error}",
                    kind.as_str()
                )));
            }
        };
        let parsed: Value = serde_json::from_str(&text).map_err(|error| {
            ConfigError::Invalid(format!(
                "parse config {path_text} ({} layer): {error}",
                kind.as_str()
            ))
        })?;
        let data = match parsed {
            Value::Object(data) => data,
            Value::Null => Map::new(),
            other => {
                return Err(ConfigError::Invalid(format!(
                    "parse config {path_text} ({} layer): layer must be a JSON object, got {}",
                    kind.as_str(),
                    describe_json(&other)
                )));
            }
        };
        self.layers.push(Layer {
            source: Source::new(kind, path_text),
            data,
            disabled: None,
        });
        Ok(())
    }

    /// The recorded layers in insertion order.
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// Folds the layers into one document and reports the winning source of
    /// every leaf key path. Higher precedence wins regardless of insertion
    /// order.
    pub fn merge(&self) -> Result<Merged> {
        let mut ordered = self.layers.clone();
        ordered.sort_by_key(|layer| layer.source.precedence());

        let mut merged = Merged::default();
        for layer in &ordered {
            if layer.disabled.is_some() {
                continue;
            }
            merge_into(
                &mut merged.document,
                &layer.data,
                "",
                &layer.source,
                &mut merged.provenance,
            )?;
        }
        Ok(merged)
    }
}

/// Deep-merges `document` into `target`. Objects merge key by key; every
/// other value replaces the previous one.
fn merge_into(
    target: &mut Map<String, Value>,
    document: &Map<String, Value>,
    prefix: &str,
    source: &Source,
    provenance: &mut BTreeMap<String, Source>,
) -> Result<()> {
    for (key, value) in document {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let Some(existing) = target.get(key) {
            match (existing, value) {
                (Value::Object(target_object), Value::Object(value_object)) => {
                    let mut target_object = target_object.clone();
                    merge_into(&mut target_object, value_object, &path, source, provenance)?;
                    target.insert(key.clone(), Value::Object(target_object));
                    continue;
                }
                (Value::Object(_), other) => {
                    return Err(shape_conflict(&path, other, source));
                }
                (other, Value::Object(_)) => {
                    return Err(shape_conflict(&path, other, source));
                }
                _ => {}
            }
        }
        target.insert(key.clone(), value.clone());
        record_provenance(provenance, &path, value, source);
    }
    Ok(())
}

fn shape_conflict(path: &str, other: &Value, source: &Source) -> ConfigError {
    ConfigError::Invalid(format!(
        "config key {path} mixes an object and a {} in {}; layers must agree on the shape",
        describe_json(other),
        source.label()
    ))
}

/// Attributes every leaf below a value to the source.
fn record_provenance(
    provenance: &mut BTreeMap<String, Source>,
    path: &str,
    value: &Value,
    source: &Source,
) {
    provenance.insert(path.to_string(), source.clone());
    if let Value::Object(object) = value {
        for (key, nested) in object {
            record_provenance(provenance, &format!("{path}.{key}"), nested, source);
        }
    }
}

fn describe_json(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// Reads a dotted key path. An empty path addresses nothing.
pub fn get<'a>(document: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    let mut current: &Value = document.get(path.split('.').next()?)?;
    for part in path.split('.').skip(1) {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

/// Writes a dotted key path, creating intermediate objects.
pub fn set(document: &mut Map<String, Value>, path: &str, value: Value) -> Result<()> {
    if path.is_empty() {
        return Err(ConfigError::Invalid(
            "config key path must not be empty".into(),
        ));
    }
    let parts: Vec<&str> = path.split('.').collect();
    let mut current = document;
    for part in &parts[..parts.len() - 1] {
        let entry = current
            .entry((*part).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        current = entry.as_object_mut().ok_or_else(|| {
            ConfigError::Invalid(format!("config key {path}: {part} is not an object"))
        })?;
    }
    current.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Returns the overrides a named profile declares. An unknown profile is an
/// error that lists what is available, because silently ignoring `--profile`
/// would run with unintended settings.
pub fn extract_profile(document: &Map<String, Value>, name: &str) -> Result<Map<String, Value>> {
    let Some(raw) = document.get("profiles") else {
        return Err(ConfigError::Invalid(format!(
            "profile \"{name}\" is not defined (no profiles are configured)"
        )));
    };
    let profiles = raw
        .as_object()
        .ok_or_else(|| ConfigError::Invalid("config key profiles must be an object".into()))?;
    let Some(selected) = profiles.get(name) else {
        let mut names: Vec<&String> = profiles.keys().collect();
        names.sort();
        if names.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "profile \"{name}\" is not defined (no profiles are configured)"
            )));
        }
        let available: Vec<&str> = names.iter().map(|name| name.as_str()).collect();
        return Err(ConfigError::Invalid(format!(
            "profile \"{name}\" is not defined (available: {})",
            available.join(", ")
        )));
    };
    selected
        .as_object()
        .cloned()
        .ok_or_else(|| ConfigError::Invalid(format!("profile \"{name}\" must be an object")))
}

/// Removes the `profiles` key so the merged document validates against a
/// typed schema that has no such field.
pub fn without_profiles(document: &mut Map<String, Value>) {
    document.remove("profiles");
}

/// The per-user configuration directory, following
/// `ZENFORGE_CONFIG_DIR` / `XDG_CONFIG_HOME`.
pub fn user_config_dir() -> Option<PathBuf> {
    if let Some(dir) = env_non_empty("ZENFORGE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = env_non_empty("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(dir).join("zenforge"));
    }
    home_dir().map(|home| home.join(".config").join("zenforge"))
}

/// The per-user configuration path.
pub fn user_config_path() -> Option<PathBuf> {
    user_config_dir().map(|dir| dir.join("zenforge.json"))
}

/// The host-wide configuration path.
pub fn system_config_path() -> PathBuf {
    PathBuf::from("/etc/zenforge/zenforge.json")
}

/// The host-wide requirements path.
pub fn requirements_path() -> PathBuf {
    PathBuf::from("/etc/zenforge/requirements.json")
}

/// Walks up from `dir` looking for the repository-local configuration file.
pub fn project_config_path(dir: impl AsRef<Path>) -> Option<PathBuf> {
    let mut current = std::path::absolute(dir).ok()?;
    loop {
        let candidate = current.join(".zenforge").join("zenforge.json");
        if candidate.is_file() {
            return Some(candidate);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            return None;
        }
        current = parent;
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    let value = env::var(name).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn write_layer(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn merges_by_precedence_not_insertion_order() {
        let mut stack = Stack::new();
        stack.add(
            Source::new(Kind::Project, ".zenforge/zenforge.json"),
            object(json!({"model": {"name": "project-model", "contextWindow": 9}})),
        );
        stack.add(
            Source::new(Kind::User, "user.json"),
            object(json!({
                "model": {"name": "user-model", "provider": "anthropic"},
                "agent": {"maxSteps": 7},
                "profiles": {"ci": {"agent": {"maxSteps": 3}}}
            })),
        );
        stack.add(
            Source::new(Kind::System, "/etc/zenforge/zenforge.json"),
            object(json!({"model": {"name": "system-model", "apiKeyEnv": "SYSTEM_KEY"}})),
        );

        let merged = stack.merge().unwrap();
        let model = merged.document["model"].as_object().unwrap();
        assert_eq!(model["name"], json!("project-model"));
        assert_eq!(model["provider"], json!("anthropic"));
        assert_eq!(model["apiKeyEnv"], json!("SYSTEM_KEY"));
        assert_eq!(merged.document["agent"]["maxSteps"], json!(7));
        assert_eq!(merged.provenance["model.name"].kind, Kind::Project);
        assert_eq!(merged.provenance["model.provider"].kind, Kind::User);
    }

    #[test]
    fn profiles_sort_above_their_defining_layer() {
        let mut stack = Stack::new();
        stack.add(
            Source::new(Kind::User, "user.json"),
            object(json!({
                "agent": {"maxSteps": 7},
                "profiles": {"ci": {"agent": {"maxSteps": 3}}}
            })),
        );
        let overrides = extract_profile(&stack.layers()[0].data, "ci").unwrap();
        stack.add(Source::profile(Kind::Profile, "user.json", "ci"), overrides);
        stack.add(
            Source::new(Kind::Project, "project.json"),
            object(json!({"agent": {"maxSteps": 11}})),
        );

        let merged = stack.merge().unwrap();
        assert_eq!(merged.document["agent"]["maxSteps"], json!(11));
        assert_eq!(merged.provenance["agent.maxSteps"].kind, Kind::Project);

        let mut profile_only = Stack::new();
        profile_only.add(
            Source::new(Kind::User, "user.json"),
            object(json!({"agent": {"maxSteps": 7}})),
        );
        profile_only.add(
            Source::profile(Kind::Profile, "", "ci"),
            object(json!({"agent": {"maxSteps": 3}})),
        );
        let merged = profile_only.merge().unwrap();
        assert_eq!(merged.document["agent"]["maxSteps"], json!(3));
    }

    #[test]
    fn extract_profile_reports_unknown_names() {
        let document = object(json!({
            "profiles": {"ci": {"agent": {"maxSteps": 1}}, "dev": {}}
        }));
        let error = extract_profile(&document, "prod").unwrap_err();
        assert!(error.to_string().contains("available: ci, dev"));
        assert!(extract_profile(&Map::new(), "ci").is_err());
        assert!(extract_profile(&object(json!({"profiles": {"ci": "nope"}})), "ci").is_err());
    }

    #[test]
    fn add_file_skips_missing_optional_layers() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.json");
        let mut stack = Stack::new();
        stack.add_file(Kind::User, &missing, false).unwrap();
        assert_eq!(stack.layers().len(), 1);
        assert!(stack.layers()[0].disabled.is_some());
        assert!(stack.add_file(Kind::File, &missing, true).is_err());

        let invalid = dir.path().join("list.json");
        write_layer(&invalid, "[1,2]");
        let error = stack.add_file(Kind::File, &invalid, true).unwrap_err();
        assert!(error.to_string().contains("parse config"));
    }

    #[test]
    fn merge_rejects_shape_conflicts() {
        let mut stack = Stack::new();
        stack.add(
            Source::new(Kind::User, "user.json"),
            object(json!({"agent": {"maxSteps": 1}})),
        );
        stack.add(
            Source::new(Kind::Project, "project.json"),
            object(json!({"agent": "disabled"})),
        );
        let error = stack.merge().unwrap_err();
        assert!(error.to_string().contains("mixes an object"), "{error}");
    }

    #[test]
    fn project_config_path_walks_up() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join(".zenforge").join("zenforge.json");
        write_layer(&config, "{}");
        let nested = root.path().join("a").join("b").join("c");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(project_config_path(&nested), Some(config));

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(project_config_path(empty.path()), None);
    }

    #[test]
    fn lists_replace_and_objects_deep_merge() {
        let mut stack = Stack::new();
        stack.add(
            Source::new(Kind::User, ""),
            object(json!({"checkpoint": {"tags": ["a", "b"]}})),
        );
        stack.add(
            Source::new(Kind::Project, ""),
            object(json!({"checkpoint": {"tags": ["c"], "enabled": true}})),
        );
        let merged = stack.merge().unwrap();
        assert_eq!(merged.document["checkpoint"]["tags"], json!(["c"]));
        assert_eq!(merged.document["checkpoint"]["enabled"], json!(true));
    }

    #[test]
    fn get_and_set_use_dotted_paths() {
        let mut document = Map::new();
        set(&mut document, "agent.prompt.variables", json!("x")).unwrap();
        assert_eq!(get(&document, "agent.prompt.variables"), Some(&json!("x")));
        assert_eq!(get(&document, "agent.missing.deep"), None);
        assert!(
            set(
                &mut object(json!({"agent": "scalar"})),
                "agent.mode",
                json!("react")
            )
            .is_err()
        );
        assert!(get(&document, "").is_none());
    }

    #[test]
    fn source_labels_name_profiles_and_paths() {
        assert_eq!(
            Source::profile(Kind::Profile, "user.json", "ci").label(),
            "profile \"ci\" (profile: user.json)"
        );
        assert_eq!(Source::new(Kind::User, "u.json").label(), "user (u.json)");
        assert_eq!(Source::new(Kind::Flags, "").label(), "flags");
    }
}
