//! SiftQL query language parser, AST, analyzer/normalizer, canonical deparser,
//! and exact document evaluation/recheck.
//!
//! Matches `src/bm25/query/{query.h,int.h,query.c,analyze.c,match.c}`.

pub mod analyze;
pub mod match_doc;
pub mod parse;

pub use analyze::{
    AnalyzeHooks, analyze_query, analyze_query_with_hooks, weigh_fields, weigh_fields_checked,
};
pub use match_doc::{
    DocView, fuzzy_dead_prefix, leaf_match, lev_within, lev_within_u32, match_doc,
    prefix_of_hashed_bytes, wild_match,
};
pub use parse::{
    QueryLimits, canon_pattern, deparse_query, deparse_query_with_fmt, parse_any, parse_query,
    parse_query_bytes_with_limits,
};

use crate::dict::nfa::Nfa;

pub const SIFT_QUERY_MAX_BYTES: usize = 256 * 1024;
pub const SIFT_QUERY_ANY_MAX_BYTES: usize = 1024 * 1024;
pub const SIFT_MAX_LEAVES: usize = 65_535;
pub const SIFT_MAX_DEPTH: usize = 1024;
pub const SIFT_MAX_PHRASE: usize = 4096;
pub const SIFT_MAX_BOOST: f64 = 1e18;
pub const SIFT_MAX_REGEX_BYTES: usize = 1000;

const WORD_SPECIALS: &[u8] = b"(){}\"^~/\\*?:";

/// Node kind in SiftQL AST (`SiftQKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum QKind {
    Term = 0,
    Prefix = 1,
    Wildcard = 2,
    Regex = 3,
    Fuzzy = 4,
    Phrase = 5,
    All = 6,
    And = 7,
    Or = 8,
    Not = 9,
    Nothing = 10,
}

/// AST node (`SiftQNode`).
#[derive(Clone, Debug)]
pub struct QNode {
    pub kind: QKind,
    pub boost: f32,
    pub loc: usize,
    pub fuzzy: u8,
    pub text: Vec<u8>,
    pub terms: Vec<Vec<u8>>,
    pub offs: Option<Vec<u32>>,
    pub children: Vec<QNode>,
    pub fieldname: Option<String>,
    pub field: u8, // 1-based analyzed field index; 0 = all text
    pub gram: bool,
    pub leafno: i32,
    pub headlen: usize,
    pub tail: Vec<char>,
    pub nfa: Option<Nfa>,
}

impl QNode {
    pub fn new(kind: QKind, loc: usize) -> Self {
        Self {
            kind,
            boost: 1.0,
            loc,
            fuzzy: 0,
            text: Vec::new(),
            terms: Vec::new(),
            offs: None,
            children: Vec::new(),
            fieldname: None,
            field: 0,
            gram: false,
            leafno: -1,
            headlen: 0,
            tail: Vec::new(),
            nfa: None,
        }
    }

    pub fn new_not(child: QNode, loc: usize) -> Self {
        let mut n = Self::new(QKind::Not, loc);
        n.children.push(child);
        n
    }

    pub fn prepare_fuzzy(&mut self) {
        if let Ok(s) = std::str::from_utf8(&self.text) {
            let mut chars = s.chars();
            if let Some(first) = chars.next() {
                self.headlen = first.len_utf8();
                self.tail = chars.collect();
            } else {
                self.headlen = 0;
                self.tail.clear();
            }
        } else {
            self.headlen = usize::from(!self.text.is_empty());
            self.tail = self
                .text
                .get(self.headlen..)
                .unwrap_or(&[])
                .iter()
                .map(|&b| char::from(b))
                .collect();
        }
    }
}

/// Parsed or analyzed SiftQL query (`SiftQuery`).
#[derive(Clone, Debug)]
pub struct Query {
    pub root: QNode,
    pub nleaves: usize,
    pub analyzed: bool,
    pub needs_recheck: bool,
}
