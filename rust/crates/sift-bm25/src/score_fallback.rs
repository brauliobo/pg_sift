//! Safe BM25 fallback scoring engine and planner helpers (`src/bm25/score_fallback.c`).
//!
//! Accumulates per-clause corpus statistics (doc count, total & per-field lengths,
//! leaf document frequencies), computes exact IEEE-754 float32 BM25 weights and
//! per-document scores (zero FMA contraction), and partitions fallback plan clauses
//! by security level.

use sift_host::SiftError;

use crate::analyze::term_encode_field_lim;
use crate::rank::{Bm25Params, bm25_idf, bm25_score, bm25_term_weight};
use crate::{SIFT_MAX_DL, SIFT_MAX_FIELDS, SIFT_MAX_TF};

/// One scoring leaf of a fallback match clause (`FbLeaf`).
#[derive(Clone, Debug)]
pub struct FbLeaf {
    /// Non-phrase leaf handle index (`node_id`), or `None` for phrase word leaves.
    pub node_id: Option<usize>,
    /// Phrase gate handle index (`gate_id`), or `None` for non-phrase leaves.
    pub gate_id: Option<usize>,
    /// Encoded index term bytes for phrase word leaves (field-prefixed if `field > 0`).
    pub term: Option<Vec<u8>>,
    /// Index field (`1..=14`), or `0` for all text.
    pub field: u8,
    pub boost: f32,
    pub w: f32,
    pub df: u64,
}

/// Host document view for counting and scoring one fallback clause (`SiftDoc`).
pub trait FbDocHost {
    fn ntokens(&self) -> usize;
    fn field_dl(&mut self, field: u8) -> usize;
    fn term_tf(&mut self, term: &[u8]) -> i32;
    fn leaf_tf(&mut self, node_id: usize) -> Result<i32, SiftError>;
    fn node_match(&mut self, gate_id: usize) -> Result<bool, SiftError>;
}

/// Corpus statistics, BM25 parameters, and scoring leaves for one fallback match clause.
#[derive(Clone, Debug)]
pub struct FbClauseState {
    pub leaves: Vec<FbLeaf>,
    pub fmask: u32,
    pub k1: f32,
    pub b: f32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
    pub bm: Bm25Params,
    pub bmf: [Bm25Params; SIFT_MAX_FIELDS],
}

impl FbClauseState {
    #[must_use]
    pub fn new(k1: f32, b: f32) -> Self {
        let zero_bm = Bm25Params::new(k1, b, 1.0);
        Self {
            leaves: Vec::new(),
            fmask: 0,
            k1,
            b,
            ndocs: 0,
            sum_dl: 0,
            sum_fdl: [0; SIFT_MAX_FIELDS],
            bm: zero_bm,
            bmf: [zero_bm; SIFT_MAX_FIELDS],
        }
    }

    fn note_field(&mut self, field: u8) {
        if field > 0 && usize::from(field) <= SIFT_MAX_FIELDS {
            self.fmask |= 1u32 << (field - 1);
        }
    }

    /// Registers a non-phrase scoring leaf (`SQ_TERM`, `SQ_PREFIX`, `SQ_WILDCARD`, `SQ_REGEX`, `SQ_FUZZY`).
    pub fn add_node_leaf(&mut self, node_id: usize, field: u8, boost: f32) {
        self.note_field(field);
        self.leaves.push(FbLeaf {
            node_id: Some(node_id),
            gate_id: None,
            term: None,
            field,
            boost,
            w: 0.0,
            df: 0,
        });
    }

    /// Registers deduplicated phrase terms with optional field encoding (`collect_leaves` `SQ_PHRASE`).
    pub fn add_phrase_terms(
        &mut self,
        gate_id: usize,
        terms: &[&[u8]],
        field: u8,
        boost: f32,
        utf8: bool,
        max_term_bytes: usize,
    ) {
        for (i, &t) in terms.iter().enumerate() {
            if terms[..i].contains(&t) {
                continue;
            }
            let encoded = if field > 0 {
                term_encode_field_lim(field, t, utf8, max_term_bytes)
            } else {
                t.to_vec()
            };
            self.note_field(field);
            self.leaves.push(FbLeaf {
                node_id: None,
                gate_id: Some(gate_id),
                term: Some(encoded),
                field,
                boost,
                w: 0.0,
                df: 0,
            });
        }
    }

    /// Accumulates one document's length, field lengths, and leaf document frequencies (`count_row`).
    pub fn count_doc<H: FbDocHost>(&mut self, doc: &mut H) -> Result<(), SiftError> {
        self.ndocs += 1;
        let dl = doc.ntokens().min(usize::from(SIFT_MAX_DL));
        self.sum_dl += dl as u64;
        for f in 0..SIFT_MAX_FIELDS {
            if ((self.fmask >> f) & 1) != 0 {
                self.sum_fdl[f] += doc.field_dl((f + 1) as u8) as u64;
            }
        }
        for leaf in &mut self.leaves {
            let tf = match (&leaf.term, leaf.node_id) {
                (Some(t), _) => doc.term_tf(t),
                (None, Some(nid)) => doc.leaf_tf(nid)?,
                (None, None) => 0,
            };
            if tf > 0 {
                leaf.df += 1;
            }
        }
        Ok(())
    }

    /// Computes corpus BM25 parameters and per-leaf IDF weights (`weigh_clause`).
    pub fn weigh(&mut self) {
        let avg = |sum: u64, ndocs: u64| -> f32 {
            if sum > 0 {
                (sum as f64 / ndocs as f64) as f32
            } else {
                1.0_f32
            }
        };
        self.bm = Bm25Params::new(self.k1, self.b, avg(self.sum_dl, self.ndocs));
        for f in 0..SIFT_MAX_FIELDS {
            if ((self.fmask >> f) & 1) != 0 {
                self.bmf[f] = Bm25Params::new(self.k1, self.b, avg(self.sum_fdl[f], self.ndocs));
            }
        }
        let n = self.ndocs as f64;
        for leaf in &mut self.leaves {
            let idf = bm25_idf(n, leaf.df as f64);
            leaf.w = bm25_term_weight(leaf.boost, idf, self.bm.k1);
        }
    }

    /// Scores one document against the weighed clause (`row_score`).
    pub fn score_doc<H: FbDocHost>(&self, doc: &mut H) -> Result<f32, SiftError> {
        let dl = doc.ntokens().min(usize::from(SIFT_MAX_DL)) as u16;
        let kn = self.bm.knorm(dl);
        let mut score = 0.0_f32;
        for leaf in &self.leaves {
            if let Some(gid) = leaf.gate_id
                && !doc.node_match(gid)?
            {
                continue;
            }
            let tf = match (&leaf.term, leaf.node_id) {
                (Some(t), _) => doc.term_tf(t),
                (None, Some(nid)) => doc.leaf_tf(nid)?,
                (None, None) => 0,
            };
            if tf > 0 {
                let tf_sat = tf.min(i32::from(SIFT_MAX_TF)) as u8;
                let knorm = if leaf.field > 0 && usize::from(leaf.field) <= SIFT_MAX_FIELDS {
                    let fdl = doc.field_dl(leaf.field) as u16;
                    self.bmf[(leaf.field - 1) as usize].knorm(fdl)
                } else {
                    kn
                };
                score += bm25_score(leaf.w, tf_sat, knorm);
            }
        }
        Ok(score)
    }
}

/// Picks the best index OID among `(oid, is_full)` candidates (`key_index`):
/// full indexes before partial ones, then lowest OID. Returns `0` (`InvalidOid`) if empty.
#[must_use]
pub fn fb_select_key_index(candidates: &[(u32, bool)]) -> u32 {
    let mut best = 0u32;
    let mut best_full = false;
    for &(oid, full) in candidates {
        if oid == 0 {
            continue;
        }
        if best != 0 && ((best_full && !full) || (best_full == full && best < oid)) {
            continue;
        }
        best = oid;
        best_full = full;
    }
    best
}

/// Clause classification outcome for `fallback_plan` (in security-level order).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FbClauseBucket {
    Skip = 0,
    Secure = 1,
    Plain = 2,
    Cut = 3,
}

/// Sorts clauses stably by `security_level` and classifies each into `(orig_idx, bucket)`
/// (`by_security_level` + `fallback_plan`).
#[must_use]
pub fn fb_classify_clauses(
    levels: &[u32],
    is_pseudo: &[bool],
    reads_score: &[bool],
    qual_sec_level: u32,
) -> Vec<(usize, FbClauseBucket)> {
    let mut order: Vec<usize> = (0..levels.len()).collect();
    sift_host::sort::sort_by_key(&mut order[..], |&i| levels[i]);
    let mut cut_level = u32::MAX;
    let mut out = Vec::with_capacity(order.len());
    for i in order {
        if is_pseudo[i] {
            out.push((i, FbClauseBucket::Skip));
            continue;
        }
        let lvl = levels[i];
        if reads_score[i] {
            cut_level = cut_level.min(lvl);
            out.push((i, FbClauseBucket::Cut));
        } else if lvl > cut_level {
            out.push((i, FbClauseBucket::Cut));
        } else if lvl < qual_sec_level {
            out.push((i, FbClauseBucket::Secure));
        } else {
            out.push((i, FbClauseBucket::Plain));
        }
    }
    out
}

/// Computes `(startup_cost, total_cost)` for a fallback score scan (`sift_fallback_publish`).
#[must_use]
pub fn fb_path_costs(
    seq_total_cost: f64,
    rel_tuples: f64,
    rel_rows: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
) -> (f64, f64) {
    let startup = 2.0 * seq_total_cost + rel_tuples * cpu_operator_cost * 100.0;
    let total = startup + rel_rows * cpu_tuple_cost;
    (startup, total)
}
