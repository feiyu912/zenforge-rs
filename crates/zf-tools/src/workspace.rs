//! Port of zenforge's `workspace` package: a sandboxed workspace abstraction,
//! binary/text detection, ignore rules, and the `grep_files` / `find_files`
//! read-only search tools.
//!
//! Every path is confined to the workspace root through [`crate::paths`].
//! Searches skip VCS/build directories, honour a small built-in ignore list,
//! consult the root `.gitignore`, and never read files detected as binary.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::paths;

/// Directory names always skipped while walking.
const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    ".idea",
];

/// File extensions treated as binary regardless of their byte contents.
const BINARY_EXTENSIONS: &[&str] = &[
    "7z", "a", "bin", "bz2", "class", "dll", "dmg", "dylib", "exe", "gz", "ico", "iso", "jar", "o",
    "pdf", "rar", "so", "tar", "tgz", "war", "xz", "zip", "png", "jpg", "jpeg", "gif", "webp",
    "woff", "woff2", "ttf", "otf", "mp3", "mp4", "mov", "wasm",
];

/// Maximum bytes inspected when sniffing for a NUL byte.
const SNIFF_BYTES: usize = 8000;
/// Default cap on grep matches.
pub const DEFAULT_MAX_MATCHES: usize = 100;
/// Cap on lines scanned per file so a single huge line cannot stall a search.
const MAX_LINE_BYTES: usize = 1 << 16;

/// Report whether a path's extension marks it binary-only.
pub fn is_binary_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| BINARY_EXTENSIONS.contains(&ext.as_str()))
}

/// Report whether the first [`SNIFF_BYTES`] contain a NUL byte, the standard
/// heuristic for binary content.
pub fn looks_binary(data: &[u8]) -> bool {
    data.iter().take(SNIFF_BYTES).any(|&byte| byte == 0)
}

/// Whether `name` is one of the always-ignored directory names.
pub fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

/// Simple `.gitignore` glob matcher supporting `*`, `?`, `**` and a trailing
/// `/` (directory-only) or leading `/` (anchored) prefix.
#[derive(Debug, Clone)]
pub struct IgnoreRule {
    pattern: String,
    dir_only: bool,
    anchored: bool,
}

impl IgnoreRule {
    fn parse(line: &str) -> Option<Self> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            return None;
        }
        let dir_only = trimmed.ends_with('/');
        let mut pattern = trimmed.trim_end_matches('/').to_string();
        let anchored = pattern.starts_with('/');
        pattern = pattern.trim_start_matches('/').to_string();
        Some(Self {
            pattern,
            dir_only,
            anchored,
        })
    }

    /// Match a root-relative slash path. `relative` is the path from the root.
    pub fn matches(&self, relative: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        if self.anchored || self.pattern.contains('/') {
            glob_match(&self.pattern, relative)
        } else {
            // Unanchored names match a single leading component or any
            // suffix component.
            relative
                .split('/')
                .any(|component| glob_match(&self.pattern, component))
        }
    }
}

/// Parse `.gitignore` text into rules (negation and comments are ignored).
pub fn parse_gitignore(contents: &str) -> Vec<IgnoreRule> {
    contents.lines().filter_map(IgnoreRule::parse).collect()
}

fn glob_match(pattern: &str, text: &str) -> bool {
    glob(pattern.as_bytes(), text.as_bytes())
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    match pattern[0] {
        b'*' => {
            if pattern.get(1) == Some(&b'*') {
                let rest = &pattern[2..];
                let rest = rest.strip_prefix(b"/").unwrap_or(rest);
                (0..=text.len()).any(|i| glob(rest, &text[i..]))
            } else {
                // A single `*` never crosses a `/`: match zero or more
                // non-slash bytes, then continue.
                let rest = &pattern[1..];
                if glob(rest, text) {
                    return true;
                }
                for (i, &byte) in text.iter().enumerate() {
                    if byte == b'/' {
                        break;
                    }
                    if glob(rest, &text[i + 1..]) {
                        return true;
                    }
                }
                false
            }
        }
        b'?' => !text.is_empty() && text[0] != b'/' && glob(&pattern[1..], &text[1..]),
        byte => !text.is_empty() && text[0] == byte && glob(&pattern[1..], &text[1..]),
    }
}

/// A matched line reported by [`grep_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// Search the workspace for lines matching `pattern` (a regex).
pub async fn grep_files(
    root: &Path,
    pattern: &str,
    subpath: &str,
    max_matches: usize,
) -> Result<Vec<Match>> {
    let regex =
        Regex::new(pattern).map_err(|err| ZfError::Tool(format!("invalid grep pattern: {err}")))?;
    let max = if max_matches == 0 {
        DEFAULT_MAX_MATCHES
    } else {
        max_matches
    };
    let start = paths::resolve_in_root(root, subpath)?;
    let ignore = load_ignore(root)?;

    let mut matches = Vec::new();
    let mut stack = vec![start];
    while let Some(dir) = stack.pop() {
        if matches.len() >= max {
            break;
        }
        let mut entries: Vec<_> = match tokio::fs::read_dir(&dir).await {
            Ok(reader) => {
                let mut reader = reader;
                let mut collected = Vec::new();
                while let Some(entry) = reader.next_entry().await.map_err(ZfError::Io)? {
                    collected.push(entry);
                }
                collected
            }
            Err(_) => continue,
        };
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.into_iter().rev() {
            let file_type = entry.file_type().await.map_err(ZfError::Io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = relative_path(root, &entry.path())?;
            if file_type.is_dir() {
                if is_ignored_dir(&name) || ignore.iter().any(|r| r.matches(&relative, true)) {
                    continue;
                }
                stack.push(entry.path());
                continue;
            }
            if !file_type.is_file()
                || is_binary_path(&entry.path())
                || ignore.iter().any(|r| r.matches(&relative, false))
            {
                continue;
            }
            search_file(&entry.path(), &relative, &regex, max, &mut matches).await?;
            if matches.len() >= max {
                break;
            }
        }
    }
    Ok(matches)
}

async fn search_file(
    path: &Path,
    relative: &str,
    regex: &Regex,
    max: usize,
    matches: &mut Vec<Match>,
) -> Result<()> {
    let Ok(data) = tokio::fs::read(path).await else {
        return Ok(());
    };
    if looks_binary(&data) {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&data);
    for (index, line) in text.lines().enumerate() {
        let line = if line.len() > MAX_LINE_BYTES {
            &line[..MAX_LINE_BYTES]
        } else {
            line
        };
        if regex.is_match(line) {
            matches.push(Match {
                path: relative.to_string(),
                line: index + 1,
                text: line.to_string(),
            });
            if matches.len() >= max {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Find files whose root-relative path matches `pattern` (a glob).
pub async fn find_files(
    root: &Path,
    pattern: &str,
    subpath: &str,
    max_results: usize,
) -> Result<Vec<String>> {
    let matcher = compile_glob(pattern)?;
    let max = if max_results == 0 { 200 } else { max_results };
    let start = paths::resolve_in_root(root, subpath)?;
    let ignore = load_ignore(root)?;

    let mut found = Vec::new();
    let mut stack = vec![start];
    while let Some(dir) = stack.pop() {
        if found.len() >= max {
            break;
        }
        let mut reader = match tokio::fs::read_dir(&dir).await {
            Ok(reader) => reader,
            Err(_) => continue,
        };
        let mut children = Vec::new();
        while let Some(entry) = reader.next_entry().await.map_err(ZfError::Io)? {
            children.push(entry);
        }
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let file_type = entry.file_type().await.map_err(ZfError::Io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = relative_path(root, &entry.path())?;
            if file_type.is_dir() {
                if is_ignored_dir(&name) || ignore.iter().any(|r| r.matches(&relative, true)) {
                    continue;
                }
                stack.push(entry.path());
            } else if file_type.is_file()
                && !ignore.iter().any(|r| r.matches(&relative, false))
                && (matcher(&relative) || glob_match(pattern, &name))
            {
                found.push(relative);
                if found.len() >= max {
                    break;
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

fn compile_glob(pattern: &str) -> Result<impl Fn(&str) -> bool> {
    if pattern.is_empty() {
        return Err(ZfError::Tool("glob pattern must not be empty".into()));
    }
    let pattern = pattern.to_string();
    Ok(move |relative: &str| glob_match(&pattern, relative))
}

fn relative_path(root: &Path, path: &Path) -> Result<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| ZfError::Tool(format!("path escapes workspace: {}", path.display())))?;
    Ok(relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

fn load_ignore(root: &Path) -> Result<Vec<IgnoreRule>> {
    let path = root.join(".gitignore");
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(parse_gitignore(&contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(ZfError::Io(err)),
    }
}

/// Read-only grep over the workspace.
pub struct GrepFilesTool {
    root: PathBuf,
}

impl GrepFilesTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
        })
    }
}

#[async_trait]
impl Tool for GrepFilesTool {
    fn name(&self) -> &str {
        "grep_files"
    }

    fn description(&self) -> &str {
        "Search text files under the workspace for lines matching a regex; returns `path:line:text` results."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression matched against each line" },
                "path": { "type": "string", "description": "Relative directory to search (default \".\")" },
                "max_matches": { "type": "integer", "minimum": 1, "description": "Maximum matches (default 100)" }
            },
            "required": ["pattern"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `pattern`".into()))?;
        let subpath = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let max = args
            .get("max_matches")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_MATCHES);
        let matches = grep_files(&self.root, pattern, subpath, max).await?;
        Ok(matches
            .iter()
            .map(|m| format!("{}:{}:{}", m.path, m.line, m.text))
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// Read-only file finder over the workspace.
pub struct FindFilesTool {
    root: PathBuf,
}

impl FindFilesTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
        })
    }
}

#[async_trait]
impl Tool for FindFilesTool {
    fn name(&self) -> &str {
        "find_files"
    }

    fn description(&self) -> &str {
        "Find files whose path matches a glob such as `**/*.rs`; returns workspace-relative paths."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob matched against the relative path or file name" },
                "path": { "type": "string", "description": "Relative directory to search (default \".\")" },
                "max_results": { "type": "integer", "minimum": 1, "description": "Maximum results (default 200)" }
            },
            "required": ["pattern"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `pattern`".into()))?;
        let subpath = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let max = args
            .get("max_results")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(200);
        let found = find_files(&self.root, pattern, subpath, max).await?;
        Ok(found.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_binary_by_extension_and_nul_byte() {
        assert!(is_binary_path(Path::new("image.png")));
        assert!(is_binary_path(Path::new("lib.SO")));
        assert!(!is_binary_path(Path::new("main.rs")));
        assert!(looks_binary(b"abc\0def"));
        assert!(!looks_binary(b"plain text\n"));
    }

    #[test]
    fn parses_gitignore_and_matches_paths() {
        let rules = parse_gitignore("target/\n*.log\n# comment\n!/keep.log\n/build\n");
        // target/ is directory-only.
        assert!(rules[0].matches("target", true));
        assert!(!rules[0].matches("target", false));
        // *.log matches by file name anywhere.
        assert!(rules[1].matches("deep/nested/run.log", false));
        // /build is anchored to the root.
        assert!(rules[2].matches("build", true));
        assert!(!rules[2].matches("src/build", true));
    }

    #[test]
    fn glob_double_star_matches_nested_paths() {
        assert!(glob_match("**/*.rs", "src/a/b.rs"));
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "dir/main.rs"));
        assert!(glob_match("src/**", "src/a/b.rs"));
    }

    #[tokio::test]
    async fn grep_finds_matches_and_skips_binary() {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical_root(dir.path()).unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nneedle\n").unwrap();
        std::fs::write(dir.path().join("b.bin"), b"needle\0x").unwrap();
        std::fs::write(dir.path().join("c.txt"), "no match\n").unwrap();
        let matches = grep_files(&root, "needle", ".", 10).await.unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "a.txt");
        assert_eq!(matches[0].line, 2);
    }

    #[tokio::test]
    async fn grep_honours_ignored_dirs_and_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical_root(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("node_modules")).unwrap();
        std::fs::write(dir.path().join("node_modules/x.js"), "needle\n").unwrap();
        std::fs::write(dir.path().join("skip.log"), "needle\n").unwrap();
        std::fs::write(dir.path().join("keep.txt"), "needle\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
        let matches = grep_files(&root, "needle", ".", 10).await.unwrap();
        let paths: Vec<_> = matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["keep.txt"]);
    }

    #[tokio::test]
    async fn grep_rejects_invalid_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical_root(dir.path()).unwrap();
        assert!(grep_files(&root, "(", ".", 10).await.is_err());
    }

    #[tokio::test]
    async fn find_files_matches_glob_and_skips_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical_root(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("src/nested/lib.rs"), "").unwrap();
        std::fs::write(dir.path().join("target/out.rs"), "").unwrap();
        let found = find_files(&root, "**/*.rs", ".", 100).await.unwrap();
        assert_eq!(found, vec!["src/main.rs", "src/nested/lib.rs"]);
    }

    #[tokio::test]
    async fn find_files_respects_max_results() {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical_root(dir.path()).unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), "").unwrap();
        }
        let found = find_files(&root, "*.txt", ".", 2).await.unwrap();
        assert_eq!(found.len(), 2);
    }

    #[tokio::test]
    async fn tools_are_read_only_and_text_outputs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world\n").unwrap();
        let grep = GrepFilesTool::new(dir.path()).unwrap();
        assert!(grep.is_read_only());
        let out = grep.call(json!({ "pattern": "hello" })).await.unwrap();
        assert_eq!(out, "a.txt:1:hello world");

        let find = FindFilesTool::new(dir.path()).unwrap();
        assert!(find.is_read_only());
        let listed = find.call(json!({ "pattern": "*.txt" })).await.unwrap();
        assert_eq!(listed, "a.txt");
    }

    #[tokio::test]
    async fn grep_rejects_escaping_subpath() {
        let dir = tempfile::tempdir().unwrap();
        let tool = GrepFilesTool::new(dir.path()).unwrap();
        let err = tool
            .call(json!({ "pattern": "x", "path": "../" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("escapes workspace"), "{err}");
    }
}
