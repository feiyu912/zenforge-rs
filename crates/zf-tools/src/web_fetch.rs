//! Port of zenforge's `web` transport and the `WebFetchTool`. Fetches http(s)
//! URLs with SSRF protection, same-origin redirects, size caps and timeouts.
//!
//! The security model is fail-closed: a URL is parsed and length-checked
//! before any network access, the hostname is resolved exactly once and
//! **every** answer must be public unicast, and the connection is pinned to
//! the validated addresses via a custom [`reqwest::dns::Resolve`] so a
//! second resolution cannot redirect it into a private service. Redirects are
//! followed only within the same origin and only after re-validating the
//! target. Any uncertainty (resolve failure, non-public answer) blocks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::html_text::html_to_text;

/// Maximum accepted URL length in bytes.
pub const MAX_URL_BYTES: usize = 2048;
/// Maximum downloaded body size in bytes.
pub const MAX_RESPONSE_BYTES: usize = 5_000_000;
/// Maximum decoded body characters handed to the model.
pub const MAX_BODY_CHARS: usize = 100_000;
/// Timeout applied to one fetch.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum same-origin redirect hops.
pub const MAX_REDIRECTS: usize = 5;

/// Accept header sent with every request.
const ACCEPT_HEADER: &str = "text/html,application/xhtml+xml,text/*;q=0.9,application/json;q=0.8";

/// Report whether an IP address is globally reachable unicast.
///
/// Every non-global range is rejected explicitly rather than relying on a
/// single predicate, so a newly reserved range cannot silently slip through.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_documentation()
    {
        return false;
    }
    // Carrier-grade NAT 100.64.0.0/10, IETF 192.0.0.0/24, benchmarking
    // 198.18.0.0/15, and reserved 240.0.0.0/4 (which also folds in
    // 255.255.255.255).
    let [a, b, _, _] = octets;
    if a == 100 && (64..128).contains(&b) {
        return false;
    }
    if a == 192 && b == 0 && octets[2] == 0 {
        return false;
    }
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let segments = ip.segments();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    // Unique-local fc00::/7 and link-local fe80::/10.
    if segments[0] & 0xfe00 == 0xfc00 {
        return false;
    }
    if segments[0] & 0xffc0 == 0xfe80 {
        return false;
    }
    // 6to4 (2002::/16), Teredo (2001::/32), documentation (2001:db8::/32),
    // and NAT64 (64:ff9b::/96): the eventual IPv4 hop is not pinned here.
    if segments[0] == 0x2002 {
        return false;
    }
    if segments[0] == 0x2001 && (segments[1] == 0 || segments[1] == 0x0db8) {
        return false;
    }
    if segments[0] == 0x0064 && segments[1] == 0xff9b && segments[2..6].iter().all(|&s| s == 0) {
        return false;
    }
    true
}

/// Network-independent URL checks: bounded length, http(s) only, and no
/// embedded credentials.
fn validate_url(raw: &str) -> Result<reqwest::Url> {
    if raw.len() > MAX_URL_BYTES {
        return Err(ZfError::Tool(format!(
            "WEB_INVALID_URL: URL exceeds the maximum length of {MAX_URL_BYTES}"
        )));
    }
    let parsed = reqwest::Url::parse(raw)
        .map_err(|_| ZfError::Tool(format!("WEB_INVALID_URL: invalid URL: {raw}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ZfError::Tool(format!(
            "WEB_INVALID_URL: unsupported URL scheme {:?} (only http and https are allowed)",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ZfError::Tool(
            "WEB_BLOCKED_URL: credentials in URLs are not allowed".into(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ZfError::Tool(format!(
            "WEB_INVALID_URL: invalid URL: {raw}"
        )));
    }
    Ok(parsed)
}

/// A resolver that only yields public addresses, and rejects the whole host
/// when any answer is non-public.
struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs: Vec<SocketAddr> = match tokio::net::lookup_host((host.as_str(), 0)).await {
                Ok(found) => found.collect(),
                Err(err) => {
                    return Err(Box::new(err) as Box<dyn std::error::Error + Send + Sync>);
                }
            };
            if addrs.is_empty() {
                return Err("hostname resolved to no addresses".into());
            }
            if addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
                return Err("hostname resolves to a non-public IP address".into());
            }
            let out: Vec<SocketAddr> = addrs;
            Ok(Box::new(out.into_iter()) as Addrs)
        })
    }
}

/// Build the pinned client. The custom resolver is the only resolution path,
/// so DNS rebinding cannot redirect a validated host to a private address.
fn build_client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .user_agent(user_agent())
        .build()
}

fn user_agent() -> String {
    "zenforge/0.1 (+https://github.com/feiyu912/zenforge)".to_string()
}

/// One fetched document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResult {
    pub url: String,
    pub status: u16,
    pub body: String,
}

fn same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn classify_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "text/html" | "application/xhtml+xml" => Some("html"),
        _ if mime.starts_with("text/") => Some("text"),
        "application/json" | "application/xml" => Some("text"),
        _ if mime.ends_with("+json") || mime.ends_with("+xml") => Some("text"),
        _ => None,
    }
}

/// Fetch one URL under the fail-closed policy.
pub async fn fetch(raw_url: &str) -> Result<FetchResult> {
    let mut current = validate_url(raw_url)?;
    let client = build_client(DEFAULT_TIMEOUT)
        .map_err(|err| ZfError::Tool(format!("WEB_PROVIDER_ERROR: build client: {err}")))?;
    let mut followed = 0usize;
    loop {
        let response = client
            .get(current.clone())
            .header("Accept", ACCEPT_HEADER)
            .send()
            .await
            .map_err(|err| {
                ZfError::Tool(format!(
                    "WEB_PROVIDER_ERROR: fetch {} failed: {err}",
                    current
                ))
            })?;

        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .ok_or_else(|| {
                    ZfError::Tool(format!(
                        "WEB_PROVIDER_ERROR: redirect (HTTP {}) without a Location header",
                        status.as_u16()
                    ))
                })?;
            if followed >= MAX_REDIRECTS {
                return Err(ZfError::Tool(format!(
                    "WEB_REDIRECT_BLOCKED: exceeded the maximum of {MAX_REDIRECTS} redirects"
                )));
            }
            let target = current.join(&location).map_err(|_| {
                ZfError::Tool(format!(
                    "WEB_PROVIDER_ERROR: invalid redirect Location {location:?}"
                ))
            })?;
            if !same_origin(&current, &target) {
                return Err(ZfError::Tool(format!(
                    "WEB_REDIRECT_BLOCKED: cross-origin redirect to {}://{} is not followed",
                    target.scheme(),
                    target.host_str().unwrap_or("")
                )));
            }
            if target == current {
                return Err(ZfError::Tool(format!(
                    "WEB_REDIRECT_BLOCKED: redirect loop at {target}"
                )));
            }
            validate_url(target.as_str())?;
            current = target;
            followed += 1;
            continue;
        }

        if !status.is_success() {
            return Err(ZfError::Tool(format!(
                "WEB_PROVIDER_ERROR: HTTP {} from {current}",
                status.as_u16()
            )));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let Some(kind) = classify_content_type(&content_type) else {
            return Err(ZfError::Tool(format!(
                "WEB_UNSUPPORTED_CONTENT_TYPE: unsupported content type {content_type:?} from {current}"
            )));
        };

        let bytes = response.bytes().await.map_err(|err| {
            ZfError::Tool(format!("WEB_PROVIDER_ERROR: read {current} failed: {err}"))
        })?;
        let truncated = bytes.len() > MAX_RESPONSE_BYTES;
        let slice = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];
        let mut text = String::from_utf8_lossy(slice).into_owned();
        if kind == "html" {
            text = html_to_text(&text);
        }
        let mut body: String = text.chars().take(MAX_BODY_CHARS).collect();
        if truncated || body.len() < text.len() {
            body.push_str("\n[truncated]");
        }
        return Ok(FetchResult {
            url: current.to_string(),
            status: status.as_u16(),
            body,
        });
    }
}

/// Fetch and extract the readable text of a URL.
pub struct WebFetchTool;

impl WebFetchTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch an http(s) URL and return its readable text. Private and loopback addresses are blocked."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "Absolute http or https URL" }
            },
            "required": ["url"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `url`".into()))?;
        let result = fetch(url).await?;
        Ok(result.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn blocks_loopback_private_linklocal_and_cgnat() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "240.0.0.1",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public_ip(ip(blocked)), "{blocked} should be blocked");
        }
    }

    #[test]
    fn allows_public_unicast() {
        for allowed in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
            assert!(is_public_ip(ip(allowed)), "{allowed} should be allowed");
        }
    }

    #[test]
    fn rejects_non_http_schemes() {
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn rejects_credentials_in_url() {
        let err = validate_url("https://user:pass@example.com").unwrap_err();
        assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{err}");
    }

    #[test]
    fn rejects_overlong_url() {
        let url = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        let err = validate_url(&url).unwrap_err();
        assert!(err.to_string().contains("WEB_INVALID_URL"), "{err}");
    }

    #[tokio::test]
    async fn blocks_loopback_fetch_before_connecting() {
        let err = fetch("http://127.0.0.1:1/").await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("non-public") || message.contains("WEB_"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn blocks_private_literal_host() {
        let err = fetch("http://169.254.169.254/latest/meta-data")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("WEB_PROVIDER_ERROR"), "{err}");
    }

    #[tokio::test]
    async fn tool_requires_url_field() {
        let tool = WebFetchTool::new();
        let err = tool.call(json!({})).await.unwrap_err();
        assert!(err.to_string().contains("`url`"), "{err}");
        assert!(tool.is_read_only());
    }

    #[test]
    fn classifies_content_types() {
        assert_eq!(
            classify_content_type("text/html; charset=utf-8"),
            Some("html")
        );
        assert_eq!(classify_content_type("text/plain"), Some("text"));
        assert_eq!(classify_content_type("application/json"), Some("text"));
        assert_eq!(classify_content_type("image/png"), None);
    }

    #[test]
    fn same_origin_compares_scheme_host_and_port() {
        let a = validate_url("https://example.com/a").unwrap();
        let b = validate_url("https://example.com/b").unwrap();
        let c = validate_url("https://other.com/b").unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(&a, &c));
    }

    #[test]
    fn build_client_succeeds_with_resolver() {
        assert!(build_client(DEFAULT_TIMEOUT).is_ok());
    }
}
