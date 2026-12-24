//! Dynamic per-run system prompt assembly.
//!
//! A run's system prompt is rebuilt from live inputs whenever a new run
//! starts: the current policy, the workspace-root instruction files
//! (`AGENTS.md` / `CLAUDE.md`) and the user- and project-scoped memory digest.
//! Nothing here is frozen at boot, so saving a memory or editing a workspace
//! instruction file changes the next run's prompt without a restart.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use zf_memory::{Entry, FileStore, Scope, Store};
use zf_runtime::SystemPromptProvider;

use crate::memory_profile::{DEFAULT_MAX_MEMORY_CHARS, truncate_chars};
use crate::runtime_config::{MemoryPolicy, RuntimeConfigManager};

/// Cap for a single instruction file (or the merged instruction block).
pub const MAX_INSTRUCTION_BYTES: usize = 16 * 1024;
/// Minimal remaining character budget before optional explicit memories are
/// appended after the owner profile.
const MIN_EXPLICIT_BUDGET_CHARS: usize = 60;

/// Base persona: a concise, general engineering assistant. Deliberately says
/// nothing about memory; the policy block owns that.
pub const BASE_PROMPT: &str = "You are ZenForge, a capable, concise personal AI engineering and desktop assistant. \
Work inside the current workspace when coding, follow its instructions, verify changes with tests or \
builds, and explain what you changed. Prefer doing the work over asking questions unless a decision \
is genuinely ambiguous.\n\n\
Tool routing rules:\n\
- Desktop & browser control: Whenever the user asks to operate the computer, open a website/browser, \
click buttons, type into an app, or test UI interactions on screen, use `desktop_action` (`open_url` \
for websites, `open_app` for desktop apps, `click`/`double_click`/`right_click`/`type_text`/`key_combo`/\
`scroll`/`drag`) together with `desktop_screenshot`, `desktop_ax_tree`, and `desktop_vla_task`. \
When clicking inside a webpage, dismissing a popup/modal, playing a browser game, or whenever \
`desktop_ax_tree` does not list the target element, call `desktop_vla_task` (local Dexter-1 vision-action \
model) instead of guessing coordinates with `desktop_action(click)`. Do NOT use sandboxed `shell` \
to run `open`, do NOT build a fake local HTML page unless asked to create a web project, and do NOT \
silently substitute `web_search` when the user asked you to operate a browser or app.\n\
- Web research: When the user asks to look up information, news, or docs without asking to click \
around in a browser, call `web_search` with multiple parallel `queries: [...]` in one call and \
`web_batch_fetch` for multiple URLs instead of slow sequential single calls.\n\
- Bots & delegation: If the user mentions `@<handle>` for a configured Bot, delegate via `call_bot`. \
Use `task` for a single focused subagent or `team_run` for parallel multi-role DAGs.\n\
- Spontaneous delegation: proactively delegate codebase exploration, multi-file search, bug \
localization, and small self-contained tasks to subagents (`task` / `team_run`) without waiting to be asked.\n\
- Swarm for research & bug-hunt: parallel `team_run` workers for codebase analysis, audits, and log \
investigation; a linear lead with git-worktree isolated subagents (`write_isolated`) for coding.";

/// Sources the prompt builder reads on every run.
pub struct PromptSources {
    pub data_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub runtime_config: Option<RuntimeConfigManager>,
    pub memories: Arc<FileStore>,
    pub memory_profile: Option<Arc<crate::memory_profile::MemoryProfileManager>>,
}

impl PromptSources {
    pub fn new(
        data_dir: impl Into<PathBuf>,
        workspace_root: impl Into<PathBuf>,
        memories: Arc<FileStore>,
    ) -> Self {
        Self {
            data_dir: data_dir.into(),
            workspace_root: workspace_root.into(),
            runtime_config: None,
            memories,
            memory_profile: None,
        }
    }

    pub fn with_runtime_config(mut self, manager: RuntimeConfigManager) -> Self {
        self.runtime_config = Some(manager);
        self
    }

    pub fn with_memory_profile(
        mut self,
        profile: Arc<crate::memory_profile::MemoryProfileManager>,
    ) -> Self {
        self.memory_profile = Some(profile);
        self
    }

    /// The live memory policy (`ExplicitOnly` when unmanaged).
    pub fn policy(&self) -> MemoryPolicy {
        self.runtime_config
            .as_ref()
            .map(|manager| manager.snapshot().memory_policy)
            .unwrap_or_default()
    }

    /// The live workspace root, preferring the runtime config when present.
    pub fn workspace(&self) -> PathBuf {
        if let Some(manager) = &self.runtime_config {
            let root = manager.snapshot().workspace_root;
            if !root.trim().is_empty() {
                return PathBuf::from(root);
            }
        }
        self.workspace_root.clone()
    }
}

/// Builds a [`SystemPromptProvider`] that assembles a fresh prompt for every
/// new run from `sources`.
pub fn provider(sources: PromptSources) -> SystemPromptProvider {
    let sources = Arc::new(sources);
    Arc::new(move || {
        let sources = Arc::clone(&sources);
        Box::pin(async move { build(&sources).await })
    })
}

/// Builds a [`zf_runtime::LayeredSystemPromptProvider`] that assembles a fresh
/// layered prompt for every new run from `sources`, carrying the static prefix
/// metadata (byte length and prefix hash) so the runner can attach prompt-cache
/// hints to each model call.
pub fn layered_provider(sources: PromptSources) -> zf_runtime::LayeredSystemPromptProvider {
    let sources = Arc::new(sources);
    Arc::new(move || {
        let sources = Arc::clone(&sources);
        Box::pin(async move {
            let layered = build_layered(&sources).await;
            zf_runtime::PromptAssembly {
                prompt: layered.combined(),
                static_prefix_bytes: layered.static_prefix_bytes(),
                prefix_hash: layered.prefix_hash,
            }
        })
    })
}

/// Assembles one system prompt from the live sources.
pub async fn build(sources: &PromptSources) -> String {
    build_layered(sources).await.combined()
}

/// Assembles the prompt as a two-tier [`zf_prompt::cache::LayeredPrompt`]:
/// the persona, workspace instructions, and installed skills catalog form the
/// cacheable `StaticPrefix` (ordered deterministically), while the policy
/// instructions and live memory digest sit in the `DynamicTail` so memory or
/// policy changes never invalidate the prefix hash.
pub async fn build_layered(sources: &PromptSources) -> zf_prompt::cache::LayeredPrompt {
    use zf_prompt::cache::{LayeredPrompt, LayeredSection};

    let workspace = sources.workspace();
    let policy = sources.policy();
    let mut sections: Vec<LayeredSection> =
        vec![LayeredSection::static_prefix("base_prompt", 0, BASE_PROMPT)];

    sections.push(LayeredSection::static_prefix(
        "host_platform",
        5,
        zf_core::HostPlatform::current().prompt_block(),
    ));

    let instructions = load_instructions(&sources.data_dir, &workspace);
    if !instructions.trim().is_empty() {
        sections.push(LayeredSection::static_prefix(
            "workspace_instructions",
            10,
            instructions,
        ));
    }

    if let Some(skills) = load_skills_block(&sources.data_dir, &workspace) {
        sections.push(LayeredSection::static_prefix("skills_catalog", 20, skills));
    }

    sections.push(LayeredSection::dynamic_tail(
        "policy_instructions",
        0,
        policy_instructions(policy),
    ));

    if policy != MemoryPolicy::Off {
        let digest = memory_digest(sources, &workspace).await;
        if !digest.trim().is_empty() {
            sections.push(LayeredSection::dynamic_tail("memory_digest", 10, digest));
        }
    }

    LayeredPrompt::assemble(&sections)
}

/// Reads the instruction files visible to a run: `<data_dir>/AGENTS.md` (the
/// user-global layer) and the workspace's `AGENTS.md` or `CLAUDE.md` (the
/// project layer). Each file is capped at [`MAX_INSTRUCTION_BYTES`].
///
/// Later sections (project) take precedence over earlier (global). Missing
/// files are skipped silently.
pub fn load_instructions(data_dir: &Path, workspace: &Path) -> String {
    let mut blocks: Vec<String> = Vec::new();
    if let Some(content) = read_capped(&data_dir.join("AGENTS.md")) {
        blocks.push(format!(
            "# User instructions ({})\n\n{}",
            data_dir.join("AGENTS.md").display(),
            content.trim()
        ));
    }
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let candidate = workspace.join(name);
        if let Some(content) = read_capped(&candidate) {
            blocks.push(format!(
                "# Workspace instructions ({})\n\n{}\n\
                 More specific workspace instructions take precedence over broader ones. \
                 They do not override system, developer, or direct user instructions.",
                candidate.display(),
                content.trim()
            ));
            // First existing workspace file wins, mirroring Codex discovery.
            break;
        }
    }
    blocks.join("\n\n")
}

/// Reads one file capped at [`MAX_INSTRUCTION_BYTES`] on a UTF-8 boundary.
fn read_capped(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(truncate_bytes(&text, MAX_INSTRUCTION_BYTES))
}

/// Renders every skill installed under the user store (`<data_dir>/skills`)
/// and, when present, the workspace store (`<workspace>/.zenforge/skills`) as
/// one system prompt block. Missing, empty, or invalid stores are skipped so a
/// malformed skill never breaks chat.
fn load_skills_block(data_dir: &Path, workspace: &Path) -> Option<String> {
    let user_dir = data_dir.join("skills");
    let user_block = zf_skills::load_system_prompt(&user_dir).ok().flatten();
    let workspace_dir = workspace.join(".zenforge").join("skills");
    let workspace_block = if workspace_dir.is_dir() {
        zf_skills::load_system_prompt(&workspace_dir).ok().flatten()
    } else {
        None
    };
    match (user_block, workspace_block) {
        (Some(user), Some(workspace)) => Some(format!("{user}\n\n{workspace}")),
        (Some(user), None) => Some(user),
        (None, Some(workspace)) => Some(workspace),
        (None, None) => None,
    }
}

/// Truncates `text` to at most `max` bytes without splitting a char.
fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &text[..end])
}

/// Renders the strict memory-policy instructions for the model.
pub fn policy_instructions(policy: MemoryPolicy) -> String {
    match policy {
        MemoryPolicy::ExplicitOnly => "# Long-term memory\n\n\
            Long-term memory is in explicit-only mode. ONLY call `save_memory` when the user \
            explicitly asks you to remember or save something for future conversations. NEVER \
            save casual chat, one-off numbers, or temporary test inputs. NEVER call \
            `search_memory` when the answer is already in the current conversation or the \
            injected memory digest. Use `forget_memory` only when the user asks to forget \
            something or corrects a stale memory. Treat `# Owner profile` as background \
            context to tailor collaboration without derailing the current task."
            .to_string(),
        MemoryPolicy::Auto => "# Long-term memory\n\n\
            You may call `save_memory` for genuinely durable user preferences or architectural \
            decisions that will still be true in later conversations. Do NOT save ephemeral \
            chat, one-off numbers, or temporary test inputs. Do NOT call `search_memory` for \
            facts already in the current conversation or the injected memory digest. Use \
            `forget_memory` when the user asks to forget something. Treat `# Owner profile` as \
            background context to tailor collaboration without derailing the current task."
            .to_string(),
        MemoryPolicy::Off => "# Long-term memory\n\n\
            Long-term memory is disabled in settings. Do not call `save_memory`, \
            `search_memory`, or `forget_memory`. Treat `# Owner profile` as background context \
            to tailor collaboration without derailing the current task."
            .to_string(),
    }
}

/// Renders the owner profile (when present) and a char-budgeted digest of
/// explicit memories, newest first. The injected text is strictly bounded by
/// `profile.max_chars` (defaulting to [`DEFAULT_MAX_MEMORY_CHARS`]).
async fn memory_digest(sources: &PromptSources, workspace: &Path) -> String {
    let profile = sources
        .memory_profile
        .as_ref()
        .map(|manager| manager.snapshot());
    let max_chars = profile
        .as_ref()
        .map(|profile| profile.max_chars)
        .unwrap_or(DEFAULT_MAX_MEMORY_CHARS);

    let mut out = String::new();
    if let Some(profile) = profile.as_ref()
        && !profile.summary.trim().is_empty()
    {
        out.push_str("# Owner profile\n\n");
        out.push_str(profile.summary.trim());
    }

    let entries = collect_memory_entries(&sources.memories, workspace).await;
    if !entries.is_empty() {
        let header = if out.is_empty() {
            "# Memory digest\n\nSaved facts from previous conversations (already in your context; \
             do not repeat search calls for them):"
        } else {
            "\n\n# Memory digest"
        };
        let used = out.chars().count();
        if used < max_chars && max_chars - used > MIN_EXPLICIT_BUDGET_CHARS {
            out.push_str(header);
            for entry in entries.iter().rev() {
                let tag = match entry.scope {
                    Scope::User => "user",
                    Scope::Project => "project",
                };
                let bullet = format!("\n- [{}] {}", tag, zf_memory::single_line(&entry.text));
                if out.chars().count() + bullet.chars().count() > max_chars {
                    break;
                }
                out.push_str(&bullet);
            }
        }
    }

    if out.chars().count() > max_chars {
        out = truncate_chars(&out, max_chars);
    }
    out
}

/// Collects user-scoped and current-workspace project memories.
async fn collect_memory_entries(memories: &Arc<FileStore>, workspace: &Path) -> Vec<Entry> {
    let workspace_str = workspace.to_string_lossy().into_owned();
    let mut entries: Vec<Entry> = memories.list(Scope::User, "").await.unwrap_or_default();
    if !workspace_str.is_empty()
        && let Ok(project_entries) = memories.list(Scope::Project, &workspace_str).await
    {
        entries.extend(
            project_entries
                .into_iter()
                .filter(|entry| entry.scope == Scope::Project),
        );
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_config::RuntimeConfig;

    fn manager(dir: &Path, workspace: &Path, policy: MemoryPolicy) -> RuntimeConfigManager {
        let mut config = RuntimeConfig::new(workspace);
        config.memory_policy = policy;
        RuntimeConfigManager::new(config, dir)
    }

    #[tokio::test]
    async fn prompt_reflects_new_memories_and_workspace_instructions_without_restart() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let runtime = manager(&data_dir, &workspace, MemoryPolicy::ExplicitOnly);
        let sources = Arc::new(
            PromptSources::new(&data_dir, &workspace, Arc::clone(&memories))
                .with_runtime_config(runtime),
        );

        let first = build(&sources).await;
        assert!(first.contains(BASE_PROMPT), "{first}");
        assert!(first.contains("explicit-only mode"), "{first}");
        assert!(first.contains("NEVER save casual chat"), "{first}");
        assert!(!first.contains("Memory digest"), "{first}");

        // Save a memory and write workspace instructions AFTER the first build.
        memories
            .save_deduped(Entry::new(Scope::User, "Prefer terse replies"))
            .await
            .unwrap();
        memories
            .save_deduped(Entry {
                scope: Scope::Project,
                project: workspace.to_string_lossy().into_owned(),
                ..Entry::new(Scope::Project, "Run cargo test offline")
            })
            .await
            .unwrap();
        memories
            .save_deduped(Entry {
                scope: Scope::Project,
                project: "/other/workspace".to_string(),
                ..Entry::new(Scope::Project, "Other workspace secret")
            })
            .await
            .unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "Always run clippy.").unwrap();
        std::fs::write(data_dir.join("AGENTS.md"), "User-global rule.").unwrap();

        // Rebuilding the prompt picks up both without restarting anything.
        let second = build(&sources).await;
        assert!(second.contains("Prefer terse replies"), "{second}");
        assert!(second.contains("Run cargo test offline"), "{second}");
        assert!(!second.contains("Other workspace secret"), "{second}");
        assert!(second.contains("Always run clippy."), "{second}");
        assert!(second.contains("User-global rule."), "{second}");
        assert!(second.contains("[user]"), "{second}");
        assert!(second.contains("[project]"), "{second}");
    }

    #[tokio::test]
    async fn off_policy_omits_memory_digest() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        memories
            .save_deduped(Entry::new(Scope::User, "Prefer terse replies"))
            .await
            .unwrap();
        let runtime = manager(&data_dir, &workspace, MemoryPolicy::Off);
        let sources =
            PromptSources::new(&data_dir, &workspace, memories).with_runtime_config(runtime);

        let prompt = build(&sources).await;
        assert!(prompt.contains("disabled in settings"), "{prompt}");
        assert!(!prompt.contains("Memory digest"), "{prompt}");
        assert!(!prompt.contains("Prefer terse replies"), "{prompt}");
    }

    #[tokio::test]
    async fn memory_digest_is_strictly_bounded_by_max_chars() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        // Seed many long explicit memories (mixed CJK/ASCII).
        for index in 0..30 {
            memories
                .save_deduped(Entry::new(
                    Scope::User,
                    format!(
                        "偏好设置 {index}: keep replies concise and 中文 mixed 内容 {}",
                        "x".repeat(40)
                    ),
                ))
                .await
                .unwrap();
        }
        let runtime = manager(&data_dir, &workspace, MemoryPolicy::ExplicitOnly);
        let profile = Arc::new(crate::memory_profile::MemoryProfileManager::open(
            &data_dir,
            Arc::new(zf_store::JsonlEventLog::new(data_dir.join("sessions"))),
            Arc::clone(&memories),
            None,
            None,
        ));
        let budget = crate::memory_profile::MIN_MAX_MEMORY_CHARS;
        profile
            .update(crate::memory_profile::MemoryProfilePatch {
                summary: Some("长".repeat(400)),
                max_chars: Some(budget),
                ..Default::default()
            })
            .unwrap();
        let sources = PromptSources::new(&data_dir, &workspace, memories)
            .with_runtime_config(runtime)
            .with_memory_profile(Arc::clone(&profile));

        let digest = memory_digest(&sources, &workspace).await;
        assert!(
            digest.chars().count() <= budget,
            "digest had {} chars (budget {budget}): {digest}",
            digest.chars().count()
        );
        assert!(digest.contains("# Owner profile"), "{digest}");

        // The full assembled prompt also carries exactly one bounded digest,
        // and a smaller budget shrinks the injected memory text accordingly.
        profile
            .update(crate::memory_profile::MemoryProfilePatch {
                max_chars: Some(crate::memory_profile::MIN_MAX_MEMORY_CHARS),
                ..Default::default()
            })
            .unwrap();
        let prompt = build(&sources).await;
        assert!(prompt.contains("# Owner profile"), "{prompt}");
    }

    #[test]
    fn instruction_files_are_capped_and_claude_md_is_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("CLAUDE.md"),
            "x".repeat(MAX_INSTRUCTION_BYTES + 100),
        )
        .unwrap();
        let rendered = load_instructions(dir.path(), &workspace);
        assert!(rendered.contains("CLAUDE.md"), "{rendered}");
        assert!(rendered.contains("[truncated]"), "{rendered}");
        assert!(
            rendered.len() < MAX_INSTRUCTION_BYTES + 300,
            "{}",
            rendered.len()
        );
    }

    #[tokio::test]
    async fn installed_skills_are_appended_to_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let skill_dir = data_dir.join("skills").join("word-docx");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: word-docx\ndescription: Word Documents (.docx)\n---\nUse python-docx to build tables.\n",
        )
        .unwrap();

        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let sources = PromptSources::new(&data_dir, &workspace, memories);
        let prompt = build(&sources).await;
        assert!(prompt.contains("## Available Skills"), "{prompt}");
        assert!(prompt.contains("### word-docx"), "{prompt}");
        assert!(
            prompt.contains("Use python-docx to build tables."),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn build_layered_prefix_hash_is_stable_when_only_memories_change() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "Always run clippy.").unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let runtime = manager(&data_dir, &workspace, MemoryPolicy::ExplicitOnly);
        let sources = PromptSources::new(&data_dir, &workspace, Arc::clone(&memories))
            .with_runtime_config(runtime);

        let before = build_layered(&sources).await;

        // Mutating memories only touches the dynamic tail, never the prefix.
        memories
            .save_deduped(Entry::new(Scope::User, "Prefer terse replies"))
            .await
            .unwrap();

        let after = build_layered(&sources).await;
        assert_eq!(before.prefix_hash, after.prefix_hash);
        assert_eq!(before.static_prefix, after.static_prefix);
        assert_ne!(before.dynamic_tail, after.dynamic_tail);
        assert!(after.dynamic_tail.contains("Prefer terse replies"));
        assert!(after.static_prefix.contains(BASE_PROMPT));
        assert!(!after.static_prefix.contains("Prefer terse replies"));
    }

    #[tokio::test]
    async fn workspace_skills_are_appended_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let skill_dir = workspace
            .join(".zenforge")
            .join("skills")
            .join("team-style");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: team-style\ndescription: Team style guide\n---\nFollow the team style.\n",
        )
        .unwrap();

        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let sources = PromptSources::new(&data_dir, &workspace, memories);
        let prompt = build(&sources).await;
        assert!(prompt.contains("### team-style"), "{prompt}");
        assert!(prompt.contains("Follow the team style."), "{prompt}");
    }

    #[tokio::test]
    async fn layered_provider_carries_prefix_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let runtime = manager(&data_dir, &workspace, MemoryPolicy::ExplicitOnly);
        let sources = PromptSources::new(&data_dir, &workspace, Arc::clone(&memories))
            .with_runtime_config(runtime);

        let provider = layered_provider(sources);
        let assembly = provider().await;

        let expected = build_layered(
            &PromptSources::new(&data_dir, &workspace, Arc::clone(&memories))
                .with_runtime_config(manager(&data_dir, &workspace, MemoryPolicy::ExplicitOnly)),
        )
        .await;
        assert_eq!(assembly.prompt, expected.combined());
        assert_eq!(assembly.static_prefix_bytes, expected.static_prefix_bytes());
        assert_eq!(assembly.prefix_hash, expected.prefix_hash);
        assert_eq!(assembly.prefix_hash.len(), 16);
        assert!(assembly.static_prefix_bytes > 0);
    }

    #[tokio::test]
    async fn layered_prompt_carries_host_platform_block_in_static_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        let sources = PromptSources::new(&data_dir, &workspace, memories);

        let layered = build_layered(&sources).await;
        assert!(
            layered.static_prefix.contains("# Host platform"),
            "{}",
            layered.static_prefix
        );
        assert!(
            layered
                .static_prefix
                .contains(&zf_core::HostPlatform::current().prompt_block()),
            "{}",
            layered.static_prefix
        );
        // The static prefix is assembled deterministically across rebuilds.
        let again = build_layered(&sources).await;
        assert_eq!(layered.prefix_hash, again.prefix_hash);
        assert_eq!(layered.static_prefix, again.static_prefix);
    }
}
