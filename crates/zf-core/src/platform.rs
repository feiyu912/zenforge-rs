//! Host platform abstraction.
//!
//! One place that describes the machine a run is executing on: operating
//! system, architecture, shell convention, path separator, hotkey modifier and
//! the small platform prompt block. Everything that needs to know "am I on
//! Windows?" or "should this shortcut say cmd or ctrl?" asks here instead of
//! scattering `cfg!` checks across tools, shell, computer-use and prompt code.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Supported host operating-system families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsKind {
    MacOs,
    Windows,
    Linux,
}

/// Shell convention for the host OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellKind {
    Zsh,
    PowerShell,
    Bash,
}

/// Owned mirror used only to deserialize [`HostPlatform`]: the live struct
/// stores `primary_modifier` as `&'static str`, which cannot borrow from
/// arbitrary input.
#[derive(Deserialize)]
struct HostPlatformRepr {
    os: OsKind,
    arch: String,
    shell: ShellKind,
    path_separator: char,
    primary_modifier: String,
}

impl<'de> Deserialize<'de> for HostPlatform {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let repr = HostPlatformRepr::deserialize(deserializer)?;
        let primary_modifier: &'static str = match repr.primary_modifier.as_str() {
            "cmd" => "cmd",
            "ctrl" => "ctrl",
            _ => "ctrl",
        };
        Ok(Self {
            os: repr.os,
            arch: repr.arch,
            shell: repr.shell,
            path_separator: repr.path_separator,
            primary_modifier,
        })
    }
}

/// Static description of a host platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostPlatform {
    pub os: OsKind,
    pub arch: String,
    pub shell: ShellKind,
    pub path_separator: char,
    pub primary_modifier: &'static str,
}

impl HostPlatform {
    /// The platform this binary is currently running on.
    pub fn current() -> Self {
        let os = if cfg!(target_os = "macos") {
            OsKind::MacOs
        } else if cfg!(target_os = "windows") {
            OsKind::Windows
        } else {
            OsKind::Linux
        };
        Self::for_os(os, std::env::consts::ARCH)
    }

    /// Describes an arbitrary OS/architecture pair, so Windows, macOS and Linux
    /// behavior is unit-testable on any host.
    pub fn for_os(os: OsKind, arch: impl Into<String>) -> Self {
        let arch = arch.into();
        let (shell, path_separator, primary_modifier) = match os {
            OsKind::MacOs => (ShellKind::Zsh, '/', "cmd"),
            OsKind::Windows => (ShellKind::PowerShell, '\\', "ctrl"),
            OsKind::Linux => (ShellKind::Bash, '/', "ctrl"),
        };
        Self {
            os,
            arch,
            shell,
            path_separator,
            primary_modifier,
        }
    }

    /// Executable and flag pair used to run a shell command on this host.
    pub fn shell_command(&self) -> (&'static str, &'static str) {
        match (self.os, self.shell) {
            (OsKind::Windows, _) | (_, ShellKind::PowerShell) => ("powershell.exe", "-NoProfile"),
            (OsKind::MacOs, _) | (_, ShellKind::Zsh) => ("zsh", "-lc"),
            _ => ("bash", "-lc"),
        }
    }

    /// Normalizes a platform-agnostic `"primary+c"` hotkey into this host's
    /// modifier. On Windows/Linux an accidentally emitted macOS modifier
    /// (`cmd` / `command` / `super` / `meta`) is also translated to `ctrl` so
    /// macOS muscle-memory never silently fails; macOS keeps its own language.
    pub fn normalize_hotkey(&self, combo: &str) -> String {
        let trimmed = combo.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let parts: Vec<String> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        if parts.is_empty() {
            return String::new();
        }

        let last_index = parts.len() - 1;
        let has_shortcut_key = matches!(
            parts[last_index].as_str(),
            "c" | "v"
                | "x"
                | "a"
                | "z"
                | "s"
                | "w"
                | "t"
                | "l"
                | "f"
                | "r"
                | "n"
                | "i"
                | "o"
                | "p"
                | "b"
                | "k"
                | "g"
                | "h"
                | "j"
                | "m"
                | "q"
                | "d"
                | "e"
                | "u"
                | "y"
                | "tab"
        );
        let mut out: Vec<String> = Vec::with_capacity(parts.len());
        for (index, token) in parts.iter().enumerate() {
            let is_tail = index == last_index;
            let mapped = if token == "primary" {
                self.primary_modifier.to_string()
            } else if self.os != OsKind::MacOs
                && !is_tail
                && has_shortcut_key
                && matches!(token.as_str(), "cmd" | "command" | "super" | "meta")
            {
                "ctrl".to_string()
            } else {
                token.clone()
            };
            if !out.contains(&mapped) {
                out.push(mapped);
            }
        }
        out.join("+")
    }

    /// Renders a deterministic, static `# Host platform` prompt section. Kept
    /// free of timestamps or run-specific data so it never perturbs prompt
    /// caching.
    pub fn prompt_block(&self) -> String {
        let arch = &self.arch;
        match self.os {
            OsKind::Windows => format!(
                "# Host platform\n\
                 - OS: Windows ({arch})\n\
                 - Shell: PowerShell (use PowerShell cmdlets like Get-ChildItem, Select-String, \
                 Get-Content, Remove-Item; do NOT use Unix-only ls -la/grep/rm -rf unless Git Bash \
                 is requested)\n\
                 - Hotkeys: use ctrl+<key> (not cmd+<key>)\n\
                 - Apps: launch Windows apps via open_app (e.g. notepad, msedge, explorer)"
            ),
            OsKind::MacOs => format!(
                "# Host platform\n\
                 - OS: macOS ({arch})\n\
                 - Shell: zsh\n\
                 - Hotkeys: use cmd+<key>\n\
                 - Apps: launch macOS apps via open_app (e.g. Safari, Finder, Notes)"
            ),
            OsKind::Linux => format!(
                "# Host platform\n\
                 - OS: Linux ({arch})\n\
                 - Shell: bash\n\
                 - Hotkeys: use ctrl+<key>"
            ),
        }
    }
}

/// The current user's home directory, resolved with Windows in mind.
///
/// Checks, in order:
/// 1. `HOME` (macOS/Linux standard),
/// 2. `USERPROFILE` (Windows standard, e.g. `C:\Users\<name>`),
/// 3. `HOMEDRIVE` + `HOMEPATH` (Windows fallback, e.g. `C:` + `\Users\<name>`).
///
/// Blank values are treated as unset.
pub fn user_home_dir() -> Option<PathBuf> {
    user_home_dir_from(|key| std::env::var_os(key))
}

/// Testable core of [`user_home_dir`]: resolves a home directory from an
/// arbitrary environment lookup, so the fallback chain can be exercised in
/// unit tests without mutating process-wide environment variables.
fn user_home_dir_from<F>(lookup: F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<std::ffi::OsString>,
{
    let non_empty = |value: Option<std::ffi::OsString>| value.filter(|raw| !raw.is_empty());
    if let Some(home) = non_empty(lookup("HOME")) {
        return Some(PathBuf::from(home));
    }
    if let Some(home) = non_empty(lookup("USERPROFILE")) {
        return Some(PathBuf::from(home));
    }
    if let Some(mut drive) = non_empty(lookup("HOMEDRIVE"))
        && let Some(path) = non_empty(lookup("HOMEPATH"))
    {
        drive.push(path);
        return Some(PathBuf::from(drive));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_descriptor() {
        let platform = HostPlatform::for_os(OsKind::MacOs, "aarch64");
        assert_eq!(platform.os, OsKind::MacOs);
        assert_eq!(platform.shell, ShellKind::Zsh);
        assert_eq!(platform.path_separator, '/');
        assert_eq!(platform.primary_modifier, "cmd");
        assert_eq!(platform.shell_command(), ("zsh", "-lc"));
    }

    #[test]
    fn windows_descriptor() {
        let platform = HostPlatform::for_os(OsKind::Windows, "x86_64");
        assert_eq!(platform.os, OsKind::Windows);
        assert_eq!(platform.shell, ShellKind::PowerShell);
        assert_eq!(platform.path_separator, '\\');
        assert_eq!(platform.primary_modifier, "ctrl");
        assert_eq!(platform.shell_command(), ("powershell.exe", "-NoProfile"));
    }

    #[test]
    fn linux_descriptor() {
        let platform = HostPlatform::for_os(OsKind::Linux, "x86_64");
        assert_eq!(platform.os, OsKind::Linux);
        assert_eq!(platform.shell, ShellKind::Bash);
        assert_eq!(platform.path_separator, '/');
        assert_eq!(platform.primary_modifier, "ctrl");
        assert_eq!(platform.shell_command(), ("bash", "-lc"));
    }

    #[test]
    fn current_matches_build_target() {
        let platform = HostPlatform::current();
        if cfg!(target_os = "macos") {
            assert_eq!(platform.os, OsKind::MacOs);
        } else if cfg!(target_os = "windows") {
            assert_eq!(platform.os, OsKind::Windows);
        } else {
            assert_eq!(platform.os, OsKind::Linux);
        }
        assert!(!platform.arch.is_empty());
    }

    #[test]
    fn normalize_hotkey_translates_primary_token() {
        let mac = HostPlatform::for_os(OsKind::MacOs, "aarch64");
        let win = HostPlatform::for_os(OsKind::Windows, "x86_64");
        let linux = HostPlatform::for_os(OsKind::Linux, "x86_64");

        assert_eq!(mac.normalize_hotkey("primary+c"), "cmd+c");
        assert_eq!(win.normalize_hotkey("primary+c"), "ctrl+c");
        assert_eq!(linux.normalize_hotkey("primary+c"), "ctrl+c");
        assert_eq!(mac.normalize_hotkey("Primary+Shift+C"), "cmd+shift+c");
    }

    #[test]
    fn normalize_hotkey_rewrites_macos_modifiers_on_windows_and_linux() {
        let win = HostPlatform::for_os(OsKind::Windows, "x86_64");
        let linux = HostPlatform::for_os(OsKind::Linux, "x86_64");
        for (combo, expected) in [
            ("cmd+c", "ctrl+c"),
            ("command+v", "ctrl+v"),
            ("super+t", "ctrl+t"),
            ("meta+w", "ctrl+w"),
            ("cmd+shift+z", "ctrl+shift+z"),
        ] {
            assert_eq!(win.normalize_hotkey(combo), expected);
            assert_eq!(linux.normalize_hotkey(combo), expected);
        }
        // macOS keeps its own shortcut language.
        let mac = HostPlatform::for_os(OsKind::MacOs, "aarch64");
        assert_eq!(mac.normalize_hotkey("cmd+c"), "cmd+c");
        // Deduplicated when both forms are present.
        assert_eq!(win.normalize_hotkey("ctrl+c"), "ctrl+c");
        assert_eq!(win.normalize_hotkey("cmd+ctrl+c"), "ctrl+c");
        // Unrelated keys are left alone.
        assert_eq!(win.normalize_hotkey("cmd+space"), "cmd+space");
        assert_eq!(win.normalize_hotkey(""), "");
    }

    #[test]
    fn prompt_block_is_static_and_platform_specific() {
        let mac = HostPlatform::for_os(OsKind::MacOs, "aarch64");
        let mac_block = mac.prompt_block();
        assert!(mac_block.starts_with("# Host platform"), "{mac_block}");
        assert!(mac_block.contains("OS: macOS (aarch64)"), "{mac_block}");
        assert!(mac_block.contains("Shell: zsh"), "{mac_block}");
        assert!(mac_block.contains("use cmd+<key>"), "{mac_block}");
        assert!(mac_block.contains("Safari"), "{mac_block}");
        assert_eq!(mac.prompt_block(), mac.prompt_block());

        let win = HostPlatform::for_os(OsKind::Windows, "x86_64");
        let win_block = win.prompt_block();
        assert!(win_block.starts_with("# Host platform"), "{win_block}");
        assert!(win_block.contains("OS: Windows (x86_64)"), "{win_block}");
        assert!(win_block.contains("Shell: PowerShell"), "{win_block}");
        assert!(win_block.contains("Get-ChildItem"), "{win_block}");
        assert!(win_block.contains("use ctrl+<key>"), "{win_block}");
        assert!(win_block.contains("notepad"), "{win_block}");

        let linux = HostPlatform::for_os(OsKind::Linux, "aarch64");
        let linux_block = linux.prompt_block();
        assert!(linux_block.starts_with("# Host platform"), "{linux_block}");
        assert!(linux_block.contains("OS: Linux (aarch64)"), "{linux_block}");
        assert!(linux_block.contains("Shell: bash"), "{linux_block}");
        assert!(linux_block.contains("use ctrl+<key>"), "{linux_block}");
    }

    #[test]
    fn platform_roundtrips_through_serde() {
        let platform = HostPlatform::for_os(OsKind::Windows, "x86_64");
        let json = serde_json::to_string(&platform).unwrap();
        assert!(json.contains("\"windows\""), "{json}");
        let parsed: HostPlatform = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, platform);
    }

    #[test]
    fn user_home_dir_prefers_home_then_userprofile_then_drive_homepath() {
        use std::collections::HashMap;
        use std::ffi::OsString;

        let resolve = |pairs: &[(&str, &str)]| {
            let env: HashMap<&str, OsString> = pairs
                .iter()
                .map(|(key, value)| (*key, OsString::from(value)))
                .collect();
            user_home_dir_from(|key| env.get(key).cloned())
        };

        // `HOME` wins when set (macOS/Linux).
        assert_eq!(
            resolve(&[
                ("HOME", "/Users/ada"),
                ("USERPROFILE", r"C:\Users\ada"),
                ("HOMEDRIVE", "C:"),
                ("HOMEPATH", r"\Users\ada"),
            ]),
            Some(PathBuf::from("/Users/ada"))
        );

        // `USERPROFILE` is the Windows standard and wins over drive+path.
        assert_eq!(
            resolve(&[
                ("USERPROFILE", r"C:\Users\ada"),
                ("HOMEDRIVE", "D:"),
                ("HOMEPATH", r"\Users\override"),
            ]),
            Some(PathBuf::from(r"C:\Users\ada"))
        );

        // `HOMEDRIVE` + `HOMEPATH` is the last resort.
        assert_eq!(
            resolve(&[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\ada")]),
            Some(PathBuf::from(r"C:\Users\ada"))
        );

        // Blank values are ignored rather than accepted.
        assert_eq!(
            resolve(&[
                ("HOME", ""),
                ("USERPROFILE", ""),
                ("HOMEDRIVE", "C:"),
                ("HOMEPATH", r"\Users\ada"),
            ]),
            Some(PathBuf::from(r"C:\Users\ada"))
        );

        // A half-specified drive combo yields nothing instead of a bare drive.
        assert_eq!(resolve(&[("HOMEDRIVE", "C:")]), None);
        assert_eq!(resolve(&[("HOMEPATH", r"\Users\ada")]), None);

        // Nothing set at all.
        assert_eq!(resolve(&[]), None);
    }
}
