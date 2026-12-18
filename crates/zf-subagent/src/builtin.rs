use crate::types::SubagentSpec;

/// Read-only tool names every built-in specialist may use.
const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_files",
    "find_files",
    "web_search",
    "web_fetch",
    "web_find",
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
    "web_find",
    "shell",
];

/// Safe default roster for custom team roles not covered by `builtin_specs`.
const CUSTOM_ROLE_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "web_search",
    "web_fetch",
    "web_find",
    "shell",
];

fn to_owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// Builds the built-in specialist roster: `helper`, `researcher`, `coder` and
/// `reviewer`.
///
/// Each spec narrows what its child run can call: `researcher` is read-only,
/// `coder` adds the workspace mutators and shell, `reviewer` is read-only and
/// `helper` sees everything the parent's base registry exposes.
pub fn builtin_specs() -> Vec<SubagentSpec> {
    let read_only = to_owned(READ_ONLY_TOOLS);
    let all = to_owned(ALL_TOOLS);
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

/// Resolves a team role name to a usable [`SubagentSpec`].
///
/// A name that matches one of [`builtin_specs`] (case-insensitive) keeps that
/// specialist's tool roster and appends the team guidance to its prompt. Any
/// other role gets a safe default read/analysis roster instead of an empty
/// tool list, so no team member is starved of tools. Recursion tools (`task`,
/// `team_run`) are never granted.
pub fn spec_for_role(role: &str) -> SubagentSpec {
    let trimmed = role.trim();
    let label = if trimmed.is_empty() { "role" } else { trimmed };
    let lowercase = label.to_ascii_lowercase();
    let mut spec = match builtin_specs()
        .into_iter()
        .find(|spec| spec.name == lowercase)
    {
        Some(spec) => spec,
        None => SubagentSpec {
            name: label.to_string(),
            system_prompt: String::new(),
            allowed_tools: to_owned(CUSTOM_ROLE_TOOLS),
        },
    };
    let team_guidance = format!(
        "You are the `{label}` member of a team. Complete your task and answer with a concise result."
    );
    if spec.system_prompt.is_empty() {
        spec.system_prompt = team_guidance;
    } else {
        spec.system_prompt.push_str("\n\n");
        spec.system_prompt.push_str(&team_guidance);
    }
    spec.name = label.to_string();
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_for_role_never_starves_a_team_member() {
        for role in [
            "researcher",
            "reviewer",
            "coder",
            "helper",
            "custom_analyst",
        ] {
            let spec = spec_for_role(role);
            assert_eq!(spec.name, role);
            assert!(
                !spec.allowed_tools.is_empty(),
                "`{role}` must receive tools"
            );
            for forbidden in ["task", "team_run"] {
                assert!(
                    !spec.allowed_tools.iter().any(|tool| tool == forbidden),
                    "`{role}` must not receive recursion tool `{forbidden}`: {:?}",
                    spec.allowed_tools
                );
            }
        }
    }

    #[test]
    fn builtin_roles_keep_their_specialist_tool_roster() {
        let builtin = |name: &str| {
            builtin_specs()
                .into_iter()
                .find(|spec| spec.name == name)
                .unwrap()
        };
        for role in ["researcher", "reviewer", "coder", "helper"] {
            let spec = spec_for_role(role);
            assert_eq!(
                spec.allowed_tools,
                builtin(role).allowed_tools,
                "`{role}` must keep its built-in roster"
            );
        }
        assert_eq!(
            spec_for_role("Coder").allowed_tools,
            builtin("coder").allowed_tools,
            "role matching is case-insensitive"
        );
        assert_eq!(spec_for_role("  coder ").name, "coder");
    }

    #[test]
    fn custom_role_gets_the_default_read_and_shell_roster() {
        let expected: Vec<String> = [
            "read_file",
            "list_dir",
            "web_search",
            "web_fetch",
            "web_find",
            "shell",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let spec = spec_for_role("architect");
        assert_eq!(spec.name, "architect");
        assert_eq!(spec.allowed_tools, expected);
        assert!(spec.system_prompt.contains("`architect`"));
    }
}
