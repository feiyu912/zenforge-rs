//! Ordered, uniquely named prompt sections with strict `{{variable}}`
//! interpolation and a runtime-context snapshot.
//!
//! References are complete simple groups — `{{name}}` where the name
//! matches `^[a-z][a-z0-9_]*$`. An unknown or malformed reference fails the
//! assembly instead of rendering empty text. A lone `{{` with no later `}}`
//! is literal prose, and substituted values are never rescanned.

#![allow(non_upper_case_globals)]

use std::collections::BTreeMap;

/// Section order slots, so third-party sections can be allocated a stable
/// position relative to first-party guidance.
pub const OrderHarnessIdentity: i32 = -1000;
pub const OrderPersonaPrefix: i32 = 0;
pub const OrderPlanPolicy: i32 = 500;
pub const OrderDeploymentPolicy: i32 = 600;
pub const OrderRuntimeContext: i32 = 700;
pub const OrderProjectRules: i32 = 800;
/// Context injected by lifecycle hooks; sits with the project rules.
pub const OrderHookContext: i32 = 820;
/// The consolidated memory summary.
pub const OrderMemoryContext: i32 = 815;
pub const OrderSkillCatalog: i32 = 850;
pub const OrderFileReference: i32 = 900;
pub const OrderToolBase: i32 = 1000;
pub const OrderToolsSDK: i32 = 5000;
pub const OrderDeliverables: i32 = 9000;
pub const OrderStructuredOutput: i32 = 9900;
pub const OrderHarnessSource: i32 = 10000;
pub const OrderWebSurface: i32 = 10100;
pub const OrderPersonaSuffix: i32 = 10200;

pub const OrderContextSandboxPolicy: i32 = 110;
pub const OrderContextApprovalPolicy: i32 = 115;
pub const OrderContextDelegation: i32 = 120;

/// Begins the joined runtime-context snapshot.
pub const ContextSnapshotPrefix: &str =
    "Current runtime context. This snapshot supersedes earlier runtime-context snapshots.";

/// Failure modes of registration and interpolation.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptError(pub String);

type Result<T> = std::result::Result<T, PromptError>;

/// One contributed part of the system prompt. Sections are concatenated in
/// ascending order; equal orders fall back to name order. A complete
/// section becomes the sole section of the rendered prompt, and more than
/// one effective complete section is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    /// Positions the section; see the `Order*` constants.
    pub order: i32,
    /// The section body. When `interpolate` is set, `{{variable}}`
    /// references are resolved against the registry variables.
    pub text: String,
    pub interpolate: bool,
    /// Replaces every other section in the rendered prompt.
    pub complete: bool,
}

impl Section {
    pub fn new(name: impl Into<String>, order: i32, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            order,
            text: text.into(),
            interpolate: false,
            complete: false,
        }
    }

    pub fn interpolated(mut self) -> Self {
        self.interpolate = true;
        self
    }

    pub fn complete(mut self) -> Self {
        self.complete = true;
        self
    }
}

/// Dynamic runtime context: rendered separately from the system prompt and
/// re-injected as a durable snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub name: String,
    pub order: i32,
    pub text: String,
    pub interpolate: bool,
}

impl Context {
    pub fn new(name: impl Into<String>, order: i32, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            order,
            text: text.into(),
            interpolate: false,
        }
    }

    pub fn interpolated(mut self) -> Self {
        self.interpolate = true;
        self
    }
}

/// One assembled section with its text resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedSection {
    pub name: String,
    pub text: String,
}

/// Collects sections, contexts, and variables for one assembly. Duplicate
/// names are rejected at registration.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    sections: BTreeMap<String, Section>,
    contexts: BTreeMap<String, Context>,
    variables: BTreeMap<String, String>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one interpolation value. Empty values are legal and
    /// substitute as the empty string.
    pub fn variable(&mut self, name: &str, value: impl Into<String>) -> Result<()> {
        if !is_variable_name(name) {
            return Err(PromptError(format!(
                "prompt variable \"{name}\" must match ^[a-z][a-z0-9_]*$"
            )));
        }
        if self.variables.contains_key(name) {
            return Err(PromptError(format!(
                "prompt variable \"{name}\" is already registered"
            )));
        }
        self.variables.insert(name.to_string(), value.into());
        Ok(())
    }

    /// Registers a batch of interpolation values in sorted name order.
    pub fn variables(&mut self, values: impl IntoIterator<Item = (String, String)>) -> Result<()> {
        let mut values: Vec<(String, String)> = values.into_iter().collect();
        values.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, value) in values {
            self.variable(&name, value)?;
        }
        Ok(())
    }

    pub fn add_section(&mut self, section: Section) -> Result<()> {
        if section.name.is_empty() {
            return Err(PromptError("prompt section requires a name".into()));
        }
        if self.sections.contains_key(&section.name) {
            return Err(PromptError(format!(
                "prompt section \"{}\" is already registered",
                section.name
            )));
        }
        self.sections.insert(section.name.clone(), section);
        Ok(())
    }

    pub fn add_context(&mut self, context: Context) -> Result<()> {
        if context.name.is_empty() {
            return Err(PromptError("prompt context requires a name".into()));
        }
        if self.contexts.contains_key(&context.name) {
            return Err(PromptError(format!(
                "prompt context \"{}\" is already registered",
                context.name
            )));
        }
        self.contexts.insert(context.name.clone(), context);
        Ok(())
    }

    /// Renders the registered sections in order, dropping empty results. A
    /// complete section must be unique and suppresses the rest.
    pub fn sections(&self) -> Result<Vec<RenderedSection>> {
        let mut ordered: Vec<&Section> = self.sections.values().collect();
        ordered.sort_by(|left, right| {
            left.order
                .cmp(&right.order)
                .then_with(|| left.name.cmp(&right.name))
        });

        let mut complete: Option<&Section> = None;
        let mut out = Vec::with_capacity(ordered.len());
        for section in ordered {
            let text =
                self.render_text(&section.text, section.interpolate, "section", &section.name)?;
            if section.complete {
                if let Some(existing) = complete {
                    return Err(PromptError(format!(
                        "prompt has more than one complete section: \"{}\" and \"{}\"",
                        existing.name, section.name
                    )));
                }
                complete = Some(section);
                continue;
            }
            if text.is_empty() {
                continue;
            }
            out.push(RenderedSection {
                name: section.name.clone(),
                text,
            });
        }

        if let Some(complete) = complete {
            let text = self.render_text(
                &complete.text,
                complete.interpolate,
                "section",
                &complete.name,
            )?;
            if text.is_empty() {
                return Ok(Vec::new());
            }
            return Ok(vec![RenderedSection {
                name: complete.name.clone(),
                text,
            }]);
        }
        Ok(out)
    }

    /// Joins the rendered sections with blank lines. Returns an empty string
    /// when every section renders empty.
    pub fn render(&self) -> Result<String> {
        Ok(join_sections(&self.sections()?))
    }

    /// Renders the runtime context contributions in order, dropping empty
    /// results.
    pub fn context_sections(&self) -> Result<Vec<RenderedSection>> {
        let mut ordered: Vec<&Context> = self.contexts.values().collect();
        ordered.sort_by(|left, right| {
            left.order
                .cmp(&right.order)
                .then_with(|| left.name.cmp(&right.name))
        });
        let mut out = Vec::with_capacity(ordered.len());
        for context in ordered {
            let text =
                self.render_text(&context.text, context.interpolate, "context", &context.name)?;
            if text.is_empty() {
                continue;
            }
            out.push(RenderedSection {
                name: context.name.clone(),
                text,
            });
        }
        Ok(out)
    }

    /// Renders the runtime-context snapshot: the preamble followed by the
    /// joined contributions, or an empty string when none are active.
    pub fn render_context(&self) -> Result<String> {
        let body = join_sections(&self.context_sections()?);
        if body.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("{ContextSnapshotPrefix}\n\n{body}"))
    }

    fn render_text(
        &self,
        text: &str,
        should_interpolate: bool,
        kind: &str,
        name: &str,
    ) -> Result<String> {
        if !should_interpolate {
            return Ok(text.to_string());
        }
        interpolate(text, &self.variables, kind, name)
    }
}

/// Joins already-rendered sections.
pub fn join_sections(sections: &[RenderedSection]) -> String {
    let texts: Vec<&str> = sections
        .iter()
        .map(|section| section.text.as_str())
        .filter(|text| !text.is_empty())
        .collect();
    texts.join("\n\n")
}

/// Resolves strict `{{variable}}` references in one body. Malformed
/// references and unknown names fail.
pub fn interpolate(
    text: &str,
    variables: &BTreeMap<String, String>,
    kind: &str,
    name: &str,
) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    while let Some(offset) = text[last..].find("{{") {
        let open = last + offset;
        let Some(close_offset) = text[open + 2..].find("}}") else {
            // A lone "{{" with no later "}}" is literal prose.
            out.push_str(&text[last..open + 2]);
            last = open + 2;
            continue;
        };
        let close = open + 2 + close_offset;
        let group = &text[open + 2..close];
        if group.contains('{') || group.contains('}') {
            return Err(PromptError(format!(
                "malformed prompt variable reference at \"{}\" in {kind} \"{name}\" (references are complete simple {{{{name}}}} groups)",
                preview(&text[open..])
            )));
        }
        if !is_variable_name(group) {
            return Err(PromptError(format!(
                "malformed prompt variable reference \"{{{{{group}}}}}\" in {kind} \"{name}\" (variable names match ^[a-z][a-z0-9_]*$)"
            )));
        }
        let Some(value) = variables.get(group) else {
            return Err(PromptError(format!(
                "unknown prompt variable \"{{{{{group}}}}}\" in {kind} \"{name}\"; registered variables: {}",
                registered_names(variables)
            )));
        };
        out.push_str(&text[last..open]);
        out.push_str(value);
        last = close + 2;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

fn is_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn registered_names(variables: &BTreeMap<String, String>) -> String {
    if variables.is_empty() {
        return "(none)".into();
    }
    variables.keys().cloned().collect::<Vec<_>>().join(", ")
}

fn preview(text: &str) -> String {
    const LIMIT: usize = 16;
    let mut preview: String = text.chars().take(LIMIT).collect();
    if text.chars().count() > LIMIT {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn sections_render_in_order_with_name_tiebreak() {
        let mut registry = Registry::new();
        registry
            .variables(vec![
                ("workspace".into(), "/tmp/ws".into()),
                ("platform".into(), "darwin/arm64".into()),
            ])
            .unwrap();
        for section in [
            Section::new(
                "runtime:environment",
                OrderRuntimeContext,
                "<environment_context/>",
            ),
            Section::new(
                "deployment:persona-prefix",
                OrderPersonaPrefix,
                "You are a reviewer in {{workspace}} on {{platform}}.",
            )
            .interpolated(),
            Section::new(
                "deployment:instructions",
                OrderDeploymentPolicy,
                "Be concise.",
            ),
            Section::new("zeta", 999, "z"),
            Section::new("alpha", 999, "a"),
            Section::new("empty", 5, ""),
        ] {
            registry.add_section(section).unwrap();
        }

        let sections = registry.sections().unwrap();
        let names: Vec<&str> = sections
            .iter()
            .map(|section| section.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "deployment:persona-prefix",
                "deployment:instructions",
                "runtime:environment",
                "alpha",
                "zeta"
            ]
        );
        assert_eq!(
            sections[0].text,
            "You are a reviewer in /tmp/ws on darwin/arm64."
        );

        let joined = registry.render().unwrap();
        assert!(joined.contains("\n\n"));
        assert!(!joined.starts_with('\n'));
    }

    #[test]
    fn duplicate_and_conflicting_registrations_fail() {
        let mut registry = Registry::new();
        registry.add_section(Section::new("dup", 1, "x")).unwrap();
        assert!(registry.add_section(Section::new("dup", 2, "y")).is_err());
        registry.add_context(Context::new("dup", 1, "x")).unwrap();
        assert!(registry.add_context(Context::new("dup", 2, "y")).is_err());
        registry.variable("var", "1").unwrap();
        assert!(registry.variable("var", "2").is_err());
        assert!(registry.variable("Bad-Name", "1").is_err());
        assert!(registry.add_section(Section::new("", 1, "")).is_err());
    }

    #[test]
    fn complete_section_suppresses_everything_else() {
        let mut registry = Registry::new();
        for section in [
            Section::new("a", 1, "first"),
            Section::new("whole", 2, "complete").complete(),
            Section::new("z", 3, "last"),
        ] {
            registry.add_section(section).unwrap();
        }
        assert_eq!(registry.render().unwrap(), "complete");

        let mut conflict = Registry::new();
        conflict
            .add_section(Section::new("one", 1, "one").complete())
            .unwrap();
        conflict
            .add_section(Section::new("two", 2, "two").complete())
            .unwrap();
        assert!(conflict.render().is_err());
    }

    #[test]
    fn interpolation_grammar_is_strict() {
        let vars = variables(&[("name", "world"), ("empty", "")]);
        assert_eq!(
            interpolate("hello {{name}}!", &vars, "section", "s").unwrap(),
            "hello world!"
        );
        assert_eq!(
            interpolate("[{{empty}}]", &vars, "section", "s").unwrap(),
            "[]"
        );
        assert_eq!(
            interpolate("use {{ to open", &vars, "section", "s").unwrap(),
            "use {{ to open"
        );
        assert!(interpolate("{{a {b} }}", &vars, "section", "s").is_err());

        let error = interpolate("{{Name}}", &vars, "section", "s").unwrap_err();
        assert!(error.to_string().contains("malformed"), "{error}");

        let error = interpolate("{{missing}}", &vars, "section", "s").unwrap_err();
        assert!(error.to_string().contains("unknown prompt variable"));
        assert!(error.to_string().contains("empty, name"));

        // Substituted values are never rescanned.
        let replay = variables(&[("a", "{{b}}"), ("b", "boom")]);
        assert_eq!(
            interpolate("{{a}}", &replay, "section", "s").unwrap(),
            "{{b}}"
        );
    }

    #[test]
    fn runtime_context_snapshot_matches_the_preamble() {
        let mut registry = Registry::new();
        registry
            .add_context(Context::new(
                "policy",
                OrderContextSandboxPolicy,
                "confined",
            ))
            .unwrap();
        registry.add_context(Context::new("empty", 1, "")).unwrap();
        assert_eq!(
            registry.render_context().unwrap(),
            format!("{ContextSnapshotPrefix}\n\nconfined")
        );
        let sections = registry.context_sections().unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].name, "policy");
        assert_eq!(Registry::new().render_context().unwrap(), "");
    }

    #[test]
    fn non_interpolated_sections_keep_braces() {
        let mut registry = Registry::new();
        registry
            .add_section(Section::new("instructions", 1, "Run {{.Task}} now"))
            .unwrap();
        assert_eq!(registry.render().unwrap(), "Run {{.Task}} now");
    }
}
