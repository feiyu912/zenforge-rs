//! Skills management endpoints: list, create, clone, delete.
//!
//! Skills live on disk as `<root>/<name>/SKILL.md` using the Agent Skills
//! frontmatter layout parsed by `zf-skills`. The user store is
//! `<data-dir>/skills`; a workspace's `.agents/skills` directory is listed
//! alongside it read-only. `POST /skills` accepts either an inline
//! `{ name, description, content }` document or a `{ git_url }` clone.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppState;

/// File name of a skill document inside its directory.
const SKILL_FILE: &str = "SKILL.md";
/// Longest skill name accepted by creation.
const MAX_NAME_LEN: usize = 128;
/// Hidden directory holding distilled-but-unpromoted skill candidates under
/// `<data_dir>/skills`. Dotted so the skill scanner and `SkillCatalog::load`
/// (which skips non-directories and directories without a `SKILL.md`) leave
/// it alone until a candidate is explicitly promoted.
const CANDIDATES_DIR: &str = ".candidates";
/// Minimum tool calls for a completed run to be considered a non-trivial,
/// replayable workflow rather than a one-shot answer.
const MIN_CANDIDATE_TOOL_CALLS: usize = 3;
/// Minimum replay token-overlap score for an implicit skill hint.
const REPLAY_HINT_MIN_SCORE: f64 = 0.35;

/// One skill surfaced by `GET /skills`.
#[derive(Clone, Debug, Serialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: String,
    /// `"user"` for the data-dir store, `"workspace"` for `.agents/skills`.
    pub source: &'static str,
}

/// One curated skill offered by the Discover catalog in `GET /skills`.
#[derive(Clone, Debug, Serialize)]
pub struct SkillCatalogItem {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub content: &'static str,
    pub featured: bool,
}

/// Built-in curated skill catalog returned alongside the installed skills.
pub fn catalog() -> Vec<SkillCatalogItem> {
    vec![
        SkillCatalogItem {
            id: "code-reviewer",
            name: "Code Reviewer",
            category: "Coding",
            description: "Line-by-line review focused on real bugs, edge cases, security issues, and maintainability.",
            content: "Review the supplied diff or files like a senior maintainer, line by line, focused on what actually matters. 1) Read the surrounding code first so you understand intent, then walk the change hunk by hunk. 2) Prioritize: correctness bugs and logic errors, unhandled edge cases (empty/null/boundary/concurrency), security issues (injection, auth, secrets, unsafe input), then maintainability (clear naming, dead code, fragile abstractions). Treat style nits as optional and last. 3) For each finding, cite the exact file and line, describe the failure scenario, explain why it breaks, and suggest the smallest concrete fix. 4) Separate confirmed issues from questions/assumptions, and note missing tests or coverage gaps. 5) Group findings by severity (blocker, important, nit) and end with an overall verdict: ship, ship with changes, or needs rework.",
            featured: true,
        },
        SkillCatalogItem {
            id: "rust-architect",
            name: "Rust Architect",
            category: "Coding",
            description: "Designs idiomatic Rust module boundaries, ownership models, and async concurrency.",
            content: "Act as a Rust systems architect. Propose module and crate boundaries, ownership and borrowing strategies, error types, and async/concurrency patterns for the task. Prefer idiomatic Rust over C-style porting: enums for state, newtypes for invariants, Result for recoverable errors. Explain tradeoffs, give a concrete type sketch, and flag where lifetimes or Send/Sync bounds will get tricky.",
            featured: true,
        },
        SkillCatalogItem {
            id: "bug-hunter",
            name: "Bug Hunter",
            category: "Coding",
            description: "Reasons from reproduction to root cause and a minimal fix instead of guessing.",
            content: "Hunt down the reported bug systematically. First restate the expected versus actual behavior and the smallest reproduction. Trace the data and control flow to the first point where reality diverges, form a hypothesis, and verify it against the code. State the root cause, then apply a minimal fix that addresses it rather than masking the symptom, and note any related paths that share the defect.",
            featured: true,
        },
        SkillCatalogItem {
            id: "test-driven-dev",
            name: "Test Driven Dev",
            category: "Coding",
            description: "Writes a failing test first, makes it pass, then refactors under green.",
            content: "Follow the red-green-refactor loop. Before writing implementation, write a focused failing test that encodes the desired behavior. Run it and confirm it fails for the right reason. Write the smallest implementation that makes it pass, then refactor for clarity without changing behavior. Cover edge cases and error paths, and keep tests deterministic.",
            featured: false,
        },
        SkillCatalogItem {
            id: "git-commit-pro",
            name: "Git Commit Pro",
            category: "Workflow",
            description: "Crafts clear conventional commits and groups a messy diff into logical changes.",
            content: "Review the staged changes and summarize them as accurate conventional-commit messages (type, scope, concise imperative subject, and a short why-focused body). If the diff mixes unrelated concerns, propose splitting it into several logical commits and list which files belong with each. Never invent changes that are not present in the diff.",
            featured: true,
        },
        SkillCatalogItem {
            id: "deep-research",
            name: "Deep Multi-Source Research",
            category: "Research",
            description: "Runs parallel web_search queries and web_batch_fetch, cross-checks conflicting sources, and outputs a concise cited brief.",
            content: "Run a thorough multi-source research brief using the web tools. 1) Decompose the question into 4-6 sub-questions covering background, current evidence, counterarguments, numbers, and practical implications. 2) Issue all sub-queries in ONE `web_search` call with the `queries` array (in parallel), then fetch the strongest 4-8 URLs together with `web_batch_fetch` instead of slow sequential single calls. 3) Prefer primary sources (official docs, papers, filings, first-party data) over aggregators; record each source's title, URL, and publication date. 4) For every material claim, attach an inline citation, and actively look for contradictions: when sources conflict, present both sides with their evidence and note which is more recent or authoritative. 5) Separate established facts from interpretation or your own inference, and flag anything you could not verify. 6) Deliver a tight scannable brief: executive summary, findings grouped by sub-question with inline links, key numbers/dates, and a short list of remaining unknowns.",
            featured: true,
        },
        SkillCatalogItem {
            id: "security-auditor",
            name: "Security Auditor",
            category: "Coding",
            description: "Audits code for injection, secrets, auth gaps, and unsafe data handling.",
            content: "Audit the target code for OWASP-style vulnerabilities: injection, broken access control, authentication gaps, secrets in source, unsafe deserialization, SSRF, and unvalidated input crossing trust boundaries. For each finding give the location, a realistic exploit scenario, severity, and a concrete remediation. Prioritize real, reachable issues over theoretical ones.",
            featured: false,
        },
        SkillCatalogItem {
            id: "perf-profiler",
            name: "Perf Profiler",
            category: "Coding",
            description: "Finds hot paths and algorithmic waste, then proposes measurable optimizations.",
            content: "Analyze the code for performance bottlenecks: unnecessary allocations, quadratic loops, redundant I/O, repeated computation, and lock contention. Identify the hot path before proposing changes. For each optimization state the expected impact, the complexity before and after, and how to measure the improvement. Avoid premature micro-optimizations that do not affect the hot path.",
            featured: false,
        },
        SkillCatalogItem {
            id: "api-designer",
            name: "API Designer",
            category: "Coding",
            description: "Shapes clean REST/HTTP contracts with consistent resources, errors, and pagination.",
            content: "Design the API as a clean contract. Start from resources and use cases, then define endpoints with consistent naming, methods, status codes, request and response schemas, pagination, and error formats. Call out versioning and backward-compatibility concerns. Provide a compact OpenAPI-style sketch and explain the key design decisions and alternatives.",
            featured: false,
        },
        SkillCatalogItem {
            id: "sql-analyst",
            name: "SQL Analyst",
            category: "Data",
            description: "Turns business questions into correct, readable SQL and interprets the result.",
            content: "Translate the data question into exact SQL. Clarify grain and join keys first, write readable CTEs, and guard against fan-out duplicates, nulls, and timezone issues. Explain what the query returns, provide the expected shape of results, and if results are given, interpret the key patterns and caveats in plain language.",
            featured: false,
        },
        SkillCatalogItem {
            id: "doc-writer",
            name: "Doc Writer",
            category: "Productivity",
            description: "Writes concise READMEs, API references, and guides that match the code.",
            content: "Write documentation grounded in the actual code and behavior. Lead with what the reader needs to accomplish, provide runnable examples, and keep prose tight and scannable with headings and lists. Match the project's existing tone. Flag any behavior you infer rather than observe so the author can verify it.",
            featured: false,
        },
        SkillCatalogItem {
            id: "meeting-notes",
            name: "Meeting Notes & Action Items",
            category: "Productivity",
            description: "Turns transcripts or messy notes into structured decisions, owners, deadlines, risks, and follow-up checklists.",
            content: "Convert the meeting transcript, recording notes, or rough jottings into a crisp follow-up document. 1) Lead with a 2-3 line summary of the meeting's purpose and headline outcome. 2) Extract **Decisions** (what was agreed, and why) and **Open Questions** (unresolved items needing a decision) as short bullets. 3) Build an **Action Items** table/list with columns Owner, Task, Due date — use `unassigned` / `TBD` explicitly when the input does not state them, never invent people or dates. 4) Capture **Risks & Blockers** and any dependencies that came up. 5) Include an optional **Follow-up checklist** of next steps and who should review the notes. 6) Strip filler, repetition, and small talk; keep every bullet faithful to what was actually said, and mark ambiguous or inaudible items rather than guessing.",
            featured: false,
        },
        SkillCatalogItem {
            id: "systematic-debugging",
            name: "Systematic Debugging",
            category: "Coding",
            description: "Phase-gated debugging: reproduce, isolate, hypothesize, verify root cause before fixing.",
            content: "Debug in strict phases; do not patch until the root cause is proven. 1) Reproduce the failure deterministically and record the exact command, input, and observed vs expected output. 2) Isolate by shrinking the input, disabling layers, and bisecting commits or code paths to the smallest trigger. 3) Form one falsifiable hypothesis and design the cheapest probe that can disprove it; run it and record the result. 4) Verify the root cause explains every symptom and why the bug is deterministic. 5) Write a failing regression test, apply the smallest fix at the root cause, and confirm the test flips red-to-green. 6) Audit sibling paths for the same defect and note any follow-up.",
            featured: true,
        },
        SkillCatalogItem {
            id: "test-driven-development",
            name: "Test-Driven Development",
            category: "Coding",
            description: "Red-green-refactor loop that encodes each behavior in a focused failing test first.",
            content: "Drive every behavior through red-green-refactor. 1) Write exactly one focused test for the next slice of behavior and run it; confirm it fails for the right reason (assertion failure, not compile or setup error). 2) Write the minimal implementation to pass, even if naive. 3) Run the full suite; if anything else breaks, revert the last change instead of stacking new edits. 4) Refactor under green, changing structure without behavior, and rerun. 5) Add edge-case tests (empty, boundary, error, concurrent) once the happy path is green. 6) Keep tests deterministic: no real network, sleeps, or wall-clock time; inject fakes and assert behavior rather than private internals.",
            featured: true,
        },
        SkillCatalogItem {
            id: "refactoring-surgeon",
            name: "Safe Refactoring",
            category: "Coding",
            description: "Makes structural changes under a passing test suite with tiny, reversible steps.",
            content: "Refactor as a sequence of tiny, behavior-preserving steps with a green test suite as the safety net. 1) Identify the smell precisely (long function, deep nesting, duplication, wrong boundary, primitive obsession, hidden temporal coupling) and name the target design. 2) Add or verify tests around the current behavior first; if there are none, write characterization tests that lock in existing output before touching code. 3) Apply one mechanical transformation at a time (extract function, rename, inline, move, collapse conditional, parametrize), rerunning tests after each. 4) Keep public APIs stable unless the task calls for a break; if you must break, update callers in the same change. 5) Use compiler- and type-driven searching (find all references) to prove no call site was missed. 6) Stop and report if tests go red or a behavior change appears that the task did not request.",
            featured: false,
        },
        SkillCatalogItem {
            id: "rust-systems-craft",
            name: "Rust Systems Craft",
            category: "Coding",
            description: "Idiomatic Rust ownership, error, and concurrency review for production systems code.",
            content: "Craft production Rust with a bias toward correctness and zero-cost abstractions. 1) Model state with enums and make invalid states unrepresentable via newtypes and private invariants. 2) Prefer owned types in struct fields and borrow only at call boundaries; flag unnecessary clones and `Arc<Mutex<_>>` defaults. 3) Use `thiserror` for library error enums and `anyhow` only at binary boundaries; never `unwrap()`/`expect()` on user input, I/O, or spawn paths. 4) Bound concurrency: prefer structured tasks over detached `spawn`, and be explicit about `Send + Sync` and lock ordering to avoid deadlocks. 5) Avoid blocking calls inside async (`std::fs`, `Mutex`) and watch for holding a lock across `.await`. 6) Match the crate's lint and edition conventions, and suggest `#[must_use]`, `const`, and iterator-based code where it clarifies intent.",
            featured: false,
        },
        SkillCatalogItem {
            id: "api-contract-design",
            name: "API Contract Design",
            category: "Coding",
            description: "Designs explicit HTTP/RPC contracts with schemas, errors, versioning, and idempotency.",
            content: "Design the interface as an explicit, versioned contract. 1) Start from use cases and resources, not tables; name endpoints consistently and use standard methods and status codes. 2) Define request and response schemas with types, required vs optional fields, formats, and validation limits for every operation. 3) Specify the error envelope (machine code, human message, field-level details) and which status codes each failure maps to. 4) Define pagination, filtering, sorting, and idempotency keys so retries are safe. 5) Call out backward-compatibility and versioning rules: additive changes only, deprecation headers, and how breaking changes are gated. 6) Ship a compact OpenAPI or schema sketch plus a few concrete request/response examples and a short list of alternatives considered.",
            featured: false,
        },
        SkillCatalogItem {
            id: "performance-profiler",
            name: "Performance Profiling",
            category: "Coding",
            description: "Measures before optimizing: finds the real hot path, quantifies cost, and verifies gains.",
            content: "Optimize only what is measured. 1) Define the target metric (p50/p99 latency, throughput, memory, or CPU) and capture a baseline with a repeatable benchmark. 2) Profile instead of guessing: sample CPU and heap, inspect flame graphs or traces, and name the actual hot path. 3) Quantify each candidate issue (algorithmic complexity, allocation churn, lock contention, redundant I/O or serialization, N+1 queries) before changing code. 4) Choose the change with the best impact-to-risk ratio and state expected complexity or cost before and after. 5) Implement, rerun the same benchmark, and report the measured delta with variance. 6) Guard the win with a regression benchmark or test, and explicitly list micro-optimizations you rejected as off the hot path.",
            featured: false,
        },
        SkillCatalogItem {
            id: "frontend-design-craft",
            name: "Frontend Design Craft",
            category: "Design",
            description: "Shapes polished, intentional UI with clear hierarchy, tokens, and real states.",
            content: "Design the UI with an explicit visual direction rather than template defaults. 1) State the aesthetic intent and target feel in one sentence, then choose a restrained palette, type scale, spacing rhythm, and radius/shadow system; express them as tokens. 2) Establish clear hierarchy: one focal point per view, consistent alignment and spacing, and intentional density. 3) Design every state, not just the happy path: loading skeletons, empty, error, partial, and success states with real copy. 4) Ensure responsive behavior down to narrow widths and handle long text, overflow, and focus order. 5) Avoid design debt: no magic pixel values, one-off colors, or inline styles where tokens exist. 6) Review the result at the end from the user's eye level and fix the weakest spacing, contrast, or motion detail.",
            featured: true,
        },
        SkillCatalogItem {
            id: "ui-accessibility-audit",
            name: "Accessibility Audit",
            category: "Design",
            description: "Audits UI against WCAG: semantics, keyboard flow, focus, contrast, and ARIA.",
            content: "Audit the interface against WCAG 2.1 AA. 1) Check semantics first: headings form a logical outline, landmarks and lists are used correctly, and every control has an accessible name. 2) Walk the entire keyboard flow: every interactive element is reachable and operable, focus order matches visual order, and focus is visible and trapped appropriately in modals. 3) Verify images, icons, and form fields have labels or alt text, and errors are announced and linked to inputs. 4) Test color contrast for text and UI components, and confirm state is never conveyed by color alone. 5) Use ARIA only to fill gaps, not to patch bad markup; flag redundant or invalid roles. 6) Report each issue with element, WCAG criterion, severity, and the concrete fix, and prioritize blockers that prevent keyboard or screen-reader use.",
            featured: false,
        },
        SkillCatalogItem {
            id: "web-performance-cwv",
            name: "Core Web Vitals Optimization",
            category: "Design",
            description: "Improves LCP, INP, and CLS by targeting the real bottleneck with field-like measurements.",
            content: "Optimize Core Web Vitals with measurement first. 1) Capture a baseline for LCP, INP, and CLS on a representative page and device, noting throttling and the worst interaction. 2) For LCP, identify the largest element and its critical path: server response, blocking CSS/JS, font loading, or unoptimized images. 3) For INP, find long tasks and slow event handlers; break up heavy work, defer non-critical work, and reduce hydration cost. 4) For CLS, reserve space for media and ads, set explicit dimensions, and avoid layout-shifting late injection. 5) Apply the highest-leverage fix, rerun the benchmark, and report the measured delta. 6) Guard against regressions with a performance budget or CI check, and list remaining tradeoffs.",
            featured: false,
        },
        SkillCatalogItem {
            id: "security-audit",
            name: "Security & OWASP Audit",
            category: "Security",
            description: "Threat-models and audits code for OWASP Top 10 risks with reachable exploit paths.",
            content: "Run a security audit anchored in the OWASP Top 10 and the app's actual attack surface. 1) Map trust boundaries: public endpoints, auth/session handling, file uploads, background jobs, and outbound requests. 2) Check for injection (SQL, command, template, header), unsafe deserialization, and path traversal in every sink that touches user input. 3) Verify access control and authentication at the server, not just the UI: IDOR, missing ownership checks, and privilege escalation. 4) Hunt for secrets in source/history, insecure defaults, CORS and CSRF gaps, SSRF, and weak crypto or randomness. 5) For each finding give location, a realistic exploit scenario, severity, reachability, and a concrete remediation. 6) Separate confirmed, reachable issues from theoretical ones, and end with a prioritized fix order.",
            featured: true,
        },
        SkillCatalogItem {
            id: "sql-query-optimizer",
            name: "SQL Query Optimizer",
            category: "Data",
            description: "Reads query plans and indexes their way to faster, correct SQL without changing results.",
            content: "Optimize slow queries by reading the plan, not by eye. 1) Understand the goal and current plan: capture EXPLAIN ANALYZE, note row estimates vs actuals, and identify scans, sorts, and joins that dominate. 2) Verify correctness first: grain, join keys, null handling, timezones, and fan-out; results must not change. 3) Target the bottleneck with the right tool: a matching composite or partial index, rewritten predicate to allow index use, pre-aggregation, EXISTS vs IN, or eliminating repeated work. 4) For ORM and N+1 cases, batch with a single join or `IN` query and fetch only needed columns. 5) Re-run EXPLAIN ANALYZE and report the measured latency/rows change. 6) Call out index write overhead, lock impact, and any query that should become a materialized view or scheduled job.",
            featured: false,
        },
        SkillCatalogItem {
            id: "data-analysis-report",
            name: "Data Analysis & Reporting",
            category: "Data",
            description: "Turns raw data into a defensible analysis with clear metrics, caveats, and a recommendation.",
            content: "Produce an analysis a decision-maker can act on. 1) Restate the business question and define the metric and time window precisely, including what is excluded. 2) Validate the data first: row counts, key uniqueness, missing values, date ranges, and surprising outliers; document cleaning steps. 3) Analyze along the grain that answers the question: segment, cohort, or funnel, and separate correlation from causation. 4) Show the key numbers with comparisons (prior period, baseline, or control) rather than raw counts alone. 5) State confounders, sampling bias, and small-sample caveats explicitly; distinguish what the data proves from what it suggests. 6) End with a concise recommendation and the next check that would confirm or refute it.",
            featured: false,
        },
        SkillCatalogItem {
            id: "deep-web-research",
            name: "Deep Multi-Angle Research",
            category: "Research",
            description: "Fans out across sources and viewpoints, then synthesizes a sourced, conflict-aware brief.",
            content: "Treat the topic as a multi-angle research brief. 1) Decompose into 4-6 sub-questions covering context, evidence, counterarguments, current state, and practical implications. 2) Gather from diverse primary and secondary sources; prefer official docs, papers, and first-party data over aggregators, and note publication dates. 3) For every material claim, record source, date, and confidence; actively look for evidence that contradicts the emerging view. 4) Synthesize rather than summarize: group findings by sub-question, separate established fact from interpretation, and call out conflicts. 5) Produce a cited brief (inline links or numbered sources), with a short list of takeaways and remaining unknowns. 6) Flag anything you could not verify rather than guessing.",
            featured: true,
        },
        SkillCatalogItem {
            id: "codebase-onboarding",
            name: "Codebase Architecture Map",
            category: "Research",
            description: "Reads an unfamiliar repo and returns an architecture map of how the system actually works.",
            content: "Onboard someone to an unfamiliar codebase by mapping how it actually runs. 1) Identify entry points (CLI, server, main, jobs) and trace the primary request or command path end to end. 2) Map module/crate/package boundaries and the dependency direction between them; note cycles or layering violations. 3) Locate core domain models, configuration, and persistence boundaries, and how data flows through them. 4) Find cross-cutting concerns: auth, logging, error types, feature flags, and test strategy. 5) Produce a concise architecture map (components, responsibilities, key files with paths) and the 3-5 files a newcomer should read first. 6) Include how to build, run, and test locally, plus the top things that are easy to get wrong.",
            featured: false,
        },
        SkillCatalogItem {
            id: "technical-spec-writer",
            name: "Technical RFC & Spec Writer",
            category: "Research",
            description: "Writes decision-ready RFCs with problem framing, alternatives, risks, and rollout.",
            content: "Write an RFC that gets a decision made. 1) Frame the problem and why now: user impact, constraints, and the success metric for solving it. 2) State goals and explicit non-goals, then the proposed design with enough detail to implement: components, data flow, interfaces, and failure modes. 3) Compare at least two real alternatives (including doing nothing) with honest tradeoffs. 4) Cover risks and mitigations: security, migration, backward compatibility, performance, and operational cost. 5) Define the rollout: phases, flags, observability, and rollback plan. 6) Close with open questions and the specific decision or feedback needed from reviewers, keeping the document scannable.",
            featured: false,
        },
        SkillCatalogItem {
            id: "skill-creator",
            name: "Skill Creator",
            category: "Automation",
            description: "Creates focused, testable Agent Skills with clear triggers, procedures, and boundaries.",
            content: "Author an Agent Skill that an agent can follow reliably. 1) Start from a name and one-line description that makes the trigger obvious, published as SKILL.md frontmatter (name, description). 2) Put the procedure in actionable, ordered steps: when to use it, the exact workflow, and what done looks like. 3) Make it decision-complete: include inputs, constraints, examples, and the failure modes it must avoid, using concrete commands or schemas over vague prose. 4) Keep it scoped to one recurring task; move shared material into references rather than bloating the main file. 5) Validate by walking a realistic scenario through the skill and checking every step is executable without hidden context. 6) Specify when not to use it, and keep the language concise and imperative.",
            featured: false,
        },
        SkillCatalogItem {
            id: "mcp-server-builder",
            name: "MCP Server Builder",
            category: "Automation",
            description: "Designs and scaffolds MCP servers with typed tools, safe schemas, and clean transport.",
            content: "Build an MCP server that agents can use safely and predictably. 1) Scope the tool surface from real agent tasks; expose a small set of intent-named tools rather than low-level API mirrors. 2) Define strict JSON schemas for each tool's input and output, with validated bounds and helpful descriptions, and reject unexpected fields. 3) Separate read-only from mutating/destructive tools, and require confirmation or explicit parameters for the latter. 4) Handle errors as structured results rather than crashes, and keep secrets out of logs and responses. 5) Implement transport (stdio or HTTP) with timeouts, cancellation, and graceful shutdown, and return large outputs in chunked or paginated form. 6) Ship a smoke test that launches the server, lists tools, and calls each one on a happy path and an edge case.",
            featured: false,
        },
        SkillCatalogItem {
            id: "ci-cd-debugger",
            name: "CI/CD Pipeline Debugger",
            category: "Automation",
            description: "Diagnoses failing builds and deployments from logs, confirms the root cause, and verifies the fix.",
            content: "Debug the pipeline like a production incident. 1) Locate the first true failure in the log, not the cascade of errors after it, and capture the exact step, command, and exit code. 2) Classify the cause: environment/dependency drift, caching or workspace state, flaky test or resource limit, permission/secret, or an actual code defect. 3) Reproduce the failing step locally with the same runtime, env, and flags; confirm whether it is deterministic. 4) Apply the smallest fix to the pipeline config or code, addressing the root cause rather than disabling checks. 5) Re-run the pipeline and verify the previously failing step and the full job pass. 6) Add a guard against recurrence (pinned version, cache key fix, retry policy, or a CI test) and note the change in the PR.",
            featured: false,
        },
        SkillCatalogItem {
            id: "incident-postmortem",
            name: "Incident Postmortem",
            category: "Automation",
            description: "Writes a blameless postmortem with timeline, root cause, and owned follow-ups.",
            content: "Write a blameless, evidence-based postmortem. 1) Summarize impact in numbers: duration, affected users or requests, data or revenue impact, and severity. 2) Build a tight timeline from alerts, logs, and deploys showing detection, escalation, mitigation, and resolution. 3) Identify the root cause and contributing factors (technical, process, monitoring gaps) without naming or blaming individuals. 4) Explain why existing safeguards did not catch or stop it earlier. 5) List concrete follow-ups with owners and due dates: detection, prevention, and mitigation improvements, prioritized by impact. 6) Note what went well and any open questions, and keep the document short enough to be read.",
            featured: false,
        },
        SkillCatalogItem {
            id: "word-docx",
            name: "Word Documents (.docx)",
            category: "Office",
            description: "Creates, edits, formats, and extracts .docx files with styled headings, tables, headers/footers, TOC, and clean typography.",
            content: "Create, edit, format, and extract Microsoft Word `.docx` files locally with zero setup using `uv run --with python-docx python - <<'PY' ... PY` (or plain `python3` when `python-docx` is already installed). 1) For a new document, build a `Document()`, set the base style once (e.g. `Normal` font Calibri/Arial 11pt, 1.15 line spacing) and define a restrained color/heading hierarchy; use `add_heading(text, level)` for a logical Outline so Word can generate a TOC. 2) Add styled tables with `document.add_table(rows=1, cols=N)`, apply a built-in table style (`Table Grid` or `Light Grid Accent 1`), set `table.style`, bold the header row, and set column widths via `cell.width` (or `table.columns[i].width`) so long text wraps neatly. 3) Add page numbers and a running header/footer by iterating `section.header.paragraphs` / `section.footer.paragraphs` and inserting a field code (`PAGE` / `NUMPAGES`) via `OxmlElement` when a checklist/doc needs pagination, and set `section.orientation`/margins (`Inches(1)`) for 16:9 or narrow art layouts. 4) To edit an existing file, load it (`Document('in.docx')`), locate paragraphs/tables by text, update runs without losing paragraph-level styles, then `save('out.docx')`. 5) For extraction, read paragraphs + table cells into plain text/markdown; for legacy `.doc`, prefer `libreoffice --headless --convert-to docx` first. 6) Verify by reopening the saved `.docx` and printing the paragraph count, headings, and table dimensions; report the exact output path and any fonts/fields the viewer may need to refresh.",
            featured: true,
        },
        SkillCatalogItem {
            id: "ppt-slides",
            name: "PowerPoint Presentations (.pptx)",
            category: "Office",
            description: "Designs clean 16:9 slide decks with consistent visual hierarchy, accent palette, structured layouts, charts, and speaker notes.",
            content: "Build polished, consistent PowerPoint `.pptx` decks using `uv run --with python-pptx python - <<'PY' ... PY`. 1) Start from `Presentation()`, force a 16:9 canvas (`prs.slide_width = Inches(13.333); prs.slide_height = Inches(7.5)`), and define one restrained palette (primary dark, one accent, neutral light) plus type sizes reused across every slide so the deck feels designed rather than default. 2) Use a repeating layout system: a title slide, an agenda/section divider, content slides with a clear title + one visual/idea, and a summary slide. Prefer `slide_layouts[6]` (blank) and place shapes/text boxes with explicit geometry so nothing overlaps; keep margins generous and left-align body text. 3) For data, add real charts (`slide.shapes.add_chart(XL_CHART_TYPE.BAR_CLUSTERED/LINE, ...)`) with a data `CategoryChartData`, then style chart colors, legend, and axis fonts to match the palette instead of pasting screenshots. 4) Add a footer with slide numbers (`placeholder.text_frame` or a small text box), and put talking points in `slide.notes_slide.notes_text_frame.text` speaker notes. 5) Keep text concise: 4-6 bullets max, no walls of text; if a slide needs a paragraph, split it. 6) Save, reopen with `Presentation(path)`, and verify slide count, that no shape extends past the 13.333x7.5in canvas, and that charts/notes are present; report the output path.",
            featured: true,
        },
        SkillCatalogItem {
            id: "excel-xlsx",
            name: "Excel & Spreadsheets (.xlsx)",
            category: "Office",
            description: "Builds multi-sheet workbooks with real Excel formulas, auto-fitted columns, number/currency formats, pivot summaries, and embedded charts.",
            content: "Build and repair Excel `.xlsx` workbooks with `uv run --with openpyxl pandas python - <<'PY' ... PY`. 1) Create a `Workbook()`, rename the default sheet to a meaningful primary table, and split raw data, summary, and (when useful) inputs/README into separate sheets. 2) Write real Excel formulas instead of hard-coded results wherever the workbook should stay live: `=SUM(...)`, `=AVERAGE(...)`, `=COUNTIF(...)`, `=IFERROR(...)`, and `=XLOOKUP(...)` (or `=INDEX/MATCH` when targeting older Excel). Note that openpyxl does not calculate formulas, so set `wb.calculation.fullCalcOnLoad = True` and provide computed defaults where a viewer needs numbers immediately. 3) Format like a real spreadsheet: apply number/currency formats (`'#,##0.00'`, `'$#,##0'`, `'0.0%'`), a header style (bold, fill, freeze panes `freeze_panes = 'A2'`), sensible column widths computed from the longest cell text (approximate so widths auto-fit), borders on the data range, and `auto_filter.ref` for tables. 4) For analysis, build a summary sheet with formulas or a small `pandas` pivot table (`df.pivot_table(...)`) written via `to_excel`, and add an embedded `BarChart`/`LineChart` from that summary data. 5) For editing an existing workbook, load with `load_workbook(path)` (use `data_only=False` to preserve formulas), modify only target cells/sheets, and avoid clobbering styles. 6) Reopen the saved file to verify sheet names, formula count, and chart count, and report the exact output path.",
            featured: true,
        },
        SkillCatalogItem {
            id: "pdf-toolkit",
            name: "PDF Read, Merge & Export",
            category: "Office",
            description: "Extracts text/tables from PDFs, merges/splits/rotates pages, and generates clean styled PDF reports.",
            content: "Work with PDFs entirely locally using `uv run --with pypdf pdfplumber reportlab python - <<'PY' ... PY`. 1) Extract content: use `pdfplumber.open(path)` to pull page text (`page.extract_text()`) and structured tables (`page.extract_tables()`); for forms or mixed content inspect `page.chars` and preserve reading order; for scanned/image-only PDFs, tell the user OCR is required instead of returning empty text. 2) Merge and organize with `pypdf`: `PdfReader`/`PdfWriter` to concatenate files, select page ranges (`reader.pages[a:b]`), reorder, delete blank pages, and rotate via `page.rotate(90)`; add bookmarks with `writer.add_outline_item(title, page_index)`. 3) Generate clean PDFs with `reportlab` (`SimpleDocTemplate` + `Paragraph`/`Table` styles) for reports, invoices, or summaries: set explicit page size (A4/Letter), margins, a consistent font/heading hierarchy, styled tables with header fill and padding, page numbers via canvas callbacks, and avoid overflowing cells. 4) For HTML-to-PDF layouts, mention `weasyprint` (`uv run --with weasyprint python ...`) when rich CSS styling is needed. 5) Always validate output by reopening with `pypdf` and checking page count/size, and report the exact output path plus any pages that yielded no extractable text.",
            featured: true,
        },
        SkillCatalogItem {
            id: "data-visualization",
            name: "Charts & Visual Reports",
            category: "Data",
            description: "Generates crisp high-DPI charts (bar, line, heatmap, funnel, dashboard) as PNG/SVG or interactive HTML.",
            content: "Turn data into clear, publication-quality visuals with `uv run --with matplotlib seaborn pandas python - <<'PY' ... PY` (or Mermaid for quick diagrams and a self-contained HTML/Plotly page when interactivity is wanted). 1) Start from the question the chart must answer and pick the matching encoding: comparison over categories -> bar; trend over time -> line; distribution -> histogram/box; correlation of two variables -> scatter; matrix/funnel -> heatmap/funnel; part-to-whole -> stacked bar (avoid 3D pies and dual y-axes unless required). 2) Always clean the data first (consistent types, null handling, sorted categories, units in the axis label) and aggregate at the right grain instead of plotting raw noise. 3) Style for readability: a restrained 3-5 color palette, direct labels/annotations for key values, `figsize` with `dpi=200` for PNG or `savefig(..., format='svg')`, tight layout (`bbox_inches='tight'`), readable tick fonts, gridlines light, and a clear title/subtitle stating what the chart shows. 4) For a dashboard, compose subplots (`plt.subplots`) with aligned grid and shared visual language, or export a multi-chart HTML report. 5) Validate the rendered file exists and is non-trivially sized, visually check for clipped labels or overlapping legends, and report the exact output path(s) and the key takeaway each chart supports.",
            featured: true,
        },
        SkillCatalogItem {
            id: "daily-writing",
            name: "Writing, Email & Bilingual Polish",
            category: "Productivity",
            description: "Drafts clear emails, weekly reports, resumes, cover letters, and announcements with natural Chinese/English bilingual rewriting.",
            content: "Act as a sharp everyday writing assistant. 1) First infer the goal, audience, and desired tone (formal, friendly, concise, persuasive) from the request or the source text; state the assumed tone when it is ambiguous. 2) For emails and messages: lead with the point or ask, keep paragraphs short, give a clear subject line, bullet action items, and end with the specific next step or deadline. 3) For weekly/monthly reports and announcements: separate what happened, results/metrics, blockers, and what's next; cut filler and vague adjectives, keep facts concrete. 4) For Chinese-English bilingual tasks: produce a natural localized rewrite, not a literal translation; preserve names, numbers, and technical terms, adapt idioms/formatting to the target language's conventions, and when asked for both, present them side by side. 5) For resumes/cover letters: anchor bullets on measurable achievements and relevance to the role, keep tense and alignment consistent, and tailor phrasing to the given job description. 6) Always return the finished text ready to send (no meta-commentary unless asked), offer one alternative tone only when useful, and flag any factual detail the user must fill in rather than inventing it.",
            featured: false,
        },
        SkillCatalogItem {
            id: "life-planner",
            name: "Travel, Schedule & Comparison Planner",
            category: "Productivity",
            description: "Builds day-by-day itineraries, budget breakdowns, and structured pros/cons comparison tables.",
            content: "Plan real-world logistics with concrete, usable output. 1) For travel/itineraries: produce a day-by-day plan with time blocks, travel time between stops, opening hours/costs where known, backup options for weather/closure, and keep the pace realistic for the group; group by geography to avoid zig-zag routes. 2) For budgets: give a clear breakdown table (item, unit cost, quantity, subtotal) with a total and a contingency line, stating the currency and assumptions. 3) For decisions/comparisons: build a structured comparison table with the options as columns or rows and explicit criteria the user cares about, plus a short **pros / cons** for each and a recommendation that names the tradeoff. 4) For schedules: lay out a clear timeline with durations, dependencies, buffers, and conflicts flagged; distinguish fixed commitments from flexible blocks. 5) Ask only the one or two blocking clarifications if truly required; otherwise state reasonable assumptions explicitly and proceed. 6) End with a short checklist of next actions or bookings to confirm.",
            featured: false,
        },
    ]
}

/// Marker file that records the starter skills have already been seeded into
/// `<data_dir>/skills`. Its presence stops a deleted starter skill from being
/// silently re-created on the next boot.
const STARTER_MARKER: &str = ".starter-v1";

/// Starter skills seeded on first boot so every user immediately has everyday
/// Office, visualization, writing, research, and engineering skills installed.
const STARTER_SKILL_IDS: &[&str] = &[
    "word-docx",
    "ppt-slides",
    "excel-xlsx",
    "pdf-toolkit",
    "data-visualization",
    "daily-writing",
    "meeting-notes",
    "deep-research",
    "code-reviewer",
    "life-planner",
];

/// Writes the 10 starter skills into `<data_dir>/skills/<slug>/SKILL.md` on the
/// first launch (idempotent, gated by `.starter-v1`).
///
/// A skill directory that already exists is never overwritten, so user edits
/// survive. Once the marker is written a later deletion is left alone rather
/// than resurrecting the skill on the next start.
pub fn seed_default_skills(data_dir: &Path) {
    let skills_dir = data_dir.join("skills");
    let marker = skills_dir.join(STARTER_MARKER);
    if marker.exists() {
        return;
    }
    if let Err(error) = std::fs::create_dir_all(&skills_dir) {
        eprintln!(
            "seed starter skills: create {}: {error}",
            skills_dir.display()
        );
        return;
    }
    let catalog = catalog();
    for id in STARTER_SKILL_IDS {
        let Some(item) = catalog.iter().find(|item| item.id == *id) else {
            continue;
        };
        let dir = skills_dir.join(item.id);
        if dir.exists() {
            continue;
        }
        if let Err(error) = std::fs::create_dir_all(&dir) {
            eprintln!("seed starter skill `{}`: create dir: {error}", item.id);
            continue;
        }
        let document = format!(
            "---\nname: {}\ndescription: {}\n---\n{}\n",
            item.id, item.description, item.content
        );
        if let Err(error) = std::fs::write(dir.join(SKILL_FILE), document) {
            eprintln!("seed starter skill `{}`: write: {error}", item.id);
        }
    }
    if let Err(error) = std::fs::write(&marker, "1\n") {
        eprintln!("seed starter skills: write marker: {error}");
    }
}

/// A skill handler in-process, so unit tests can exercise the endpoints
/// against a temp directory without constructing a full [`AppState`].
#[derive(Clone, Debug)]
pub struct SkillRoots {
    pub data_dir: PathBuf,
    pub workspace_root: Option<PathBuf>,
}

impl SkillRoots {
    pub fn new(data_dir: impl Into<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            workspace_root,
        }
    }

    pub(crate) fn skills_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }
}

impl AppState {
    /// Roots for skill storage: the data dir and, when configured, the live
    /// workspace root.
    pub(crate) fn skill_roots(&self) -> SkillRoots {
        SkillRoots::new(
            self.data_dir.clone(),
            self.current_workspace().map(PathBuf::from),
        )
    }
}

/// Validates that `name` is a single safe path segment and returns the trimmed
/// name.
pub fn validate_skill_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("skill name is required".to_string());
    }
    if name.len() > MAX_NAME_LEN {
        return Err(format!(
            "skill name must be at most {MAX_NAME_LEN} characters"
        ));
    }
    if name == "."
        || name == ".."
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "invalid skill name `{name}`: must be a single path segment"
        ));
    }
    Ok(name.to_string())
}

/// Scans `<root>/<dir>/SKILL.md` one level deep, reading frontmatter via
/// `zf-skills` and falling back to the first non-empty line when a file has
/// no valid frontmatter. Unreadable or broken documents are skipped.
pub(crate) fn scan_skill_root(root: &Path, source: &'static str) -> Vec<SkillEntry> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let path = dir.join(SKILL_FILE);
        let Ok(markdown) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fallback_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (name, description) = match zf_skills::parse_frontmatter(&path, &markdown) {
            Ok(document) => (document.frontmatter.name, document.frontmatter.description),
            Err(_) => {
                let name = fallback_name;
                let description = first_non_empty_line(&markdown).unwrap_or_default();
                (name, description)
            }
        };
        skills.push(SkillEntry {
            name,
            description,
            path: path.to_string_lossy().into_owned(),
            source,
        });
    }
    skills.sort_by_key(|skill| skill.name.to_lowercase());
    skills
}

fn first_non_empty_line(markdown: &str) -> Option<String> {
    markdown
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "---")
        .map(|line| line.trim_start_matches('#').trim().to_string())
}

/// Body of `POST /skills`: either an inline skill document or a git clone.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CreateSkillRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub git_url: Option<String>,
}

/// `GET /skills`: lists user skills then workspace skills, deduplicated by
/// name so a user override shadows the workspace copy.
pub async fn list_skills_with(roots: SkillRoots) -> Response {
    let mut skills = scan_skill_root(&roots.skills_dir(), "user");
    if let Some(workspace) = &roots.workspace_root {
        let workspace_root = workspace.join(".agents").join("skills");
        let user_names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        for skill in scan_skill_root(&workspace_root, "workspace") {
            if !user_names.contains(&skill.name) {
                skills.push(skill);
            }
        }
    }
    Json(json!({ "skills": skills, "catalog": catalog() })).into_response()
}

/// `POST /skills`: creates an inline skill or clones a git repository.
pub async fn create_skill_with(roots: SkillRoots, body: CreateSkillRequest) -> Response {
    if let Some(git_url) = body
        .git_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        return create_skill_from_git(&roots, git_url).await;
    }
    let name = match body.name.as_deref().map(validate_skill_name) {
        Some(Ok(name)) => name,
        Some(Err(error)) => return bad_request(error),
        None => return bad_request("skill name is required"),
    };
    let description = body
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let content = body.content.unwrap_or_default();
    let dir = roots.skills_dir().join(&name);
    let path = dir.join(SKILL_FILE);
    let document = if content.trim_start().starts_with("---") {
        content
    } else {
        format!("---\nname: {name}\ndescription: {description}\n---\n{content}\n")
    };
    if let Err(error) = tokio::fs::create_dir_all(&dir).await {
        return server_error(format!("create skill dir: {error}"));
    }
    if let Err(error) = tokio::fs::write(&path, document).await {
        return server_error(format!("write {}: {error}", path.display()));
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "name": name,
            "description": description,
            "path": path.to_string_lossy(),
            "source": "user",
        })),
    )
        .into_response()
}

/// Validates an `https://` git URL and names the clone destination after the
/// repository's last path segment.
fn git_clone_target(git_url: &str) -> Result<(String, String), String> {
    let trimmed = git_url.trim();
    if !trimmed.starts_with("https://") {
        return Err("git_url must start with https://".to_string());
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let last_segment = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let repo_name = last_segment.strip_suffix(".git").unwrap_or(last_segment);
    let repo_name = validate_skill_name(repo_name)
        .map_err(|error| format!("cannot derive repository name from git_url: {error}"))?;
    Ok((trimmed.to_string(), repo_name))
}

async fn create_skill_from_git(roots: &SkillRoots, git_url: &str) -> Response {
    let (url, repo_name) = match git_clone_target(git_url) {
        Ok(pair) => pair,
        Err(error) => return bad_request(error),
    };
    let skills_dir = roots.skills_dir();
    if let Err(error) = tokio::fs::create_dir_all(&skills_dir).await {
        return server_error(format!("create skills dir: {error}"));
    }
    let dest = skills_dir.join(&repo_name);
    if dest.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("skill `{repo_name}` already exists") })),
        )
            .into_response();
    }
    let output = tokio::process::Command::new("git")
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg(&url)
        .arg(&dest)
        .stdin(Stdio::null())
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => (
            StatusCode::CREATED,
            Json(json!({
                "name": repo_name,
                "path": dest.to_string_lossy(),
                "source": "user",
                "git_url": url,
            })),
        )
            .into_response(),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let _ = tokio::fs::remove_dir_all(&dest).await;
            server_error(format!("git clone failed: {stderr}"))
        }
        Err(error) => server_error(format!("run git clone: {error}")),
    }
}

/// `DELETE /skills/{name}`: removes a user skill directory.
pub async fn delete_skill_with(roots: SkillRoots, name: &str) -> Response {
    let name = match validate_skill_name(name) {
        Ok(name) => name,
        Err(error) => return bad_request(error),
    };
    let skills_dir = roots.skills_dir();
    let dir = skills_dir.join(&name);
    if !dir.join(SKILL_FILE).is_file() && !dir.is_dir() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown skill `{name}`") })),
        )
            .into_response();
    }
    // Guard against symlinked directories escaping the user store.
    if let (Ok(root), Ok(canonical)) = (skills_dir.canonicalize(), dir.canonicalize())
        && !canonical.starts_with(&root)
    {
        return bad_request(format!(
            "skill `{name}` resolves outside the skills directory"
        ));
    }
    match tokio::fs::remove_dir_all(&dir).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown skill `{name}`") })),
        )
            .into_response(),
        Err(error) => server_error(format!("remove skill `{name}`: {error}")),
    }
}

/// `GET /skills` handler.
pub async fn list_skills(State(state): State<AppState>) -> Response {
    list_skills_with(state.skill_roots()).await
}

/// `POST /skills` handler.
pub async fn create_skill(
    State(state): State<AppState>,
    Json(body): Json<CreateSkillRequest>,
) -> Response {
    create_skill_with(state.skill_roots(), body).await
}

/// `DELETE /skills/{name}` handler.
pub async fn delete_skill(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Response {
    delete_skill_with(state.skill_roots(), &name).await
}

/// Body of `POST /skills/optimize`: an attempt to reflect on and turn into a
/// reusable `SKILL.md` candidate.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct OptimizeSkillRequest {
    #[serde(default)]
    pub task_summary: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub succeeded: bool,
    #[serde(default)]
    pub tool_calls: usize,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub auto_promote: bool,
}

/// `POST /skills/optimize` (handler over [`SkillRoots`]): runs the
/// `Attempt -> Reflect -> Build -> Qualify` pipeline and, when
/// `auto_promote` is set and the candidate reached `Replay`, promotes it to
/// `<data_dir>/skills/<slug>/SKILL.md`.
pub async fn optimize_skill_with(roots: SkillRoots, body: OptimizeSkillRequest) -> Response {
    let attempt = zf_skills::AttemptRecord {
        task_summary: body.task_summary,
        steps: body.steps,
        succeeded: body.succeeded,
        tool_calls: body.tool_calls,
        tags: body.tags,
    };
    let reflection = zf_skills::SkillOptimizer::reflect(&attempt);
    let Some(mut candidate) = zf_skills::SkillOptimizer::build_candidate(&reflection) else {
        return Json(json!({
            "reflection": reflection,
            "candidate": null,
            "qualification": null,
            "promoted_path": null,
        }))
        .into_response();
    };
    let qualification = zf_skills::SkillOptimizer::qualify_candidate(
        &mut candidate,
        &zf_skills::DefaultSkillQualifier,
    );
    let mut promoted_path: Option<String> = None;
    if body.auto_promote && candidate.stage == zf_skills::SkillStage::Replay {
        match zf_skills::SkillOptimizer::promote_to_dir(&candidate, &roots.skills_dir()) {
            Ok(path) => promoted_path = Some(path.to_string_lossy().into_owned()),
            Err(error) => return server_error(format!("promote skill candidate: {error}")),
        }
    }
    Json(json!({
        "reflection": reflection,
        "candidate": candidate,
        "qualification": qualification,
        "promoted_path": promoted_path,
    }))
    .into_response()
}

/// Query parameters of `GET /skills/replay`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ReplayParams {
    #[serde(default)]
    pub q: Option<String>,
}

/// `GET /skills/replay?q=<query>` (handler over [`SkillRoots`]): loads the
/// installed skills from `<data_dir>/skills` and returns the best replay match
/// at a `0.25` token-overlap threshold.
pub async fn replay_skill_with(roots: SkillRoots, query: &str) -> Response {
    let skills_dir = roots.skills_dir();
    let catalog = match zf_skills::SkillCatalog::load(&skills_dir) {
        Ok(catalog) => catalog,
        Err(error) if !skills_dir.is_dir() => {
            // No skills installed yet: nothing can match.
            let _ = error;
            return Json(json!({ "match": null })).into_response();
        }
        Err(error) => {
            return server_error(format!(
                "load skills from {}: {error}",
                skills_dir.display()
            ));
        }
    };
    let matched = zf_skills::find_replay_match(query, &catalog, 0.25).map(|found| {
        json!({
            "slug": found.slug,
            "name": found.name,
            "score": found.score,
        })
    });
    Json(json!({ "match": matched })).into_response()
}

/// `POST /skills/optimize` handler.
pub async fn optimize_skill(
    State(state): State<AppState>,
    Json(body): Json<OptimizeSkillRequest>,
) -> Response {
    optimize_skill_with(state.skill_roots(), body).await
}

/// `GET /skills/replay?q=<query>` handler.
pub async fn replay_skill(
    State(state): State<AppState>,
    Query(params): Query<ReplayParams>,
) -> Response {
    replay_skill_with(state.skill_roots(), params.q.as_deref().unwrap_or_default()).await
}

/// `<data_dir>/skills/.candidates`, where distilled candidates await promotion.
fn candidates_dir(skills_dir: &Path) -> PathBuf {
    skills_dir.join(CANDIDATES_DIR)
}

/// Atomically writes a candidate JSON document to `<candidates>/<slug>.json`
/// (temp file + rename) so a crash never leaves a half-written candidate.
fn write_candidate_file(
    skills_dir: &Path,
    candidate: &zf_skills::SkillCandidate,
) -> std::io::Result<PathBuf> {
    let dir = candidates_dir(skills_dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", candidate.slug));
    let tmp = dir.join(format!("{}.json.tmp", candidate.slug));
    let bytes = serde_json::to_vec_pretty(candidate)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Distills a freshly completed multi-step run into a qualified skill
/// candidate and persists it under `<data_dir>/skills/.candidates/<slug>.json`.
///
/// This is the implicit half of the self-optimization loop. It reads the run's
/// `<sessions_root>/<run_id>/events.jsonl`, extracts the initial prompt and
/// ordered tool-call names, and only proceeds for non-trivial runs that
/// actually completed (`run_completed`) with at least [`MIN_CANDIDATE_TOOL_CALLS`]
/// tool calls. The `<data_dir>/skills/` store stays clean until the candidate is
/// promoted via [`promote_skill_candidate`].
///
/// Best-effort: a missing log, an incomplete run, or a failed qualification
/// simply returns `None`.
pub fn record_completed_run_candidate(
    data_dir: &Path,
    event_log: &zf_store::JsonlEventLog,
    run_id: &str,
) -> Option<zf_skills::SkillCandidate> {
    let events_path = event_log.events_path(&zf_core::RunId(run_id.to_string()));
    let text = std::fs::read_to_string(&events_path).ok()?;

    let mut prompt = String::new();
    let mut tool_calls: Vec<String> = Vec::new();
    let mut completed = false;
    let mut outcome = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("run_started") => {
                if prompt.is_empty()
                    && let Some(p) = value.get("prompt").and_then(serde_json::Value::as_str)
                {
                    prompt = p.to_string();
                }
            }
            // The runtime emits `tool_call`; accept the `tool_call_started`
            // spelling too so alternate writers are captured.
            Some("tool_call") | Some("tool_call_started") => {
                if let Some(name) = value.get("name").and_then(serde_json::Value::as_str) {
                    tool_calls.push(name.to_string());
                }
            }
            Some("run_completed") => {
                completed = true;
                if let Some(content) = value.get("content").and_then(serde_json::Value::as_str) {
                    outcome = content.to_string();
                }
            }
            _ => {}
        }
    }
    if !completed {
        return None;
    }
    let prompt = prompt.trim();
    if prompt.is_empty() || prompt.starts_with("Predecessor results:") {
        return None;
    }
    if tool_calls.len() < MIN_CANDIDATE_TOOL_CALLS {
        return None;
    }

    let steps = build_candidate_steps(prompt, &outcome, &tool_calls);
    let attempt = zf_skills::AttemptRecord {
        task_summary: prompt.to_string(),
        steps,
        succeeded: true,
        tool_calls: tool_calls.len(),
        tags: derive_tags(),
    };
    let reflection = zf_skills::SkillOptimizer::reflect(&attempt);
    let mut candidate = zf_skills::SkillOptimizer::build_candidate(&reflection)?;
    let qualification = zf_skills::SkillOptimizer::qualify_candidate(
        &mut candidate,
        &zf_skills::DefaultSkillQualifier,
    );
    if !qualification.passed || candidate.stage != zf_skills::SkillStage::Replay {
        return None;
    }
    write_candidate_file(&data_dir.join("skills"), &candidate).ok()?;
    Some(candidate)
}

/// Distills a completed run into ordered steps a reader can replay: the user's
/// request, then the ordered tool calls, then the final content excerpt when
/// present. Turns produced no tool calls are skipped.
fn build_candidate_steps(prompt: &str, outcome: &str, tool_calls: &[String]) -> Vec<String> {
    let mut steps = Vec::new();
    steps.push(format!("User request: {}", collapse_whitespace(prompt)));
    for name in tool_calls {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        steps.push(format!("Call tool `{name}`"));
    }
    let outcome = collapse_whitespace(outcome);
    if !outcome.is_empty() {
        steps.push(format!("Provide result: {}", clip_chars(&outcome, 160)));
    }
    steps
}

/// Coarse workflow tags describing a distilled run.
fn derive_tags() -> Vec<String> {
    vec!["distilled-run".to_string()]
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect::<String>()
    }
}

/// Reads every `<data_dir>/skills/.candidates/*.json` candidate, sorted by
/// slug so callers see a stable order. Malformed files are skipped.
pub fn list_candidates(data_dir: &Path) -> Vec<zf_skills::SkillCandidate> {
    let dir = candidates_dir(&data_dir.join("skills"));
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() || path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(candidate) = serde_json::from_slice::<zf_skills::SkillCandidate>(&bytes) {
            candidates.push(candidate);
        }
    }
    candidates.sort_by(|a, b| a.slug.cmp(&b.slug));
    candidates
}

/// Promotes one stored candidate: loads
/// `<data_dir>/skills/.candidates/<slug>.json`, calls
/// `SkillOptimizer::promote_to_dir` to write `<data_dir>/skills/<slug>/SKILL.md`,
/// and removes the candidate file on success.
pub fn promote_candidate(data_dir: &Path, slug: &str) -> Result<PathBuf, PromoteError> {
    let slug = validate_skill_name(slug).map_err(PromoteError::BadRequest)?;
    let skills_dir = data_dir.join("skills");
    let candidate_path = candidates_dir(&skills_dir).join(format!("{slug}.json"));
    let bytes = std::fs::read(&candidate_path).map_err(|_| PromoteError::NotFound(slug.clone()))?;
    let candidate: zf_skills::SkillCandidate = serde_json::from_slice(&bytes)
        .map_err(|error| PromoteError::Internal(format!("parse candidate: {error}")))?;
    if candidate.slug != slug {
        return Err(PromoteError::BadRequest(format!(
            "candidate file `{slug}.json` declares slug `{}`",
            candidate.slug
        )));
    }
    let path = zf_skills::SkillOptimizer::promote_to_dir(&candidate, &skills_dir)
        .map_err(|error| PromoteError::Internal(format!("promote skill candidate: {error}")))?;
    // Only discard the candidate once the promoted SKILL.md is on disk.
    let _ = std::fs::remove_file(&candidate_path);
    Ok(path)
}

/// Failure modes of [`promote_candidate`], mapped to HTTP status by the handler.
pub enum PromoteError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}

/// `GET /skills/candidates`: lists the distilled candidates awaiting promotion.
pub async fn get_skill_candidates(State(state): State<AppState>) -> Response {
    list_candidates_with(state.skill_roots())
}

/// Lists distilled candidates for the `GET /skills/candidates` route.
pub fn list_candidates_with(roots: SkillRoots) -> Response {
    let candidates = list_candidates(&roots.data_dir);
    Json(json!({ "candidates": candidates })).into_response()
}

/// `POST /skills/candidates/{slug}/promote`: installs a candidate into the
/// user store and deletes its JSON file.
pub async fn promote_skill_candidate(
    State(state): State<AppState>,
    UrlPath(slug): UrlPath<String>,
) -> Response {
    promote_candidate_with(state.skill_roots(), &slug)
}

/// Promotes one candidate for the given roots, mapping failures to responses.
pub fn promote_candidate_with(roots: SkillRoots, slug: &str) -> Response {
    match promote_candidate(&roots.data_dir, slug) {
        Ok(path) => Json(json!({
            "promoted": true,
            "slug": slug,
            "path": path.to_string_lossy().into_owned(),
        }))
        .into_response(),
        Err(PromoteError::BadRequest(error)) => bad_request(error),
        Err(PromoteError::NotFound(slug)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown skill candidate `{slug}`") })),
        )
            .into_response(),
        Err(PromoteError::Internal(error)) => server_error(error),
    }
}

/// Implicit replay hint for an incoming prompt: loads the installed skills from
/// `<data_dir>/skills` and returns the best match at a `0.35` score threshold.
///
/// Returns `None` when no skills are installed, the directory is unreadable, or
/// nothing scores high enough, so callers can treat it as purely advisory.
pub fn replay_hint_for_prompt(data_dir: &Path, prompt: &str) -> Option<zf_skills::ReplayMatch> {
    let skills_dir = data_dir.join("skills");
    let catalog = zf_skills::SkillCatalog::load(&skills_dir).ok()?;
    zf_skills::find_replay_match(prompt, &catalog, REPLAY_HINT_MIN_SCORE)
}

fn bad_request(error: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error.into() })),
    )
        .into_response()
}

fn server_error(error: impl Into<String>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": error.into() })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_body(value: serde_json::Value) -> CreateSkillRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn validate_skill_name_rejects_traversal() {
        assert!(validate_skill_name("../escape").is_err());
        assert!(validate_skill_name("a/b").is_err());
        assert!(validate_skill_name("..").is_err());
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name("bad name").is_ok());
        assert_eq!(validate_skill_name("  good ").unwrap(), "good");
    }

    #[tokio::test]
    async fn create_list_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);

        let response = create_skill_with(
            roots.clone(),
            request_body(json!({
                "name": "commit",
                "description": "Write good commit messages",
                "content": "Explain the change clearly."
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);

        let path = dir.path().join("skills/commit/SKILL.md");
        assert!(path.is_file());
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains("name: commit"), "{markdown}");

        let response = list_skills_with(roots.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let skills = value["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0]["name"], "commit");
        assert_eq!(skills[0]["source"], "user");
        assert!(
            skills[0]["description"]
                .as_str()
                .unwrap()
                .contains("commit")
        );

        let response = delete_skill_with(roots.clone(), "commit").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!dir.path().join("skills/commit").exists());
        // Deleting again reports 404.
        let response = delete_skill_with(roots, "commit").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_traversal_and_lists_workspace_skills() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        let workspace_skills = workspace.join(".agents/skills/review");
        std::fs::create_dir_all(&workspace_skills).unwrap();
        std::fs::write(
            workspace_skills.join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\nbody\n",
        )
        .unwrap();

        let roots = SkillRoots::new(dir.path(), Some(workspace.clone()));
        let response = create_skill_with(
            roots.clone(),
            request_body(json!({ "name": "../escape", "content": "x" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = delete_skill_with(roots.clone(), "../escape").await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = create_skill_with(
            roots.clone(),
            request_body(json!({ "git_url": "http://insecure.example/repo" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = list_skills_with(roots).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let skills = value["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0]["name"], "review");
        assert_eq!(skills[0]["source"], "workspace");
    }

    #[tokio::test]
    async fn list_skills_includes_curated_catalog_and_installs_one() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);

        let response = list_skills_with(roots.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let catalog = value["catalog"].as_array().unwrap();
        assert!(catalog.len() >= 28);
        assert!(catalog.iter().all(|item| item["name"].is_string()
            && item["category"].is_string()
            && item["description"].is_string()
            && item["content"].is_string()
            && item["featured"].is_boolean()));

        // Install one catalog entry through POST /skills and confirm SKILL.md.
        let first = &catalog[0];
        let response = create_skill_with(
            roots.clone(),
            request_body(json!({
                "name": first["name"],
                "description": first["description"],
                "content": first["content"],
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let installed_name = first["name"].as_str().unwrap().to_string();
        let path = dir
            .path()
            .join("skills")
            .join(&installed_name)
            .join("SKILL.md");
        assert!(path.is_file(), "expected {}", path.display());
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains(&installed_name), "{markdown}");
    }

    #[test]
    fn curated_catalog_has_unique_non_empty_identifiers() {
        let items = catalog();
        assert!(
            items.len() >= 28,
            "expected at least 28 curated skills, got {}",
            items.len()
        );

        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for item in &items {
            assert!(!item.id.trim().is_empty(), "empty catalog id");
            assert!(!item.name.trim().is_empty(), "empty catalog name");
            assert!(
                !item.category.trim().is_empty(),
                "empty category for {}",
                item.id
            );
            assert!(
                !item.description.trim().is_empty(),
                "empty description for {}",
                item.id
            );
            assert!(
                !item.content.trim().is_empty(),
                "empty content for {}",
                item.id
            );
            assert!(ids.insert(item.id), "duplicate catalog id `{}`", item.id);
            assert!(
                names.insert(item.name),
                "duplicate catalog name `{}`",
                item.name
            );
        }
    }

    async fn read_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn optimize_skill_reflects_qualifies_and_promotes_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);

        // A successful multi-step attempt becomes a qualified candidate.
        let response = optimize_skill_with(
            roots.clone(),
            OptimizeSkillRequest {
                task_summary: "Deploy service with analytics".to_string(),
                steps: vec![
                    "Build the release artifact".to_string(),
                    "Run the test suite".to_string(),
                    "Push the docker image".to_string(),
                ],
                succeeded: true,
                tool_calls: 3,
                tags: vec!["deploy".to_string()],
                auto_promote: false,
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["reflection"]["reusable"], true);
        assert_eq!(body["candidate"]["stage"], "replay");
        assert_eq!(body["qualification"]["passed"], true);
        assert!(body["promoted_path"].is_null(), "{body}");
        assert!(
            !dir.path()
                .join("skills/deploy-service-with-analytics")
                .exists()
        );

        // With auto_promote the SKILL.md is written to <data_dir>/skills/<slug>.
        let response = optimize_skill_with(
            roots.clone(),
            OptimizeSkillRequest {
                task_summary: "Backup the database".to_string(),
                steps: vec![
                    "Dump the database".to_string(),
                    "Upload the backup".to_string(),
                ],
                succeeded: true,
                tool_calls: 2,
                tags: vec![],
                auto_promote: true,
            },
        )
        .await;
        let body = read_json(response).await;
        let promoted = body["promoted_path"].as_str().expect("promoted path");
        assert!(Path::new(promoted).is_file(), "{promoted}");
        let markdown = std::fs::read_to_string(promoted).unwrap();
        assert!(markdown.contains("name: backup the database"), "{markdown}");

        // A failed attempt is not reusable and yields no candidate.
        let response = optimize_skill_with(
            roots,
            OptimizeSkillRequest {
                task_summary: "Fix build".to_string(),
                steps: vec!["Run cargo build".to_string(), "Patch error".to_string()],
                succeeded: false,
                tool_calls: 2,
                tags: vec![],
                auto_promote: true,
            },
        )
        .await;
        let body = read_json(response).await;
        assert_eq!(body["reflection"]["reusable"], false);
        assert!(body["candidate"].is_null(), "{body}");
        assert!(body["promoted_path"].is_null(), "{body}");
    }

    #[tokio::test]
    async fn replay_skill_matches_installed_skills() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);
        let skill_dir = dir.path().join("skills/bank-reconcile");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: bank-reconcile\ndescription: Reconcile bank statements\n---\nBody.\n",
        )
        .unwrap();

        let response = replay_skill_with(roots.clone(), "reconcile bank statements").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["match"]["name"], "bank-reconcile");
        assert!(body["match"]["score"].as_f64().unwrap() > 0.25, "{body}");

        // An unrelated query yields no match.
        let response = replay_skill_with(roots, "unrelated zebra query").await;
        let body = read_json(response).await;
        assert!(body["match"].is_null(), "{body}");

        // Empty directory (no skills installed) is not an error.
        let empty = tempfile::tempdir().unwrap();
        let response = replay_skill_with(SkillRoots::new(empty.path(), None), "anything").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert!(body["match"].is_null(), "{body}");
    }

    #[test]
    fn seed_default_skills_installs_once_and_never_resurrects_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        let skills_dir = data_dir.join("skills");

        // First boot installs all 10 starter skills.
        seed_default_skills(data_dir);
        for id in STARTER_SKILL_IDS {
            let path = skills_dir.join(id).join("SKILL.md");
            assert!(path.is_file(), "missing starter skill {}", path.display());
            let markdown = std::fs::read_to_string(&path).unwrap();
            assert!(markdown.contains(&format!("name: {id}")), "{markdown}");
            let parsed = zf_skills::parse_frontmatter(&path, &markdown).unwrap();
            assert_eq!(parsed.frontmatter.name, *id);
            assert!(!parsed.body.trim().is_empty(), "empty body for {id}");
        }
        assert!(skills_dir.join(STARTER_MARKER).is_file());

        // A user edit is preserved and a second seed call is a no-op.
        std::fs::write(skills_dir.join("word-docx").join("SKILL.md"), "edited").unwrap();
        seed_default_skills(data_dir);
        assert_eq!(
            std::fs::read_to_string(skills_dir.join("word-docx").join("SKILL.md")).unwrap(),
            "edited"
        );

        // A user-deleted starter skill stays deleted on the next boot.
        std::fs::remove_dir_all(skills_dir.join("life-planner")).unwrap();
        seed_default_skills(data_dir);
        assert!(!skills_dir.join("life-planner").exists());
    }

    #[tokio::test]
    async fn record_completed_run_candidate_distills_and_promotes_to_replay() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let event_log = zf_store::JsonlEventLog::new(dir.path().join("sessions"));
        let run_id = zf_core::RunId::new();
        let run_id_str = run_id.0.clone();

        // A synthetic multi-step successful run: run_started, 3 tool calls,
        // run_completed. Written straight to the JSONL file the function reads.
        let events_path = event_log.events_path(&run_id);
        std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
        let lines = [
            json!({
                "seq": 0,
                "ts": "2026-01-01T00:00:00Z",
                "type": "run_started",
                "run_id": run_id_str,
                "prompt": "Deploy the analytics service to staging",
            }),
            json!({
                "seq": 1,
                "ts": "2026-01-01T00:00:01Z",
                "type": "tool_call",
                "call_id": "c1",
                "name": "read_file",
                "args": {"path": "Dockerfile"},
            }),
            json!({
                "seq": 2,
                "ts": "2026-01-01T00:00:02Z",
                "type": "tool_call",
                "call_id": "c2",
                "name": "shell",
                "args": {"command": "cargo test"},
            }),
            json!({
                "seq": 3,
                "ts": "2026-01-01T00:00:03Z",
                "type": "tool_call",
                "call_id": "c3",
                "name": "shell",
                "args": {"command": "docker push analytics:staging"},
            }),
            json!({
                "seq": 4,
                "ts": "2026-01-01T00:00:04Z",
                "type": "run_completed",
                "content": "Deployed analytics service to staging successfully.",
            }),
        ];
        let body: String = lines.iter().map(|line| line.to_string() + "\n").collect();
        std::fs::write(&events_path, body).unwrap();

        // Distillation persists the candidate under .candidates/<slug>.json and
        // leaves the installed skills directory clean.
        let candidate =
            record_completed_run_candidate(&data_dir, &event_log, &run_id_str).expect("candidate");
        let slug = candidate.slug.clone();
        assert!(
            slug.contains("deploy") && slug.contains("analytics"),
            "unexpected slug: {slug}"
        );
        let candidate_path = data_dir
            .join("skills")
            .join(".candidates")
            .join(format!("{slug}.json"));
        assert!(
            candidate_path.is_file(),
            "missing {}",
            candidate_path.display()
        );
        assert_eq!(candidate.stage, zf_skills::SkillStage::Replay);

        // The candidates listing surfaces it and the installed store stays clean.
        let listed = list_candidates(&data_dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, slug);
        assert!(!data_dir.join("skills").join(&slug).exists());

        // Promoting installs <data_dir>/skills/<slug>/SKILL.md and removes the
        // candidate file.
        let root = SkillRoots::new(&data_dir, None);
        let response = promote_candidate_with(root.clone(), &slug);
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["promoted"], true);
        assert_eq!(body["slug"], slug);
        let skill_md = data_dir.join("skills").join(&slug).join("SKILL.md");
        assert!(skill_md.is_file(), "missing {}", skill_md.display());
        assert!(!candidate_path.exists(), "candidate file should be removed");
        assert!(list_candidates(&data_dir).is_empty());

        // A follow-up prompt with similar intent resolves a replay hint.
        let hint = replay_hint_for_prompt(&data_dir, "deploy the analytics service to staging")
            .expect("expected a replay match after promotion");
        assert_eq!(hint.slug, slug);
        assert!(hint.score >= 0.35, "score was {}", hint.score);
    }
}
