//! `zf-bench`: End-to-end and large-scale (100–1000+ agent) Swarm ablation
//! benchmark suite for ZenForge's cross-layer Agent Runtime & AI Infra stack.
//!
//! Runs controlled A->E ablations exercising the real production primitives:
//! - [`zf_infra::MultiResourceScheduler`] (multi-resource admission + weight/KV accounting)
//! - [`zf_tools::SharedToolCache`] (singleflight deduplication + bounded read-only cache)
//! - [`zf_compaction::AutoCompactionController`] (cache-aware epoch compaction)
//! - [`zf_subagent::MessageBoard`] + [`zf_subagent::BoardReadTool`] (delta cursors)
//! - [`zf_model::CacheAwareRouter`] + [`zf_model::CacheAwareModelClient`] (prefix-affinity routing)

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zf_compaction::{
    AutoCompactionConfig, AutoCompactionController, Estimator, HeuristicEstimator,
};
use zf_core::{Message, Result, TokenUsage};
use zf_infra::{MultiResourceScheduler, ResourceCapacity, ResourceDemand, TaskPriority};
use zf_model::{
    CacheAwareModelClient, CacheAwareRouter, CacheEndpointConfig, CompletionRequest,
    CompletionResponse, ModelClient,
};
use zf_prompt::{CachePolicy, LayeredPrompt, LayeredSection, PromptCachePolicy};
use zf_subagent::{BoardReadTool, MessageBoard, MessageKind};
use zf_tools::{SharedToolCache, Tool};

/// Which optimization group in the ablation ladder is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AblationStage {
    /// Fixed round-robin, no shared tool cache, naive full board reads, naive compaction.
    Baseline,
    /// + Multi-resource scheduler with shared-weight vs KV accounting.
    AMultiResource,
    /// A + SharedToolCache (singleflight + read-only result cache).
    BSharedToolSingleflight,
    /// B + Cache-aware epoch compaction (avoids mid-epoch cache thrashing).
    CEpochCompaction,
    /// C + Delta-cursor MessageBoard reads.
    DDeltaBoard,
    /// D + Prefix Cache-Aware Model Router across multi-worker inference pool.
    ECacheAwareRouting,
}

impl AblationStage {
    pub const ALL: [Self; 6] = [
        Self::Baseline,
        Self::AMultiResource,
        Self::BSharedToolSingleflight,
        Self::CEpochCompaction,
        Self::DDeltaBoard,
        Self::ECacheAwareRouting,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "Baseline (Fixed)",
            Self::AMultiResource => "A: +MultiResource",
            Self::BSharedToolSingleflight => "B: +Singleflight",
            Self::CEpochCompaction => "C: +EpochCompact",
            Self::DDeltaBoard => "D: +DeltaBoard",
            Self::ECacheAwareRouting => "E: +CacheRouter",
        }
    }

    fn use_scheduler(self) -> bool {
        !matches!(self, Self::Baseline)
    }

    fn use_shared_tool_cache(self) -> bool {
        matches!(
            self,
            Self::BSharedToolSingleflight
                | Self::CEpochCompaction
                | Self::DDeltaBoard
                | Self::ECacheAwareRouting
        )
    }

    fn use_epoch_compaction(self) -> bool {
        matches!(
            self,
            Self::CEpochCompaction | Self::DDeltaBoard | Self::ECacheAwareRouting
        )
    }

    fn use_delta_board(self) -> bool {
        matches!(self, Self::DDeltaBoard | Self::ECacheAwareRouting)
    }

    fn use_cache_router(self) -> bool {
        matches!(self, Self::ECacheAwareRouting)
    }
}

/// Measured results for one ablation stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AblationMetrics {
    pub stage: String,
    pub agent_count: usize,
    pub makespan_ms: u64,
    pub p95_latency_ms: u64,
    pub total_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub prefix_cache_hit_rate: f64,
    pub actual_tool_executions: u64,
    pub duplicate_tool_calls_saved: u64,
    pub compaction_invalidations: u64,
    pub board_messages_read: u64,
}

/// Simulated inference backend modeling real KV prefix cache hits/misses.
struct SimulatedKvBackend {
    hot_prefixes: Mutex<VecDeque<String>>,
    hot_cap: usize,
    cold_prefill_ms: u64,
    warm_prefill_ms: u64,
    prefix_tokens: u64,
    suffix_tokens: u64,
}

impl SimulatedKvBackend {
    fn new(hot_cap: usize, cold_prefill_ms: u64, warm_prefill_ms: u64) -> Self {
        Self {
            hot_prefixes: Mutex::new(VecDeque::with_capacity(hot_cap)),
            hot_cap,
            cold_prefill_ms,
            warm_prefill_ms,
            prefix_tokens: 8_000,
            suffix_tokens: 2_000,
        }
    }
}

#[async_trait]
impl ModelClient for SimulatedKvBackend {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let key = request.prompt_cache_key.clone();
        let is_hit = if let Some(ref k) = key {
            let mut lru = self.hot_prefixes.lock().unwrap();
            if let Some(pos) = lru.iter().position(|x| x == k) {
                lru.remove(pos);
                lru.push_front(k.clone());
                true
            } else {
                if lru.len() >= self.hot_cap {
                    lru.pop_back();
                }
                lru.push_front(k.clone());
                false
            }
        } else {
            false
        };

        let delay = if is_hit {
            self.warm_prefill_ms
        } else {
            self.cold_prefill_ms
        };
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        let cached = if is_hit { self.prefix_tokens } else { 0 };
        let mut resp = CompletionResponse::text("ok");
        resp.usage = Some(TokenUsage::new(
            self.prefix_tokens + self.suffix_tokens,
            256,
            cached,
        ));
        Ok(resp)
    }
}

/// Simulated read-only workspace tool (`grep_files` / `read_file`) with latency.
struct SimulatedReadTool {
    executions: Arc<AtomicU64>,
    latency_ms: u64,
}

#[async_trait]
impl Tool for SimulatedReadTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Simulated read-only workspace file read"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {"path": {"type": "string"}}})
    }
    fn is_read_only(&self) -> bool {
        true
    }
    async fn call(&self, args: Value) -> Result<String> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        if self.latency_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.latency_ms)).await;
        }
        Ok(format!("contents of {}", args["path"]))
    }
}

/// Runs one ablation stage with `agent_count` concurrent swarm agents across
/// 4 inference workers and 4 shared repository clusters.
pub async fn run_ablation_stage(stage: AblationStage, agent_count: usize) -> AblationMetrics {
    let agent_count = agent_count.max(1);
    let num_workers = 4usize;
    let num_repo_clusters = 4usize;

    // Build 4 simulated inference workers (each with limited KV hot slots = 1
    // so blind round-robin across mixed clusters constantly evicts prefixes,
    // whereas prefix-affinity routing pins each repo cluster to its warm worker!).
    let mut workers_map: BTreeMap<String, Arc<dyn ModelClient>> = BTreeMap::new();
    let mut workers_vec: Vec<Arc<dyn ModelClient>> = Vec::new();
    let mut router_cfgs = Vec::new();
    for i in 0..num_workers {
        let id = format!("worker-{i}");
        let backend: Arc<dyn ModelClient> = Arc::new(SimulatedKvBackend::new(1, 12, 2));
        workers_map.insert(id.clone(), Arc::clone(&backend));
        workers_vec.push(backend);
        router_cfgs.push(CacheEndpointConfig {
            id,
            max_concurrency: (agent_count / num_workers).max(8),
            supports_prefix_cache: true,
            hot_prefix_capacity: 1,
        });
    }

    let cache_router = CacheAwareRouter::new(router_cfgs);
    let cache_client = Arc::new(CacheAwareModelClient::new(workers_map, cache_router));

    // Multi-resource scheduler (Apple Unified / Cloud API hybrid budget).
    let scheduler = MultiResourceScheduler::new(ResourceCapacity {
        cpu_cores: 16.0,
        ram_mb: 32_768,
        accelerator_memory_mb: 24_000,
        api_slots: (agent_count / 2).clamp(16, 128) as u32,
        unified_memory: true,
    });
    scheduler.register_shared_model("shared-swarm-model", 8_000);

    // Shared tool singleflight + read-only cache.
    let tool_execs = Arc::new(AtomicU64::new(0));
    let read_tool: Arc<dyn Tool> = Arc::new(SimulatedReadTool {
        executions: Arc::clone(&tool_execs),
        latency_ms: 3,
    });
    let shared_cache = Arc::new(SharedToolCache::new());

    // Shared MessageBoard pre-populated with 20 team updates + live posts.
    let board = Arc::new(MessageBoard::new());
    for i in 0..20 {
        board.post_with_topic(
            "bench-team",
            format!("seed-agent-{i}"),
            None,
            MessageKind::Knowledge,
            format!("finding #{i}"),
            Some("findings".to_string()),
        );
    }

    // Pre-build deterministic static prefix keys for each repo cluster.
    let policy = CachePolicy::openai_prefix();
    let cluster_keys: Vec<String> = (0..num_repo_clusters)
        .map(|c| {
            let prompt = LayeredPrompt::assemble(&[LayeredSection::static_prefix(
                "repo-context",
                0,
                format!("Shared repository architecture & tool schemas for cluster {c}"),
            )]);
            policy
                .hints(&prompt)
                .prompt_cache_key
                .unwrap_or_else(|| format!("cluster-{c}"))
        })
        .collect();

    // Pre-build a synthetic long conversation for compaction measurement.
    let mut base_msgs = vec![Message::system("Stable system prompt")];
    for turn in 0..10 {
        base_msgs.push(Message::user(format!("Turn {turn}: analyze module {turn}")));
        base_msgs.push(Message::assistant(format!(
            "Analysis {turn}: {}",
            "x".repeat(320)
        )));
    }
    let estimator = HeuristicEstimator::default();

    let total_input_tokens = Arc::new(AtomicU64::new(0));
    let cached_input_tokens = Arc::new(AtomicU64::new(0));
    let compaction_invalidations = Arc::new(AtomicU64::new(0));
    let board_messages_read = Arc::new(AtomicU64::new(0));
    let rr_counter = Arc::new(AtomicU64::new(0));
    let latencies_ms = Arc::new(Mutex::new(Vec::<u64>::with_capacity(agent_count)));

    let start = Instant::now();
    let mut handles = Vec::with_capacity(agent_count);

    for agent_idx in 0..agent_count {
        // Realistic workload: waves of 5 agents share the same repo cluster,
        // so blind round-robin scatters a team across all 4 workers while
        // CacheAwareRouter pins each repo cluster to its warm worker.
        let cluster = (agent_idx / 5) % num_repo_clusters;
        let prefix_key = cluster_keys[cluster].clone();
        let scheduler = scheduler.clone();
        let cache_client = Arc::clone(&cache_client);
        let workers_vec = workers_vec.clone();
        let read_tool = Arc::clone(&read_tool);
        let shared_cache = Arc::clone(&shared_cache);
        let board = Arc::clone(&board);
        let base_msgs = base_msgs.clone();
        let estimator = estimator;
        let total_input_tokens = Arc::clone(&total_input_tokens);
        let cached_input_tokens = Arc::clone(&cached_input_tokens);
        let compaction_invalidations = Arc::clone(&compaction_invalidations);
        let board_messages_read = Arc::clone(&board_messages_read);
        let rr_counter = Arc::clone(&rr_counter);
        let latencies_ms = Arc::clone(&latencies_ms);

        handles.push(tokio::spawn(async move {
            let t0 = Instant::now();

            // 1. Multi-resource admission lease (when enabled).
            let _lease = if stage.use_scheduler() {
                Some(
                    scheduler
                        .acquire(ResourceDemand::cloud_agent(), TaskPriority::Subagent)
                        .await,
                )
            } else {
                None
            };

            // 2. Read 2 shared workspace files (overlapping across agents in same cluster).
            for file_slot in 0..2 {
                let args = json!({ "path": format!("crates/cluster_{cluster}/file_{file_slot}.rs") });
                if stage.use_shared_tool_cache() {
                    let _ = shared_cache.execute(read_tool.as_ref(), args).await;
                } else {
                    let _ = read_tool.call(args).await;
                }
            }

            // 3. Read peer board twice during the agent's 2-step loop.
            let reader = if stage.use_delta_board() {
                BoardReadTool::new_with_reader(
                    Arc::clone(&board),
                    "bench-team",
                    format!("agent-{agent_idx}"),
                )
            } else {
                BoardReadTool::new(Arc::clone(&board), "bench-team")
            };
            for _step in 0..2 {
                if let Ok(raw) = reader.call(json!({"topic": "findings", "limit": 20})).await {
                    if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw) {
                        board_messages_read.fetch_add(arr.len() as u64, Ordering::Relaxed);
                    }
                }
            }

            // 4. Evaluate compaction across 3 steps near the 80% context watermark.
            let compact_cfg = AutoCompactionConfig {
                trigger_ratio: 0.78,
                target_ratio: 0.55,
                min_turns_between_compactions: 3,
                hard_ceiling_ratio: 0.92,
                ..AutoCompactionConfig::default()
            };
            let controller = AutoCompactionController::new(compact_cfg);
            let mut last_compaction_turn: Option<usize> = Some(0);
            // Context window sized so `base_msgs` sits at ~82% (between trigger 78% and hard 92%).
            let base_toks = estimator.estimate_messages(&base_msgs) as usize;
            let context_window = ((base_toks as f64) / 0.82).round() as usize;
            for step in 1..=2 {
                let compacted = if stage.use_epoch_compaction() {
                    controller.maybe_compact_with_epoch(
                        &base_msgs,
                        context_window,
                        &estimator,
                        step,
                        last_compaction_turn,
                    )
                } else if controller.should_compact(base_toks, context_window) {
                    Some(controller.compact_with(&base_msgs, context_window, &estimator))
                } else {
                    None
                };
                if compacted.is_some() {
                    last_compaction_turn = Some(step);
                    compaction_invalidations.fetch_add(1, Ordering::Relaxed);
                }
            }

            // 5. Issue 2 inference turns routed either via CacheAwareModelClient or blind round-robin.
            for turn in 0..2 {
                let req = CompletionRequest::new(vec![Message::user(format!(
                    "agent {agent_idx} turn {turn}"
                ))])
                .with_prompt_cache_key(prefix_key.clone());

                let resp = if stage.use_cache_router() {
                    cache_client.complete(req).await.unwrap()
                } else {
                    // Use stride-3 round-robin so blind balancing doesn't accidentally
                    // lock-step with `agent_idx % 4`.
                    let seq = rr_counter.fetch_add(1, Ordering::Relaxed) as usize;
                    let idx = (seq + turn) % workers_vec.len();
                    workers_vec[idx].complete(req).await.unwrap()
                };

                if let Some(usage) = resp.usage {
                    total_input_tokens.fetch_add(usage.input_tokens, Ordering::Relaxed);
                    cached_input_tokens.fetch_add(usage.cached_tokens, Ordering::Relaxed);
                }
            }

            latencies_ms
                .lock()
                .unwrap()
                .push(t0.elapsed().as_millis() as u64);
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let makespan_ms = start.elapsed().as_millis() as u64;
    let mut lats = latencies_ms.lock().unwrap().clone();
    lats.sort_unstable();
    let p95_idx = ((lats.len() as f64) * 0.95).ceil() as usize;
    let p95_latency_ms = lats
        .get(p95_idx.saturating_sub(1).min(lats.len() - 1))
        .copied()
        .unwrap_or(0);

    let total_in = total_input_tokens.load(Ordering::Relaxed);
    let cached_in = cached_input_tokens.load(Ordering::Relaxed);
    let hit_rate = if total_in == 0 {
        0.0
    } else {
        (cached_in as f64) / (total_in as f64)
    };

    AblationMetrics {
        stage: stage.label().to_string(),
        agent_count,
        makespan_ms,
        p95_latency_ms,
        total_input_tokens: total_in,
        cached_input_tokens: cached_in,
        prefix_cache_hit_rate: hit_rate,
        actual_tool_executions: tool_execs.load(Ordering::Relaxed),
        duplicate_tool_calls_saved: if stage.use_shared_tool_cache() {
            shared_cache.duplicate_calls_saved()
        } else {
            0
        },
        compaction_invalidations: compaction_invalidations.load(Ordering::Relaxed),
        board_messages_read: board_messages_read.load(Ordering::Relaxed),
    }
}

/// Runs the full Baseline -> E ablation ladder for `agent_count` swarm agents.
pub async fn run_ablation_suite(agent_count: usize) -> Vec<AblationMetrics> {
    let mut results = Vec::with_capacity(AblationStage::ALL.len());
    for stage in AblationStage::ALL {
        results.push(run_ablation_stage(stage, agent_count).await);
    }
    results
}

/// Formats ablation results as a GitHub-flavored Markdown comparison table.
pub fn format_ablation_markdown(rows: &[AblationMetrics]) -> String {
    let mut out = String::from(
        "| Stage | Agents | Makespan (ms) | P95 (ms) | Prefix Cache Hit | Tool Execs (Saved) | Compaction Invalidations | Board Msgs Read |\n\
         |---|---:|---:|---:|---:|---:|---:|---:|\n",
    );
    for r in rows {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {:.1}% | {} ({}) | {} | {} |\n",
            r.stage,
            r.agent_count,
            r.makespan_ms,
            r.p95_latency_ms,
            r.prefix_cache_hit_rate * 100.0,
            r.actual_tool_executions,
            r.duplicate_tool_calls_saved,
            r.compaction_invalidations,
            r.board_messages_read,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hundred_agent_swarm_ablation_demonstrates_cross_layer_gains() {
        let rows = run_ablation_suite(100).await;
        assert_eq!(rows.len(), 6);

        let baseline = &rows[0];
        let stage_b = &rows[2];
        let stage_c = &rows[3];
        let stage_d = &rows[4];
        let stage_e = &rows[5];

        // Singleflight + shared cache eliminates >90% of duplicate workspace reads across 100 agents.
        assert_eq!(baseline.actual_tool_executions, 200);
        assert!(
            stage_b.actual_tool_executions <= 16,
            "expected <= 16 actual tool runs with Singleflight+Cache, got {}",
            stage_b.actual_tool_executions
        );
        assert!(stage_b.duplicate_tool_calls_saved >= 184);

        // Epoch compaction eliminates mid-epoch cache thrashing between trigger (78%) and hard ceiling (92%).
        assert!(baseline.compaction_invalidations > 0);
        assert_eq!(stage_c.compaction_invalidations, 0);

        // Delta board reads halve repeated board payload reads.
        assert!(stage_d.board_messages_read < baseline.board_messages_read);

        // Prefix Cache-Aware Router dramatically beats blind round-robin prefix hit rate.
        assert!(
            stage_e.prefix_cache_hit_rate > baseline.prefix_cache_hit_rate + 0.30,
            "expected E hit rate ({:.2}) >> baseline ({:.2})",
            stage_e.prefix_cache_hit_rate,
            baseline.prefix_cache_hit_rate
        );
    }
}
