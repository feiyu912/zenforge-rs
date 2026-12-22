# Research Note — `Cache × Compaction × Swarm × Infra`

> **Pillar 6 / Independent Research Track.** This note is the reference for the
> design space sitting between **prompt caching** (`zf-prompt`), **context
> compaction** (`zf-compaction`), **agent swarms** (`zf-subagent`), and
> **inference infrastructure** (`zf-infra`). It is deliberately kept out of the
> core runtime: every mechanism referenced here is a **pluggable trait** that can
> be benchmarked, swapped, and A/B-tested without hard-coupling experimental
> heuristics into the harness.

---

## 1. Thesis

Individually, each of the four subsystems is well understood. The interesting
engineering — and where real token spend and latency are won or lost — is at
their **intersection**:

- **Compaction rewrites history.** That is exactly what breaks prompt-cache
  prefixes. A compaction strategy that is "cheapest" on a single turn can cost
  more over a long run if it invalidates a warm KV / prompt prefix on every
  pass.
- **Swarms multiply everything.** \(N\) parallel workers each pay the
  prefill cost of the shared static prefix unless that prefix is byte-stable
  and intentionally shared. The same compaction policy that is fine for one
  agent becomes an \(N\times\) cache-invalidation penalty across a swarm.
- **Infrastructure sets the limits.** Concurrency, memory, and provider rate
  caps decide whether a swarm is even allowed to fan out, and therefore whether
  a shared prefix can be amortized at all.

The union question is therefore:

> *Given a long-running multi-agent workload on real hardware, which
> combination of **cache policy × compaction strategy × swarm topology × infra
> budget** minimizes total uncached tokens and wall-clock latency while keeping
> task quality constant?*

---

## 2. The Four Composable Trait Surfaces

Each subsystem exposes one pluggable trait. They are independent, so the
research matrix is the Cartesian product of their choices.

| Layer | Crate / module | Trait | Choices |
| :--- | :--- | :--- | :--- |
| **Cache** | `zf-prompt::cache` | `PromptCachePolicy` | `AnthropicEphemeralPolicy`, `OpenAiPrefixPolicy`, `LocalKvPrefixPolicy`, `NoCachePolicy`, custom |
| **Compaction** | `zf-compaction::strategy` | `CompactionStrategy` | `ToolOutputPruneStrategy`, `RecencySlidingStrategy`, `FullOverviewSummaryStrategy`, `HybridCompactionStrategy` |
| **Swarm** | `zf-subagent::topology` | `SwarmTopologyKind` | `TaskBoard`, `OrchestratorDag`, `RecursiveSubagent` |
| **Infra** | `zf-subagent::topology` / `zf-infra` | `HardwareHint` → `SwarmSchedulePlan` | CPU cores, free memory, active local workers, remote API concurrency cap |

### 2.1 Cache — `PromptCachePolicy`

`LayeredPrompt::assemble` splits the prompt into a byte-stable **`StaticPrefix`**
(identity, tool catalogue, skill index, project rules) and a mutable
**`DynamicTail`** (timestamps, volatile status, recent memory). The static
prefix is hashed with 64-bit FNV-1a into `prefix_hash`.

A `PromptCachePolicy` turns that into provider hints (`CacheHints`):

- `AnthropicEphemeralPolicy` — sets an ephemeral `cache_control` breakpoint on
  the static prefix.
- `OpenAiPrefixPolicy` / `LocalKvPrefixPolicy` — emit a `prompt_cache_key`
  derived from `prefix_hash` so automatic prefix caching (OpenAI, vLLM, MLX)
  reuses the same KV entry.
- `NoCachePolicy` — baseline for A/B measurement.

The invariant that matters downstream: **as long as the static prefix and its
hash stay byte-identical, the cache stays warm.** Any compaction strategy that
mutates the leading region invalidates it.

### 2.2 Compaction — `CompactionStrategy`

All four strategies are pure and deterministic — same input, same output — so
benchmarks and replay compare apple-to-apple. Each `apply` returns the new
message list plus a `CompactionReport`:

```rust
pub struct CompactionReport {
    pub strategy_used: CompactionStrategyKind,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub saved_tokens: usize,
    pub prefix_preserved: bool,   // does the cached prefix survive?
    pub escalated: bool,          // did Hybrid escalate past prune?
    pub pruned_tool_outputs: usize,
    pub dropped_messages: usize,
}
```

| Strategy | Prefix-preserving | What it does | Best for |
| :--- | :---: | :--- | :--- |
| `ToolOutputPrune` | ✅ | Shrinks oversized **tool results outside the recent-turn window** into a `[pruned tool output … omitted]` marker. Leaves all conversation turns in place. | Tool-heavy coding sessions |
| `RecencySliding` | ❌ | Replaces the entire middle (all but the last `keep_recent_turns` user turns) with one `[older context condensed: …; intents: …]` marker. | Long histories with redundant reasoning |
| `FullOverviewSummary` | ❌ | Model-free structured checkpoint (`# Session Overview Checkpoint`: Goal / Key Steps & Tools / Recent State) + the latest user turn. | Extreme pressure; cheapest reset |
| `Hybrid` | ✅ then escalates | Runs `ToolOutputPrune` first. If the target is met, stops (prefix preserved). Otherwise escalates to `RecencySliding`, then `FullOverviewSummary` (prefix traded). | Default; workload-adaptive |

`AutoCompactionController` owns the threshold logic: `should_compact(used,
window)` triggers at `trigger_ratio` (default `0.78`) and targets
`target_ratio` (default `0.55`).

### 2.3 Swarm — `SwarmTopologyKind`

- **`TaskBoard`** — lease-based shared board with TTL expiry and a
  deadlock/starvation watchdog. Best for write-heavy coding work.
- **`OrchestratorDag`** — lead pre-plans a dependency DAG and fans out ready
  nodes. Default for parallel research.
- **`RecursiveSubagent`** — depth-bounded worker recursion
  (`RecursiveDepthGuard`).

`recommend_execution_mode(goal)` routes spontaneously: research/analysis goals →
`ExecutionMode::ResearchSwarm` (shared checkout, read-only); mutation/coding
goals → `ExecutionMode::LinearCodingWorktree` (isolated worktree per worker).

### 2.4 Infra — `HardwareHint` → `SwarmSchedulePlan`

`plan_swarm(goal, preferred_topology, hw)` derives:

```rust
let free_cpus = hw.cpu_cores.saturating_sub(hw.active_local_workers);
let budget    = free_cpus.min(hw.available_memory_gb.floor() as usize).max(1);
let max_conc  = budget.min(hw.remote_api_concurrency_cap).max(1);
```

`SwarmSchedulePlan` carries `max_concurrency`, `use_worktree_isolation`, and
`share_static_prefix` (true whenever `max_concurrency > 1`). This is the seam
where infra decides how much parallelism — and therefore how much shared-prefix
amortization — is possible.

---

## 3. How the Four Compose

```text
                      goal text + hardware hint
                                 │
                    ┌────────────▼─────────────┐
                    │ recommend_execution_mode │  (zf-subagent)
                    │   plan_swarm(hw)         │──► SwarmSchedulePlan
                    └────────────┬─────────────┘       max_concurrency
                                 │                     share_static_prefix
              ┌──────────────────┼──────────────────┐
              ▼                  ▼                  ▼
        worker 1              worker 2          worker N
              │                  │                  │
        ┌─────▼─────┐      ┌─────▼─────┐      ┌─────▼─────┐
        │ Layered   │      │ Layered   │      │ Layered   │
        │ Prompt    │◄─────┤ Prompt    │ ...  │ Prompt    │  ← zf-prompt
        └─────┬─────┘      └─────┬─────┘      └─────┬─────┘
   static prefix │              │(identical)       │
                 └──────────────┼──────────────────┘
                                ▼
                  PromptCachePolicy → CacheHints
                  (one shared prefix_hash, N hits)
                                │
                       provider / local KV
                                │
                    ┌───────────▼───────────┐
                    │ AutoCompactionController│  (zf-compaction)
                    │  strategy.apply(...)   │──► CompactionReport
                    │  prefix_preserved?     │
                    └───────────┬───────────┘
                                │
                 prefix_preserved=true  ──► cache stays warm across turns/swarm
                 prefix_preserved=false ──► prefix invalidated, N cold misses
```

The critical coupling is the **`prefix_preserved` bit**. A prefix-preserving
compaction pass (`ToolOutputPrune`, or `Hybrid` that stops at prune) keeps the
`LayeredPrompt::prefix_hash` unchanged, so the provider serves the next request
from the warm KV entry for *every* worker. A prefix-breaking pass
(`RecencySliding`, `FullOverviewSummary`, or `Hybrid` escalation) rewrites the
leading region, invalidates the hash, and forces each worker to re-prefill.

---

## 4. Benchmark Methodology

The harness lives in
`crates/zf-compaction/tests/cache_compaction_bench.rs`. It is **pure, offline,
and deterministic**: fixed fixtures, fixed `HeuristicEstimator` (4 chars /
token, +4 tokens per message), no clock, no network.

### Run

```bash
cargo test --offline -p zf-compaction --test cache_compaction_bench -- --nocapture
```

### Workloads

- **Workload A — Tool-heavy coding session** (`tool_heavy_coding_session(12)`):
  12 user turns alternating `shell` (cargo test log, ~6 000 chars) and
  `read_file` (~5 000 chars) tool results + concise assistant replies.
  Baseline ≈ **18 373 tokens**.
- **Workload B — Research / `/go` goal loop** (`research_goal_loop(24)`):
  24 user turns of `web_search` results (~3 500 chars) + reasoning synthesis
  (~900 chars). Baseline ≈ **27 679 tokens**.

### What is measured and asserted

1. **Token reduction** — `saved_tokens > 0` and `after_tokens < before_tokens`
   for every strategy on both workloads.
2. **Prefix preservation** — `ToolOutputPrune` reports
   `prefix_preserved == true` and the system prefix is byte-identical in the
   output; `RecencySliding` / `FullOverviewSummary` report `false` and trade
   depth for prefix stability.
3. **Hybrid adaptivity** — on Workload A at a 128k window `Hybrid` stops at
   `ToolOutputPrune` (`prefix_preserved == true`, `escalated == false`); under
   sustained/tight pressure (Workload B at a 1000-token window, `target_ratio =
   0.25`) it escalates past pruning to a prefix-breaking strategy
   (`escalated == true`).
4. **Determinism** — every `CompactionStrategy` is pure: two `apply` calls on
   identical input return identical messages and reports; `after_tokens` matches
   re-estimation; `saved_tokens` accounting is exact.
5. **5-agent Swarm shared static prefix** — a 5-worker × 4-turn swarm sharing
   one `static_prefix` + `prefix_hash` reaches **95.0 % hit rate** (19 hits / 20
   requests) and **87.7 % token savings**, well above the `> 70 %` bar.
6. **Counterfactual** — if each worker's prefix carries volatile data (distinct
   hash per worker), the cache splits into 5 entries and cross-worker reuse
   drops to zero — the failure mode Pillar 1's static/dynamic split prevents.
7. **Infra budget** — an `InfraBudget` model mirrors `HardwareHint` →
   `SwarmSchedulePlan`: concurrency scales with free CPU / memory, is clamped
   by `remote_api_concurrency_cap`, and `can_share_prefix()` is only true when
   `max_concurrency > 1`.

### Reference numbers (deterministic, from a clean run)

Workload A — 18 373 tokens before:

| Strategy | after | saved | % saved | prefix kept | escalated | pruned | dropped |
| :--- | ---: | ---: | ---: | :---: | :---: | ---: | ---: |
| `ToolOutputPrune` | 7 861 | 10 512 | 57.2 % | ✅ | – | 8 | 0 |
| `RecencySliding` | 6 287 | 12 086 | 65.8 % | ❌ | – | 0 | 32 |
| `FullOverviewSummary` | 510 | 17 863 | 97.2 % | ❌ | – | 0 | 46 |
| `Hybrid` | 7 861 | 10 512 | 57.2 % | ✅ | ❌ | 8 | 0 |

Workload B — 27 679 tokens before:

| Strategy | after | saved | % saved | prefix kept | escalated | pruned | dropped |
| :--- | ---: | ---: | ---: | :---: | :---: | ---: | ---: |
| `ToolOutputPrune` | 11 399 | 16 280 | 58.8 % | ✅ | – | 20 | 0 |
| `RecencySliding` | 5 010 | 22 669 | 81.9 % | ❌ | – | 0 | 80 |
| `FullOverviewSummary` | 880 | 26 799 | 96.8 % | ❌ | – | 0 | 94 |

Swarm shared static prefix: 2 037-token prefix, 20 requests, 19 hits, **95.0 %
hit rate**, 87.7 % token savings. Distinct-prefix control: 5 entries, 12 hits,
75.0 % within-worker only (zero cross-worker reuse).

---

## 5. Design Implications (validated so far)

1. **`ToolOutputPrune` is the cache-safe default** for tool-heavy workloads: it
   captures ~57–59 % of the savings while keeping `prefix_preserved == true`,
   so the shared swarm prefix stays warm.
2. **`Hybrid` is a good default** because it stays cache-safe when pruning
   suffices and only pays the cache-invalidation cost when pressure truly
   demands it. The escalation decision is driven by
   `after_prune_tokens <= hybrid_target_tokens`.
3. **`FullOverviewSummary` is the pressure valve, not the default**: ~97 %
   reduction at the cost of the entire cached prefix. It is the right choice
   when approaching a hard context wall, not for routine turns.
4. **Shared static prefix is the dominant swarm lever**: one byte-stable prefix
   + `prefix_hash` turns 5 workers into 19 cache hits out of 20 requests. The
   moment volatile content leaks into the prefix, hit rate collapses and every
   worker re-prefills.
5. **Infra caps concurrency directly**, which caps how many workers can amortize
   the shared prefix. A memory- or rate-capped swarm with `max_concurrency == 1`
   cannot amortize at all — `share_static_prefix` is correctly false.

---

## 6. Open Optimization Questions (for future iteration)

- **Cache-aware Hybrid threshold.** The current Hybrid target is a context-window
  ratio, not a cache-cost model. Should it escalate only when
  `expected_cache_invalidation_cost < unrecovered_pressure_cost`? A cost model
  needs provider pricing (cached vs uncached input token price) + prefix token
  count.
- **Breakpoint placement inside a long prefix.** With Anthropic's ephemeral
  breakpoints, placing a breakpoint after the *stable* sub-prefix (before the
  first tool output that pruning would shrink) would let `ToolOutputPrune` keep
  even more of the prefix warm than the leading system message alone.
- **Per-worker vs. shared prefix hashing.** The corner case in §5.4 suggests a
  `SwarmPrefixBudget`: a byte-budget for shared static prefix such that the
  marginal cache hit rate stays above a target (e.g. `> 70 %`) as workers scale.
- **Compaction × local-KV lifecycle.** For local MLX/vLLM workers, is it cheaper
  to keep a warm KV entry for an old prefix than to recompute after a
  prefix-breaking compaction? A `LocalKvPrefixPolicy` would need KV-memory
  eviction pressure as an input.
- **Quality, not just tokens.** The current harness measures tokens and prefix
  stability. The missing axis is **task-success rate** on long `/go` runs after
  each strategy — this needs a graded task set and is the next benchmark to add.
- **RecursiveSubagent topology.** Not yet exercised in the benchmark; a deep
  research tree multiplies prefix-sharing opportunities differently from a flat
  OrchestratorDag.
- **Prompt-cache telemetry loop.** Feed provider-reported
  `cached_input_tokens` (Pillar 1.3) back into compaction decisions so the
  strategy can observe actual cache hits/misses instead of only predicting them.

---

## 7. References

- `crates/zf-prompt/src/cache.rs` — `LayeredPrompt`, `PromptCachePolicy`,
  `CacheHints`, `CacheMetrics`.
- `crates/zf-compaction/src/strategy.rs` — `CompactionStrategy`,
  `AutoCompactionController`, `CompactionReport`.
- `crates/zf-compaction/tests/cache_compaction_bench.rs` — the reproducible
  benchmark harness.
- `crates/zf-subagent/src/topology.rs` — `SwarmTopologyKind`, `HardwareHint`,
  `plan_swarm`, `ExecutionMode`.
- `docs/ROADMAP.md` — Pillars 1, 2, 3, 6 context.
- `docs/adr/0004-hardware-aware-agent-runtime.md` — the `zf-infra` hardware-aware
  runtime that the Infra layer plugs into.
