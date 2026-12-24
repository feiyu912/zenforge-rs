//! Expansion entry point and opt-in inline shell.

use std::path::PathBuf;

use crate::command::Command;
use crate::error::{CommandError, Result};
use crate::include::expand_includes;
use crate::template::substitute_arguments;

/// Bounds how many inline shell expressions one body may run.
const MAX_BASH_RUNS: usize = 10;

/// Environment the expander needs. Authoring features are off by default so a
/// checked-in command file cannot become an execution primitive on its own.
#[derive(Debug, Clone)]
pub struct ExpandOptions {
    /// Permits inline shell in the body when the definition opted in.
    pub allow_bash: bool,
    /// Root `@path` includes resolve against.
    pub workspace: PathBuf,
    /// Byte budget for one include.
    pub max_include_bytes: usize,
}

impl Default for ExpandOptions {
    fn default() -> Self {
        Self {
            allow_bash: false,
            workspace: PathBuf::new(),
            max_include_bytes: crate::include::DEFAULT_MAX_INCLUDE_BYTES,
        }
    }
}

/// Turns a command plus its arguments into the task text.
pub fn expand(command: &Command, args: &str, opts: &ExpandOptions) -> Result<String> {
    let args = args.trim();
    let substituted = substitute_arguments(&command.body, args);
    let included = expand_includes(&substituted, opts)?;
    let rendered = if opts.allow_bash {
        expand_bash(&included, &command.name)?
    } else {
        included
    };
    let trimmed = rendered.trim();
    if trimmed.is_empty() {
        return Err(CommandError::EmptyExpansion {
            name: command.name.clone(),
        });
    }
    Ok(trimmed.to_string())
}

/// Replaces `` !`cmd` `` with the command's output. Without the opt-in the text
/// is left verbatim so the author sees it was not run.
fn expand_bash(body: &str, name: &str) -> Result<String> {
    if !body.contains("!`") {
        return Ok(body.to_string());
    }
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    let mut runs = 0usize;
    while let Some(index) = rest.find("!`") {
        out.push_str(&rest[..index]);
        let tail = &rest[index + 2..];
        let Some(end) = tail.find('`') else {
            return Err(CommandError::parse(
                name,
                "unterminated inline shell expression",
            ));
        };
        runs += 1;
        if runs > MAX_BASH_RUNS {
            return Err(CommandError::parse(
                name,
                format!("runs more than {MAX_BASH_RUNS} inline shell expressions"),
            ));
        }
        let expression = &tail[..end];
        let output = run_shell(expression)?;
        out.push_str(output.trim_end_matches('\n'));
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn run_shell(expression: &str) -> Result<String> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("powershell.exe");
        command
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg(expression);
        command
    };
    #[cfg(not(target_os = "windows"))]
    let mut command = {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(expression);
        command
    };
    let output = command.output().map_err(|err| CommandError::Bash {
        expression: expression.to_string(),
        msg: err.to_string(),
    })?;
    if !output.status.success() {
        return Err(CommandError::Bash {
            expression: expression.to_string(),
            msg: format!("exited with {}", output.status),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(body: &str) -> Command {
        Command {
            name: "demo".into(),
            body: body.into(),
            ..Command::default()
        }
    }

    #[test]
    fn bash_is_left_verbatim_unless_allowed() {
        let rendered = expand(
            &command("before !`echo hi` after"),
            "",
            &ExpandOptions::default(),
        )
        .expect("expand");
        assert_eq!(rendered, "before !`echo hi` after");
    }

    #[test]
    fn bash_runs_when_allowed() {
        let opts = ExpandOptions {
            allow_bash: true,
            ..ExpandOptions::default()
        };
        let rendered = expand(&command("before !`echo hi` after"), "", &opts).expect("expand");
        assert_eq!(rendered, "before hi after");
    }
}
