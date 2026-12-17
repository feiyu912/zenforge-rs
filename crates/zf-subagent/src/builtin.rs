use crate::types::SubagentSpec;

/// Read-only tool names every built-in specialist may use.
const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_files",
    "find_files",
    "web_search",
    "web_fetch",
];

/// Every tool name the built-in specs may reach. Anything else is ignored by
/// [`filter_tools`], so unknown hosts simply see a narrower roster.
const ALL_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "apply_patch",
    "list_dir",
    "grep_files",
    "find_files",
    "web_search",
    "web_fetch",
    "shell",
];

/// Builds the built-in specialist roster: `helper`, `researcher`, `coder` and
/// `reviewer`.
///
/// Each spec narrows what its child run can call: `researcher` is read-only,
/// `coder` adds the workspace mutators and shell, `reviewer` is read-only and
/// `helper` sees everything the parent's base registry exposes.
pub fn builtin_specs() -> Vec<SubagentSpec> {
    let read_only: Vec<String> = READ_ONLY_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    let all: Vec<String> = ALL_TOOLS.iter().map(|name| (*name).to_string()).collect();
    vec![
        SubagentSpec {
            name: "helper".to_string(),
            system_prompt: "You are a general-purpose helper subagent. Complete the assigned \
task with the tools you are given and answer with a concise result."
                .to_string(),
            allowed_tools: all.clone(),
        },
        SubagentSpec {
            name: "researcher".to_string(),
            system_prompt: "You are a read-only research subagent. Inspect the codebase and web \
sources to answer the question. Do not modify files. Report concrete findings with file paths \
and line references, plus anything you could not confirm."
                .to_string(),
            allowed_tools: read_only.clone(),
        },
        SubagentSpec {
            name: "coder".to_string(),
            system_prompt: "You are a focused implementation subagent. Make the smallest correct \
change, run the relevant tests or checks, and report the files changed and the verification \
results."
                .to_string(),
            allowed_tools: all.clone(),
        },
        SubagentSpec {
            name: "reviewer".to_string(),
            system_prompt: "You are an independent code reviewer. Look for correctness bugs, \
security issues, regressions and unhandled edge cases in the requested scope. Do not modify \
files. List findings by severity with file paths and line references."
                .to_string(),
            allowed_tools: read_only,
        },
    ]
}
