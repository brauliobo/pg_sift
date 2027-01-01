use core::ops::Range;
use std::collections::HashMap;

use sift_bm25::analyze::{Analyzer, AnalyzerConfig, Token};
use sift_bm25::query::{QKind, QNode, QueryLimits, Words, read_query};
use sift_host::SiftError;

const SNIPPET_MAX_TOKENS: i32 = 64;
const HIGHLIGHT_LIMITS: QueryLimits = QueryLimits { max_depth: 32, ..QueryLimits::DEFAULT };

#[derive(Debug)]
pub struct Highlighter {
    analyzer: Analyzer,
    exact: HashMap<Vec<u8>, Vec<(u8, usize)>>,
    patterns: Vec<(u8, usize, Words)>,
    phrases: Vec<(u8, usize, Vec<Vec<u8>>)>,
}

fn field_applies(field: u8, col: Option<usize>) -> bool {
    field == 0 || col.is_none_or(|c| usize::from(field - 1) == c)
}

impl Highlighter {
    pub fn new(analyzer: AnalyzerConfig, queries: &[&[u8]]) -> Result<Self, SiftError> {
        let analyzer = Analyzer::new(analyzer);
        let (mut exact, mut patterns, mut phrases, mut order) = (HashMap::new(), Vec::new(), Vec::new(), 0);
        for query_bytes in queries {
            let query = read_query(query_bytes, &analyzer, &HIGHLIGHT_LIMITS)?;
            collect_node(&query.root, &mut order, &mut exact, &mut patterns, &mut phrases)?;
        }
        Ok(Self { analyzer, exact, patterns, phrases })
    }

    fn mark(&mut self, text: &[u8], col: Option<usize>) -> Result<(Vec<Token>, Vec<u32>), SiftError> {
        self.analyzer.check_length(text)?;
        let tokens = self.analyzer.analyze_tokens(text);
        let (mut span, mut leaf_order, mut nspan) = (vec![0u32; tokens.len()], vec![-1isize; tokens.len()], 0u32);
        for (i, tok) in tokens.iter().enumerate() {
            let mut last = self.exact.get(&tok.term).map_or(-1isize, |es| {
                es.iter().filter(|&&(f, _)| field_applies(f, col)).map(|&(_, o)| o as isize).max().unwrap_or(-1)
            });
            for (field, ord, words) in &mut self.patterns {
                if (*ord as isize) > last && field_applies(*field, col) && words.matches_word(&tok.term)? {
                    last = *ord as isize;
                }
            }
            if last >= 0 {
                (leaf_order[i], nspan) = (last, nspan + 1);
                span[i] = nspan;
            }
        }
        for &(field, ord, ref terms) in &self.phrases {
            if !field_applies(field, col) || terms.is_empty() || terms.len() > tokens.len() {
                continue;
            }
            for i in 0..=tokens.len() - terms.len() {
                if !terms
                    .iter()
                    .enumerate()
                    .all(|(k, w)| tokens[i + k].pos == tokens[i].pos + k as u32 && tokens[i + k].term == *w)
                {
                    continue;
                }
                nspan += 1;
                for k in 0..terms.len() {
                    if leaf_order[i + k] < ord as isize {
                        span[i + k] = nspan;
                    }
                }
            }
        }
        Ok((tokens, span))
    }

    pub fn render(
        &mut self,
        text: &[u8],
        col: Option<usize>,
        open: &[u8],
        close: &[u8],
        ellipsis: Option<(&[u8], i32)>,
    ) -> Result<Vec<u8>, SiftError> {
        let (tokens, span) = self.mark(text, col)?;
        if tokens.is_empty() {
            return Ok(if ellipsis.is_some() { Vec::new() } else { text.to_vec() });
        }
        let Some((ell, ntokens)) = ellipsis else {
            let mut out = Vec::with_capacity(text.len() + 64);
            out.extend_from_slice(&text[..tokens[0].start]);
            append_range(&mut out, text, &tokens, &span, 0..tokens.len(), open, close);
            out.extend_from_slice(&text[tokens[tokens.len() - 1].end..]);
            return Ok(out);
        };
        let n = ntokens.clamp(1, SNIPPET_MAX_TOKENS) as usize;
        let (from, mut out) = (best_window(&span, n), Vec::with_capacity(256));
        let to = (from + n).min(tokens.len());
        if from > 0 {
            out.extend_from_slice(ell);
        }
        append_range(&mut out, text, &tokens, &span, from..to, open, close);
        if to < tokens.len() {
            out.extend_from_slice(ell);
        }
        Ok(out)
    }
}

fn collect_node(
    node: &QNode,
    order: &mut usize,
    exact: &mut HashMap<Vec<u8>, Vec<(u8, usize)>>,
    patterns: &mut Vec<(u8, usize, Words)>,
    phrases: &mut Vec<(u8, usize, Vec<Vec<u8>>)>,
) -> Result<(), SiftError> {
    match node.kind {
        QKind::And | QKind::Or => {
            for child in &node.children {
                collect_node(child, order, exact, patterns, phrases)?;
            }
        }
        QKind::Not | QKind::Nothing | QKind::All => {}
        QKind::Phrase => {
            phrases.push((node.field, *order, node.terms.clone()));
            *order += 1;
        }
        QKind::Term => {
            exact.entry(node.text.clone()).or_default().push((node.field, *order));
            *order += 1;
        }
        QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy => {
            patterns.push((node.field, *order, Words::of(node, true)?));
            *order += 1;
        }
    }
    Ok(())
}

fn append_range(
    dst: &mut Vec<u8>,
    text: &[u8],
    tokens: &[Token],
    span: &[u32],
    range: Range<usize>,
    open: &[u8],
    close: &[u8],
) {
    let (mut inside, mut at) = (0u32, tokens[range.start].start);
    for i in range {
        let tok = &tokens[i];
        if inside != 0 && span[i] != inside {
            dst.extend_from_slice(close);
            inside = 0;
        }
        dst.extend_from_slice(&text[at..tok.start]);
        if span[i] != 0 && inside == 0 {
            dst.extend_from_slice(open);
            inside = span[i];
        }
        dst.extend_from_slice(&text[tok.start..tok.end]);
        at = tok.end;
    }
    if inside != 0 {
        dst.extend_from_slice(close);
    }
}

fn best_window(span: &[u32], n: usize) -> usize {
    let len = span.len();
    let mut cur = span[..n.min(len)].iter().filter(|&&s| s != 0).count();
    let (mut best, mut at) = (cur, 0usize);
    for i in 1..=len.saturating_sub(n) {
        if i + n > len {
            break;
        }
        cur = cur + usize::from(span[i + n - 1] != 0) - usize::from(span[i - 1] != 0);
        if cur > best {
            (best, at) = (cur, i);
        }
    }
    let window = &span[at..len.min(at + n)];
    let first = window.iter().position(|&s| s != 0).unwrap_or(0);
    let last = window.iter().rposition(|&s| s != 0).unwrap_or(first);
    let shift = (n as isize - (last - first + 1) as isize) / 2;
    (at as isize + first as isize - shift).clamp(0, len.saturating_sub(n) as isize) as usize
}
