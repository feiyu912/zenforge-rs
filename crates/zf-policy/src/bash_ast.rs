//! A real bash AST walk over `tree-sitter-bash`.
//!
//! Shell operators are parse structure, so the walk must see them as nodes
//! instead of bytes. `tree-sitter-bash` only recognises an operator when a
//! space surrounds it (`a&&b` parses as the single word `a&&b`), so the
//! source is first lexed by a quote-aware [`Scanner`] that separates
//! operators, wraps each one in spaces, escapes operators that start a word
//! (as bash does), keeps quoted content for the parser, and blanks comments
//! and here-document bodies. In the same pass the lexer records, per
//! character, which logical word that character belongs to after quote
//! removal and unescaping, so argv values come from one audited place instead
//! of raw source slices.
//!
//! The walk fails closed: an ERROR node, an unrecognised construct, or a value
//! that cannot be proven statically denies the whole command line.
//!
//! Wrappers (`env`, `sudo`, `sh -c`, `bash -c`, `xargs`, `timeout`, `eval`,
//! …) hand control to a nested command. Those nested commands are expanded
//! into more sub-commands and judged on their own; the wrapper itself is never
//! judged by a policy rule, so a rule for `env` cannot vouch for what `env`
//! runs.

use std::cell::RefCell;
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Parser, Tree};

use crate::analyze::Scanner;

const ERROR_KIND: &str = "ERROR";

thread_local! {
    /// A per-thread parser reused across every `analyze` call on this thread.
    /// `Parser::set_language` allocates parser internals, so constructing a
    /// parser per command is pure overhead on the hot policy path; the parser
    /// holds no state between parses. Each thread owns its own parser because
    /// `Parser` is not `Sync`.
    static PARSER: RefCell<Parser> = RefCell::new(Parser::new());
}

fn bash_language() -> &'static Language {
    static LANGUAGE: OnceLock<Language> = OnceLock::new();
    LANGUAGE.get_or_init(|| tree_sitter_bash::LANGUAGE.into())
}

/// Bound on nested wrapper expansion, so `env env env …` cannot recurse.
const MAX_EXPANSION_DEPTH: usize = 4;

/// Bound on total expansions per command line, against amplification.
const MAX_EXPANSIONS: usize = 64;

/// The only redirection targets that cannot be an attacker-chosen file.
const DEVICE_SINKS: &[&str] = &["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty"];

/// Wrappers whose remaining arguments are the command they run.
const PASSTHROUGH_WRAPPERS: &[&str] = &[
    "sudo", "doas", "nice", "ionice", "nohup", "time", "command", "builtin", "xargs", "exec",
    "stdbuf", "timeout",
];

/// Shell interpreters that run `-c SCRIPT`.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Top level of the source, or a `sh -c` / `eval` script.
    Script,
    /// A nested executable such as `sudo cmd`: only the first word is the
    /// command, the rest are arguments, and piped stdin words are appended.
    Nested,
}

/// A command line split for evaluation: one entry per sub-command in source
/// order, plus every construct whose static value could not be proven.
#[derive(Debug, Default)]
pub(crate) struct Analysis {
    pub subcommands: Vec<Subcommand>,
    pub violations: Vec<Violation>,
}

/// One independently judged command, already reduced to its argv.
#[derive(Debug)]
pub(crate) struct Subcommand {
    /// Logical word spelling of the command as the source wrote it.
    pub display: String,
    /// The words a shell would pass, after quote removal and unescaping.
    pub argv: Vec<String>,
}

/// A construct the walk refused to prove.
#[derive(Debug, Clone)]
pub(crate) struct Violation {
    /// The operator or AST node that triggered the refusal, e.g. `>`, `>>`,
    /// `$(`, `` ` ``, `<(` or `if_statement`.
    pub operator: String,
    /// Why that construct denies the line.
    pub reason: String,
}

/// Source text plus its tree-sitter tree and per-character word ownership.
struct Lexed {
    masked: String,
    words: Vec<String>,
    owner: Vec<u32>,
    tree: Tree,
}

/// Parses `command` and returns every sub-command and violation. Returns
/// `None` when the parser itself cannot run; callers treat that as a denial.
pub(crate) fn analyze(command: &str) -> Option<Analysis> {
    let lexed = Lexed::parse(command)?;
    let mut sink = Sink::default();
    Walker::new(&lexed, &mut sink).process(&lexed, Mode::Script);
    Some(Analysis {
        subcommands: sink.subcommands,
        violations: sink.violations,
    })
}

impl Lexed {
    fn parse(source: &str) -> Option<Self> {
        let scan = Scanner::new(source).run();
        let tree = PARSER.with(|parser| {
            let mut parser = parser.borrow_mut();
            // `set_language` is idempotent: the parser keeps the same language
            // across calls, so only the first parse on each thread pays for it.
            parser.set_language(bash_language()).ok()?;
            parser.parse(&scan.text, None)
        })?;
        Some(Self {
            masked: scan.text,
            words: scan.words,
            owner: scan.owner,
            tree,
        })
    }

    fn root(&self) -> Node<'_> {
        self.tree.root_node()
    }

    /// Logical text of a node, for display and text tests.
    fn text(&self, node: Node) -> String {
        let start = node.start_byte();
        let end = node.end_byte();
        if start >= end || end > self.owner.len() {
            return String::new();
        }
        let owners = &self.owner[start..end];
        let Some(&first) = owners.first() else {
            return String::new();
        };
        if owners.iter().any(|owner| *owner != first) {
            return String::new();
        }
        self.words.get(first as usize).cloned().unwrap_or_default()
    }

    fn raw(&self, node: Node) -> &str {
        self.masked
            .get(node.start_byte()..node.end_byte())
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct Sink {
    subcommands: Vec<Subcommand>,
    violations: Vec<Violation>,
    expansions: usize,
}

impl Sink {
    fn deny(&mut self, operator: impl Into<String>, reason: impl Into<String>) {
        self.violations.push(Violation {
            operator: operator.into(),
            reason: reason.into(),
        });
    }
}

struct Walker<'a> {
    lexed: &'a Lexed,
    sink: &'a mut Sink,
}

impl<'a> Walker<'a> {
    fn new(lexed: &'a Lexed, sink: &'a mut Sink) -> Self {
        Self { lexed, sink }
    }

    /// Walks `lexed` (not necessarily the root source) in `mode`.
    fn process(&mut self, lexed: &'a Lexed, mode: Mode) {
        let mut walker = Walker::new(lexed, self.sink);
        walker.walk(mode);
    }

    fn walk(&mut self, mode: Mode) {
        if self.lexed.root().has_error() {
            self.sink.deny(
                ERROR_KIND,
                "command contains unparseable shell syntax".to_owned(),
            );
        }
        let mut cursor = self.lexed.root().walk();
        let children: Vec<Node> = self.lexed.root().children(&mut cursor).collect();
        for child in children {
            self.statement(child, mode);
        }
    }

    fn statement(&mut self, node: Node, mode: Mode) {
        match node.kind() {
            "comment" => {}
            // A list separator between two statements has already been
            // judged by the surrounding statements; it carries no command.
            ";" | "\n" => {}
            "&" => {
                self.sink
                    .deny("&", "background `&` starts an unjudged background job");
            }
            "command" => self.command(node, mode),
            "pipeline" | "list" | "negated_command" => self.siblings(node, mode),
            "redirected_statement" => self.redirected(node, mode),
            "test_command" => {
                self.sink.deny(
                    "test",
                    "`[[ ]]` and `[ ]` are shell builtins, not argv commands",
                );
            }
            other => {
                self.sink.deny(
                    other,
                    format!("`{other}` is not a statically evaluable command"),
                );
            }
        }
    }

    fn siblings(&mut self, node: Node, mode: Mode) {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children {
            self.statement(child, mode);
        }
    }

    fn redirected(&mut self, node: Node, mode: Mode) {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        let mut has_body = false;
        for child in &children {
            match child.kind() {
                "file_redirect" => self.check_redirect(*child),
                "heredoc_redirect" => self.sink.deny(
                    "<<",
                    "here-document body is not inspected and cannot be proven",
                ),
                "herestring_redirect" => self
                    .sink
                    .deny("<<<", "here-string feeds stdin and cannot be proven"),
                _ => {
                    has_body = true;
                    self.statement(*child, mode);
                }
            }
        }
        if !has_body {
            self.sink
                .deny("redirect", "redirected statement has no command to judge");
        }
    }

    fn check_redirect(&mut self, node: Node) {
        let mut cursor = node.walk();
        let operator = node
            .children(&mut cursor)
            .find(|child| !child.is_named() && child.kind() != "file_descriptor")
            .map(|child| child.kind().to_owned())
            .unwrap_or_else(|| ">".to_owned());
        // The scanner glues some descriptor spellings (`2>&1`); if the tree
        // still yields a bare `>`/`<`, the number is a normal word and the
        // redirect is judged from the operator alone.

        match operator.as_str() {
            "<" | ">&" | "<&" => {}
            ">" if self.is_device_sink(node) => {}
            _ => self.sink.deny(
                operator.clone(),
                format!("`{operator}` redirection can write a file"),
            ),
        }
    }

    fn is_device_sink(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let target = node.named_children(&mut cursor).find(|child| {
            !matches!(
                child.kind(),
                "file_descriptor" | "heredoc_start" | "heredoc_body" | "heredoc_end"
            )
        });
        target.is_some_and(|target| {
            matches!(target.kind(), "word" | "number")
                && DEVICE_SINKS.contains(&self.lexed.text(target).as_str())
        })
    }

    fn command(&mut self, node: Node, mode: Mode) {
        if !self.static_words(node) {
            return;
        }
        // A command directly followed by a redirect that is a lone descriptor
        // number (`cmd 2 > f`) must not treat that number as an argument.
        let Some((mut words, assignment_only)) = self.words_of(node) else {
            return;
        };
        if mode == Mode::Script && !assignment_only {
            let skip = words.iter().take_while(|word| is_assignment(word)).count();
            words.drain(..skip);
        }
        self.drop_descriptor(node, &mut words);
        if words.is_empty() {
            return;
        }
        if !self.expand(&words, mode, 0) {
            return;
        }
        self.record(&words);
    }

    /// Drops a lone descriptor digit that names the file descriptor of a
    /// redirect immediately after this command (`cmd 2 > f`).
    fn drop_descriptor(&mut self, node: Node, words: &mut Vec<String>) {
        let mut cursor = node.walk();
        let mut previous = None;
        for child in node.named_children(&mut cursor) {
            previous = Some(child);
        }
        let Some(last) = previous else {
            return;
        };
        if last.kind() != "number" {
            return;
        }
        // Only a write-style redirect (`> f`) reinterprets a trailing number as
        // its descriptor; input redirects (`< f`) never do.
        let redirect = enclosing_redirect(node).is_some_and(is_write_redirect);
        if redirect && words.len() > 1 && is_descriptor(&words[words.len() - 1]) {
            words.pop();
        }
    }

    fn words_of(&mut self, node: Node) -> Option<(Vec<String>, bool)> {
        let mut words = Vec::new();
        let mut assignment_only = true;
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "command_name" => {
                    assignment_only = false;
                    words.push(self.word(child.named_child(0)?, "command_name")?);
                }
                "variable_assignment" => words.push(self.word(child, "variable_assignment")?),
                "number" | "word" | "package_version" | "string" | "raw_string"
                | "concatenation" => {
                    assignment_only = false;
                    words.push(self.word(child, child.kind())?);
                }
                "herestring_redirect" => {
                    self.sink
                        .deny("<<<", "here-string feeds stdin and cannot be proven");
                }
                "ansi_c_string" => {
                    self.sink
                        .deny("$'", "`$'…'` quoting silently unescapes control characters");
                }
                other => {
                    self.sink.deny(
                        other,
                        format!("`{other}` inside a command is not statically evaluable"),
                    );
                    return None;
                }
            }
        }
        if self.herestring(node) {
            return None;
        }
        Some((words, assignment_only))
    }

    /// `herestring_redirect` may sit inside a `command` node rather than a
    /// `redirected_statement`; detect it directly.
    fn herestring(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .any(|child| child.kind() == "herestring_redirect")
    }

    fn word(&mut self, node: Node, kind: &str) -> Option<String> {
        let value = self.lexed.text(node);
        if value.is_empty() {
            self.sink.deny(
                kind,
                format!("`{kind}` cannot be reduced to a literal word"),
            );
            return None;
        }
        Some(value)
    }

    /// Rejects any substitution or expansion whose value depends on runtime
    /// output, recording the first one found under `node`.
    fn static_words(&mut self, node: Node) -> bool {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            let operator = match current.kind() {
                "command_substitution" => Some("$(".to_owned()),
                "process_substitution" => {
                    Some(self.lexed.raw(current).get(..2).unwrap_or("<(").to_owned())
                }
                "arithmetic_expansion" => Some("$((".to_owned()),
                "simple_expansion" | "expansion" | "translated_string" => Some("$".to_owned()),
                "ansi_c_string" => Some("$'".to_owned()),
                _ => None,
            };
            if let Some(operator) = operator {
                self.sink.deny(
                    operator.clone(),
                    format!("`{operator}` substitution or expansion is not statically evaluable"),
                );
                return false;
            }
            let mut cursor = current.walk();
            stack.extend(current.named_children(&mut cursor));
        }
        true
    }

    /// Expands `words` if they form a wrapper. Returns `false` when the
    /// wrapper was recognised but its target could not be proven.
    fn expand(&mut self, words: &[String], mode: Mode, depth: usize) -> bool {
        let args: Vec<&str> = words.iter().map(String::as_str).collect();
        let Some(head) = program_name(args[0]) else {
            return true;
        };

        if SHELLS.contains(&head)
            && let Some(script) = shell_command_flag(&args[1..])
        {
            return self.nested_script(&script, mode, depth);
        }
        if head == "eval" {
            return self.nested_script(&args[1..].join(" "), mode, depth);
        }
        let target = if head == "env" {
            args[1..]
                .iter()
                .skip_while(|arg| arg.starts_with('-') || is_assignment(arg))
                .copied()
                .collect::<Vec<_>>()
        } else if PASSTHROUGH_WRAPPERS.contains(&head) {
            args[1..]
                .iter()
                .skip_while(|arg| is_option(arg) || arg.parse::<f64>().is_ok())
                .copied()
                .collect::<Vec<_>>()
        } else {
            return true;
        };
        self.nested(&target, depth)
    }

    fn nested(&mut self, target: &[&str], depth: usize) -> bool {
        if target.is_empty() {
            self.sink.deny("wrapper", "wrapper has no target command");
            return false;
        }
        if depth + 1 >= MAX_EXPANSION_DEPTH {
            self.sink
                .deny("wrapper", "wrapper nesting is too deep to prove");
            return false;
        }
        let words: Vec<String> = target.iter().map(|arg| (*arg).to_owned()).collect();
        if !self.expand(&words, Mode::Nested, depth + 1) {
            return false;
        }
        self.record(&words);
        true
    }

    fn nested_script(&mut self, script: &str, mode: Mode, depth: usize) -> bool {
        if depth + 1 >= MAX_EXPANSION_DEPTH {
            self.sink
                .deny("wrapper", "wrapper nesting is too deep to prove");
            return false;
        }
        let Some(lexed) = Lexed::parse(script) else {
            self.sink
                .deny("wrapper", "nested script could not be parsed");
            return false;
        };
        let mut walker = Walker::new(&lexed, self.sink);
        walker.walk(mode);
        true
    }

    fn record(&mut self, words: &[String]) {
        self.sink.expansions += 1;
        if self.sink.expansions > MAX_EXPANSIONS {
            self.sink
                .deny("expansion", "command expands to too many sub-commands");
            return;
        }
        self.sink.subcommands.push(Subcommand {
            display: words.join(" "),
            argv: words.to_vec(),
        });
    }
}

fn program_name(word: &str) -> Option<&str> {
    let name = word.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

/// Recognises `-c SCRIPT` / `-lc SCRIPT` / `-xc SCRIPT` and returns SCRIPT.
fn shell_command_flag(args: &[&str]) -> Option<String> {
    let index = args.iter().position(|arg| {
        arg.strip_prefix('-').is_some_and(|flags| {
            !flags.is_empty()
                && flags.contains('c')
                && flags.chars().all(|c| c.is_ascii_alphabetic())
        })
    })?;
    args.get(index + 1).map(|script| (*script).to_owned())
}

fn is_option(word: &str) -> bool {
    word.starts_with('-') && word != "-"
}

fn enclosing_redirect(node: Node) -> Option<Node> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.kind() == "redirected_statement" {
            let mut cursor = parent.walk();
            let redirect = parent
                .named_children(&mut cursor)
                .find(|child| child.kind() == "file_redirect");
            if redirect.is_some() {
                return redirect;
            }
        }
        current = parent;
    }
    None
}

fn is_write_redirect(redirect: Node) -> bool {
    let mut cursor = redirect.walk();
    let op = redirect
        .children(&mut cursor)
        .find(|child| !child.is_named() && child.kind() != "file_descriptor")
        .map(|child| child.kind());
    matches!(op, Some(">" | ">>" | ">|" | "&>" | "&>>" | "<>"))
}

fn is_descriptor(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_digit())
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}
