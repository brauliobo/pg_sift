//! Sorted projection granule seeking (`proj/seek.{h,c}`) and IN-list multi-stream
//! seeking (`proj/in_seek.{h,c}`).

use sift_f2_derived::{ProjKey, ProjSpec};

use crate::proj::choose::{ProjPredOp, ProjQuery, SortUse};

/// Constant key value used for sorted projection seek bounds.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum SeekKeyVal {
    I64(i64),
    Bytes(Vec<u8>),
}

/// Concrete bound predicate on a single column leaf.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeekPred {
    pub leaf: i16,
    pub op: SeekPredKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SeekPredKind {
    Eq(SeekKeyVal),
    Ge(SeekKeyVal),
    Gt(SeekKeyVal),
    Le(SeekKeyVal),
    Lt(SeekKeyVal),
    In(Vec<SeekKeyVal>),
}

/// Inclusive granule key mark (`[first_key, last_key]` of one sorted granule).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GranuleMark {
    pub granule_id: u32,
    pub first_key: SeekKeyVal,
    pub last_key: SeekKeyVal,
}

/// Inclusive range of granule indices `[first_gran, last_gran]` to scan in one sorted part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeekGranuleRange {
    pub first_gran: usize,
    pub last_gran: usize,
}

/// Binary-searches sorted ascending [`GranuleMark`]s in O(log granules) for the leading
/// sort key predicates (`sift_agg_proj_seek_plan`).
///
/// Returns `Ok(None)` when predicates prove zero granules match, or `Ok(Some(range))`.
pub fn seek_granule_range(
    marks: &[GranuleMark],
    lead_leaf: i16,
    lead_desc: bool,
    preds: &[SeekPred],
) -> Option<SeekGranuleRange> {
    if marks.is_empty() {
        return None;
    }
    let mut lo_bound: Option<&SeekKeyVal> = None;
    let mut hi_bound: Option<&SeekKeyVal> = None;

    for p in preds {
        if p.leaf != lead_leaf {
            continue;
        }
        match &p.op {
            SeekPredKind::Eq(v) => {
                lo_bound = Some(lo_bound.map_or(v, |cur| cur.max(v)));
                hi_bound = Some(hi_bound.map_or(v, |cur| cur.min(v)));
            }
            SeekPredKind::Ge(v) | SeekPredKind::Gt(v) => {
                lo_bound = Some(lo_bound.map_or(v, |cur| cur.max(v)));
            }
            SeekPredKind::Le(v) | SeekPredKind::Lt(v) => {
                hi_bound = Some(hi_bound.map_or(v, |cur| cur.min(v)));
            }
            SeekPredKind::In(_) => {}
        }
    }

    if let (Some(lo), Some(hi)) = (lo_bound, hi_bound)
        && lo > hi
    {
        return None;
    }

    if !lead_desc {
        // Ascending marks: mark[i].first_key <= mark[i].last_key <= mark[i+1].first_key.
        let first = match lo_bound {
            Some(lo) => marks.partition_point(|m| &m.last_key < lo),
            None => 0,
        };
        let end = match hi_bound {
            Some(hi) => marks.partition_point(|m| &m.first_key <= hi),
            None => marks.len(),
        };
        if first >= end {
            None
        } else {
            Some(SeekGranuleRange {
                first_gran: first,
                last_gran: end - 1,
            })
        }
    } else {
        // Descending marks: mark[i].first_key >= mark[i].last_key >= mark[i+1].first_key.
        let first = match hi_bound {
            Some(hi) => marks.partition_point(|m| &m.last_key > hi),
            None => 0,
        };
        let end = match lo_bound {
            Some(lo) => marks.partition_point(|m| &m.first_key >= lo),
            None => marks.len(),
        };
        if first >= end {
            None
        } else {
            Some(SeekGranuleRange {
                first_gran: first,
                last_gran: end - 1,
            })
        }
    }
}

/// Deduplicates `IN (...)` predicate values in sorted order (`sift_agg_in_seek_values`).
pub fn in_seek_distinct_values(vals: &[SeekKeyVal]) -> Vec<SeekKeyVal> {
    let mut out = vals.to_vec();
    out.sort();
    out.dedup();
    out
}

/// Rewrites `preds` replacing `preds[in_idx]` with `Eq(val)` for one sought stream
/// (`sift_agg_in_seek_preds`).
pub fn in_seek_stream_preds(preds: &[SeekPred], in_idx: usize, val: &SeekKeyVal) -> Vec<SeekPred> {
    let mut out = preds.to_vec();
    if let Some(slot) = out.get_mut(in_idx) {
        slot.op = SeekPredKind::Eq(val.clone());
    }
    out
}

/// Finds the predicate index holding the leading sort column to an `IN` list
/// (`sift_agg_in_seek_pred_index`).
pub fn in_seek_pred_index(
    order: &ProjSpec,
    use_info: &SortUse,
    preds: &[SeekPred],
) -> Option<usize> {
    if !use_info.in_merge {
        return None;
    }
    let key_idx = use_info.in_key_idx?;
    let leaf = order.keys.get(key_idx)?.leaf;
    preds
        .iter()
        .position(|p| p.leaf == leaf && matches!(p.op, SeekPredKind::In(_)))
}

/// Builds the merge order spec for an `IN`-seek merge (`sift_agg_in_seek_order`).
pub fn in_seek_merge_order(q: &ProjQuery) -> ProjSpec {
    ProjSpec {
        keys: q.order.clone(),
        all_columns: false,
        include: Vec::new(),
    }
}

/// Convenience helper checking whether `q` has an `IN` predicate on `leaf`.
#[inline]
pub fn query_has_in_on_leaf(q: &ProjQuery, leaf: i16) -> bool {
    q.preds
        .iter()
        .any(|p| p.leaf == leaf && p.op == ProjPredOp::In && p.nvals > 0)
}

/// Convenience helper constructing an ascending/descending [`ProjKey`].
#[inline]
pub const fn proj_key(leaf: i16, desc: bool, nulls_first: bool) -> ProjKey {
    ProjKey {
        leaf,
        desc,
        nulls_first,
        notnull: false,
    }
}
