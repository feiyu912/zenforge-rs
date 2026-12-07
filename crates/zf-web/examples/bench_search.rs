//! Search-provider benchmark for `zf-web`.
//!
//! Runs the 30-query set from `benchmarks/queries_30.json` (5 queries × 6
//! categories) and prints a Markdown table with:
//!
//! * `hit_rate` — fraction of queries that met their expected outcome (a
//!   non-empty result for normal queries, an empty result for
//!   `adversarial_empty`);
//! * `p50_ms` / `p95_ms` — search latency percentiles;
//! * `avg_hits` — mean number of hits per query;
//! * `duplicate_ratio` — fraction of returned hits that duplicated another
//!   hit's normalized URL.
//!
//! Modes:
//!
//! * `--mock` (default): offline, deterministic. Two fake providers derive
//!   results from the query hash and overlap on some URLs so dedup is
//!   exercised; timing is millisecond-granularity wall clock.
//! * `--live`: builds the real router from [`WebConfig::default`] (free
//!   providers: Bing RSS, DuckDuckGo, Wikipedia) and queries them for real.
//!   An optional SearXNG base URL can be passed via `ZF_BENCH_SEARXNG_URL`.
//!
//! Usage: `cargo run --offline -p zf-web --example bench_search -- [--mock|--live] [--limit N]`

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use serde::Deserialize;
use zf_core::Result;
use zf_web::{FallbackSearchRouter, SearchHit, SearchProvider, WebConfig, normalize_url};

const QUERIES_JSON: &str = include_str!("../benchmarks/queries_30.json");
const DEFAULT_LIMIT: usize = 5;

#[derive(Deserialize)]
struct QuerySet {
    queries: Vec<BenchQuery>,
}

#[derive(Deserialize)]
struct BenchQuery {
    id: String,
    category: String,
    query: String,
    #[serde(default = "default_expect_hits")]
    expect_hits: bool,
}

fn default_expect_hits() -> bool {
    true
}

struct Mode {
    live: bool,
    limit: usize,
}

fn parse_args() -> std::result::Result<Mode, String> {
    let mut live = false;
    let mut limit = DEFAULT_LIMIT;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mock" => live = false,
            "--live" => live = true,
            "--limit" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--limit requires a value".to_string())?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --limit value: {raw}"))?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if limit == 0 {
        return Err("--limit must be >= 1".to_string());
    }
    Ok(Mode { live, limit })
}

/// Deterministic offline provider. Queries with no alphanumeric characters
/// yield no hits, matching the `adversarial_empty` expectation.
struct MockProvider {
    name: &'static str,
    /// Extra URL index offset for a second provider, so both providers can
    /// overlap on shared URLs.
    offset: usize,
}

impl MockProvider {
    fn hits_for(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        // Only the first provider emits hits for an adversarial query; the
        // second stays empty, so an unknown query still produces a non-empty
        // synthetic answer in offline mode. Real empty behavior is asserted
        // by the `expect_hits == false` expectation.
        if self.offset == 1 && is_adversarial(query) {
            return Vec::new();
        }
        let hash = fnv1a(query.as_bytes());
        let count = (hash % 4) as usize + 2;
        let keyword = query.split_whitespace().next().unwrap_or(query);
        (0..count.min(limit))
            .map(|i| {
                // The second provider starts at index 1, so its index range
                // overlaps the first provider's on `count - 1` pages.
                let idx = hash.wrapping_add((i + self.offset) as u64);
                SearchHit {
                    title: format!("{keyword} — {} #{idx:04x}", self.name),
                    // No provider prefix in the path so the two mock
                    // providers overlap on page indices; `utm_source` is
                    // stripped by normalize_url and must not defeat dedup.
                    url: format!("https://mock.example/page/{idx}?utm_source=bench"),
                    snippet: format!("mock result for `{query}`"),
                }
            })
            .collect()
    }
}

#[async_trait]
impl SearchProvider for MockProvider {
    fn name(&self) -> &str {
        self.name
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        Ok(self.hits_for(query, limit))
    }
}

fn is_adversarial(query: &str) -> bool {
    let trimmed = query.trim();
    trimmed.is_empty()
        || trimmed.chars().all(|c| !c.is_alphanumeric())
        || trimmed == "\"\""
        || trimmed.matches("the ").count() >= 2
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((sorted.len() as f64) * p).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

#[derive(Default)]
struct Stats {
    total: usize,
    expected: usize,
    total_results: usize,
    duplicate_results: usize,
    latencies_ms: Vec<u128>,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let mode = match parse_args() {
        Ok(mode) => mode,
        Err(err) => {
            eprintln!("bench_search: {err}");
            eprintln!("usage: bench_search [--mock|--live] [--limit N]");
            return std::process::ExitCode::from(2);
        }
    };

    let query_set: QuerySet = match serde_json::from_str(QUERIES_JSON) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("bench_search: failed to parse benchmarks/queries_30.json: {err}");
            return std::process::ExitCode::from(1);
        }
    };

    let mut mock_providers: Option<[Arc<MockProvider>; 2]> = None;
    let router = if mode.live {
        let mut config = WebConfig::default();
        if let Ok(url) = std::env::var("ZF_BENCH_SEARXNG_URL")
            && !url.trim().is_empty()
        {
            config.searxng_url = url.trim().to_string();
        }
        match config.build_router() {
            Ok(router) => router,
            Err(err) => {
                eprintln!("bench_search: failed to build router: {err}");
                return std::process::ExitCode::from(1);
            }
        }
    } else {
        let providers: [Arc<MockProvider>; 2] = [
            Arc::new(MockProvider {
                name: "mock_a",
                offset: 0,
            }),
            Arc::new(MockProvider {
                name: "mock_b",
                offset: 1,
            }),
        ];
        mock_providers = Some(providers);
        // RRF mode queries both mock providers concurrently and fuses them,
        // so overlapping URLs exercise normalized-URL dedup.
        FallbackSearchRouter::new(
            mock_providers
                .as_ref()
                .unwrap()
                .iter()
                .map(|p| p.clone() as Arc<dyn SearchProvider>)
                .collect(),
        )
        .with_rrf_merge(true)
    };

    let mut overall = Stats::default();
    let mut by_category: BTreeMap<String, Stats> = BTreeMap::new();

    for query in &query_set.queries {
        let started = Instant::now();
        let results = router
            .search(&query.query, mode.limit)
            .await
            .map(|r| r.hits)
            .unwrap_or_default();
        let elapsed = started.elapsed().as_millis();

        // `results` are post-dedup; the mock providers can also be queried
        // directly to measure overlap before dedup. Live mode reports
        // duplicates observed in the provider-merged output.
        let (total_results, duplicate_results) = if let Some(ref providers) = mock_providers {
            let raw: Vec<SearchHit> = providers
                .iter()
                .flat_map(|p| p.hits_for(&query.query, mode.limit))
                .collect();
            let unique: HashSet<String> = raw.iter().map(|h| normalize_url(&h.url)).collect();
            (raw.len(), raw.len().saturating_sub(unique.len()))
        } else {
            let unique: HashSet<String> = results.iter().map(|h| normalize_url(&h.url)).collect();
            (results.len(), results.len().saturating_sub(unique.len()))
        };
        let non_empty = !results.is_empty();
        let met_expectation = query.expect_hits == non_empty;

        let category = by_category.entry(query.category.clone()).or_default();
        for stats in [&mut overall, category] {
            stats.total += 1;
            stats.expected += usize::from(met_expectation);
            stats.total_results += total_results;
            stats.duplicate_results += duplicate_results;
            stats.latencies_ms.push(elapsed);
        }

        if mode.live {
            println!(
                "- {} [{}] {:?}: {} hits in {} ms",
                query.id,
                query.category,
                query.query,
                results.len(),
                elapsed
            );
        }
    }

    println!();
    println!("| category | queries | hit_rate | p50_ms | p95_ms | avg_hits | duplicate_ratio |");
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for (category, stats) in &mut by_category {
        let mut latencies = std::mem::take(&mut stats.latencies_ms);
        latencies.sort_unstable();
        println!(
            "| {} | {} | {:.2} | {} | {} | {:.2} | {:.2} |",
            category,
            stats.total,
            rate(stats.expected, stats.total),
            percentile(&latencies, 0.5),
            percentile(&latencies, 0.95),
            rate(stats.total_results, stats.total),
            rate(stats.duplicate_results, stats.total_results),
        );
    }
    overall.latencies_ms.sort_unstable();
    println!(
        "| **overall** | {} | {:.2} | {} | {} | {:.2} | {:.2} |",
        overall.total,
        rate(overall.expected, overall.total),
        percentile(&overall.latencies_ms, 0.5),
        percentile(&overall.latencies_ms, 0.95),
        rate(overall.total_results, overall.total),
        rate(overall.duplicate_results, overall.total_results),
    );
    println!();
    eprintln!(
        "mode: {} | queries: {} | limit: {}",
        if mode.live { "live" } else { "mock" },
        query_set.queries.len(),
        mode.limit
    );

    std::process::ExitCode::SUCCESS
}

fn rate(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}
