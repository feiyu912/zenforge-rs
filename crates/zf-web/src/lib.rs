//! `zf-web`: model-agnostic, free-first web retrieval infrastructure.
//!
//! Layers:
//!
//! * [`provider`] — uniform `SearchProvider`/`FetchProvider` traits and the
//!   built-in backends (SearXNG, DuckDuckGo, Wikipedia, Exa, Tavily, Brave).
//! * [`router`] — priority fallback with temporary circuit breaking, optional
//!   concurrent RRF fusion, and URL-normalization dedup.
//! * [`cache`] — persistent SQLite (WAL) cache at `<data-dir>/web-cache.db`.
//! * [`fetch`] — fail-closed SSRF-safe fetching, HTML→Markdown, optional Jina
//!   L2 fallback, and the untrusted-document boundary wrapper.
//! * [`bm25`] — English/Chinese mixed BM25 chunk recall.
//! * [`tools`] — the four read-only model tools (`web_search`, `web_fetch`,
//!   `web_batch_fetch`, `web_find`).

pub mod bm25;
pub mod cache;
pub mod fetch;
pub mod provider;
pub mod router;
pub mod tools;

pub use bm25::{
    Bm25Index, Chunk, ScoredChunk, chunk_markdown, render_hits as render_passages, tokenize,
};
pub use cache::{CACHE_FILE, FETCH_TTL, SEARCH_TTL, WebCache};
pub use fetch::{
    FIRECRAWL_DEFAULT_URL, FetchOptions, FirecrawlFetcher, JINA_READER_PREFIX, L2_MIN_CHARS,
    L2_MIN_OUTPUT_CHARS, RawFetch, ValidatedTarget, build_client, build_pinned_client,
    content_hash, fetch_page, fetch_raw, html_to_markdown, resolve_validated_target, sha256_hex,
    utc_rfc3339_now, validate_and_resolve_url, validate_pinned_addrs, validate_redirect_target,
    validate_redirect_target_resolved, validate_url, wrap_untrusted,
};
pub use provider::{
    BingRssProvider, BraveProvider, DeepSeekSearchProvider, DuckDuckGoProvider, ExaProvider,
    FetchProvider, FetchedPage, GoogleNewsRssProvider, MAX_CONTENT_CHARS, MAX_SNIPPET_CHARS,
    SearchHit, SearchProvider, SearxngProvider, TavilyProvider, WikipediaProvider,
    google_news_locale, parse_bing_rss, parse_brave, parse_deepseek, parse_exa,
    parse_google_news_rss, parse_searxng, parse_tavily, parse_wikipedia,
};
pub use router::{DEFAULT_COOLDOWN, FallbackSearchRouter, RoutedSearch, normalize_url, rrf_merge};
pub use tools::{
    BATCH_CONCURRENCY, BuildError, PER_DOMAIN_CONCURRENCY, SharedSearchRouter, WebBatchFetchTool,
    WebConfig, WebConfigUpdate, WebConfigView, WebFetchTool, WebFindTool, WebSearchTool,
    WebSettings, WebToolContext, build_tools, render_with_provenance,
};
