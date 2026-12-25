//! SiftQL term matchers and exact document evaluation/recheck (`src/bm25/query/match.c`).

use std::collections::HashMap;

use crate::analyze::{
    Analyzer, SIFT_TERM_HEAD, SIFT_TERM_TAIL, Token, is_synthetic_term, term_encode_field,
};
use crate::query::parse::char_len;
use crate::query::{QKind, QNode, Query};
use crate::{
    SIFT_FIELD_BASE, SIFT_FIELD_SEP, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF,
    SIFT_PREFIX_SEP,
};

// ---- Term & Document Matching (match.c) ----

/// Wildcard pattern matcher (`*`, `?`, `\c`) matching `wild_match` in `match.c`.
pub fn wild_match(pat: &[u8], term: &[u8]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    let mut sp: Option<usize> = None;
    let mut st = 0usize;

    while t < term.len() {
        if p < pat.len() && pat[p] == b'*' {
            p += 1;
            sp = Some(p);
            st = t;
            continue;
        }
        if p < pat.len() && pat[p] == b'?' {
            p += 1;
            t += char_len(&term[t..]);
            continue;
        }
        if p < pat.len() {
            let lit = if pat[p] == b'\\' && p + 1 < pat.len() {
                p + 1
            } else {
                p
            };
            let l = char_len(&pat[lit..]);
            if l <= term.len() - t && pat[lit..lit + l] == term[t..t + l] {
                p = lit + l;
                t += l;
                continue;
            }
        }
        let Some(saved_p) = sp else {
            return false;
        };
        st += char_len(&term[st..]);
        t = st;
        p = saved_p;
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

/// Banded Levenshtein distance `<= k` over `u32` codepoints (`lev_within` in `match.c`).
pub fn lev_within_u32(a: &[u32], b: &[u32], k: usize) -> bool {
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > k {
        return false;
    }
    let big = k + 1;
    let mut prev = vec![big; m + 1];
    let mut row = vec![big; m + 1];
    for (j, slot) in prev.iter_mut().enumerate().take((m + 1).min(k + 2)) {
        *slot = j.min(big);
    }
    for i in 1..=n {
        let lo = i.saturating_sub(k).max(1);
        let hi = (i + k).min(m);
        row[lo - 1] = if lo == 1 { i.min(big) } else { big };
        let mut best = row[lo - 1];
        for j in lo..=hi {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let v = (prev[j - 1] + cost)
                .min(prev[j] + 1)
                .min(row[j - 1] + 1)
                .min(big);
            row[j] = v;
            if v < best {
                best = v;
            }
        }
        if hi < m {
            row[hi + 1] = big;
        }
        if best > k {
            return false;
        }
        std::mem::swap(&mut prev, &mut row);
    }
    prev[m] <= k
}

/// Banded Levenshtein distance `<= k` (`lev_within` in `match.c`).
pub fn lev_within(a: &[char], b: &[char], k: usize) -> bool {
    let au: Vec<u32> = a.iter().map(|&c| c as u32).collect();
    let bu: Vec<u32> = b.iter().map(|&c| c as u32).collect();
    lev_within_u32(&au, &bu, k)
}

/// Shortest byte prefix of `term` that no extension can match the fuzzy leaf (`fuzzy_dead_prefix`).
pub fn fuzzy_dead_prefix(head: &[u8], qw: &[u32], k: usize, term: &[u8], utf8: bool) -> usize {
    let l = head.len();
    if term.len() < l || &term[..l] != head {
        return 0;
    }
    let mut tw = Vec::new();
    let mut byte_ends = Vec::new();
    let mut off = l;
    while off < term.len() {
        let (cp, clen) = if utf8 {
            if term[off] < 0x80 {
                (u32::from(term[off]), 1)
            } else if let Some((cp, n)) = crate::analyze::utf8_decode(&term[off..]) {
                (cp, n)
            } else {
                (u32::from(term[off]), 1)
            }
        } else {
            (u32::from(term[off]), 1)
        };
        tw.push(cp);
        off += clen;
        byte_ends.push(off);
    }
    let n = qw.len();
    let m = tw.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut row = vec![0usize; n + 1];
    for i in 1..=m {
        row[0] = i;
        let mut best = i;
        let lo = i.saturating_sub(k).max(1);
        let hi = (i + k).min(n);
        if lo > 1 {
            row[lo - 1] = k + 1;
        }
        for j in lo..=hi {
            let cost = usize::from(tw[i - 1] != qw[j - 1]);
            let v = (prev[j - 1] + cost).min(prev[j].min(row[j - 1]) + 1);
            row[j] = v;
            if v < best {
                best = v;
            }
        }
        if best > k {
            return byte_ends[i - 1];
        }
        if hi < n {
            row[hi + 1] = k + 1;
        }
        std::mem::swap(&mut prev, &mut row);
    }
    0
}

/// Checks whether `term` is a hashed overlong term whose unhashed prefix matches `prefix`.
pub fn prefix_of_hashed_bytes(prefix: &[u8], term: &[u8]) -> bool {
    if term.len() < SIFT_TERM_TAIL {
        return false;
    }
    let head = term.len() - SIFT_TERM_TAIL;
    head + 4 >= SIFT_TERM_HEAD
        && head < prefix.len()
        && &term[head..head + 3] == b"\xEF\xBF\xBF"
        && term[head + 3..]
            .iter()
            .all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && term[..head] == prefix[..head]
}

fn prefix_of_hashed(leaf: &QNode, term: &[u8]) -> bool {
    prefix_of_hashed_bytes(&leaf.text, term)
}

/// Evaluates whether an analyzed query leaf matches an index word `term` (without field prefix).
pub fn leaf_match(leaf: &QNode, term: &[u8]) -> bool {
    if is_synthetic_term(term) {
        return false;
    }
    match leaf.kind {
        QKind::Term => term == leaf.text.as_slice(),
        QKind::Prefix => term.starts_with(&leaf.text) || prefix_of_hashed(leaf, term),
        QKind::Wildcard => wild_match(&leaf.text, term),
        QKind::Regex => leaf.nfa.as_ref().is_some_and(|nfa| nfa.matches(term)),
        QKind::Fuzzy => {
            let l = leaf.headlen;
            if term.len() < l || term[..l] != leaf.text[..l] {
                return false;
            }
            if term.len().abs_diff(leaf.text.len()) > 4 * usize::from(leaf.fuzzy) {
                return false;
            }
            let tw: Vec<char> = String::from_utf8_lossy(&term[l..]).chars().collect();
            lev_within(&leaf.tail, &tw, usize::from(leaf.fuzzy))
        }
        _ => false,
    }
}

/// Evaluates an analyzed document (`SiftDoc` in `match.c`).
#[derive(Clone, Debug)]
pub struct DocView {
    pub tokens: Vec<Token>,
    pub sections: Vec<u8>,
    grouped: HashMap<Vec<u8>, Vec<usize>>,
}

impl DocView {
    pub fn open(a: &Analyzer, text: &[u8]) -> Self {
        let tokens = a.analyze_tokens(text);
        let mut sections = vec![0u8; tokens.len()];
        if a.config().nfields() > 0 && text.contains(&SIFT_FIELD_SEP) {
            let mut sec = 0usize;
            let mut sep = text.iter().position(|&b| b == SIFT_FIELD_SEP);
            for (idx, tok) in tokens.iter().enumerate() {
                while let Some(sp) = sep {
                    if sp >= tok.start {
                        break;
                    }
                    sec += 1;
                    sep = text[sp + 1..]
                        .iter()
                        .position(|&b| b == SIFT_FIELD_SEP)
                        .map(|d| sp + 1 + d);
                }
                sections[idx] = sec.min(usize::from(u8::MAX)) as u8;
            }
        }
        let mut grouped: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        for (i, tok) in tokens.iter().enumerate() {
            grouped.entry(tok.term.clone()).or_default().push(i);
        }
        Self {
            tokens,
            sections,
            grouped,
        }
    }

    pub fn field_dl(&self, field_1based: u8) -> u16 {
        let mut counts: HashMap<&[u8], usize> = HashMap::new();
        for (i, tok) in self.tokens.iter().enumerate() {
            if self.sections[i] + 1 == field_1based {
                *counts.entry(&tok.term).or_insert(0) += 1;
            }
        }
        let dl: usize = counts
            .values()
            .map(|&c| c.min(usize::from(SIFT_MAX_TF)))
            .sum();
        dl.min(usize::from(u16::MAX)) as u16
    }

    fn eval_phrase(&self, n: &QNode) -> bool {
        if n.terms.is_empty() {
            return false;
        }
        let mut lists: Vec<&[usize]> = Vec::with_capacity(n.terms.len());
        let mut anchor = 0usize;
        for (i, t) in n.terms.iter().enumerate() {
            let Some(v) = self.grouped.get(t) else {
                return false;
            };
            if i == 0 || v.len() < lists[anchor].len() {
                anchor = i;
            }
            lists.push(v);
        }
        let anchor_off = n.offs.as_ref().map_or(anchor as u32, |o| o[anchor]);
        for &tok_idx in lists[anchor] {
            if n.field > 0 && self.sections[tok_idx] + 1 != n.field {
                continue;
            }
            let pos = self.tokens[tok_idx].pos;
            if pos < anchor_off {
                continue;
            }
            let start_pos = pos - anchor_off;
            let mut ok = true;
            for i in 0..n.terms.len() {
                if i == anchor {
                    continue;
                }
                let want = start_pos + n.offs.as_ref().map_or(i as u32, |o| o[i]);
                let found = lists[i]
                    .binary_search_by_key(&want, |&ti| self.tokens[ti].pos)
                    .ok()
                    .is_some_and(|k| {
                        let ti = lists[i][k];
                        n.field == 0 || self.sections[ti] + 1 == n.field
                    });
                if !found {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
        false
    }

    pub fn eval_node(&self, n: &QNode) -> bool {
        if n.field > 0 && n.kind != QKind::Phrase {
            for (i, tok) in self.tokens.iter().enumerate() {
                if self.sections[i] + 1 != n.field {
                    continue;
                }
                if leaf_match_word(n, &tok.term) {
                    return true;
                }
            }
            return false;
        }
        match n.kind {
            QKind::And => n.children.iter().all(|c| self.eval_node(c)),
            QKind::Or => n.children.iter().any(|c| self.eval_node(c)),
            QKind::Not => n.children.first().is_none_or(|c| !self.eval_node(c)),
            QKind::Nothing => false,
            QKind::All => true,
            QKind::Term => self.grouped.contains_key(&n.text),
            QKind::Phrase => self.eval_phrase(n),
            QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy => {
                self.grouped.keys().any(|w| leaf_match(n, w))
            }
        }
    }

    /// Exact occurrence count of an index term (including field & prefix synthetic terms).
    pub fn term_tf(&self, mut term: &[u8]) -> u32 {
        let mut field = 0u8;
        if let Some(&b0) = term.first()
            && b0 >= SIFT_FIELD_BASE
            && usize::from(b0 - SIFT_FIELD_BASE) < SIFT_MAX_FIELDS
        {
            field = b0 - SIFT_FIELD_BASE + 1;
            term = &term[1..];
        }
        if term.first() == Some(&SIFT_PREFIX_SEP) {
            let pfx = &term[1..];
            return self
                .tokens
                .iter()
                .enumerate()
                .filter(|&(i, tok)| {
                    (field == 0 || self.sections[i] + 1 == field) && tok.term.starts_with(pfx)
                })
                .count() as u32;
        }
        let Some(indices) = self.grouped.get(term) else {
            return 0;
        };
        if field == 0 {
            indices.len() as u32
        } else {
            indices
                .iter()
                .filter(|&&i| self.sections[i] + 1 == field)
                .count() as u32
        }
    }
}

fn leaf_match_word(leaf: &QNode, word: &[u8]) -> bool {
    if leaf.field > 0 && leaf.kind != QKind::Term && 1 + word.len() > SIFT_MAX_TERM_BYTES {
        let enc = term_encode_field(leaf.field, word, true);
        return leaf_match(leaf, &enc[1..]);
    }
    leaf_match(leaf, word)
}

/// Evaluates an analyzed query against raw document text (`sift_query_match_doc`).
pub fn match_doc(q: &Query, a: &Analyzer, text: &[u8]) -> bool {
    if q.root.kind == QKind::Nothing {
        return false;
    }
    DocView::open(a, text).eval_node(&q.root)
}
