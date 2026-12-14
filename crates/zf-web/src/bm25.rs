//! Dependency-free BM25 retrieval over Markdown/mixed-language documents.
//!
//! Splits Markdown/mixed-language web pages into chunks, tokenizes English
//! (`lowercase` words) and Chinese (bigrams plus unigrams), and scores each
//! chunk with Okapi BM25 so callers can return only the most relevant
//! passages instead of a whole long page.

use std::collections::{HashMap, HashSet};

/// One Markdown section of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Zero-based position of the chunk in the source document.
    pub index: usize,
    /// Heading of the containing section (empty if the document had none).
    pub heading: String,
    /// Section body, excluding the heading line itself.
    pub text: String,
}

/// A chunk paired with its BM25 relevance score.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredChunk {
    pub chunk: Chunk,
    pub score: f64,
}

const K1: f64 = 1.2;
const B: f64 = 0.75;

/// Lowercased English words plus Chinese bigram/unigram tokens.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut han: Vec<char> = Vec::new();

    let flush_word = |word: &mut String, tokens: &mut Vec<String>| {
        if !word.is_empty() {
            tokens.push(std::mem::take(word));
        }
    };
    let flush_han = |han: &mut Vec<char>, tokens: &mut Vec<String>| {
        if han.is_empty() {
            return;
        }
        for &ch in han.iter() {
            tokens.push(ch.to_string());
        }
        if han.len() >= 2 {
            for pair in han.windows(2) {
                tokens.push(pair.iter().collect::<String>());
            }
        }
        han.clear();
    };

    for ch in text.chars() {
        if is_han(ch) {
            flush_word(&mut word, &mut tokens);
            han.push(ch);
        } else if ch.is_ascii_alphanumeric() {
            flush_han(&mut han, &mut tokens);
            word.push(ch.to_ascii_lowercase());
        } else if ch.is_alphabetic() {
            flush_han(&mut han, &mut tokens);
            word.push_str(&ch.to_lowercase().to_string());
        } else {
            flush_word(&mut word, &mut tokens);
            flush_han(&mut han, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_han(&mut han, &mut tokens);
    tokens
}

fn is_han(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0xF900..=0xFAFF
    )
}

/// Split Markdown into heading-delimited sections.
///
/// Fenced code blocks are kept inside their section (their `#` lines are not
/// headings). Text before any heading becomes an untitled chunk when non-empty.
pub fn chunk_markdown(markdown: &str) -> Vec<Chunk> {
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut heading = String::new();
    let mut body = String::new();
    let mut in_fence = false;

    let flush = |heading: &str, body: &mut String, chunks: &mut Vec<Chunk>| {
        let text = body.trim().to_string();
        body.clear();
        if text.is_empty() && heading.is_empty() {
            return;
        }
        let index = chunks.len();
        chunks.push(Chunk {
            index,
            heading: heading.trim().to_string(),
            text,
        });
    };

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            body.push_str(line);
            body.push('\n');
            continue;
        }
        if !in_fence && let Some(title) = heading_text(trimmed) {
            flush(&heading, &mut body, &mut chunks);
            heading = title.to_string();
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    flush(&heading, &mut body, &mut chunks);
    chunks
}

/// Extracts heading text from an ATX heading (`# ...` through `###### ...`).
fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if rest.is_empty() || !rest.starts_with(' ') {
        return None;
    }
    Some(rest.trim().trim_end_matches('#').trim())
}

/// BM25 index over a document's chunks.
pub struct Bm25Index {
    chunks: Vec<Chunk>,
    doc_freq: HashMap<String, usize>,
    doc_tokens: Vec<Vec<String>>,
    doc_lens: Vec<usize>,
    avg_len: f64,
}

impl Bm25Index {
    /// Builds an index from pre-chunked Markdown. Both the heading and the
    /// body of a chunk are indexed so a query matching a title still recalls
    /// its body, while the heading itself is boosted once.
    pub fn from_chunks(chunks: Vec<Chunk>) -> Self {
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        let mut doc_tokens: Vec<Vec<String>> = Vec::with_capacity(chunks.len());
        let mut doc_lens: Vec<usize> = Vec::with_capacity(chunks.len());

        for chunk in &chunks {
            let mut tokens = tokenize(&chunk.heading);
            tokens.extend(tokenize(&chunk.text));
            let unique: HashSet<&String> = tokens.iter().collect();
            for token in unique {
                *doc_freq.entry(token.clone()).or_insert(0) += 1;
            }
            doc_lens.push(tokens.len());
            doc_tokens.push(tokens);
        }
        let avg_len = if doc_lens.is_empty() {
            0.0
        } else {
            doc_lens.iter().sum::<usize>() as f64 / doc_lens.len() as f64
        };
        Self {
            chunks,
            doc_freq,
            doc_tokens,
            doc_lens,
            avg_len,
        }
    }

    /// Convenience constructor from raw Markdown.
    pub fn from_markdown(markdown: &str) -> Self {
        Self::from_chunks(chunk_markdown(markdown))
    }

    /// Returns the top `k` chunks scored against `query`, ordered by score
    /// descending (ties broken by source order). Chunks with zero score are
    /// omitted.
    pub fn search(&self, query: &str, k: usize) -> Vec<ScoredChunk> {
        if k == 0 || self.chunks.is_empty() {
            return Vec::new();
        }
        let query_tokens = tokenize(query);
        if query_tokens.is_empty() {
            return Vec::new();
        }
        let n = self.chunks.len() as f64;
        let mut scored: Vec<ScoredChunk> = Vec::new();
        for (idx, chunk) in self.chunks.iter().enumerate() {
            let tokens = &self.doc_tokens[idx];
            if tokens.is_empty() {
                continue;
            }
            let len = self.doc_lens[idx] as f64;
            let mut score = 0.0;
            for q in &query_tokens {
                let tf = tokens.iter().filter(|t| *t == q).count() as f64;
                if tf == 0.0 {
                    continue;
                }
                let df = *self.doc_freq.get(q).unwrap_or(&0) as f64;
                let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                let denom = tf + K1 * (1.0 - B + B * len / self.avg_len.max(1.0));
                score += idf * (tf * (K1 + 1.0)) / denom;
            }
            if score > 0.0 {
                scored.push(ScoredChunk {
                    chunk: chunk.clone(),
                    score,
                });
            }
        }
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.chunk.index.cmp(&b.chunk.index))
        });
        scored.truncate(k);
        scored
    }

    /// Number of indexed chunks.
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

/// Renders scored chunks into a readable snippet block for the model.
pub fn render_hits(hits: &[ScoredChunk]) -> String {
    if hits.is_empty() {
        return "No relevant passages found.".to_string();
    }
    let mut out = String::new();
    for (i, hit) in hits.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&format!("--- passage {} ---\n", i + 1));
        if !hit.chunk.heading.is_empty() {
            out.push_str(&format!("## {}\n", hit.chunk.heading));
        }
        out.push_str(&hit.chunk.text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_english_lowercase_words() {
        assert_eq!(
            tokenize("Hello, World! Rust 2024"),
            vec!["hello", "world", "rust", "2024"]
        );
    }

    #[test]
    fn tokenizes_chinese_into_bigrams_and_unigrams() {
        let tokens = tokenize("网页检索");
        // unigrams: 网,页,检,索; bigrams: 网页,页检,检索
        for expected in ["网", "页", "检", "索", "网页", "页检", "检索"] {
            assert!(
                tokens.iter().any(|t| t == expected),
                "missing {expected} in {tokens:?}"
            );
        }
    }

    #[test]
    fn chunks_markdown_by_heading_and_keeps_code_fences() {
        let md =
            "intro text\n# Title\nbody one\n## Code\n```rust\n# not a heading\nfn x() {}\n```\n";
        let chunks = chunk_markdown(md);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading, "");
        assert_eq!(chunks[0].text, "intro text");
        assert_eq!(chunks[1].heading, "Title");
        assert_eq!(chunks[1].text, "body one");
        assert_eq!(chunks[2].heading, "Code");
        assert!(chunks[2].text.contains("# not a heading"));
    }

    #[test]
    fn empty_markdown_yields_no_chunks() {
        assert!(chunk_markdown("").is_empty());
        assert!(chunk_markdown("\n\n  \n").is_empty());
    }

    #[test]
    fn bm25_ranks_the_matching_chunk_first() {
        let md = "# Install\nUse cargo install foo.\n\n# Nature\nForests and rivers.\n";
        let index = Bm25Index::from_markdown(md);
        let hits = index.search("cargo install", 3);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].chunk.heading, "Install");
    }

    #[test]
    fn bm25_recalls_chinese_queries() {
        let md = "# 背景\n这是一段关于森林和河流的描述。\n\n# 检索\n网页检索使用 BM25 排序。\n";
        let index = Bm25Index::from_markdown(md);
        let hits = index.search("网页检索", 2);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].chunk.heading, "检索");
    }

    #[test]
    fn search_with_no_matching_terms_is_empty() {
        let md = "# A\nhello world\n";
        let index = Bm25Index::from_markdown(md);
        assert!(index.search("zebra", 3).is_empty());
        assert!(index.search("hello", 0).is_empty());
    }

    #[test]
    fn render_hits_formats_passages() {
        assert_eq!(render_hits(&[]), "No relevant passages found.");
        let index = Bm25Index::from_markdown("# H\nneedle text\n");
        let rendered = render_hits(&index.search("needle", 1));
        assert!(rendered.contains("--- passage 1 ---"));
        assert!(rendered.contains("## H"));
        assert!(rendered.contains("needle text"));
    }

    #[test]
    fn index_reports_len_and_ties_break_by_source_order() {
        let index = Bm25Index::from_markdown("# A\nsame words\n\n# B\nsame words\n");
        assert_eq!(index.len(), 2);
        assert!(!index.is_empty());
        let hits = index.search("same words", 2);
        // Equal scores surface in source order.
        assert_eq!(hits[0].chunk.index, 0);
        assert_eq!(hits[1].chunk.index, 1);
    }
}
