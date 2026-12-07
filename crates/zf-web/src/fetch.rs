//! Safe web fetcher: L1 local HTTP + HTML→Markdown conversion, strict SSRF
//! protection, and an optional L2 Jina Reader fallback for JS-shell pages.
//!
//! The security model is fail-closed:
//!
//! * The initial URL is validated (http/https only, no embedded credentials,
//!   bounded length) before any network access.
//! * Every DNS answer must be public unicast. Before each hop the host is
//!   resolved once, every answer is checked, and the validated [`SocketAddr`]
//!   set is pinned into that hop's reqwest client via `resolve_to_addrs`. The
//!   connection therefore goes only to the IPs that were validated — a
//!   second DNS answer cannot steer the socket into a private service (DNS
//!   rebinding / TOCTOU).
//! * Automatic redirect following is disabled. Each 301/302/307/308 hop is
//!   re-validated (scheme, credentials, non-public/hostile target) and
//!   re-resolved/re-pinned before it is followed, and loopback / private /
//!   link-local / `169.254.169.254` targets are rejected at every hop.
//! * The L2 Jina Reader fallback (`https://r.jina.ai/<url>`) is only used when
//!   the L1 body is a short JS shell; a 401/403 from either L1 or L2 is
//!   surfaced as a refusal and never bypassed.
//! * Every returned document is wrapped in
//!   `<external_web_document url="..." untrusted="true">...</external_web_document>`
//!   to mark it as untrusted data for prompt-injection defense.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use zf_core::{Result, ZfError};

use crate::provider::{FetchProvider, FetchedPage};

/// Maximum accepted URL length in bytes.
pub const MAX_URL_BYTES: usize = 2048;
/// Maximum downloaded body size in bytes.
pub const MAX_RESPONSE_BYTES: usize = 5_000_000;
/// Maximum decoded body characters handed to the model.
pub const MAX_BODY_CHARS: usize = 100_000;
/// Timeout applied to one fetch.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum redirect hops followed.
pub const MAX_REDIRECTS: usize = 5;
/// L1 body shorter than this (in characters) is treated as a JS-shell page
/// candidate for the L2 reader fallback.
pub const L2_MIN_CHARS: usize = 200;
/// Prefix of the Jina Reader fallback endpoint.
pub const JINA_READER_PREFIX: &str = "https://r.jina.ai/";

const ACCEPT_HEADER: &str = "text/html,application/xhtml+xml,text/*;q=0.9,application/json;q=0.8";
const USER_AGENT: &str = "zenforge/0.1 (+https://github.com/feiyu912/zenforge)";

/// Report whether an IP address is globally reachable unicast.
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
    if segments[0] & 0xfe00 == 0xfc00 {
        return false;
    }
    if segments[0] & 0xffc0 == 0xfe80 {
        return false;
    }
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

/// Network-independent URL checks: bounded length, http(s) only, no embedded
/// credentials, and a literal non-public IP host is rejected.
pub fn validate_url(raw: &str) -> Result<reqwest::Url> {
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
    let Some(host) = parsed.host_str() else {
        return Err(ZfError::Tool(format!(
            "WEB_INVALID_URL: invalid URL: {raw}"
        )));
    };
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return Err(ZfError::Tool(format!(
            "WEB_BLOCKED_URL: loopback host {host} is not allowed"
        )));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
        && !is_public_ip(ip)
    {
        return Err(ZfError::Tool(format!(
            "WEB_BLOCKED_URL: {ip} is a non-public address"
        )));
    }
    Ok(parsed)
}

/// Validated URL plus the exact address set that may be connected to.
#[derive(Debug, Clone)]
pub struct ValidatedTarget {
    pub url: reqwest::Url,
    /// Lowercase host name (or IP literal) that [`Self::addrs`] pins.
    pub host: String,
    /// Socket addresses checked to be public unicast. Connect targets are
    /// taken only from this set, so a later DNS answer cannot rebind.
    pub addrs: Vec<SocketAddr>,
}

/// Checks that `addrs` is non-empty and contains only public unicast
/// addresses. This is the single gate between "resolved" and "pinnable": a
/// mixed public+private answer set is rejected wholesale (fail-closed).
pub fn validate_pinned_addrs(addrs: &[SocketAddr]) -> Result<Vec<SocketAddr>> {
    if addrs.is_empty() {
        return Err(ZfError::Tool(
            "WEB_BLOCKED_URL: hostname resolved to no addresses".into(),
        ));
    }
    if let Some(bad) = addrs.iter().find(|addr| !is_public_ip(addr.ip())) {
        return Err(ZfError::Tool(format!(
            "WEB_BLOCKED_URL: {} is a non-public address",
            bad.ip()
        )));
    }
    Ok(addrs.to_vec())
}

/// Resolves `url`'s host, validates every answer, and returns the host plus
/// the pinned public addresses. Literal IP hosts are validated directly and
/// need no DNS lookup.
pub async fn resolve_validated_target(url: &reqwest::Url) -> Result<ValidatedTarget> {
    let host = url
        .host_str()
        .ok_or_else(|| ZfError::Tool(format!("WEB_INVALID_URL: URL has no host: {url}")))?
        .to_ascii_lowercase();
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let addrs = validate_pinned_addrs(&[SocketAddr::new(ip, 0)])?;
        return Ok(ValidatedTarget {
            url: url.clone(),
            host,
            addrs,
        });
    }
    let port = url.port_or_known_default().unwrap_or(0);
    let resolved: Vec<SocketAddr> = match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(found) => found.collect(),
        Err(err) => {
            return Err(ZfError::Tool(format!(
                "WEB_PROVIDER_ERROR: resolve {host} failed: {err}"
            )));
        }
    };
    let addrs = validate_pinned_addrs(&resolved)?;
    Ok(ValidatedTarget {
        url: url.clone(),
        host,
        addrs,
    })
}

/// Network-independent checks + DNS resolution + public-address validation.
/// The returned address list must be pinned into the request client.
pub async fn validate_and_resolve_url(raw: &str) -> Result<ValidatedTarget> {
    let url = validate_url(raw)?;
    resolve_validated_target(&url).await
}

/// Rejects a redirect target that fails scheme/credential/host checks.
pub fn validate_redirect_target(current: &reqwest::Url, location: &str) -> Result<reqwest::Url> {
    let target = current.join(location).map_err(|_| {
        ZfError::Tool(format!(
            "WEB_PROVIDER_ERROR: invalid redirect Location {location:?}"
        ))
    })?;
    validate_url(target.as_str())?;
    if &target == current {
        return Err(ZfError::Tool(format!(
            "WEB_REDIRECT_BLOCKED: redirect loop at {target}"
        )));
    }
    Ok(target)
}

/// Same as [`validate_redirect_target`], additionally resolving and pinning
/// the redirect host's public addresses before the hop is followed.
pub async fn validate_redirect_target_resolved(
    current: &reqwest::Url,
    location: &str,
) -> Result<ValidatedTarget> {
    let target = validate_redirect_target(current, location)?;
    resolve_validated_target(&target).await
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
                Err(err) => return Err(Box::new(err) as Box<dyn std::error::Error + Send + Sync>),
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

/// Build the pinned client. Redirects are disabled so each hop is validated
/// manually; DNS goes exclusively through [`PublicOnlyResolver`].
pub fn build_client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|err| ZfError::Tool(format!("WEB_PROVIDER_ERROR: build client: {err}")))
}

/// Builds a client for exactly one hop whose host resolution is pinned to
/// the already-validated addresses.
pub fn build_pinned_client(timeout: Duration, target: &ValidatedTarget) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .resolve_to_addrs(&target.host, &target.addrs)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|err| ZfError::Tool(format!("WEB_PROVIDER_ERROR: build client: {err}")))
}

/// Minimal raw fetch result before Markdown conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFetch {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

/// Fetches `raw_url` with per-hop SSRF validation and no auto-redirects.
///
/// Each hop resolves the host once, validates every answer, and connects
/// through a client pinned to that exact address set (`resolve_to_addrs`), so
/// a DNS rebinding between check and connect cannot reach a private service.
pub async fn fetch_raw(raw_url: &str) -> Result<RawFetch> {
    let mut target = validate_and_resolve_url(raw_url).await?;
    let mut followed = 0usize;
    loop {
        let client = build_pinned_client(DEFAULT_TIMEOUT, &target)?;
        let current = target.url.clone();
        let response = client
            .get(current.clone())
            .header("Accept", ACCEPT_HEADER)
            .send()
            .await
            .map_err(|err| {
                ZfError::Tool(format!("WEB_PROVIDER_ERROR: fetch {current} failed: {err}"))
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
            target = validate_redirect_target_resolved(&current, &location).await?;
            followed += 1;
            continue;
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ZfError::Tool(format!(
                "WEB_ACCESS_DENIED: HTTP {} from {current}",
                status.as_u16()
            )));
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
        let bytes = response.bytes().await.map_err(|err| {
            ZfError::Tool(format!("WEB_PROVIDER_ERROR: read {current} failed: {err}"))
        })?;
        let truncated = bytes.len() > MAX_RESPONSE_BYTES;
        let slice = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];
        let mut body = String::from_utf8_lossy(slice).into_owned();
        if truncated {
            body.push_str("\n[truncated]");
        }
        return Ok(RawFetch {
            url: current.to_string(),
            status: status.as_u16(),
            content_type,
            body,
        });
    }
}

/// Parses the `Content-Type` header into `html` or `text` (or `None`).
pub fn classify_content_type(content_type: &str) -> Option<&'static str> {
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

/// Extracts the document `<title>` from HTML, if present.
pub fn extract_title(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let Some(start) = lower.find("<title") else {
        return String::new();
    };
    let Some(open_end) = lower[start..].find('>') else {
        return String::new();
    };
    let content_start = start + open_end + 1;
    let Some(close) = lower[content_start..].find("</title>") else {
        return String::new();
    };
    html_to_markdown(&html[content_start..content_start + close])
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Converts HTML to clean Markdown, keeping headings, code blocks, lists and
/// links while stripping `script`/`style`/`nav`/`footer`/`header`/`noscript`
/// and other non-content sections.
pub fn html_to_markdown(html: &str) -> String {
    let mut out = MarkdownBuilder::default();
    let mut source = html;
    while !source.is_empty() {
        let Some(open) = source.find('<') else {
            out.push_text(source);
            break;
        };
        out.push_text(&source[..open]);
        source = &source[open..];
        if source.starts_with("<!--") {
            match source.find("-->") {
                Some(end) => source = &source[end + 3..],
                None => break,
            }
            continue;
        }
        let Some(close) = source.find('>') else {
            break;
        };
        let raw_tag = &source[1..close];
        source = &source[close + 1..];
        let (name, attrs, closing, self_closing) = split_tag(raw_tag);
        if !closing && is_dropped_tag(&name) && !self_closing {
            if let Some(end) = find_closing_tag(source, &name) {
                let after = &source[end..];
                source = match after.find('>') {
                    Some(gt) => &after[gt + 1..],
                    None => "",
                };
            } else {
                source = "";
            }
            continue;
        }
        out.handle_tag(&name, attrs, closing);
    }
    out.finish()
}

fn is_dropped_tag(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "nav" | "footer" | "header" | "noscript" | "template" | "svg" | "head"
    )
}

fn find_closing_tag(source: &str, name: &str) -> Option<usize> {
    let lower = source.to_ascii_lowercase();
    lower.find(&format!("</{name}"))
}

/// Splits a raw tag body into `(lowercase name, attributes, is_closing, self_closing)`.
fn split_tag(tag: &str) -> (String, &str, bool, bool) {
    let trimmed = tag.trim();
    let closing = trimmed.starts_with('/');
    let without_slash = trimmed.trim_start_matches('/');
    let self_closing = without_slash.trim_end().ends_with('/');
    let core = without_slash.trim_end_matches('/');
    let (name, attrs) = match core.find([' ', '\t', '\r', '\n']) {
        Some(idx) => (&core[..idx], &core[idx + 1..]),
        None => (core, ""),
    };
    (
        name.trim().to_ascii_lowercase(),
        attrs,
        closing,
        self_closing,
    )
}

fn attr_value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{name}=");
    let idx = lower.find(&needle)?;
    let value = &attrs[idx + needle.len()..];
    let first = value.chars().next()?;
    if first == '"' || first == '\'' {
        let end = value[1..].find(first)?;
        return Some(value[1..1 + end].trim());
    }
    let end = value
        .find([' ', '\t', '\r', '\n', '>'])
        .unwrap_or(value.len());
    Some(value[..end].trim())
}

/// Stateful Markdown builder over the HTML stream.
#[derive(Default)]
struct MarkdownBuilder {
    out: String,
    in_pre: bool,
    list_depth: usize,
    pending_link: Option<String>,
    link_text: String,
}

impl MarkdownBuilder {
    fn push_text(&mut self, text: &str) {
        let decoded = decode_entities(text);
        if self.in_pre {
            self.out.push_str(&decoded);
            return;
        }
        let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            self.out.push(' ');
            return;
        }
        if self.pending_link.is_some() {
            self.link_text.push_str(&collapsed);
            return;
        }
        self.out.push_str(&collapsed);
    }

    fn handle_tag(&mut self, name: &str, attrs: &str, closing: bool) {
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !closing => {
                let level = name.as_bytes()[1].saturating_sub(b'0') as usize;
                self.ensure_newlines(2);
                for _ in 0..level {
                    self.out.push('#');
                }
                self.out.push(' ');
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.ensure_newlines(2),
            "p" | "div" | "section" | "article" | "blockquote" | "table" | "tr" | "hr" => {
                self.ensure_newlines(2)
            }
            "br" => self.out.push('\n'),
            "ul" | "ol" if !closing => {
                self.ensure_newlines(1);
                self.list_depth += 1;
            }
            "ul" | "ol" => {
                self.list_depth = self.list_depth.saturating_sub(1);
                self.ensure_newlines(1);
            }
            "li" if !closing => {
                self.ensure_newlines(1);
                self.out
                    .push_str(&"  ".repeat(self.list_depth.saturating_sub(1)));
                self.out.push_str("- ");
            }
            "li" => self.ensure_newlines(1),
            "pre" if !closing => {
                self.ensure_newlines(2);
                self.out.push_str("```\n");
                self.in_pre = true;
            }
            "pre" => {
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.out.push_str("```\n\n");
                self.in_pre = false;
            }
            "code" if !self.in_pre && !closing => self.out.push('`'),
            "code" if !self.in_pre => self.out.push('`'),
            "a" if !closing => {
                self.pending_link = Some(attr_value(attrs, "href").unwrap_or("").to_string());
                self.link_text.clear();
            }
            "a" => {
                if let Some(href) = self.pending_link.take() {
                    let text = self.link_text.trim().to_string();
                    self.link_text.clear();
                    let href = href.trim();
                    if !text.is_empty() {
                        if href.starts_with('#') || href.is_empty() {
                            self.out.push_str(&text);
                        } else {
                            self.out.push_str(&format!("[{text}]({href})"));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn ensure_newlines(&mut self, count: usize) {
        let trimmed = self.out.trim_end_matches([' ', '\t']);
        let trailing = self.out.len() - trimmed.len();
        if trailing > 0 && !self.out.ends_with('\n') {
            self.out.truncate(trimmed.len());
        }
        let existing = self.out.chars().rev().take_while(|c| *c == '\n').count();
        for _ in existing..count {
            self.out.push('\n');
        }
    }

    fn finish(mut self) -> String {
        self.out = self.out.replace('\r', "");
        let lines: Vec<String> = self
            .out
            .split('\n')
            .map(|line| {
                if line.starts_with('#')
                    || line.starts_with("```")
                    || line.trim_start().starts_with("- ")
                {
                    line.trim_end().to_string()
                } else {
                    line.split_whitespace().collect::<Vec<_>>().join(" ")
                }
            })
            .collect();
        // Collapse runs of blank lines to a single blank line.
        let mut result: Vec<String> = Vec::new();
        for line in lines {
            if line.is_empty() && result.last().map(|l| l.is_empty()).unwrap_or(false) {
                continue;
            }
            result.push(line);
        }
        while result.last().is_some_and(|l| l.is_empty()) {
            result.pop();
        }
        result.join("\n").trim().to_string()
    }
}

/// Decodes common named entities plus numeric character references.
pub fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        let entity = &rest[1..semi];
        if let Some(decoded) = decode_entity(entity) {
            out.push(decoded);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    let named = match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let number = entity.strip_prefix('#')?;
    let code = if let Some(hex) = number.strip_prefix(['x', 'X']) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        number.parse::<u32>().ok()?
    };
    char::from_u32(code)
}

/// Wraps untrusted web content in the boundary tag.
pub fn wrap_untrusted(url: &str, content: &str) -> String {
    let escaped_url = url.replace('"', "%22");
    format!(
        "<external_web_document url=\"{escaped_url}\" untrusted=\"true\">\n{content}\n</external_web_document>"
    )
}

/// Computes the lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Current UTC time as an RFC 3339 timestamp (e.g. `2026-12-15T08:30:00Z`).
pub fn utc_rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Lowercase hex SHA-256 of the page's extracted Markdown/text content.
pub fn content_hash(markdown: &str) -> String {
    sha256_hex(markdown.as_bytes())
}

/// Optional L2 Jina Reader fetcher. Resolves and pins the reader host exactly
/// like the L1 path, so no hop can be steered into a private address.
pub struct JinaReaderFetcher {
    target: ValidatedTarget,
}

impl JinaReaderFetcher {
    /// Resolves and pins the reader endpoint. Must be awaited inside an async
    /// context because resolution uses the tokio runtime.
    pub async fn new() -> Result<Self> {
        Self::for_prefix(JINA_READER_PREFIX).await
    }

    async fn for_prefix(prefix: &str) -> Result<Self> {
        let url = reqwest::Url::parse(prefix)
            .map_err(|_| ZfError::Tool(format!("WEB_PROVIDER_ERROR: invalid URL: {prefix}")))?;
        let target = resolve_validated_target(&url).await?;
        Ok(Self { target })
    }
}

#[async_trait::async_trait]
impl FetchProvider for JinaReaderFetcher {
    fn name(&self) -> &str {
        "jina"
    }

    async fn fetch(&self, url: &str) -> Result<FetchedPage> {
        let request_url = format!("{JINA_READER_PREFIX}{url}");
        let client = build_pinned_client(DEFAULT_TIMEOUT, &self.target)?;
        let response = client.get(&request_url).send().await.map_err(|err| {
            ZfError::Tool(format!("WEB_PROVIDER_ERROR: jina request failed: {err}"))
        })?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ZfError::Tool(format!(
                "WEB_ACCESS_DENIED: L2 reader HTTP {} (not bypassed)",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(ZfError::Tool(format!(
                "WEB_PROVIDER_ERROR: L2 reader HTTP {}",
                status.as_u16()
            )));
        }
        let text = response
            .text()
            .await
            .map_err(|err| ZfError::Tool(format!("WEB_PROVIDER_ERROR: read L2 body: {err}")))?;
        let truncated: String = text.chars().take(MAX_BODY_CHARS).collect();
        let retrieved_at = utc_rfc3339_now();
        let hash = content_hash(&truncated);
        Ok(FetchedPage {
            url: url.to_string(),
            status: status.as_u16(),
            markdown: truncated,
            title: String::new(),
            via_fallback: true,
            retrieved_at,
            content_hash: hash,
        })
    }
}

/// Options controlling the L1/L2 fetch pipeline.
#[derive(Debug, Clone, Default)]
pub struct FetchOptions {
    /// Whether a short L1 body may be upgraded through Jina Reader.
    pub jina_fallback: bool,
}

/// Fetches `url` via L1, converting HTML to Markdown and applying the
/// optional L2 fallback for JS-shell pages.
pub async fn fetch_page(url: &str, options: &FetchOptions) -> Result<FetchedPage> {
    // Validate the original URL before any network access; `fetch_raw` then
    // resolves and pins the host before connecting (including for the L2
    // path, which would otherwise forward arbitrary URLs to Jina).
    validate_url(url)?;
    let raw = fetch_raw(url).await?;
    let Some(kind) = classify_content_type(&raw.content_type) else {
        return Err(ZfError::Tool(format!(
            "WEB_UNSUPPORTED_CONTENT_TYPE: unsupported content type {:?} from {}",
            raw.content_type, raw.url
        )));
    };
    let (markdown, title) = if kind == "html" {
        (html_to_markdown(&raw.body), extract_title(&raw.body))
    } else {
        (
            raw.body.chars().take(MAX_BODY_CHARS).collect::<String>(),
            String::new(),
        )
    };

    let is_short_shell = markdown.trim().chars().count() < L2_MIN_CHARS;
    if options.jina_fallback && is_short_shell {
        let jina = JinaReaderFetcher::new().await?;
        return match jina.fetch(url).await {
            Ok(mut page) => {
                if page.title.is_empty() {
                    page.title = title;
                }
                Ok(page)
            }
            // Fail-closed: an access denial from L2 is surfaced directly.
            Err(err) => Err(err),
        };
    }

    let retrieved_at = utc_rfc3339_now();
    let hash = content_hash(&markdown);
    Ok(FetchedPage {
        url: raw.url,
        status: raw.status,
        markdown,
        title,
        via_fallback: false,
        retrieved_at,
        content_hash: hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn blocks_loopback_private_linklocal_metadata_and_cgnat() {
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
            "::ffff:169.254.169.254",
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
    fn rejects_non_http_schemes_and_credentials() {
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        let err = validate_url("https://user:pass@example.com").unwrap_err();
        assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{err}");
    }

    #[test]
    fn rejects_loopback_and_metadata_literal_hosts() {
        for blocked in [
            "http://localhost/admin",
            "http://127.0.0.1:8080/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "http://foo.localhost/",
        ] {
            let err = validate_url(blocked).unwrap_err();
            assert!(
                err.to_string().contains("WEB_BLOCKED_URL"),
                "{blocked}: {err}"
            );
        }
    }

    #[test]
    fn redirect_to_private_or_metadata_target_is_blocked() {
        let current = validate_url("https://public.example/a").unwrap();
        for location in [
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.1/admin",
            "http://192.168.1.1/",
            "http://localhost/",
            "http://[fe80::1]/",
        ] {
            let err = validate_redirect_target(&current, location).unwrap_err();
            assert!(
                err.to_string().contains("WEB_BLOCKED_URL"),
                "{location}: {err}"
            );
        }
    }

    #[test]
    fn redirect_to_public_target_and_loop_detection() {
        let current = validate_url("https://public.example/a").unwrap();
        let target = validate_redirect_target(&current, "https://public.example/b").unwrap();
        assert_eq!(target.as_str(), "https://public.example/b");
        let err = validate_redirect_target(&current, "").unwrap_err();
        assert!(err.to_string().contains("WEB_REDIRECT_BLOCKED"), "{err}");
        let loop_err = validate_redirect_target(&current, "https://public.example/a").unwrap_err();
        assert!(
            loop_err.to_string().contains("WEB_REDIRECT_BLOCKED"),
            "{loop_err}"
        );
    }

    #[tokio::test]
    async fn blocks_loopback_and_metadata_fetch_before_connecting() {
        assert!(fetch_raw("http://127.0.0.1:1/").await.is_err());
        let err = fetch_raw("http://169.254.169.254/").await.unwrap_err();
        assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{err}");
    }

    #[test]
    fn html_to_markdown_keeps_structure_and_strips_chrome() {
        let html = r#"<!doctype html><html><head><title>Demo &amp; Title</title><style>.x{color:red}</style></head>
        <body><nav><a href="/home">Home</a></nav>
        <h1>Main Heading</h1><p>Hello <a href="https://example.com">link</a> world.</p>
        <ul><li>one</li><li>two</li></ul>
        <pre><code>fn main() {
    println!("hi");
}</code></pre>
        <footer>Copyright</footer><script>alert(1)</script></body></html>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("# Main Heading"), "{md}");
        assert!(md.contains("[link](https://example.com)"), "{md}");
        assert!(md.contains("- one"), "{md}");
        assert!(md.contains("- two"), "{md}");
        assert!(md.contains("```"), "{md}");
        assert!(md.contains("fn main()"), "{md}");
        assert!(!md.contains("alert(1)"), "{md}");
        assert!(!md.contains("color:red"), "{md}");
        assert!(!md.contains("Home"), "{md}");
        assert!(!md.contains("Copyright"), "{md}");
        assert_eq!(extract_title(html), "Demo & Title");
    }

    #[test]
    fn untrusted_wrapper_marks_document() {
        let wrapped = wrap_untrusted("https://example.com/a", "some content");
        assert!(wrapped.starts_with(
            "<external_web_document url=\"https://example.com/a\" untrusted=\"true\">"
        ));
        assert!(wrapped.contains("some content"));
        assert!(wrapped.trim_end().ends_with("</external_web_document>"));
        let escaped = wrap_untrusted("https://x/\"quote", "c");
        assert!(escaped.contains("url=\"https://x/%22quote\""));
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
    fn decodes_named_and_numeric_entities() {
        assert_eq!(
            decode_entities("a &amp; b &lt;c&gt; &#65; &#x42;"),
            "a & b <c> A B"
        );
    }

    #[test]
    fn pinned_helper_accepts_only_public_sets() {
        let public = [
            SocketAddr::new(ip("93.184.216.34"), 443),
            SocketAddr::new(ip("2606:2800:220:1:248:1893:25c8:1946"), 443),
        ];
        assert_eq!(validate_pinned_addrs(&public).unwrap(), public.to_vec());
    }

    #[test]
    fn pinned_helper_rejects_empty_mixed_and_private_sets() {
        let empty: [SocketAddr; 0] = [];
        let err = validate_pinned_addrs(&empty).unwrap_err();
        assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{err}");

        // A rebinding answer that mixes a public IP with a private/metadata IP
        // must be rejected wholesale, never partially trusted.
        for bad in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.5",
            "192.168.1.10",
            "::1",
            "::ffff:169.254.169.254",
        ] {
            let mixed = [
                SocketAddr::new(ip("93.184.216.34"), 443),
                SocketAddr::new(ip(bad), 443),
            ];
            let err = validate_pinned_addrs(&mixed).unwrap_err();
            assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{bad}: {err}");
        }
    }

    #[tokio::test]
    async fn resolve_pins_literal_public_ip_without_dns() {
        let target = validate_and_resolve_url("https://93.184.216.34/")
            .await
            .unwrap();
        assert_eq!(target.host, "93.184.216.34");
        assert_eq!(target.addrs, vec![SocketAddr::new(ip("93.184.216.34"), 0)]);

        let err = validate_and_resolve_url("https://10.0.0.1/")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("WEB_BLOCKED_URL"), "{err}");
    }

    #[test]
    fn pinned_client_builds_with_validated_addrs() {
        let target = ValidatedTarget {
            url: reqwest::Url::parse("https://public.example/a").unwrap(),
            host: "public.example".into(),
            addrs: vec![SocketAddr::new(ip("93.184.216.34"), 443)],
        };
        assert!(build_pinned_client(DEFAULT_TIMEOUT, &target).is_ok());
    }

    #[test]
    fn content_hash_is_deterministic_sha256_hex() {
        let a = content_hash("# Title\n\nHello world.");
        let b = content_hash("# Title\n\nHello world.");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64, "sha256 hex is 64 chars");
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        // Known vector: SHA-256 of the empty input.
        assert_eq!(
            content_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // Changing one byte changes the digest.
        assert_ne!(content_hash("abc"), content_hash("abd"));
    }

    #[test]
    fn provenance_line_formats_url_timestamp_and_short_hash() {
        let page = FetchedPage {
            url: "https://example.com/a".into(),
            status: 200,
            markdown: "body".into(),
            title: "T".into(),
            via_fallback: false,
            retrieved_at: "2026-12-15T08:30:00Z".into(),
            content_hash: "0123456789abcdefdeadbeef".into(),
        };
        let line = page.provenance_line();
        assert_eq!(
            line,
            "Source: https://example.com/a | Fetched: 2026-12-15T08:30:00Z | SHA-256: 0123456789abcdef"
        );
        let rendered = crate::tools::render_with_provenance(&page, "# T\n\nbody");
        assert!(rendered.starts_with(&line));
        assert!(rendered.ends_with("# T\n\nbody"));
    }

    #[test]
    fn utc_rfc3339_now_is_zulu_utc() {
        let now = utc_rfc3339_now();
        assert!(now.ends_with('Z'), "{now}");
        assert!(now.len() == 20, "expected YYYY-MM-DDTHH:MM:SSZ, got {now}");
        assert!(chrono::DateTime::parse_from_rfc3339(&now).is_ok(), "{now}");
    }
}
