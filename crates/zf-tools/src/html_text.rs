//! Port of zenforge's `web.HTMLToText`: a dependency-free HTML-to-text
//! extractor used by the web fetch tool.
//!
//! Script, style, head and other non-visible sections are dropped, block
//! elements become line breaks, anchors keep their target as a trailing
//! `(href)` when useful, and HTML entities are decoded. This is a
//! deliberate simplification of a full DOM walk: it preserves the property
//! that matters for the model — visible text with no markup or script
//! bodies.

const DROPPED: &[&str] = &["script", "style", "head", "noscript", "template", "svg"];

const BLOCK: &[&str] = &[
    "br",
    "p",
    "div",
    "section",
    "article",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "table",
    "header",
    "footer",
    "nav",
    "ul",
    "ol",
    "hr",
];

/// Convert an HTML document to readable text.
pub fn html_to_text(document: &str) -> String {
    let mut out = String::new();
    let mut open_hrefs: Vec<String> = Vec::new();
    let mut source = document;
    while !source.is_empty() {
        let Some(open) = source.find('<') else {
            push_decoded(&mut out, source);
            break;
        };
        push_decoded(&mut out, &source[..open]);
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
        let tag = &source[1..close];
        source = &source[close + 1..];
        let (name, attributes) = split_tag(tag);
        let closing = tag.trim_start().starts_with('/');

        if DROPPED.contains(&name.as_str()) && !closing {
            if let Some(end) = source.to_ascii_lowercase().find(&format!("</{name}")) {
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

        if BLOCK.contains(&name.as_str()) {
            push_line_break(&mut out);
        } else if name == "td" || name == "th" {
            push_space(&mut out);
        } else if name == "a" && closing {
            if let Some(href) = open_hrefs.pop()
                && !href.is_empty()
            {
                push_space(&mut out);
                out.push('(');
                out.push_str(&href);
                out.push(')');
            }
        } else if name == "a" {
            let href = attribute_value(attributes, "href").unwrap_or_default();
            // A same-page fragment target adds no information to the text.
            let href = if href.starts_with('#') {
                String::new()
            } else {
                href.to_string()
            };
            open_hrefs.push(href);
        }
    }
    normalize_whitespace(&out)
}

fn push_decoded(out: &mut String, text: &str) {
    out.push_str(&decode_entities(text));
}

/// Insert a line break unless the output already ends one (or is empty).
fn push_line_break(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// Insert a single separating space unless one already precedes.
fn push_space(out: &mut String) {
    if !out.is_empty() && !out.ends_with([' ', '\n']) {
        out.push(' ');
    }
}

fn split_tag(tag: &str) -> (String, &str) {
    let tag = tag.trim_end_matches('/');
    let (name, attributes) = match tag.find([' ', '\t', '\r', '\n']) {
        Some(index) => (&tag[..index], &tag[index + 1..]),
        None => (tag, ""),
    };
    (
        name.trim_start_matches('/').to_ascii_lowercase(),
        attributes,
    )
}

fn attribute_value<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let lower = attributes.to_ascii_lowercase();
    let needle = format!("{name}=");
    let index = lower.find(&needle)?;
    let value = &attributes[index + needle.len()..];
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

/// Decode the most common named entities plus numeric character references.
fn decode_entities(text: &str) -> String {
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

/// Collapse runs of blank lines and inner spaces while keeping paragraph
/// breaks.
fn normalize_whitespace(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for raw in normalized.split('\n') {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        // Visible text only: each source line is its own paragraph.
        if line.is_empty() {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_and_keeps_text() {
        assert_eq!(html_to_text("<p>hello <b>world</b></p>"), "hello world");
    }

    #[test]
    fn drops_script_style_head_and_comments() {
        let html = "<head><title>T</title></head><script>evil()</script>\
                    <style>.x{}</style><!-- hidden --><p>visible</p>";
        assert_eq!(html_to_text(html), "visible");
    }

    #[test]
    fn block_elements_become_line_breaks() {
        let html = "<h1>Title</h1><p>one</p><p>two</p>";
        assert_eq!(html_to_text(html), "Title\none\ntwo");
    }

    #[test]
    fn anchors_keep_useful_href() {
        let html = r#"<a href="https://example.com">site</a>"#;
        assert_eq!(html_to_text(html), "site (https://example.com)");
    }

    #[test]
    fn fragment_anchor_href_is_dropped() {
        let html = r##"<a href="#top">up</a>"##;
        assert_eq!(html_to_text(html), "up");
    }

    #[test]
    fn decodes_named_and_numeric_entities() {
        let html = "a &amp; b &lt;c&gt; &#65; &#x42; &nbsp;d";
        assert_eq!(html_to_text(html), "a & b <c> A B d");
    }

    #[test]
    fn collapses_blank_lines_and_spaces() {
        let html = "<div>  spaced   out  </div>\n\n\n<div>next</div>";
        assert_eq!(html_to_text(html), "spaced out\nnext");
    }

    #[test]
    fn table_cells_separate_with_space() {
        let html = "<table><tr><td>a</td><td>b</td></tr></table>";
        assert_eq!(html_to_text(html), "a b");
    }

    #[test]
    fn empty_document_is_empty() {
        assert_eq!(html_to_text(""), "");
    }
}
