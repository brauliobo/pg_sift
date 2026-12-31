//! SiftQL term matchers and exact document evaluation/recheck (`src/bm25/query/match.c`).

use crate::analyze::{SIFT_TERM_HEAD, SIFT_TERM_TAIL};
use crate::query::parse::char_len;

/// The characters of `s`. A byte that starts none stands for itself.
pub fn code_points(s: &[u8], utf8: bool) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s;
    while let Some(&b) = rest.first() {
        let decoded = if utf8 { crate::analyze::utf8_decode(rest) } else { None };
        let (point, len) = decoded.unwrap_or((u32::from(b), 1));
        out.push(point);
        rest = &rest[len..];
    }
    out
}

pub fn first_char_len(s: &[u8], utf8: bool) -> usize {
    let decoded = if utf8 { crate::analyze::utf8_decode(s) } else { None };
    decoded.map_or(s.len().min(1), |(_, len)| len)
}

// ---- Term & Document Matching (match.c) ----

/// Wildcard pattern matcher (`*`, `?`, `\c`) matching `wild_match` in `match.c`.
pub fn wild_match(pat: &[u8], term: &[u8]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    let mut sp: Option<usize> = None;
    let mut st = 0usize;

    loop {
        if t >= term.len() {
            break;
        }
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
            let lit = if pat[p] == b'\\' && p + 1 < pat.len() { p + 1 } else { p };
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
    p += pat[p..].iter().take_while(|&&v| v == b'*').count();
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
            let v = (prev[j - 1] + cost).min(prev[j] + 1).min(row[j - 1] + 1).min(big);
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

/// Shortest byte prefix of `term` that no extension can match the fuzzy leaf (`fuzzy_dead_prefix`).
pub fn fuzzy_dead_prefix(head: &[u8], qw: &[u32], k: usize, term: &[u8], utf8: bool) -> usize {
    let l = head.len();
    if term.len() < l || &term[..l] != head {
        return 0;
    }
    let mut tw = Vec::new();
    let mut byte_ends = Vec::new();
    let mut off = l;
    loop {
        let Some(&b) = term.get(off) else {
            break;
        };
        let (cp, clen) = if utf8 {
            if b < 0x80 {
                (u32::from(b), 1)
            } else if let Some((cp, n)) = crate::analyze::utf8_decode(&term[off..]) {
                (cp, n)
            } else {
                (u32::from(b), 1)
            }
        } else {
            (u32::from(b), 1)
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
        && term[head + 3..].iter().all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && term[..head] == prefix[..head]
}
