//! Safe-Rust implementation of lazy B-tree dimension lookup eligibility,
//! plan-chain classification, tiebreak index matching, spec equality, and
//! per-query shared cache payload merging (`src/agg/star/lazy.c`).

use crate::dim_guard::{BT_GREATER, BT_LESS, MODE_LEFT_EQUI};
use crate::star::dim_cost::STAR_MAX_KEYS;
use crate::star::dim_cost::STAR_MAX_PAY;
use crate::star::dim_cost::STAR_SSC_INT;
use crate::star::dim_cost::STAR_SSC_STR;
use sift_abi::pg::BPCHAROID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;

/// `INDOPTION_*` flags (mirrors `catalog/pg_index.h`).
pub const PG_INDOPTION_DESC: i16 = 0x0001;
pub const PG_INDOPTION_NULLS_FIRST: i16 = 0x0002;

/// Minimum heap size thresholds for unprobed lazy lookup (`src/agg/star/lazy.c`).
pub(crate) const LAZY_MIN_TUPLES: f64 = 1000.0;
pub(crate) const LAZY_MIN_PAGES: u32 = 16;
pub(crate) const LAZY_MIN_SHARED_BUDGET: u64 = 65_536;

/// `ScanDirection` values (mirrors `access/sdir.h`).
pub const SCAN_DIR_BACKWARD: i32 = -1;
pub const SCAN_DIR_NONE: i32 = 0;
pub const SCAN_DIR_FORWARD: i32 = 1;

pub const LPN_INDEX_SCAN: u8 = 1;
pub const LPN_INDEX_ONLY_SCAN: u8 = 2;
pub const LPN_SEQ_SCAN: u8 = 3;
pub(crate) const LPN_BITMAP_HEAP_SCAN: u8 = 4;
pub const LPN_NEST_LOOP: u8 = 5;
pub const LPN_LIMIT: u8 = 6;
pub const LPN_SORT: u8 = 7;
pub const LPN_RESULT: u8 = 8;
pub const LPN_MEMOIZE: u8 = 9;
pub(crate) const LPN_SUBQUERY_SCAN: u8 = 10;
pub const LPN_UNIQUE: u8 = 11;

/// `LazyChainNode::flags` bits.
pub const LPF_HAS_QUAL: u8 = 1 << 0;
pub const LPF_NL_INNER_NO_JQUAL: u8 = 1 << 1;
pub const LPF_LIMIT_ONE: u8 = 1 << 2;
pub const LPF_RES_CONST_QUAL: u8 = 1 << 3;

/// One node along a linear `PlanState` chain.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LazyChainNode {
    pub tag: u8,
    pub flags: u8,
}

/// Returns true iff `typid` is an integer or text type supported by lazy B-tree probing.
#[inline]
pub const fn lazy_key_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID
    )
}

#[derive(Debug)]
pub struct LazyTryEligibleArgs<'a0, 'a1> {
    pub mode: u8,
    pub null_safe: u32,
    pub nkeys: i32,
    pub has_on: bool,
    pub guard_dims: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
    pub key_cls: &'a0 [u32],
    pub key_native: &'a1 [bool],
    pub skip_unsafe: bool,
}
/// Initial dimension-shape eligibility gate (`sift_star_lazy_try`).
pub fn lazy_try_eligible(
    LazyTryEligibleArgs {
        mode,
        null_safe,
        nkeys,
        has_on,
        guard_dims,
        date_to_ts_mask,
        dim_date_to_ts_mask,
        key_cls,
        key_native,
        skip_unsafe,
    }: LazyTryEligibleArgs<'_, '_>,
) -> bool {
    if mode != MODE_LEFT_EQUI
        || null_safe != 0
        || nkeys < 1
        || (nkeys as usize) > STAR_MAX_KEYS
        || has_on
        || guard_dims != 0
        || date_to_ts_mask != 0
        || dim_date_to_ts_mask != 0
        || skip_unsafe
    {
        return false;
    }
    let nk = nkeys as usize;
    if key_cls.len() < nk || key_native.len() < nk {
        return false;
    }
    for k in 0..nk {
        if (key_cls[k] != STAR_SSC_INT && key_cls[k] != STAR_SSC_STR) || !key_native[k] {
            return false;
        }
    }
    true
}

/// Checks heap size threshold for unprobed lazy lookup.
#[inline]
pub fn lazy_heap_size_ok(reltuples: f64, relpages: u32) -> bool {
    !(reltuples < LAZY_MIN_TUPLES && relpages < LAZY_MIN_PAGES)
}

/// Checks fact-to-dim row ratio threshold (`sift_star_lazy_try`).
#[inline]
pub fn lazy_fact_ratio_ok(unfiltered_fact_rows: f64, reltuples: f64) -> bool {
    !(unfiltered_fact_rows > 0.0 && unfiltered_fact_rows * 4.0 >= reltuples)
}

/// Result of classifying a probed lateral `PlanState` chain (`init_probed_lazy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProbedChainPlan {
    pub join_idx: usize,
    pub limit_idx: usize,
    pub sort_idx: i32,
    pub scan_idx: usize,
}

/// Walks a probed lateral `PlanState` chain and returns `(join, limit, sort, scan)`.
pub fn classify_probed_chain(nodes: &[LazyChainNode]) -> Option<ProbedChainPlan> {
    let mut join_idx: Option<usize> = None;
    let mut limit_idx: Option<usize> = None;
    let mut sort_idx = -1i32;

    for (i, n) in nodes.iter().enumerate() {
        if n.tag == LPN_INDEX_SCAN || n.tag == LPN_INDEX_ONLY_SCAN {
            return Some(ProbedChainPlan {
                join_idx: join_idx?,
                limit_idx: limit_idx?,
                sort_idx,
                scan_idx: i,
            });
        }
        if (n.flags & LPF_HAS_QUAL) != 0 {
            return None;
        }
        match n.tag {
            LPN_NEST_LOOP => {
                if join_idx.is_some() || (n.flags & LPF_NL_INNER_NO_JQUAL) == 0 {
                    return None;
                }
                join_idx = Some(i);
            }
            LPN_LIMIT => {
                if join_idx.is_none() || limit_idx.is_some() || (n.flags & LPF_LIMIT_ONE) == 0 {
                    return None;
                }
                limit_idx = Some(i);
            }
            LPN_SORT => {
                if join_idx.is_none() || limit_idx.is_none() || sort_idx >= 0 {
                    return None;
                }
                sort_idx = i as i32;
            }
            LPN_RESULT => {
                if (n.flags & LPF_RES_CONST_QUAL) != 0 {
                    return None;
                }
            }
            LPN_MEMOIZE | LPN_SUBQUERY_SCAN => {}
            _ => return None,
        }
    }
    None
}

/// Result of classifying an unprobed `PlanState` chain (`init_unprobed_lazy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UnprobedChainPlan {
    pub uniq_idx: i32,
    pub sort_idx: i32,
    pub scan_idx: usize,
}

/// Walks an unprobed `PlanState` chain and returns `(uniq, sort, scan)`.
pub fn classify_unprobed_chain(
    nodes: &[LazyChainNode],
    first_row: bool,
) -> Option<UnprobedChainPlan> {
    let mut uniq_idx = -1i32;
    let mut sort_idx = -1i32;

    for (i, n) in nodes.iter().enumerate() {
        if matches!(
            n.tag,
            LPN_SEQ_SCAN | LPN_INDEX_SCAN | LPN_INDEX_ONLY_SCAN | LPN_BITMAP_HEAP_SCAN
        ) {
            if uniq_idx < 0 && !first_row {
                return None;
            }
            return Some(UnprobedChainPlan {
                uniq_idx,
                sort_idx,
                scan_idx: i,
            });
        }
        if (n.flags & LPF_HAS_QUAL) != 0 {
            return None;
        }
        match n.tag {
            LPN_UNIQUE => {
                if uniq_idx >= 0 {
                    return None;
                }
                uniq_idx = i as i32;
            }
            LPN_SORT => {
                if sort_idx >= 0 {
                    return None;
                }
                sort_idx = i as i32;
            }
            LPN_SUBQUERY_SCAN => {}
            LPN_RESULT => {
                if (n.flags & LPF_RES_CONST_QUAL) != 0 {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

#[derive(Debug)]
pub struct IndexMatchesTiebreakArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub indnkeyatts: i32,
    pub nconst: i32,
    pub nkeys: i32,
    pub ntb: i32,
    pub indkeys: &'a0 [i16],
    pub indopts: &'a1 [i16],
    pub indcolls: &'a2 [u32],
    pub strats: &'a3 [i32],
    pub tb_attnums: &'a4 [i16],
    pub tb_colls: &'a5 [u32],
    pub tb_nulls_first: &'a6 [bool],
}
/// Checks whether a B-tree index matches the tiebreak ordering (`index_matches_tiebreak`).
///
/// Returns `SCAN_DIR_FORWARD (1)`, `SCAN_DIR_BACKWARD (-1)`, or `SCAN_DIR_NONE (0)`.
pub fn index_matches_tiebreak(
    IndexMatchesTiebreakArgs {
        indnkeyatts,
        nconst,
        nkeys,
        ntb,
        indkeys,
        indopts,
        indcolls,
        strats,
        tb_attnums,
        tb_colls,
        tb_nulls_first,
    }: IndexMatchesTiebreakArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> i32 {
    if ntb <= 0 || indnkeyatts < nconst + nkeys + ntb {
        return SCAN_DIR_NONE;
    }
    let n = ntb as usize;
    if indkeys.len() < n
        || indopts.len() < n
        || indcolls.len() < n
        || strats.len() < n
        || tb_attnums.len() < n
        || tb_colls.len() < n
        || tb_nulls_first.len() < n
    {
        return SCAN_DIR_NONE;
    }
    let mut fwd_ok = true;
    let mut bwd_ok = true;
    for i in 0..n {
        let ind_desc = (indopts[i] & PG_INDOPTION_DESC) != 0;
        let ind_nfirst = (indopts[i] & PG_INDOPTION_NULLS_FIRST) != 0;
        let strat = strats[i];
        if indkeys[i] != tb_attnums[i]
            || (tb_colls[i] != 0 && indcolls[i] != tb_colls[i])
            || (strat != BT_LESS && strat != BT_GREATER)
        {
            return SCAN_DIR_NONE;
        }
        let want_desc = strat == BT_GREATER;
        fwd_ok &= ind_desc == want_desc && ind_nfirst == tb_nulls_first[i];
        bwd_ok &= (!ind_desc) == want_desc && (!ind_nfirst) == tb_nulls_first[i];
    }
    if fwd_ok {
        SCAN_DIR_FORWARD
    } else if bwd_ok {
        SCAN_DIR_BACKWARD
    } else {
        SCAN_DIR_NONE
    }
}

/// Checks that `col_attnums[0..nkeys]` is a bijection of `key_attnums[0..nkeys]`
/// (`cols_match_keys`).
pub fn cols_match_keys(key_attnums: &[i16], col_attnums: &[i16]) -> bool {
    let n = key_attnums.len();
    if n != col_attnums.len() || n > STAR_MAX_KEYS {
        return false;
    }
    let mut seen = 0u32;
    for &c in col_attnums {
        if c <= 0 {
            return false;
        }
        let mut found = None;
        for (k, &ka) in key_attnums.iter().enumerate() {
            if ka == c {
                found = Some(k);
                break;
            }
        }
        let Some(k) = found else {
            return false;
        };
        if ((seen >> (k as u32)) & 1) != 0 {
            return false;
        }
        seen |= 1u32 << (k as u32);
    }
    true
}

/// Computes `col_to_key` inverse map and checks range-scan eligibility
/// (`sift_star_lazy_try` + `setup_range_scan`).
pub fn lazy_col_to_key_and_range_ok(
    dir: i32,
    nconst: i32,
    nkeys: i32,
    idx_col: &[i16],
    key_cls: &[u32],
    last_indopt: i16,
    col_to_key_out: &mut [u8],
) -> (bool, usize) {
    let nk = (nkeys.max(0) as usize).min(STAR_MAX_KEYS);
    for k in 0..nk {
        if k < idx_col.len() {
            let pos = (idx_col[k] as i32) - 1 - nconst;
            if pos >= 0 && (pos as usize) < col_to_key_out.len() {
                col_to_key_out[pos as usize] = k as u8;
            }
        }
    }
    if dir != SCAN_DIR_FORWARD || nk < 1 || nk > col_to_key_out.len() {
        return (false, 0);
    }
    let last_k = col_to_key_out[nk - 1] as usize;
    let ok = last_k < key_cls.len()
        && key_cls[last_k] == STAR_SSC_INT
        && (last_indopt & PG_INDOPTION_DESC) == 0;
    (ok, last_k)
}

/// Compact metadata view of `LazySpec` for `lazy_spec_equal`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LazySpecIr {
    pub heap_relid: u32,
    pub index_relid: u32,
    pub dir: i32,
    pub nkeys: i32,
    pub ntb: i32,
    pub nconst: i32,
    pub key_attnum: [i16; STAR_MAX_KEYS],
    pub key_typid: [u32; STAR_MAX_KEYS],
    pub key_coll: [u32; STAR_MAX_KEYS],
    pub key_cls: [u8; STAR_MAX_KEYS],
    pub tb_attnum: [i16; STAR_MAX_KEYS],
    pub tb_op: [u32; STAR_MAX_KEYS],
    pub tb_coll: [u32; STAR_MAX_KEYS],
    pub tb_nulls_first: [bool; STAR_MAX_KEYS],
}

/// Compares two `LazySpecIr` structs (`lazy_spec_equal`).
pub fn lazy_spec_equal(
    a: &LazySpecIr,
    b: &LazySpecIr,
    check_kcls: bool,
    quals_equal: bool,
) -> bool {
    if !quals_equal
        || a.heap_relid != b.heap_relid
        || a.index_relid != b.index_relid
        || a.dir != b.dir
        || a.nkeys != b.nkeys
        || a.ntb != b.ntb
        || a.nconst != b.nconst
    {
        return false;
    }
    let nk = (a.nkeys.max(0) as usize).min(STAR_MAX_KEYS);
    for k in 0..nk {
        if a.key_attnum[k] != b.key_attnum[k]
            || a.key_typid[k] != b.key_typid[k]
            || a.key_coll[k] != b.key_coll[k]
            || (check_kcls && a.key_cls[k] != b.key_cls[k])
        {
            return false;
        }
    }
    let nt = (a.ntb.max(0) as usize).min(STAR_MAX_KEYS);
    for i in 0..nt {
        if a.tb_attnum[i] != b.tb_attnum[i]
            || a.tb_op[i] != b.tb_op[i]
            || a.tb_coll[i] != b.tb_coll[i]
            || a.tb_nulls_first[i] != b.tb_nulls_first[i]
        {
            return false;
        }
    }
    true
}

/// Checks if two payload slots reference the same attribute (`sift_star_lazy_same_pay`).
#[inline]
pub fn lazy_same_pay(a_npay: i32, pa: i32, a_att: i16, b_npay: i32, pb: i32, b_att: i16) -> bool {
    pa >= 0 && pa < a_npay && pb >= 0 && pb < b_npay && a_att == b_att
}

/// Result of merging a lazy lookup's payload columns into an existing `LazyShared`
/// cache (`lazy_shared_bind`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LazySharedMerge {
    pub new_npay: usize,
    pub nadd: usize,
    pub pay_mask: u32,
    pub pay_map: [i8; STAR_MAX_PAY],
    pub add_att: [i16; STAR_MAX_PAY],
    pub add_cls: [u8; STAR_MAX_PAY],
}

/// Attempts to map `lz_att[0..lz_npay]`/`lz_cls[0..lz_npay]` onto an existing
/// shared cache's payload slots, extending up to `STAR_MAX_PAY`.
pub fn lazy_shared_merge_pay(
    c_att: &[i16],
    c_cls: &[u8],
    lz_att: &[i16],
    lz_cls: &[u8],
) -> Option<LazySharedMerge> {
    let c_npay = c_att.len().min(c_cls.len());
    let lz_npay = lz_att.len().min(lz_cls.len());
    if c_npay > STAR_MAX_PAY || lz_npay > STAR_MAX_PAY {
        return None;
    }
    let mut out = LazySharedMerge {
        new_npay: c_npay,
        ..LazySharedMerge::default()
    };
    for p in 0..lz_npay {
        let mut sp = -1i32;
        for q in 0..c_npay {
            if c_att[q] == lz_att[p] && c_cls[q] == lz_cls[p] {
                sp = q as i32;
                break;
            }
        }
        if sp < 0 {
            for q in 0..out.nadd {
                if out.add_att[q] == lz_att[p] && out.add_cls[q] == lz_cls[p] {
                    sp = (c_npay + q) as i32;
                    break;
                }
            }
        }
        if sp < 0 {
            if out.new_npay >= STAR_MAX_PAY {
                return None;
            }
            sp = out.new_npay as i32;
            out.new_npay += 1;
            out.add_att[out.nadd] = lz_att[p];
            out.add_cls[out.nadd] = lz_cls[p];
            out.nadd += 1;
        }
        out.pay_map[p] = sp as i8;
        out.pay_mask |= 1u32 << (sp as u32);
    }
    Some(out)
}

/// Computes initial identity payload mask and clamped budget for a new `LazyShared`.
pub fn lazy_shared_init_meta(npay: usize, budget: u64) -> (u32, u64) {
    let n = npay.min(STAR_MAX_PAY);
    let mask = if n == 0 {
        0
    } else if n >= 32 {
        u32::MAX
    } else {
        (1u32 << (n as u32)) - 1
    };
    (mask, budget.max(LAZY_MIN_SHARED_BUDGET))
}

/// Candidate index selection decision (`lazy_pick_index_and_quals`).
///
/// Returns `(keep_this_ix, stop_searching, clear_ntb, chosen_dir)`:
/// - `keep_this_ix`: replace current selected index with this candidate
/// - `stop_searching`: break out of candidate loop after applying
/// - `clear_ntb`: tiebreak was satisfied by index order (`spec.ntb = 0`)
/// - `chosen_dir`: `ScanDirection` to record on `lz->spec.dir`
#[inline]
pub const fn lazy_pick_fallback_decision(
    have_ix: bool,
    want_tiebreak: bool,
    tb_dir: i32,
) -> (bool, bool, bool, i32) {
    let ordered = want_tiebreak && tb_dir != SCAN_DIR_NONE;
    if !have_ix || ordered {
        let dir = if ordered { tb_dir } else { SCAN_DIR_FORWARD };
        let stop = ordered || !want_tiebreak;
        (true, stop, ordered, dir)
    } else {
        (false, false, false, SCAN_DIR_NONE)
    }
}
