//! Model-agnostic search and fetch provider traits plus the built-in
//! free-first search backends.
//!
//! `SearxngProvider` (self-hosted, free), `GoogleNewsRssProvider` (key-free
//! news RSS), `BingRssProvider` (key-free RSS), `DuckDuckGoProvider` (key-free
//! HTML) and `WikipediaProvider` (key-free MediaWiki API) need no API key. The
//! remaining providers (`DeepSeekSearch`, `Exa`, `Tavily`, `Brave`) activate
//! only when a key is configured.

use async_trait::async_trait;
use serde_json::Value;
use zf_core::{Result, ZfError};
use zf_tools::html_text::html_to_text;

/// Maximum response body accepted from a search backend, in bytes.
pub const MAX_RESPONSE_BYTES: usize = 2_000_000;
/// Upper bound on snippet length in characters.
pub const MAX_SNIPPET_CHARS: usize = 400;
/// Upper bound on rich page content returned by full-content providers
/// (e.g. DeepSeek `need_content: true`) so one search round can carry enough
/// context for the model without flooding the window.
pub const MAX_CONTENT_CHARS: usize = 1200;
/// Per-request timeout for search calls.
pub const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// TCP/TLS connect timeout so blocked endpoints fail fast and trip the breaker.
pub const DEFAULT_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

const USER_AGENT: &str =
    "Mozilla/5.0 (compatible; zenforge/0.1; +https://github.com/feiyu912/zenforge)";

const BING_RSS_ENDPOINT: &str = "https://cn.bing.com/search";
const DUCKDUCKGO_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const WIKIPEDIA_API: &str = "https://zh.wikipedia.org/w/api.php";
const EXA_ENDPOINT: &str = "https://api.exa.ai/search";
const TAVILY_ENDPOINT: &str = "https://api.tavily.com/search";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const DEEPSEEK_SEARCH_ENDPOINT: &str = "https://api.deepseek.com/v1/tools/search";
const GOOGLE_NEWS_RSS_ENDPOINT: &str = "https://news.google.com/rss/search";

/// One uniform search hit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Uniform search backend.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    /// Stable backend name (`searxng`, `duckduckgo`, ...).
    fn name(&self) -> &str;

    /// Runs a query and returns at most `limit` hits.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>>;
}

/// Uniform page fetcher used by the L1/L2 fetch pipeline.
#[async_trait]
pub trait FetchProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Fetches `url` and returns clean Markdown (or an error string for a
    /// fail-closed refusal).
    async fn fetch(&self, url: &str) -> Result<FetchedPage>;
}

/// Result of a fetch provider call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPage {
    /// Final URL after any validated redirects.
    pub url: String,
    /// HTTP status observed at the final hop.
    pub status: u16,
    /// Clean Markdown (or plain text) body.
    pub markdown: String,
    /// Header/title extracted from the source if available.
    pub title: String,
    /// True when the page came from the L2 reader fallback.
    pub via_fallback: bool,
    /// UTC RFC 3339 timestamp when the page was retrieved.
    pub retrieved_at: String,
    /// Lowercase hex SHA-256 of the extracted `markdown`.
    pub content_hash: String,
}

impl FetchedPage {
    /// Builds a provenance header line for tool output, e.g.
    /// `Source: <url> | Fetched: <retrieved_at> | SHA-256: <first 16 hex>`.
    pub fn provenance_line(&self) -> String {
        let short_hash: String = self.content_hash.chars().take(16).collect();
        format!(
            "Source: {} | Fetched: {} | SHA-256: {}",
            self.url, self.retrieved_at, short_hash
        )
    }
}

fn build_client(timeout: std::time::Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|err| ZfError::Tool(format!("WEB_PROVIDER_ERROR: build client: {err}")))
}

fn provider_err(provider: &str, message: impl std::fmt::Display) -> ZfError {
    ZfError::Tool(format!("WEB_PROVIDER_ERROR: {provider}: {message}"))
}

/// Truncates and collapses a snippet to [`MAX_SNIPPET_CHARS`].
fn truncate_snippet(snippet: &str) -> String {
    let collapsed = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_SNIPPET_CHARS).collect()
}

/// Collapses whitespace and truncates rich page content to
/// [`MAX_CONTENT_CHARS`] characters for the `web_search` snippet field.
fn truncate_content(content: &str) -> String {
    let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_CONTENT_CHARS).collect()
}

async fn read_capped(response: reqwest::Response, provider: &str) -> Result<String> {
    let bytes = response
        .bytes()
        .await
        .map_err(|err| provider_err(provider, format!("read body: {err}")))?;
    let slice = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];
    Ok(String::from_utf8_lossy(slice).into_owned())
}

/// Percent-decodes `input` (`+` as space) for query strings / wrapped links.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{name}=");
    let idx = lower.find(&needle)?;
    let rest = &attrs[idx + needle.len()..];
    let first = rest.chars().next()?;
    if first == '"' || first == '\'' {
        let end = rest[1..].find(first)?;
        Some(rest[1..1 + end].to_string())
    } else {
        let end = rest
            .find([' ', '\t', '\r', '\n', '>'])
            .unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

/// Unwraps a DuckDuckGo `uddg=` redirect link into the real destination.
fn unwrap_ddg_href(href: &str) -> String {
    let href = href.trim();
    let absolute = if href.starts_with("//") {
        format!("https:{href}")
    } else if href.starts_with('/') {
        format!("https://duckduckgo.com{href}")
    } else {
        href.to_string()
    };
    if let Some(pos) = absolute.find("uddg=") {
        let rest = &absolute[pos + "uddg=".len()..];
        let end = rest.find('&').unwrap_or(rest.len());
        return percent_decode(&rest[..end]);
    }
    absolute
}

/// Parses the DuckDuckGo HTML results page into hits.
pub fn parse_duckduckgo(html: &str, max_results: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("class=\"") {
        let after = &rest[start + "class=\"".len()..];
        let Some(quote_end) = after.find('"') else {
            break;
        };
        let class = &after[..quote_end];
        let tag_start = rest[..start].rfind('<').unwrap_or(0);
        let tag = &rest[tag_start..];
        let Some(gt) = tag.find('>') else {
            break;
        };
        let consumed = tag_start + gt + 1;
        let is_result_block = class.split_whitespace().any(|token| token == "result");
        rest = &rest[consumed..];
        if !is_result_block || hits.len() >= max_results {
            continue;
        }
        let block = rest;
        let block_end = block
            .find("class=\"result ")
            .or_else(|| block.find("class=\"result\""))
            .unwrap_or(block.len());
        let block = &block[..block_end];
        if let Some(hit) = parse_ddg_block(block) {
            hits.push(hit);
        }
    }
    hits
}

fn parse_ddg_block(block: &str) -> Option<SearchHit> {
    let anchor = block.find("result__a")?;
    let anchor_tag_start = block[..anchor].rfind('<')?;
    let anchor_tag_end = anchor + block[anchor..].find('>')?;
    let attrs = &block[anchor_tag_start..anchor_tag_end];
    let href = attr_value(attrs, "href")?;
    let url = unwrap_ddg_href(&href);
    let title = html_to_text(&block[anchor_tag_end + 1..]);
    let title = title.lines().next().unwrap_or("").trim().to_string();
    let snippet = block
        .find("result__snippet")
        .and_then(|s| {
            let tag_end = s + block[s..].find('>')? + 1;
            let close = tag_end + block[tag_end..].find("</a>")?;
            Some(html_to_text(&block[tag_end..close]))
        })
        .unwrap_or_default();
    if url.is_empty() || title.is_empty() {
        return None;
    }
    Some(SearchHit {
        title,
        url,
        snippet: truncate_snippet(&snippet),
    })
}

/// SearXNG search provider (self-hosted, JSON output).
pub struct SearxngProvider {
    endpoint: String,
    client: reqwest::Client,
}

impl SearxngProvider {
    /// Builds a provider against `base_url`; `format=json` is appended.
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        let endpoint = format!("{}/search", base_url.into().trim_end_matches('/'));
        Ok(Self {
            endpoint,
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for SearxngProvider {
    fn name(&self) -> &str {
        "searxng"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let response = self
            .client
            .get(&self.endpoint)
            .query(&[("q", query), ("format", "json")])
            .send()
            .await
            .map_err(|err| provider_err("searxng", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "searxng",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "searxng").await?;
        parse_searxng(&body, limit)
    }
}

/// Parses SearXNG JSON (`{"results":[{title,url,content}]}`) into hits.
pub fn parse_searxng(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("searxng", format!("invalid JSON: {err}")))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?.to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&url)
                .to_string();
            let snippet = item
                .get("content")
                .and_then(Value::as_str)
                .map(truncate_snippet)
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Key-free DuckDuckGo HTML search provider.
pub struct DuckDuckGoProvider {
    client: reqwest::Client,
}

impl DuckDuckGoProvider {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for DuckDuckGoProvider {
    fn name(&self) -> &str {
        "duckduckgo"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let response = self
            .client
            .post(DUCKDUCKGO_ENDPOINT)
            .form(&[("q", query)])
            .send()
            .await
            .map_err(|err| provider_err("duckduckgo", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "duckduckgo",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "duckduckgo").await?;
        Ok(parse_duckduckgo(&body, limit))
    }
}

/// Key-free Wikipedia search via the MediaWiki API, routed to `zh` or `en`
/// based on whether the query contains CJK characters.
pub struct WikipediaProvider {
    client: reqwest::Client,
}

impl WikipediaProvider {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

/// Picks the Wikipedia language edition for a query.
pub fn wikipedia_lang(query: &str) -> &'static str {
    if query.chars().any(is_han_char) {
        "zh"
    } else {
        "en"
    }
}

fn is_han_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0xF900..=0xFAFF
    )
}

#[async_trait]
impl SearchProvider for WikipediaProvider {
    fn name(&self) -> &str {
        "wikipedia"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let lang = wikipedia_lang(query);
        let endpoint = if lang == "zh" {
            WIKIPEDIA_API.to_string()
        } else {
            WIKIPEDIA_API.replace("/zh.", "/en.")
        };
        let response = self
            .client
            .get(&endpoint)
            .query(&[
                ("action", "query".to_string()),
                ("list", "search".to_string()),
                ("srsearch", query.to_string()),
                ("format", "json".to_string()),
                ("srlimit", limit.to_string()),
            ])
            .send()
            .await
            .map_err(|err| provider_err("wikipedia", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "wikipedia",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "wikipedia").await?;
        parse_wikipedia(&body, lang, limit)
    }
}

/// Parses a MediaWiki `list=search` JSON response into hits.
pub fn parse_wikipedia(body: &str, lang: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("wikipedia", format!("invalid JSON: {err}")))?;
    let results = value
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.to_string();
            let slug = title.replace(' ', "_");
            let url = format!("https://{lang}.wikipedia.org/wiki/{slug}");
            let snippet = item
                .get("snippet")
                .and_then(Value::as_str)
                .map(html_to_text)
                .map(|s| truncate_snippet(&s))
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Exa neural search provider (requires API key).
pub struct ExaProvider {
    api_key: String,
    client: reqwest::Client,
}

impl ExaProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Ok(Self {
            api_key: api_key.into(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for ExaProvider {
    fn name(&self) -> &str {
        "exa"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let payload = serde_json::json!({
            "query": query,
            "numResults": limit,
            "contents": { "text": { "maxCharacters": 300 } },
        });
        let response = self
            .client
            .post(EXA_ENDPOINT)
            .header("x-api-key", &self.api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| provider_err("exa", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "exa",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "exa").await?;
        parse_exa(&body, limit)
    }
}

/// Parses an Exa `/search` JSON response.
pub fn parse_exa(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("exa", format!("invalid JSON: {err}")))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?.to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&url)
                .to_string();
            let snippet = item
                .get("text")
                .or_else(|| item.get("snippet"))
                .and_then(Value::as_str)
                .map(truncate_snippet)
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Tavily search provider (requires API key).
pub struct TavilyProvider {
    api_key: String,
    client: reqwest::Client,
}

impl TavilyProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Ok(Self {
            api_key: api_key.into(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for TavilyProvider {
    fn name(&self) -> &str {
        "tavily"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let payload = serde_json::json!({
            "query": query,
            "max_results": limit,
            "search_depth": "basic",
        });
        let response = self
            .client
            .post(TAVILY_ENDPOINT)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&payload)
            .send()
            .await
            .map_err(|err| provider_err("tavily", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "tavily",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "tavily").await?;
        parse_tavily(&body, limit)
    }
}

/// Parses a Tavily `/search` JSON response.
pub fn parse_tavily(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("tavily", format!("invalid JSON: {err}")))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?.to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&url)
                .to_string();
            let snippet = item
                .get("content")
                .and_then(Value::as_str)
                .map(truncate_snippet)
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Brave Web Search provider (requires API key).
pub struct BraveProvider {
    api_key: String,
    client: reqwest::Client,
}

impl BraveProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Ok(Self {
            api_key: api_key.into(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for BraveProvider {
    fn name(&self) -> &str {
        "brave"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let response = self
            .client
            .get(BRAVE_ENDPOINT)
            .header("X-Subscription-Token", &self.api_key)
            .header("Accept", "application/json")
            .query(&[("q", query), ("count", &limit.to_string())])
            .send()
            .await
            .map_err(|err| provider_err("brave", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "brave",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "brave").await?;
        parse_brave(&body, limit)
    }
}

/// Parses a Brave Web Search JSON response.
pub fn parse_brave(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("brave", format!("invalid JSON: {err}")))?;
    let results = value
        .get("web")
        .and_then(|web| web.get("results"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?.to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&url)
                .to_string();
            let snippet = item
                .get("description")
                .and_then(Value::as_str)
                .map(html_to_text)
                .map(|d| truncate_snippet(&d))
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Official DeepSeek Search provider (`POST /v1/tools/search`).
///
/// Sends `need_content: true` so each hit carries the page's readable content
/// (truncated to [`MAX_CONTENT_CHARS`]) in `snippet`, letting the model answer
/// from one search round. Requires an API key.
pub struct DeepSeekSearchProvider {
    api_key: String,
    endpoint: String,
    client: reqwest::Client,
}

impl DeepSeekSearchProvider {
    /// Builds a provider against the official endpoint.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Self::with_endpoint(api_key, DEEPSEEK_SEARCH_ENDPOINT)
    }

    /// Builds a provider against an explicit `endpoint` (used by tests).
    pub fn with_endpoint(api_key: impl Into<String>, endpoint: impl Into<String>) -> Result<Self> {
        Ok(Self {
            api_key: api_key.into(),
            endpoint: endpoint.into(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for DeepSeekSearchProvider {
    fn name(&self) -> &str {
        "deepseek"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let count = limit.clamp(1, 20);
        let payload = serde_json::json!({
            "query": query,
            "count": count,
            "need_content": true,
        });
        let response = self
            .client
            .post(&self.endpoint)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&payload)
            .send()
            .await
            .map_err(|err| provider_err("deepseek", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "deepseek",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "deepseek").await?;
        parse_deepseek(&body, count)
    }
}

/// Parses a DeepSeek Search response into [`SearchHit`]s.
///
/// Accepts results under a top-level `results`, `data.results`, or `items`
/// array. Each entry needs a `url`/`link` and `title`; `content` is preferred
/// over `snippet`/`summary` and truncated to [`MAX_CONTENT_CHARS`].
pub fn parse_deepseek(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| provider_err("deepseek", format!("invalid JSON: {err}")))?;
    let results = value
        .get("results")
        .or_else(|| value.get("data").and_then(|data| data.get("results")))
        .or_else(|| value.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .iter()
        .take(max_results)
        .filter_map(|item| {
            let url = item
                .get("url")
                .or_else(|| item.get("link"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if url.is_empty() {
                return None;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| url.clone());
            let snippet = ["content", "snippet", "summary"]
                .iter()
                .find_map(|key| item.get(*key).and_then(Value::as_str))
                .map(truncate_content)
                .unwrap_or_default();
            Some(SearchHit {
                title,
                url,
                snippet,
            })
        })
        .collect())
}

/// Key-free Google News RSS search provider.
///
/// Uses the `hl=zh-CN&gl=CN&ceid=CN:zh-Hans` feed when the query contains
/// non-ASCII characters (Chinese/Japanese/Korean) and `hl=en-US&gl=US&ceid=US:en`
/// otherwise, giving fast key-free Chinese/English news recall.
pub struct GoogleNewsRssProvider {
    endpoint: String,
    client: reqwest::Client,
}

impl GoogleNewsRssProvider {
    pub fn new() -> Result<Self> {
        Ok(Self {
            endpoint: GOOGLE_NEWS_RSS_ENDPOINT.to_string(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

/// Picks the Google News locale parameters for a query: `zh-CN` feed for
/// non-ASCII (e.g. CJK) queries, `en-US` otherwise.
pub fn google_news_locale(query: &str) -> (&'static str, &'static str, &'static str) {
    if !query.is_ascii() {
        ("zh-CN", "CN", "CN:zh-Hans")
    } else {
        ("en-US", "US", "US:en")
    }
}

#[async_trait]
impl SearchProvider for GoogleNewsRssProvider {
    fn name(&self) -> &str {
        "google_news_rss"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let (hl, gl, ceid) = google_news_locale(query);
        let response = self
            .client
            .get(&self.endpoint)
            .header("Accept", "application/rss+xml, application/xml, text/xml")
            .query(&[("q", query), ("hl", hl), ("gl", gl), ("ceid", ceid)])
            .send()
            .await
            .map_err(|err| provider_err("google_news_rss", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "google_news_rss",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "google_news_rss").await?;
        let hits = parse_google_news_rss(&body, limit);
        if hits.is_empty() {
            return Err(provider_err("google_news_rss", "no results parsed"));
        }
        Ok(hits)
    }
}

/// Parses a Google News RSS 2.0 XML response into uniform [`SearchHit`]s.
pub fn parse_google_news_rss(xml: &str, max_results: usize) -> Vec<SearchHit> {
    parse_rss_items(xml, max_results)
}

/// Key-free Bing RSS search provider (`https://cn.bing.com/search?format=rss`).
///
/// Works directly without a proxy in both global and China networks and returns
/// clean RSS 2.0 `<item>` entries with titles, links, and snippets.
pub struct BingRssProvider {
    endpoint: String,
    client: reqwest::Client,
}

impl BingRssProvider {
    pub fn new() -> Result<Self> {
        Ok(Self {
            endpoint: BING_RSS_ENDPOINT.to_string(),
            client: build_client(DEFAULT_TIMEOUT)?,
        })
    }
}

#[async_trait]
impl SearchProvider for BingRssProvider {
    fn name(&self) -> &str {
        "bing_rss"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let response = self
            .client
            .get(&self.endpoint)
            .header("Accept", "application/rss+xml, application/xml, text/xml")
            .query(&[("q", query), ("format", "rss")])
            .send()
            .await
            .map_err(|err| provider_err("bing_rss", format!("request: {err}")))?;
        if !response.status().is_success() {
            return Err(provider_err(
                "bing_rss",
                format!("HTTP {}", response.status().as_u16()),
            ));
        }
        let body = read_capped(response, "bing_rss").await?;
        let hits = parse_bing_rss(&body, limit);
        if hits.is_empty() {
            return Err(provider_err("bing_rss", "no results parsed"));
        }
        Ok(hits)
    }
}

/// Extracts the inner text of the first `<tag>...</tag>` occurrence in `slice`.
fn extract_xml_tag<'a>(slice: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = slice.find(&open)? + open.len();
    let rest = &slice[start..];
    let end = rest.find(&close)?;
    let raw = rest[..end].trim();
    if let Some(inner) = raw
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        Some(inner.trim())
    } else {
        Some(raw)
    }
}

/// Parses a Bing RSS 2.0 XML response into uniform [`SearchHit`]s.
pub fn parse_bing_rss(xml: &str, max_results: usize) -> Vec<SearchHit> {
    parse_rss_items(xml, max_results)
}

/// Parses RSS 2.0 `<item>` entries (`<title>`, `<link>`, `<description>`) into
/// uniform [`SearchHit`]s. Shared by the Bing and Google News RSS providers.
fn parse_rss_items(xml: &str, max_results: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut rest = xml;
    while hits.len() < max_results {
        let Some(item_start) = rest.find("<item>") else {
            break;
        };
        let after_open = &rest[item_start + "<item>".len()..];
        let Some(item_end) = after_open.find("</item>") else {
            break;
        };
        let item = &after_open[..item_end];
        rest = &after_open[item_end + "</item>".len()..];

        let Some(raw_link) = extract_xml_tag(item, "link") else {
            continue;
        };
        let url = html_to_text(raw_link).trim().to_string();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            continue;
        }
        let title = extract_xml_tag(item, "title")
            .map(|t| html_to_text(t).trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| url.clone());
        let snippet = extract_xml_tag(item, "description")
            .map(html_to_text)
            .map(|s| truncate_snippet(&s))
            .unwrap_or_default();

        hits.push(SearchHit {
            title,
            url,
            snippet,
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_searxng_json() {
        let body =
            r#"{"results":[{"title":"Rust","url":"https://rust-lang.org","content":"fast"}]}"#;
        let hits = parse_searxng(body, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Rust");
    }

    #[test]
    fn parses_exa_and_tavily_and_brave() {
        let exa = r#"{"results":[{"title":"E","url":"https://e.dev","text":"exa text"}]}"#;
        assert_eq!(parse_exa(exa, 5).unwrap()[0].snippet, "exa text");
        let tavily = r#"{"results":[{"title":"T","url":"https://t.dev","content":"tavily"}]}"#;
        assert_eq!(parse_tavily(tavily, 5).unwrap()[0].url, "https://t.dev");
        let brave = r#"{"web":{"results":[{"title":"B","url":"https://b.dev","description":"d &amp; e"}]}}"#;
        assert_eq!(parse_brave(brave, 5).unwrap()[0].snippet, "d & e");
    }

    #[test]
    fn wikipedia_routes_chinese_queries_to_zh() {
        assert_eq!(wikipedia_lang("网页检索"), "zh");
        assert_eq!(wikipedia_lang("rust language"), "en");
        let zh =
            r#"{"query":{"search":[{"title":"Rust 语言","snippet":"<span>系统</span>编程"}]}}"#;
        let hits = parse_wikipedia(zh, "zh", 5).unwrap();
        assert_eq!(hits[0].url, "https://zh.wikipedia.org/wiki/Rust_语言");
        assert_eq!(hits[0].snippet, "系统编程");
    }

    #[test]
    fn duckduckgo_real_url_is_decoded() {
        let html = r#"<div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&rut=x">Rust</a><a class="result__snippet">Fast</a></div>"#;
        let hits = parse_duckduckgo(html, 5);
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");
        assert_eq!(hits[0].snippet, "Fast");
    }

    #[test]
    fn percent_decode_handles_plus_and_percent() {
        assert_eq!(percent_decode("a%20b+c%2Fd"), "a b c/d");
        assert_eq!(percent_decode("100%zz"), "100%zz");
    }

    #[test]
    fn parses_bing_rss_chinese_and_english_items() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel>
  <title>Rust tokio</title>
  <item>
    <title>Tokio &amp; Rust 异步运行时</title>
    <link>https://tokio.rs/</link>
    <description><![CDATA[An asynchronous <b>Rust</b> runtime &amp; ecosystem.]]></description>
  </item>
  <item>
    <title>Skip Relative</title>
    <link>/relative/path</link>
    <description>ignored</description>
  </item>
  <item>
    <title>中文文档</title>
    <link>https://course.rs/async/intro.html</link>
    <description>Rust 异步编程指南</description>
  </item>
</channel></rss>"#;
        let hits = parse_bing_rss(xml, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Tokio & Rust 异步运行时");
        assert_eq!(hits[0].url, "https://tokio.rs/");
        assert_eq!(hits[0].snippet, "An asynchronous Rust runtime & ecosystem.");
        assert_eq!(hits[1].title, "中文文档");
        assert_eq!(hits[1].url, "https://course.rs/async/intro.html");
        assert_eq!(hits[1].snippet, "Rust 异步编程指南");
    }

    #[test]
    fn bing_rss_respects_max_results() {
        let xml = r#"<rss><channel>
<item><title>A</title><link>https://a.example</link><description>1</description></item>
<item><title>B</title><link>https://b.example</link><description>2</description></item>
</channel></rss>"#;
        let hits = parse_bing_rss(xml, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a.example");
    }

    #[test]
    fn parses_deepseek_top_level_results_and_prefers_content() {
        let long = "x".repeat(MAX_CONTENT_CHARS + 200);
        let body = serde_json::json!({
            "results": [
                {
                    "title": "Rust 2026",
                    "url": "https://rust.example/post",
                    "content": long,
                    "snippet": "short"
                },
                {
                    "title": "Fallback",
                    "link": "https://fallback.example/",
                    "summary": "summary only"
                }
            ]
        })
        .to_string();
        let hits = parse_deepseek(&body, 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust 2026");
        assert_eq!(hits[0].url, "https://rust.example/post");
        // rich content preferred over snippet, truncated to MAX_CONTENT_CHARS
        assert_eq!(hits[0].snippet.chars().count(), MAX_CONTENT_CHARS);
        assert_eq!(hits[1].url, "https://fallback.example/");
        assert_eq!(hits[1].snippet, "summary only");
    }

    #[test]
    fn parses_deepseek_nested_and_items_shapes() {
        let nested =
            r#"{"data":{"results":[{"title":"N","url":"https://n.dev","snippet":"nested"}]}}"#;
        let hits = parse_deepseek(nested, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://n.dev");
        assert_eq!(hits[0].snippet, "nested");

        let items = r#"{"items":[{"title":"I","url":"https://i.dev"}]}"#;
        let hits = parse_deepseek(items, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "I");

        // Entries without a URL are skipped; malformed JSON errors.
        let skipped = r#"{"results":[{"title":"no url"},{"url":"https://ok.dev"}]}"#;
        let hits = parse_deepseek(skipped, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "https://ok.dev");
        assert!(parse_deepseek("not json", 5).is_err());
    }

    #[test]
    fn parses_google_news_rss_items() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel>
  <title>"AI" - Google News</title>
  <item>
    <title>Rust 发布新版本 - 科技日报</title>
    <link>https://news.google.com/rss/articles/abc</link>
    <description>Rust 编程语言发布新版本</description>
  </item>
  <item>
    <title>Missing Link</title>
    <description>ignored</description>
  </item>
  <item>
    <title>OpenAI news</title>
    <link>https://news.google.com/rss/articles/def</link>
    <description>Latest AI &amp; ML updates</description>
  </item>
</channel></rss>"#;
        let hits = parse_google_news_rss(xml, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust 发布新版本 - 科技日报");
        assert_eq!(hits[0].url, "https://news.google.com/rss/articles/abc");
        assert_eq!(hits[0].snippet, "Rust 编程语言发布新版本");
        assert_eq!(hits[1].snippet, "Latest AI & ML updates");
        assert_eq!(parse_google_news_rss(xml, 1).len(), 1);
    }

    #[test]
    fn google_news_locale_switches_on_non_ascii_queries() {
        assert_eq!(
            google_news_locale("人工智能 新闻"),
            ("zh-CN", "CN", "CN:zh-Hans")
        );
        assert_eq!(google_news_locale("rust news"), ("en-US", "US", "US:en"));
    }

    #[tokio::test]
    async fn deepseek_provider_sends_bearer_auth_and_need_content() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let mut req = String::new();
            // Read headers + body (Content-Length bounded).
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.push_str(&String::from_utf8_lossy(&buf[..n]));
                if let Some(idx) = req.find("\r\n\r\n") {
                    let head = &req[..idx];
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if req.len() >= idx + 4 + content_len {
                        break;
                    }
                }
            }
            let body = r#"{"results":[{"title":"DS","url":"https://ds.dev","content":"body"}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            req
        });

        let provider = DeepSeekSearchProvider::with_endpoint(
            "ds-test-key",
            format!("http://{addr}/v1/tools/search"),
        )
        .unwrap();
        let hits = provider.search("rust web search", 30).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "DS");
        assert_eq!(hits[0].url, "https://ds.dev");
        assert_eq!(hits[0].snippet, "body");

        let req = server.await.unwrap();
        assert!(req.starts_with("POST /v1/tools/search "), "{req}");
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer ds-test-key"),
            "{req}"
        );
        // Count clamps to 20 and need_content is always requested.
        assert!(req.contains(r#""count":20"#), "{req}");
        assert!(req.contains(r#""need_content":true"#), "{req}");
    }
}
