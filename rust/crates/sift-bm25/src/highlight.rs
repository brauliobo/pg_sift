//! Safe BM25 field-weight parsing, highlight term index + rendering, and
//! segment disjointness seen-block table drained from `src/bm25/funcs.c` and
//! `src/bm25/segment/sql.c` into `#![forbid(unsafe_code)]` Rust.

use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::{HashMap, HashSet};

use sift_host::SiftError;

/// Parses `"title^3, body, tags^0.5"` into `(names, weights, comma_joined_names)`.
pub fn parse_field_weights(
    spec: &str,
    max_boost: f64,
) -> Result<(Vec<String>, Vec<f64>, String), SiftError> {
    let mut names = Vec::new();
    let mut weights = Vec::new();
    let mut joined = String::new();
    if !spec.is_empty() {
        for raw_part in spec.split(',') {
            let (name_raw, w) = if let Some(caret) = raw_part.find('^') {
                let lhs = &raw_part[..caret];
                let rhs = raw_part[caret + 1..].trim_matches(|c| c == ' ' || c == '\t');
                let parsed = rhs.parse::<f64>().ok();
                let valid = parsed.is_some_and(|v| v > 0.0 && v <= max_boost);
                if !valid {
                    return Err(SiftError::Range {
                        msg: format!("invalid weight for field \"{lhs}\""),
                    });
                }
                (lhs, parsed.unwrap_or(1.0))
            } else {
                (raw_part, 1.0)
            };
            let name = name_raw.trim_matches(|c| c == ' ' || c == '\t');
            if name.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: format!("empty field in \"{spec}\""),
                });
            }
            if !joined.is_empty() {
                joined.push(',');
            }
            joined.push_str(name);
            names.push(name.to_owned());
            weights.push(w);
        }
    }
    if names.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "no field to weigh".to_owned(),
        });
    }
    Ok((names, weights, joined))
}

/// Safe highlight term matcher (`HighlightIndex` in `src/bm25/funcs.c`).
#[derive(Debug, Default)]
pub struct HighlightSet {
    pub exact: HashSet<Vec<u8>>,
    pub wild: Vec<usize>,
}

impl HighlightSet {
    pub fn add_exact(&mut self, term: &[u8]) {
        self.exact.insert(term.to_vec());
    }

    pub fn add_wild(&mut self, node_id: usize) {
        self.wild.push(node_id);
    }

    /// Highlights matching tokens in `doc`, invoking `wild_match(node_id, tok_bytes)` for
    /// non-exact query leaves.
    pub fn render<F>(
        &self,
        doc: &[u8],
        tokens: &[(&[u8], usize, usize)],
        start_tag: &[u8],
        stop_tag: &[u8],
        mut wild_match: F,
    ) -> Vec<u8>
    where
        F: FnMut(usize, &[u8]) -> bool,
    {
        let mut out = Vec::with_capacity(doc.len() + 64);
        let mut done = 0usize;
        for &(tok, start, end) in tokens {
            let hit = self.exact.contains(tok) || self.wild.iter().any(|&w| wild_match(w, tok));
            if !hit {
                continue;
            }
            out.extend_from_slice(&doc[done..start]);
            out.extend_from_slice(start_tag);
            out.extend_from_slice(&doc[start..end]);
            out.extend_from_slice(stop_tag);
            done = end;
        }
        out.extend_from_slice(&doc[done..]);
        out
    }
}

/// Bounded per-block live-offset table for verifying invariant I1 across segments
/// (`SeenBlock` / `disjoint_from_seen` in `src/bm25/segment/sql.c`).
#[derive(Debug)]
pub struct SeenBlocks {
    map: HashMap<u32, [u64; SIFT_OFFMASK_WORDS]>,
    max_entries: usize,
    pub full: bool,
}

impl SeenBlocks {
    pub fn new(budget_bytes: usize) -> Self {
        let entry_bytes = core::mem::size_of::<u32>() + SIFT_OFFMASK_WORDS * 8 + 8;
        let max_entries = (budget_bytes / entry_bytes).max(512);
        Self {
            map: HashMap::new(),
            max_entries,
            full: false,
        }
    }

    /// Merges `live` offsets for `block`. Returns `true` if a clash occurred or the
    /// table exceeded its memory budget (caller falls back to pairwise check).
    pub fn merge_block(&mut self, block: u32, live: &[u64; SIFT_OFFMASK_WORDS]) -> bool {
        if self.full {
            return true;
        }
        if let Some(cur) = self.map.get_mut(&block) {
            let mut clash = false;
            for i in 0..SIFT_OFFMASK_WORDS {
                if (cur[i] & live[i]) != 0 {
                    clash = true;
                }
                cur[i] |= live[i];
            }
            return clash;
        }
        if self.map.len() >= self.max_entries {
            self.full = true;
            return true;
        }
        self.map.insert(block, *live);
        false
    }
}
