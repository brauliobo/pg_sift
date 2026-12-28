//! Pure Rust algorithms backing `src/col/f2/agg/proj/sort_{limit,ios,exec}.c`:
//! - Overflow-safe `LIMIT + OFFSET` bound computation (`limit_rows`)
//! - Direct-mapped vetted-tuple cache indexing (`vet_cache_idx`)
//! - Leading sort-key integer range extraction (`first_key_bounds`)
//! - Time-envelope ordering of served projection parts for Top-K draining (`sort_drain_candidates`).

pub use crate::map_preagg::contract_emit::SPO_GT;
use core::cmp::Ordering;

use crate::proj::SIFT_PROJ_VET_CACHE_SZ;

/// Projection predicate operators matching `SiftProjOp` (`src/col/f2/proj/proj.h`).
pub const SPO_LT: u32 = 0;
pub const SPO_LE: u32 = 1;
pub const SPO_EQ: u32 = 2;
pub const SPO_GE: u32 = 3;
pub const SPO_NE: u32 = 5;
pub(crate) const SPO_IN: u32 = 6;

/// Overflow-safe row budget for `LIMIT n OFFSET off` (`sort_limit.c:limit_rows`).
///
/// Returns `0` when `n == 0`, `(n + off) as i32` when `n > 0`, `off >= 0`, and
/// `n + off <= i32::MAX`, or `-1` (unbounded) otherwise.
#[inline]
pub fn limit_rows(n: i64, off: i64) -> i32 {
    if n == 0 {
        return 0;
    }
    if n > 0
        && off >= 0
        && let Some(rows) = n.checked_add(off)
        && rows <= i64::from(i32::MAX)
    {
        return rows as i32;
    }
    -1
}

/// Direct-mapped slot index in the 64-entry `SiftProjVetCache` (`sort_ios.c:vet_cache_idx`).
#[inline]
pub const fn vet_cache_idx(tid: u64) -> usize {
    ((tid ^ (tid >> 6) ^ (tid >> 16)) as usize) & (SIFT_PROJ_VET_CACHE_SZ - 1)
}

/// Extracted integer predicate on a leaf for [`first_key_bounds`].
#[derive(Clone, Copy, Debug)]
pub struct FirstKeyIntPred<'a> {
    pub leaf: i32,
    pub op: u32,
    pub vals: &'a [i64],
}

/// Computes the conservative `[lo, hi]` integer superset left by predicates on
/// `lead_leaf` (`sort_exec.c:first_key_bounds`). Returns `None` when no predicate
/// bounds `lead_leaf`.
pub fn first_key_bounds(lead_leaf: i32, preds: &[FirstKeyIntPred<'_>]) -> Option<(i64, i64)> {
    let mut bound = false;
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;

    for p in preds {
        if p.leaf != lead_leaf || p.vals.is_empty() {
            continue;
        }
        match p.op {
            SPO_EQ | SPO_IN => {
                for &v in p.vals {
                    lo = if bound { lo.min(v) } else { v };
                    hi = if bound { hi.max(v) } else { v };
                    bound = true;
                }
            }
            SPO_GT | SPO_GE => {
                lo = lo.max(p.vals[0]);
                bound = true;
            }
            SPO_LT | SPO_LE => {
                hi = hi.min(p.vals[0]);
                bound = true;
            }
            _ => {}
        }
    }
    bound.then_some((lo, hi))
}

/// One served base part candidate for time-envelope-ordered Top-K draining
/// (`sort_exec.c:drain_order_cmp`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DrainPartCandidate {
    pub base_idx: i32,
    pub has_time: bool,
    pub time_min: i64,
    pub time_max: i64,
}

/// Sorts served base part candidates so parts lacking time envelopes run first
/// (tightening the Top-K threshold conservatively) and parts with time envelopes
/// follow in best-first order (`desc`: highest `time_max` first; `asc`: lowest `time_min` first).
pub fn sort_drain_candidates(cands: &mut [DrainPartCandidate], desc: bool) {
    sift_host::sort::sort_by(&mut cands[..], &mut |a, b| {
        if a.has_time != b.has_time {
            return if a.has_time {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if a.has_time {
            let va = if desc { a.time_max } else { a.time_min };
            let vb = if desc { b.time_max } else { b.time_min };
            if va != vb {
                return if desc { vb.cmp(&va) } else { va.cmp(&vb) };
            }
        }
        a.base_idx.cmp(&b.base_idx)
    });
}

/// Builds the deduplicated list of leaves needed to scan the unserved base rest:
/// `read` columns followed by the first `nkeys` projection key leaves (`sort_exec.c:rest_leaves`).
pub fn rest_leaves_union(
    read: &[i16],
    key_leaves: &[i16],
    norder: usize,
    out: &mut [i32],
) -> usize {
    let nkeys = if norder > 0 {
        key_leaves.len()
    } else {
        key_leaves.len().min(1)
    };
    let mut n = 0usize;
    for &leaf in read.iter().chain(key_leaves.iter().take(nkeys)) {
        let l = i32::from(leaf);
        if !out[..n].contains(&l) && n < out.len() {
            out[n] = l;
            n += 1;
        }
    }
    n
}

/// PostgreSQL default equality / inequality selectivities (`utils/selfuncs.h`).
pub(crate) const DEFAULT_EQ_SEL: f64 = 0.005;
pub(crate) const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;

/// Projection query predicate ops (`SiftAggPredOp` in `col/f2/agg/proj/ffi.h`).
pub(crate) const SAGG_P_EQ: u8 = 0;
pub(crate) const SAGG_P_RANGE: u8 = 1;
pub(crate) const SAGG_P_IN: u8 = 2;
pub(crate) const SAGG_P_NE: u8 = 3;

/// Classifies a `SiftProjPred` `(op, nvals)` into `(SiftAggProjOp, selectivity)`
/// (`ctx.c:sift_agg_proj_query_pred`).
#[inline]
pub fn proj_query_pred_classify(op: u8, nvals: i32) -> (u8, f64) {
    match u32::from(op) {
        SPO_EQ => (SAGG_P_EQ, DEFAULT_EQ_SEL),
        SPO_IN => (
            SAGG_P_IN,
            (f64::from(nvals.max(1)) * DEFAULT_EQ_SEL).min(1.0),
        ),
        SPO_NE => (SAGG_P_NE, 1.0 - DEFAULT_EQ_SEL),
        _ => (SAGG_P_RANGE, DEFAULT_INEQ_SEL),
    }
}

/// Binary searches ascending `part_gen` values (`ctx.c:sift_agg_proj_part_of`).
#[inline]
pub fn proj_part_binary_search<F>(nparts: usize, target_gen: u64, gen_at: F) -> Option<usize>
where
    F: Fn(usize) -> u64,
{
    let mut lo = 0usize;
    let mut hi = nparts;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let g = gen_at(mid);
        if g == target_gen {
            return Some(mid);
        }
        if g < target_gen {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    None
}

/// Key type class for projection predicate compilation (`key.c:KeyClass`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjKeyClass {
    None,
    Int,
    Float,
    Numeric,
    Text,
    Bytea,
    Uuid,
}

use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};

/// Classifies `(att_oid, arg_oid)` for projection predicate conversion (`key.c:class_of`).
#[inline]
pub const fn proj_key_class_of(att: u32, arg: u32) -> ProjKeyClass {
    const fn is_int(t: u32) -> bool {
        t == INT2OID || t == INT4OID || t == INT8OID
    }
    const fn is_flt(t: u32) -> bool {
        t == FLOAT4OID || t == FLOAT8OID
    }
    const fn is_txt(t: u32) -> bool {
        t == TEXTOID || t == VARCHAROID
    }
    if is_int(att) && is_int(arg) {
        return ProjKeyClass::Int;
    }
    if is_flt(att) && is_flt(arg) {
        return ProjKeyClass::Float;
    }
    if att != arg {
        return if is_txt(att) && is_txt(arg) {
            ProjKeyClass::Text
        } else {
            ProjKeyClass::None
        };
    }
    match att {
        DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID => ProjKeyClass::Int,
        NUMERICOID => ProjKeyClass::Numeric,
        TEXTOID | VARCHAROID => ProjKeyClass::Text,
        BYTEAOID => ProjKeyClass::Bytea,
        UUIDOID => ProjKeyClass::Uuid,
        _ => ProjKeyClass::None,
    }
}

/// Maps `ProjKeyClass` to `SiftCellKind` (`SIFT_CELL_INT=1`, `SIFT_CELL_STR=2`, `SIFT_CELL_F8=3`).
#[inline]
pub const fn proj_cell_kind_of(kc: ProjKeyClass) -> u32 {
    match kc {
        ProjKeyClass::Float => 3,
        ProjKeyClass::Text | ProjKeyClass::Uuid | ProjKeyClass::Bytea => 2,
        _ => 1,
    }
}
