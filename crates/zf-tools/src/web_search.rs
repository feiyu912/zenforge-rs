//! The `web_search` builtin tool.
//!
//! Defaults to the free DuckDuckGo HTML endpoint (no API key). Two optional
//! JSON backends are selected by environment variable: `TAVILY_API_KEY` and,
//! failing that, `BRAVE_API_KEY`. Results are parsed into a uniform
//! `title/url/snippet` list capped at [`MAX_RESULTS`].

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::html_text::html_to_text;

/// Default number of results requested when `max_results` is omitted.
pub const DEFAULT_MAX_RESULTS: usize = 5;
/// Hard ceiling on returned results.
pub const MAX_RESULTS: usize = 10;
/// Maximum accepted query length in bytes.
pub const MAX_QUERY_BYTES: usize = 512;
/// Maximum query characters echoed back / used internally.
pub const MAX_QUERY_CHARS: usize = 400;
/// Maximum snippet length in characters.
pub const MAX_SNIPPET_CHARS: usize = 400;
/// Maximum response body accepted from a search backend, in bytes.
pub const MAX_RESPONSE_BYTES: usize = 2_000_000;
/// Timeout applied to one search request.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

const DUCKDUCKGO_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const TAVILY_ENDPOINT: &str = "https://api.tavily.com/search";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

/// Environment variable opting into the Tavily JSON backend.
pub const TAVILY_API_KEY_ENV: &str = "TAVILY_API_KEY";
/// Environment variable opting into the Brave Search JSON backend.
pub const BRAVE_API_KEY_ENV: &str = "BRAVE_API_KEY";

const USER_AGENT: &str =
    "Mozilla/5.0 (compatible; zenforge/0.1; +https://github.com/feiyu912/zenforge)";

/// One parsed search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Which backend a search will use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    DuckDuckGo,
    Tavily(String),
    Brave(String),
}

impl Backend {
    /// Picks a backend from the process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Testable core of [`Backend::from_env`].
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |name: &str| {
            lookup(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        if let Some(key) = non_empty(TAVILY_API_KEY_ENV) {
            return Backend::Tavily(key);
        }
        if let Some(key) = non_empty(BRAVE_API_KEY_ENV) {
            return Backend::Brave(key);
        }
        Backend::DuckDuckGo
    }
}

fn build_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(DEFAULT_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
}

/// Validates and normalizes the caller's query and result count.
fn validate_args(query: &str, max_results: Option<i64>) -> Result<(String, usize)> {
    let query = query.trim();
    if query.is_empty() {
        return Err(ZfError::Tool(
            "SEARCH_INVALID: query must not be empty".into(),
        ));
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(ZfError::Tool(format!(
            "SEARCH_INVALID: query exceeds the maximum length of {MAX_QUERY_BYTES} bytes"
        )));
    }
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let count = match max_results {
        None => DEFAULT_MAX_RESULTS,
        Some(n) if n < 1 => {
            return Err(ZfError::Tool(
                "SEARCH_INVALID: max_results must be at least 1".into(),
            ));
        }
        Some(n) => (n as usize).min(MAX_RESULTS),
    };
    Ok((query, count))
}

fn truncate_snippet(snippet: &str) -> String {
    let collapsed = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_SNIPPET_CHARS).collect()
}

fn percent_decode(input: &str) -> String {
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

/// Extracts the real destination from a DuckDuckGo `result__a` link, which
/// wraps the target in `uddg=`; falls back to the raw href otherwise.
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

/// Returns the substring contents of every `<div ... class="...result..."...>`.
fn find_result_blocks(html: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("class=\"") {
        let after = &rest[start + "class=\"".len()..];
        let Some(quote_end) = after.find('"') else {
            break;
        };
        let class = &after[..quote_end];
        // Walk back to the opening `<` of this tag.
        let tag_start = rest[..start].rfind('<').unwrap_or(0);
        let tag = &rest[tag_start..];
        let Some(gt) = tag.find('>') else {
            break;
        };
        let consumed = tag_start + gt + 1;
        let is_result_block = class.split_whitespace().any(|token| token == "result");
        if is_result_block {
            // Take the block up to the next result block or end.
            let block_rest = &rest[consumed..];
            let block_end = block_rest
                .find("class=\"result ")
                .or_else(|| block_rest.find("class=\"result\""))
                .unwrap_or(block_rest.len());
            blocks.push(&block_rest[..block_end]);
        }
        rest = &rest[consumed..];
    }
    blocks
}

/// Parses the DuckDuckGo HTML results page into hits.
pub fn parse_duckduckgo(html: &str, max_results: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for block in find_result_blocks(html) {
        if hits.len() >= max_results {
            break;
        }
        let Some(anchor) = block.find("result__a") else {
            continue;
        };
        let anchor_tag_start = block[..anchor].rfind('<').unwrap_or(0);
        let anchor_tag_end = match block[anchor..].find('>') {
            Some(gt) => anchor + gt,
            None => continue,
        };
        let attrs = &block[anchor_tag_start..anchor_tag_end];
        let Some(href) = attr_value(attrs, "href") else {
            continue;
        };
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
            continue;
        }
        hits.push(SearchHit {
            title,
            url,
            snippet: truncate_snippet(&snippet),
        });
    }
    hits
}

fn parse_tavily(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body).map_err(|err| {
        ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: tavily invalid JSON: {err}"))
    })?;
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

fn parse_brave(body: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let value: Value = serde_json::from_str(body).map_err(|err| {
        ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: brave invalid JSON: {err}"))
    })?;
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

async fn read_capped(response: reqwest::Response) -> Result<String> {
    let bytes = response
        .bytes()
        .await
        .map_err(|err| ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: read body: {err}")))?;
    let slice = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];
    Ok(String::from_utf8_lossy(slice).into_owned())
}

async fn search(backend: &Backend, query: &str, max_results: usize) -> Result<Vec<SearchHit>> {
    let client = build_client()
        .map_err(|err| ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: build client: {err}")))?;
    match backend {
        Backend::DuckDuckGo => {
            let response = client
                .post(DUCKDUCKGO_ENDPOINT)
                .form(&[("q", query)])
                .send()
                .await
                .map_err(|err| {
                    ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: duckduckgo request: {err}"))
                })?;
            let status = response.status();
            if !status.is_success() {
                return Err(ZfError::Tool(format!(
                    "SEARCH_PROVIDER_ERROR: duckduckgo HTTP {}",
                    status.as_u16()
                )));
            }
            let body = read_capped(response).await?;
            Ok(parse_duckduckgo(&body, max_results))
        }
        Backend::Tavily(key) => {
            let payload = json!({
                "api_key": key,
                "query": query,
                "max_results": max_results,
                "search_depth": "basic",
            })
            .to_string();
            let response = client
                .post(TAVILY_ENDPOINT)
                .header("Authorization", format!("Bearer {key}"))
                .header("Content-Type", "application/json")
                .body(payload)
                .send()
                .await
                .map_err(|err| {
                    ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: tavily request: {err}"))
                })?;
            ensure_success("tavily", &response)?;
            parse_tavily(&read_capped(response).await?, max_results)
        }
        Backend::Brave(key) => {
            let response = client
                .get(BRAVE_ENDPOINT)
                .header("X-Subscription-Token", key)
                .header("Accept", "application/json")
                .query(&[("q", query), ("count", &max_results.to_string())])
                .send()
                .await
                .map_err(|err| {
                    ZfError::Tool(format!("SEARCH_PROVIDER_ERROR: brave request: {err}"))
                })?;
            ensure_success("brave", &response)?;
            parse_brave(&read_capped(response).await?, max_results)
        }
    }
}

fn ensure_success(provider: &str, response: &reqwest::Response) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    Err(ZfError::Tool(format!(
        "SEARCH_PROVIDER_ERROR: {provider} HTTP {}",
        status.as_u16()
    )))
}

/// Renders hits as a compact, model-friendly numbered list.
pub fn render(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No results.".to_string();
    }
    let mut out = String::new();
    for (index, hit) in hits.iter().enumerate() {
        out.push_str(&format!("{}. {}\n   {}\n", index + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out.trim_end().to_string()
}

/// Builtin free web search tool.
pub struct WebSearchTool {
    backend: Backend,
}

impl WebSearchTool {
    pub fn new() -> Self {
        Self::with_backend(Backend::from_env())
    }

    pub fn with_backend(backend: Backend) -> Self {
        Self { backend }
    }
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the web and return the top results (title, url, snippet). \
         Uses a free backend by default."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search query" },
                "max_results": {
                    "type": "integer",
                    "description": "Number of results to return (1-10, default 5)",
                    "minimum": 1,
                    "maximum": MAX_RESULTS
                }
            },
            "required": ["query"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `query`".into()))?;
        let max_results = args.get("max_results").and_then(Value::as_i64);
        let (query, count) = validate_args(query, max_results)?;
        let hits = search(&self.backend, &query, count).await?;
        Ok(render(&hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DDG_HTML: &str = r##"
    <html><body>
    <div class="result results_links results_links_deep web-result">
      <div class="links_main links_deep result__body">
        <h2 class="result__title">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&amp;rut=abc">Rust Programming Language</a>
        </h2>
        <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F">A language empowering everyone &amp; fast.</a>
      </div>
    </div>
    <div class="result results_links results_links_deep web-result">
      <div class="links_main links_deep result__body">
        <h2 class="result__title">
          <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F">The Rust Book</a>
        </h2>
        <a class="result__snippet" href="#">Learn Rust with a book.</a>
      </div>
    </div>
    </body></html>"##;

    #[test]
    fn parses_titles_urls_and_snippets() {
        let hits = parse_duckduckgo(DDG_HTML, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust Programming Language");
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");
        assert_eq!(hits[0].snippet, "A language empowering everyone & fast.");
        assert_eq!(hits[1].url, "https://doc.rust-lang.org/book/");
    }

    #[test]
    fn empty_results_yield_no_hits() {
        assert!(parse_duckduckgo("<html><body>nothing</body></html>", 5).is_empty());
        assert_eq!(render(&[]), "No results.");
    }

    #[test]
    fn url_decoding_handles_percent_and_plus() {
        assert_eq!(percent_decode("a%20b+c%2Fd"), "a b c/d");
        // Invalid escape is preserved literally.
        assert_eq!(percent_decode("100%zz"), "100%zz");
        assert_eq!(
            unwrap_ddg_href("//duckduckgo.com/l/?uddg=https%3A%2F%2Fx.dev%2Fa&rut=1"),
            "https://x.dev/a"
        );
    }

    #[test]
    fn max_results_caps_and_validates() {
        assert!(validate_args("   ", None).is_err());
        assert!(validate_args("ok", Some(0)).is_err());
        assert_eq!(validate_args("ok", None).unwrap().1, DEFAULT_MAX_RESULTS);
        assert_eq!(validate_args("ok", Some(50)).unwrap().1, MAX_RESULTS);
        let overlong = "q".repeat(MAX_QUERY_BYTES + 1);
        assert!(validate_args(&overlong, None).is_err());
    }

    #[test]
    fn snippet_is_truncated() {
        let long = "x".repeat(MAX_SNIPPET_CHARS + 100);
        assert_eq!(truncate_snippet(&long).chars().count(), MAX_SNIPPET_CHARS);
        let hits = parse_duckduckgo(DDG_HTML, 1);
        assert!(hits[0].snippet.len() <= MAX_SNIPPET_CHARS);
    }

    #[test]
    fn parses_tavily_and_brave_json() {
        let tavily = r#"{"results":[{"title":"T","url":"https://t.dev","content":"c"}]}"#;
        let hits = parse_tavily(tavily, 5).unwrap();
        assert_eq!(hits[0].url, "https://t.dev");

        let brave = r#"{"web":{"results":[{"title":"B","url":"https://b.dev","description":"d &amp; e"}]}}"#;
        let hits = parse_brave(brave, 5).unwrap();
        assert_eq!(hits[0].snippet, "d & e");
    }

    #[test]
    fn backend_selection_prefers_tavily_then_brave() {
        assert_eq!(
            Backend::from_lookup(|n| (n == TAVILY_API_KEY_ENV).then(|| "t".into())),
            Backend::Tavily("t".into())
        );
        assert_eq!(
            Backend::from_lookup(|n| (n == BRAVE_API_KEY_ENV).then(|| "b".into())),
            Backend::Brave("b".into())
        );
        assert_eq!(Backend::from_lookup(|_| None), Backend::DuckDuckGo);
    }

    #[tokio::test]
    async fn tool_requires_query_and_is_read_only() {
        let tool = WebSearchTool::with_backend(Backend::DuckDuckGo);
        assert!(tool.is_read_only());
        assert_eq!(tool.name(), "web_search");
        let err = tool.call(json!({})).await.unwrap_err();
        assert!(err.to_string().contains("`query`"), "{err}");
    }
}
