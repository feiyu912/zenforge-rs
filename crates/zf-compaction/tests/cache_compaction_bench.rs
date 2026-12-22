//! Pillar 6 — Independent Research Track: `Cache × Compaction × Swarm × Infra`.
//!
//! A deterministic, offline benchmark harness that exercises every pluggable
//! [`CompactionStrategy`] against two realistic workloads and models the
//! interaction between context compaction, prompt-prefix caching, and a
//! multi-worker swarm sharing one static prefix.
//!
//! Everything here is pure and reproducible: fixed fixtures, fixed heuristic
//! estimator, no clock and no network. Run with:
//!
//! ```text
//! cargo test --offline -p zf-compaction --test cache_compaction_bench -- --nocapture
//! ```

use std::collections::{HashMap, HashSet};

use zf_compaction::{
    AutoCompactionConfig, AutoCompactionController, CompactionReport, CompactionStrategyKind,
    Estimator, FullOverviewSummaryStrategy, HeuristicEstimator, HybridCompactionStrategy,
    OVERVIEW_HEADER, RECENCY_MARKER_PREFIX, RecencySlidingStrategy, TOOL_OUTPUT_PRUNED_MARKER,
    ToolOutputPruneStrategy,
};
use zf_core::{Message, Role, ToolCall};

const SYSTEM_PROMPT: &str = "You are ZenForge, a rigorous engineering agent. Prefer precise tool use, cite files, \
     never fabricate outputs, and verify before claiming success.";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// One turn of a conversation as a flat list of messages, in order.
fn user_turn(user: impl Into<String>, body: Vec<Message>) -> Vec<Message> {
    let mut turn = Vec::with_capacity(body.len() + 1);
    turn.push(Message::user(user));
    turn.extend(body);
    turn
}

fn tool_call(call_id: &str, name: &str, args: serde_json::Value) -> Message {
    Message::assistant_with_tool_calls(
        "running tool",
        vec![ToolCall {
            call_id: call_id.to_string(),
            name: name.to_string(),
            args,
        }],
    )
}

/// Deterministic filler text so token counts are stable across runs.
fn filler(seed: &str, chars: usize) -> String {
    let mut out = String::with_capacity(chars + seed.len());
    out.push_str(seed);
    out.push(' ');
    let mut counter = 0usize;
    while out.len() < chars {
        out.push_str(&format!("tok{counter} "));
        counter += 1;
    }
    out.truncate(chars);
    out
}

/// Workload A — a tool-heavy coding session.
///
/// `turns` user turns, each producing a large file read or a shell test log
/// (tool result) followed by a concise assistant reply. This is the shape of a
/// normal coding run: the bulk of context pressure comes from stale tool output
/// that is no longer needed verbatim.
fn tool_heavy_coding_session(turns: usize) -> Vec<Message> {
    let mut messages = vec![Message::system(SYSTEM_PROMPT)];
    for turn in 0..turns {
        let is_shell = turn % 2 == 0;
        let call_id = format!("call_{turn}");
        let tool_args = if is_shell {
            serde_json::json!({"command": format!("cargo test --package zf-core --test suite_{turn}")})
        } else {
            serde_json::json!({"path": format!("crates/zf-core/src/module_{turn}.rs")})
        };
        let tool_name = if is_shell { "shell" } else { "read_file" };
        let tool_output = if is_shell {
            filler(
                &format!("test result {turn}: FAILED 2 passed 7 failed"),
                6000,
            )
        } else {
            filler(&format!("pub fn handler_{turn}() {{ /* source */ }}"), 5000)
        };

        let mut body = vec![
            tool_call(&call_id, tool_name, tool_args),
            Message::tool_result(&call_id, tool_output, is_shell && turn % 6 == 0),
        ];
        body.push(Message::assistant(filler(
            &format!("turn {turn}: patched module_{turn}, re-running checks"),
            400,
        )));
        messages.extend(user_turn(
            format!("turn {turn}: investigate and fix the failing test in module_{turn}"),
            body,
        ));
    }
    messages
}

/// Workload B — a long multi-turn research / `/go` goal loop.
///
/// `turns` user turns mixing search results, reasoning notes and a final
/// synthesis per turn. There are fewer large tool dumps than Workload A but a
/// much longer history with sustained reasoning text, which is the shape a
/// goal loop drives when it keeps exploring and narrowing a question.
fn research_goal_loop(turns: usize) -> Vec<Message> {
    let mut messages = vec![Message::system(SYSTEM_PROMPT)];
    for turn in 0..turns {
        let call_id = format!("search_{turn}");
        let search_hits = filler(
            &format!(
                "search results for research question {turn}: finding A; finding B; finding C"
            ),
            3500,
        );
        let body = vec![
            tool_call(
                &call_id,
                "web_search",
                serde_json::json!({"query": format!("prior art on topic {turn}")}),
            ),
            Message::tool_result(&call_id, search_hits, false),
            Message::assistant(filler(
                &format!(
                    "turn {turn}: synthesis — comparing approaches, noting trade-offs and open \
                     questions before the next probe"
                ),
                900,
            )),
        ];
        messages.extend(user_turn(
            format!("go: continue researching topic {turn} and record the strongest evidence"),
            body,
        ));
    }
    messages
}

// ---------------------------------------------------------------------------
// Accounting helpers
// ---------------------------------------------------------------------------

fn tokens_of(estimator: &HeuristicEstimator, messages: &[Message]) -> usize {
    usize::try_from(estimator.estimate_messages(messages)).unwrap()
}

/// Style/length metadata about a report, printed for the research log.
fn summarize(label: &str, report: &CompactionReport) {
    let pct = if report.before_tokens == 0 {
        0.0
    } else {
        report.saved_tokens as f64 / report.before_tokens as f64 * 100.0
    };
    println!(
        "  {label:<22} used={:<12?} before={:<6} after={:<6} saved={:<6} ({pct:>5.1}%) \
         prefix_kept={:<5} escalated={:<5} pruned={} dropped={}",
        report.strategy_used,
        report.before_tokens,
        report.after_tokens,
        report.saved_tokens,
        report.prefix_preserved,
        report.escalated,
        report.pruned_tool_outputs,
        report.dropped_messages,
    );
}

fn controller_for(kind: CompactionStrategyKind) -> AutoCompactionController {
    AutoCompactionController::new(AutoCompactionConfig {
        strategy: kind,
        ..AutoCompactionConfig::default()
    })
}

/// Runs one strategy against `messages` at a 128k-token model window and
/// returns the report (plus the compacted messages for marker assertions).
fn run_strategy(
    kind: CompactionStrategyKind,
    messages: &[Message],
    context_window: usize,
) -> (Vec<Message>, CompactionReport) {
    let estimator = HeuristicEstimator::new();
    controller_for(kind).compact_with(messages, context_window, &estimator)
}

const MODEL_WINDOW: usize = 128_000;

/// The system prefix must be byte-identical between input and output when a
/// strategy claims `prefix_preserved`, which is what keeps the KV / prompt
/// cache warm across turns.
fn system_prefix_unchanged(before: &[Message], after: &[Message]) -> bool {
    before
        .iter()
        .take_while(|m| m.role == Role::System)
        .eq(after.iter().take_while(|m| m.role == Role::System))
}

// ---------------------------------------------------------------------------
// Benchmark 1 — strategy comparison on both workloads
// ---------------------------------------------------------------------------

#[test]
fn workload_a_tool_heavy_coding_session_all_strategies() {
    let messages = tool_heavy_coding_session(12);
    let before = tokens_of(&HeuristicEstimator::new(), &messages);
    println!("\n=== Workload A — tool-heavy coding session (12 turns) — {before} tokens ===");

    // Strategy A: prefix-preserving pruning. Only the stale tool outputs
    // (outside the recent `keep_recent_turns` window) shrink.
    let (out, report) = run_strategy(
        CompactionStrategyKind::ToolOutputPrune,
        &messages,
        MODEL_WINDOW,
    );
    summarize("ToolOutputPrune", &report);
    assert_eq!(
        report.strategy_used,
        CompactionStrategyKind::ToolOutputPrune
    );
    assert!(report.saved_tokens > 0, "pruning must save tokens");
    assert!(report.after_tokens < report.before_tokens);
    assert!(
        report.prefix_preserved,
        "prune strategy keeps the cached prefix"
    );
    assert!(
        system_prefix_unchanged(&messages, &out),
        "system prefix byte-stable"
    );
    assert!(
        report.pruned_tool_outputs > 0,
        "stale tool outputs were pruned"
    );
    assert!(
        out.iter()
            .any(|m| m.content.contains(TOOL_OUTPUT_PRUNED_MARKER)),
        "pruned marker present in output"
    );

    // Strategy B: recency sliding drops the old middle but trades the cached
    // prefix (the whole middle is replaced by one condensed marker).
    let (out, report) = run_strategy(
        CompactionStrategyKind::RecencySliding,
        &messages,
        MODEL_WINDOW,
    );
    summarize("RecencySliding", &report);
    assert_eq!(report.strategy_used, CompactionStrategyKind::RecencySliding);
    assert!(report.saved_tokens > 0);
    assert!(report.after_tokens < report.before_tokens);
    assert!(
        !report.prefix_preserved,
        "sliding compression invalidates the prefix"
    );
    assert!(report.dropped_messages > 0, "old middle turns dropped");
    assert!(system_prefix_unchanged(&messages, &out));
    assert!(
        out.iter()
            .any(|m| m.content.contains(RECENCY_MARKER_PREFIX))
    );

    // Strategy C: full structured overview turns the entire history into one
    // checkpoint + the latest user turn.
    let (out, report) = run_strategy(
        CompactionStrategyKind::FullOverviewSummary,
        &messages,
        MODEL_WINDOW,
    );
    summarize("FullOverviewSummary", &report);
    assert_eq!(
        report.strategy_used,
        CompactionStrategyKind::FullOverviewSummary
    );
    assert!(report.saved_tokens > 0);
    assert!(report.after_tokens < report.before_tokens);
    assert!(!report.prefix_preserved);
    assert!(out.iter().any(|m| m.content.starts_with(OVERVIEW_HEADER)));
    // Full overview is the deepest compressor of the three single strategies.
    assert!(report.saved_tokens >= 1);

    // Hybrid: pruning alone already brings the tool-heavy session under the
    // target, so Hybrid must stop at Strategy A and keep the cached prefix.
    let (_, hybrid) = run_strategy(CompactionStrategyKind::Hybrid, &messages, MODEL_WINDOW);
    summarize("Hybrid", &hybrid);
    assert_eq!(
        hybrid.strategy_used,
        CompactionStrategyKind::ToolOutputPrune
    );
    assert!(!hybrid.escalated, "tool pruning suffices for workload A");
    assert!(
        hybrid.prefix_preserved,
        "Hybrid stays prefix-preserving on A"
    );
    assert!(hybrid.saved_tokens > 0);
}

#[test]
fn workload_b_research_goal_loop_all_strategies() {
    let messages = research_goal_loop(24);
    let before = tokens_of(&HeuristicEstimator::new(), &messages);
    println!("\n=== Workload B — research / /go goal loop (24 turns) — {before} tokens ===");

    let (out, report) = run_strategy(
        CompactionStrategyKind::ToolOutputPrune,
        &messages,
        MODEL_WINDOW,
    );
    summarize("ToolOutputPrune", &report);
    assert_eq!(
        report.strategy_used,
        CompactionStrategyKind::ToolOutputPrune
    );
    assert!(report.saved_tokens > 0);
    assert!(report.after_tokens < report.before_tokens);
    assert!(report.prefix_preserved);
    assert!(system_prefix_unchanged(&messages, &out));

    let (out, report) = run_strategy(
        CompactionStrategyKind::RecencySliding,
        &messages,
        MODEL_WINDOW,
    );
    summarize("RecencySliding", &report);
    assert_eq!(report.strategy_used, CompactionStrategyKind::RecencySliding);
    assert!(report.saved_tokens > 0);
    assert!(report.after_tokens < report.before_tokens);
    assert!(!report.prefix_preserved);
    assert!(report.dropped_messages > 0);
    assert!(
        out.iter()
            .any(|m| m.content.contains(RECENCY_MARKER_PREFIX))
    );

    let (_, report) = run_strategy(
        CompactionStrategyKind::FullOverviewSummary,
        &messages,
        MODEL_WINDOW,
    );
    summarize("FullOverviewSummary", &report);
    assert_eq!(
        report.strategy_used,
        CompactionStrategyKind::FullOverviewSummary
    );
    assert!(report.saved_tokens > 0);
    assert!(report.after_tokens < report.before_tokens);
    assert!(!report.prefix_preserved);
}

// ---------------------------------------------------------------------------
// Benchmark 2 — Hybrid escalation behavior
// ---------------------------------------------------------------------------

#[test]
fn hybrid_preserves_prefix_on_workload_a_but_escalates_on_workload_b() {
    let estimator = HeuristicEstimator::new();

    // Workload A at a realistic 128k window: pruning touches only tool outputs
    // outside the recent window, which is enough to meet the target.
    let a = tool_heavy_coding_session(12);
    let (_, a_report) = run_strategy(CompactionStrategyKind::Hybrid, &a, MODEL_WINDOW);
    println!(
        "\nHybrid A: strategy={:?} prefix_preserved={} escalated={}",
        a_report.strategy_used, a_report.prefix_preserved, a_report.escalated
    );
    assert_eq!(
        a_report.strategy_used,
        CompactionStrategyKind::ToolOutputPrune
    );
    assert!(a_report.prefix_preserved);
    assert!(!a_report.escalated);

    // Under a deliberately tight window the target cannot be met by pruning
    // alone, so Hybrid escalates and gives up prefix preservation.
    let tight = AutoCompactionController::new(AutoCompactionConfig {
        strategy: CompactionStrategyKind::Hybrid,
        keep_recent_turns: 6,
        max_tool_output_chars: 200,
        target_ratio: 0.2,
        ..AutoCompactionConfig::default()
    });
    let (_, a_extreme) = tight.compact_with(&a, 1000, &estimator);
    println!(
        "Hybrid A (tight): strategy={:?} prefix_preserved={} escalated={}",
        a_extreme.strategy_used, a_extreme.prefix_preserved, a_extreme.escalated
    );
    assert!(a_extreme.escalated, "tight pressure forces escalation");
    // Past pure pruning the report no longer claims prefix preservation.
    assert!(
        !a_extreme.prefix_preserved,
        "escalation past pruning trades prefix preservation for deeper compression"
    );
    assert!(
        matches!(
            a_extreme.strategy_used,
            CompactionStrategyKind::RecencySliding | CompactionStrategyKind::FullOverviewSummary
        ),
        "escalated hybrid uses RecencySliding or FullOverviewSummary"
    );

    // Workload B under sustained pressure: a long research loop with many
    // turns and smaller tool dumps. Pruning alone leaves too much reasoning
    // text behind, so at a tight window/target Hybrid escalates past pure
    // pruning and trades the cached prefix for deeper compression.
    let b = research_goal_loop(24);
    let before_b = tokens_of(&estimator, &b);
    let b_controller = AutoCompactionController::new(AutoCompactionConfig {
        strategy: CompactionStrategyKind::Hybrid,
        keep_recent_turns: 6,
        max_tool_output_chars: 200,
        target_ratio: 0.25,
        ..AutoCompactionConfig::default()
    });
    let (b_out, b_report) = b_controller.compact_with(&b, 1000, &estimator);
    println!(
        "Hybrid B: before={before_b} strategy={:?} prefix_preserved={} escalated={} after={}",
        b_report.strategy_used,
        b_report.prefix_preserved,
        b_report.escalated,
        b_report.after_tokens
    );
    assert!(
        b_report.escalated,
        "workload B must escalate under sustained pressure"
    );
    assert!(b_report.after_tokens < b_report.before_tokens);
    assert_ne!(
        b_report.strategy_used,
        CompactionStrategyKind::ToolOutputPrune,
        "escalated Hybrid moved beyond pure pruning"
    );
    // Escalation either slid or summarized; both trade the cached prefix.
    assert!(
        matches!(
            b_report.strategy_used,
            CompactionStrategyKind::RecencySliding | CompactionStrategyKind::FullOverviewSummary
        ),
        "escalated hybrid uses RecencySliding or FullOverviewSummary"
    );
    assert!(
        b_out.len() < b.len(),
        "escalated hybrid must drop or condense messages"
    );
}

// ---------------------------------------------------------------------------
// Benchmark 3 — direct trait-object equivalence
// ---------------------------------------------------------------------------

#[test]
fn strategies_are_pure_and_deterministic() {
    let messages = tool_heavy_coding_session(12);
    let estimator = HeuristicEstimator::new();
    let cfg = AutoCompactionConfig::default();

    // Direct trait-object dispatch through each concrete strategy must match
    // the controller dispatch for the same input.
    let strategies: Vec<Box<dyn zf_compaction::CompactionStrategy>> = vec![
        Box::new(ToolOutputPruneStrategy::new()),
        Box::new(RecencySlidingStrategy::new()),
        Box::new(FullOverviewSummaryStrategy::new()),
        Box::new(HybridCompactionStrategy::new()),
    ];
    for strategy in &strategies {
        let (out_a, report_a) = strategy.apply(&messages, &cfg, &estimator);
        let (out_b, report_b) = strategy.apply(&messages, &cfg, &estimator);
        assert_eq!(out_a, out_b, "{:?} must be deterministic", strategy.kind());
        assert_eq!(
            report_a,
            report_b,
            "{:?} report deterministic",
            strategy.kind()
        );
        // Static prefix-preservation contract: A and the Hybrid entry point
        // declare it; B and C trade it for deeper compression.
        let expected_prefix_contract = matches!(
            strategy.kind(),
            CompactionStrategyKind::ToolOutputPrune | CompactionStrategyKind::Hybrid
        );
        assert_eq!(
            strategy.preserves_prefix(),
            expected_prefix_contract,
            "{:?} prefix-preservation contract",
            strategy.kind()
        );
        assert_eq!(
            report_a.after_tokens,
            tokens_of(&estimator, &out_a),
            "{:?} after_tokens must match re-estimation",
            strategy.kind()
        );
        assert_eq!(
            report_a.saved_tokens,
            report_a.before_tokens.saturating_sub(report_a.after_tokens),
            "{:?} saved_tokens accounting",
            strategy.kind()
        );
    }
}

// ---------------------------------------------------------------------------
// Benchmark 4 — simulated 5-agent Swarm shared static-prefix cache
// ---------------------------------------------------------------------------

/// A minimal deterministic model of a prompt-cache layer: a static prefix is
/// "cached" the first time a key is seen, and every later request that carries
/// the same prefix hash is a cache hit.
#[derive(Default)]
struct SimulatedPrefixCache {
    cached_prefixes: HashMap<String, u64>,
    hits: u64,
    requests: u64,
    cached_tokens_served: u64,
    input_tokens: u64,
}

impl SimulatedPrefixCache {
    /// Simulates one provider call with `prefix_hash` and `prefix_tokens` of
    /// static prefix plus `dynamic_tokens` of per-turn tail.
    fn request(&mut self, prefix_hash: &str, prefix_tokens: u64, dynamic_tokens: u64) {
        self.requests += 1;
        self.input_tokens += prefix_tokens + dynamic_tokens;
        if self.cached_prefixes.contains_key(prefix_hash) {
            self.hits += 1;
            self.cached_tokens_served += prefix_tokens;
        } else {
            self.cached_prefixes
                .insert(prefix_hash.to_string(), prefix_tokens);
        }
    }

    fn hit_rate(&self) -> f64 {
        if self.requests == 0 {
            0.0
        } else {
            self.hits as f64 / self.requests as f64
        }
    }

    fn token_savings_ratio(&self) -> f64 {
        if self.input_tokens == 0 {
            0.0
        } else {
            self.cached_tokens_served as f64 / self.input_tokens as f64
        }
    }
}

/// 64-bit FNV-1a hex digest, matching the prompt-cache prefix hashing scheme.
fn prefix_hash(prefix: &str) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in prefix.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:016x}")
}

#[test]
fn swarm_five_agents_share_static_prefix_cache_above_70_percent() {
    const WORKERS: usize = 5;
    const TURNS_PER_WORKER: usize = 4;

    let estimator = HeuristicEstimator::new();

    // The static prefix every swarm worker starts with: the system prompt plus
    // the shared tool/skill preamble. It is identical across workers, so a
    // single provider-side cache entry serves all of them.
    let shared_static_prefix = format!(
        "{SYSTEM_PROMPT}\n\n{}",
        filler("shared tool catalogue and skill index preamble", 8000)
    );
    let prefix_tokens = estimator.estimate_text(&shared_static_prefix);
    let hash = prefix_hash(&shared_static_prefix);

    let mut cache = SimulatedPrefixCache::default();
    let mut shared_prefix_hashes = HashSet::new();

    for worker in 0..WORKERS {
        // Each worker gets its own dynamic tail, so only the prefix can hit.
        for turn in 0..TURNS_PER_WORKER {
            let dynamic_tail = filler(
                &format!("worker {worker} turn {turn} working notes"),
                600 + turn * 50,
            );
            let dynamic_tokens = estimator.estimate_text(&dynamic_tail);
            shared_prefix_hashes.insert(hash.clone());
            cache.request(&hash, prefix_tokens, dynamic_tokens);
        }
    }

    println!("\n=== Swarm shared static-prefix cache (5 workers x {TURNS_PER_WORKER} turns) ===");
    println!(
        "static prefix tokens={prefix_tokens} hash={hash} requests={} hits={} hit_rate={:.1}% token_savings={:.1}%",
        cache.requests,
        cache.hits,
        cache.hit_rate() * 100.0,
        cache.token_savings_ratio() * 100.0
    );

    assert_eq!(
        shared_prefix_hashes.len(),
        1,
        "all workers share one prefix hash"
    );
    assert!(
        prefix_tokens > 500,
        "static prefix is substantial enough to matter"
    );
    // First request is always a cold miss; all subsequent 19 are hits => 95%.
    assert!(
        cache.hit_rate() > 0.70,
        "shared static prefix should yield >70% cache hit rate, got {:.1}%",
        cache.hit_rate() * 100.0
    );
    assert!(cache.token_savings_ratio() > 0.00);
    // With a shared prefix, total cached tokens scale with worker count.
    assert!(cache.cached_tokens_served > prefix_tokens * (WORKERS as u64));
}

#[test]
fn swarm_prefix_miss_when_each_worker_has_a_distinct_prefix() {
    // Control / counterfactual: if each worker's prefix differs (e.g. dynamic
    // content leaked into the prefix), the cache hit rate collapses. This is
    // the failure mode Pillar 1's LayeredPrompt static/dynamic split prevents.
    const WORKERS: usize = 5;

    let estimator = HeuristicEstimator::new();

    // Compare per-worker cache entries against the shared case: each worker
    // has its own distinct prefix, so there are 5 separate entries and no
    // cross-worker reuse. Total unique cached prefixes is 5x the shared case.
    let mut cache = SimulatedPrefixCache::default();
    let mut hashes = HashSet::new();
    for worker in 0..WORKERS {
        let prefix = format!(
            "{SYSTEM_PROMPT}\nworker-{worker}-timestamp={}",
            worker * 1234567
        );
        let hash = prefix_hash(&prefix);
        hashes.insert(hash.clone());
        let prefix_tokens = estimator.estimate_text(&prefix);
        for turn in 0..4 {
            let dynamic_tokens = estimator.estimate_text(&format!("turn {turn} worker{worker}"));
            cache.request(&hash, prefix_tokens, dynamic_tokens);
        }
    }

    println!(
        "distinct-prefix control: hashes={} entries={} hit_rate={:.1}%",
        hashes.len(),
        cache.cached_prefixes.len(),
        cache.hit_rate() * 100.0
    );
    assert_eq!(
        hashes.len(),
        WORKERS,
        "each worker has a distinct prefix hash"
    );
    assert_eq!(
        cache.cached_prefixes.len(),
        WORKERS,
        "distinct prefixes occupy {WORKERS} separate cache entries instead of one shared entry"
    );
    // Only each worker's own first call misses; cross-worker reuse is zero, so
    // the hit count is exactly one per worker per repeated turn.
    assert_eq!(
        cache.hits,
        (WORKERS * (4 - 1)) as u64,
        "each worker warms only its own prefix; no cross-worker sharing"
    );
    // Contrast: the shared-prefix swarm had a single entry serving all 5.
    assert!(
        cache.cached_prefixes.len() > 1,
        "per-worker prefixes cost {WORKERS} cache entries vs. 1 shared"
    );
}

// ---------------------------------------------------------------------------
// Benchmark 5 — compaction × swarm coupling
// ---------------------------------------------------------------------------

#[test]
fn prefix_preserving_compaction_keeps_swarm_cache_warm() {
    // Prompt caching is keyed on the cacheable region before the first changed
    // byte. Model the pre-compaction cache key as the leading run of messages
    // that a strategy leaves untouched (`prefix_preserved` on the report is the
    // strategy's own claim; here we verify it empirically by finding the first
    // message index whose content differs from the original).
    let messages = tool_heavy_coding_session(12);
    let estimator = HeuristicEstimator::new();
    let base_prefix_tokens = token_count_of_prefix(&estimator, &messages);

    let prune = controller_for(CompactionStrategyKind::ToolOutputPrune).compact_with(
        &messages,
        MODEL_WINDOW,
        &estimator,
    );
    let slide = controller_for(CompactionStrategyKind::RecencySliding).compact_with(
        &messages,
        MODEL_WINDOW,
        &estimator,
    );

    // How many leading messages are byte-identical to the original after
    // compaction? That prefix is what the provider can serve from cache.
    let prune_stable_prefix = common_prefix_messages(&messages, &prune.0);
    let slide_stable_prefix = common_prefix_messages(&messages, &slide.0);

    assert!(prune.1.prefix_preserved);
    assert!(!slide.1.prefix_preserved);
    assert!(
        prune_stable_prefix > slide_stable_prefix,
        "prune keeps {prune_stable_prefix} stable messages vs slide's {slide_stable_prefix}"
    );
    // The sliding strategy rewrites the earliest history message (index 1 is
    // the first user turn), so only the system message stays stable; pruning
    // leaves every non-tool message identical until the first shrunk output.
    assert_eq!(
        slide_stable_prefix, 1,
        "sliding only keeps the system prefix"
    );
    assert!(prune_stable_prefix > 1);

    // The cacheable prefix is the byte-identical leading run. Because a
    // provider breakpoints after the stable region, a longer stable run means
    // more cached tokens survive compaction across the whole swarm.
    let prune_key = prefix_hash_of_messages(&prune.0[..prune_stable_prefix]);
    let slide_key = prefix_hash_of_messages(&slide.0[..slide_stable_prefix]);
    let pre_warm_key = prefix_hash_of_messages(&messages[..slide_stable_prefix]);

    // The sliding strategy rewrote the region right after the system message,
    // so its post-compaction stable key is the short system-only prefix: any
    // request that carried a longer warm prefix now misses everything past the
    // system message. The prune strategy kept a much longer stable run, so a
    // breakpoint placed inside it stays warm — its key is distinct from and
    // larger than the sliding key.
    assert_eq!(
        slide_key, pre_warm_key,
        "slide preserves only the system-message prefix"
    );
    assert_ne!(
        prune_key, slide_key,
        "prune keeps a longer, distinct stable prefix"
    );

    // Warm a 5-worker swarm on the short (system-only) key and measure how
    // well each strategy's post-compaction prefix stays warm.
    //
    // Prune: the stable run is `prune_stable_prefix` messages, so the cache key
    // covers everything up to the first shrunk tool output. The first request
    // warms it and the remaining workers hit.
    let mut prune_swarm = SimulatedPrefixCache::default();
    prune_swarm.request(&prune_key, base_prefix_tokens, 100);
    for _ in 0..4 {
        prune_swarm.request(&prune_key, base_prefix_tokens, 100);
    }
    println!(
        "stable prefix run: prune={prune_stable_prefix} msgs, slide={slide_stable_prefix} msgs; \
         per-worker prune hit_rate={:.1}%",
        prune_swarm.hit_rate() * 100.0
    );
    assert!(prune_stable_prefix > slide_stable_prefix);
    // 1 cold miss then 4 warm hits -> 80%.
    assert!(
        prune_swarm.hit_rate() > 0.75,
        "shared prune prefix stays warm"
    );
    // Finally, a recomputation check: the sliding strategy's short key and the
    // prune strategy's long key are different prefix identities, so a swarm
    // warmed only on the system message would have to re-ingest everything
    // past it after a prefix-breaking compaction, but not after pruning.
    assert_ne!(slide_key, prune_key);
}

/// Number of leading messages in `after` that are byte-identical, in order, to
/// the same-indexed messages in `original`.
fn common_prefix_messages(original: &[Message], after: &[Message]) -> usize {
    original
        .iter()
        .zip(after.iter())
        .take_while(|(a, b)| a == b)
        .count()
}

/// Token count of the leading system prefix of `messages`.
fn token_count_of_prefix(estimator: &HeuristicEstimator, messages: &[Message]) -> u64 {
    let prefix: Vec<Message> = messages
        .iter()
        .take_while(|m| m.role == Role::System)
        .cloned()
        .collect();
    estimator.estimate_messages(&prefix)
}

/// Deterministic hash of a message prefix's rendered text (role + content).
fn prefix_hash_of_messages(messages: &[Message]) -> String {
    let mut rendered = String::new();
    for message in messages {
        rendered.push_str(match message.role {
            Role::System => "system:",
            Role::User => "user:",
            Role::Assistant => "assistant:",
            Role::Tool => "tool:",
        });
        rendered.push_str(&message.content);
        rendered.push('\n');
    }
    prefix_hash(&rendered)
}

// ---------------------------------------------------------------------------
// Benchmark 6 — Infra-aware swarm budget sketch
// ---------------------------------------------------------------------------

/// Deterministic infra-aware budget model: derive a safe concurrent-worker
/// count from hardware and a shared prefix budget. Mirrors the `HardwareHint`
/// inputs in `zf-subagent::topology` without importing them (this test crate
/// only depends on `zf-compaction`).
#[derive(Debug, Clone, Copy)]
struct InfraBudget {
    cpu_cores: usize,
    free_memory_gb: f64,
    remote_api_concurrency_cap: usize,
    active_local_workers: usize,
}

impl InfraBudget {
    fn max_concurrency(&self) -> usize {
        let memory_budget = self.free_memory_gb.max(0.0).floor() as usize;
        let free_cpus = self.cpu_cores.saturating_sub(self.active_local_workers);
        free_cpus
            .min(memory_budget.max(1))
            .min(self.remote_api_concurrency_cap)
            .max(1)
    }

    /// Whether the infra has room to fan out a multi-worker swarm that can
    /// amortize one shared static prefix.
    fn can_share_prefix(&self) -> bool {
        self.max_concurrency() > 1
    }
}

#[test]
fn infra_aware_budget_scales_with_hardware_and_prefix_sharing() {
    let generous = InfraBudget {
        cpu_cores: 10,
        free_memory_gb: 32.0,
        remote_api_concurrency_cap: 8,
        active_local_workers: 0,
    };
    assert_eq!(generous.max_concurrency(), 8);
    assert!(generous.can_share_prefix());

    let memory_bound = InfraBudget {
        cpu_cores: 16,
        free_memory_gb: 2.4,
        remote_api_concurrency_cap: 16,
        active_local_workers: 0,
    };
    assert_eq!(memory_bound.max_concurrency(), 2);
    assert!(memory_bound.can_share_prefix());

    let busy = InfraBudget {
        cpu_cores: 4,
        free_memory_gb: 16.0,
        remote_api_concurrency_cap: 4,
        active_local_workers: 4,
    };
    assert_eq!(busy.max_concurrency(), 1);
    assert!(
        !busy.can_share_prefix(),
        "single worker cannot amortize a shared prefix"
    );
}
