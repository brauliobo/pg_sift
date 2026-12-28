//! Safe-Rust planner engines for `src/agg/scope/keys.c`:
//! distinct counts, key count eligibility, key filters, 6-bit bin-filter masks,
//! and scan-by-key verification.

use crate::scope_plan::ScopeHost;

use crate::scope_plan::AGG_COUNT_DISTINCT;
use crate::scope_plan::BT_EQUAL;
use crate::scope_plan::BT_GREATER;
use crate::scope_plan::BT_LESS;
use crate::scope_plan::BT_LESS_EQUAL;
use crate::scope_plan::COL_KEYS;
use crate::scope_plan::FCLAUSE_DIST_DIM;
use crate::scope_plan::FCLAUSE_DIST_NOTNULL;
use crate::scope_plan::SE_AGG_ACT_STRAT;
use crate::scope_plan::SE_ANDS_IMPLICIT;
use crate::scope_plan::SE_COLL_IS_DET;
use crate::scope_plan::SE_COMMUTATOR;
use crate::scope_plan::SE_CONTAIN_AGG_WIN;
use crate::scope_plan::SE_CONTAIN_SUBPLANS;
use crate::scope_plan::SE_CONTAIN_VAR;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_ELEM_ARRAY_TYPE;
use crate::scope_plan::SE_TYPE_INFO;
use crate::scope_plan::SN_AGGREF;
use crate::scope_plan::SN_BOOLEXPR;
use crate::scope_plan::SN_CASEEXPR;
use crate::scope_plan::SN_CASEWHEN;
use crate::scope_plan::SN_NULLTEST;
use crate::scope_plan::SN_OPEXPR;
use crate::scope_plan::SN_RESTRICTINFO;
use crate::scope_plan::SN_SCALAR_ARRAY_OP;
use crate::scope_plan::SN_TLE;
use crate::scope_plan::ST_BOOLEXPR;
use crate::scope_plan::ST_CASEEXPR;
use crate::scope_plan::ST_CONST;
use crate::scope_plan::ST_NULLTEST;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_SCALAR_ARRAY_OP;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::STRATEGY_NE;
use crate::scope_plan::ScopeHostExt;
use crate::scope_plan::TOPK_MAX_KEYS;

/// Keys extension opcodes (`ext_cb`).
pub(crate) const KY_PLAN_INFO: u32 = 100;
pub(crate) const KY_AGG_KIND: u32 = 101;
pub(crate) const KY_INDEX_COL: u32 = 102;
pub(crate) const KY_SCALAR_DIM: u32 = 103;
pub(crate) const KY_MEASURE_OF: u32 = 104;
pub(crate) const KY_KEY_EQUALITY: u32 = 105;
pub(crate) const KY_KEY_CODES: u32 = 106;
pub(crate) const KY_PAIRS_ATTNO: u32 = 107;
pub(crate) const KY_READS_OTHER: u32 = 108;
pub(crate) const KY_PAIRS_PRED_OK: u32 = 109;
pub(crate) const KY_REFUSE: u32 = 110;
pub(crate) const KY_SET_KEY_EXPR: u32 = 111;
pub(crate) const KY_CONST_DOUBLE: u32 = 112;
pub(crate) const KY_BIN_CUT: u32 = 113;
pub(crate) const KY_SCAN_BY_KEY_CHECK: u32 = 114;

/// Pure 6-bit bin-filter mask computation matching `sift_agg_scope_bin_filter`.
///
/// `cut_idx` is 0 for `bin_cut[m][0]` or 1 for `bin_cut[m][1]`.
pub const fn bin_filter_op_mask(cut_idx: i32, strat_in: i32, swapped: bool) -> Option<i32> {
    if (cut_idx != 0 && cut_idx != 1) || strat_in == 0 {
        return None;
    }
    let st = if swapped && strat_in != BT_EQUAL && strat_in != STRATEGY_NE {
        BT_GREATER + BT_LESS - strat_in
    } else {
        strat_in
    };
    let mask = match st {
        BT_EQUAL => {
            if cut_idx == 0 {
                0x02
            } else {
                0x08
            }
        }
        STRATEGY_NE => {
            if cut_idx == 0 {
                0x1D
            } else {
                0x17
            }
        }
        BT_LESS => {
            if cut_idx == 0 {
                0x01
            } else {
                0x07
            }
        }
        BT_LESS_EQUAL => {
            if cut_idx == 0 {
                0x03
            } else {
                0x0F
            }
        }
        BT_GREATER => {
            if cut_idx == 0 {
                0x1C
            } else {
                0x10
            }
        }
        _ => {
            if cut_idx == 0 {
                0x1E
            } else {
                0x18
            }
        }
    };
    Some(mask)
}

#[derive(Debug)]
pub struct KeyCountOkPureArgs<'a0, 'a1, 'a2, 'a3> {
    pub cols: &'a0 [i32],
    pub agg_kinds: &'a1 [i32],
    pub agg_fclauses: &'a2 [i32],
    pub agg_is_keymap: &'a3 [bool],
    pub has_dim_usage: bool,
    pub map_each: bool,
    pub has_entity_month: bool,
    pub map_agg_mask: u32,
    pub by_key: bool,
    pub keys_bound: bool,
    pub keys_listed: bool,
    pub nparts: i32,
}
/// Pure eligibility check matching `sift_agg_scope_key_count_ok`.
pub fn key_count_ok_pure(
    KeyCountOkPureArgs {
        cols,
        agg_kinds,
        agg_fclauses,
        agg_is_keymap,
        has_dim_usage,
        map_each,
        has_entity_month,
        map_agg_mask,
        by_key,
        keys_bound,
        keys_listed,
        nparts,
    }: KeyCountOkPureArgs<'_, '_, '_, '_>,
) -> bool {
    let counts = cols.contains(&COL_KEYS);
    for (j, &kind) in agg_kinds.iter().enumerate() {
        if kind == AGG_COUNT_DISTINCT {
            let is_km = agg_is_keymap.get(j).copied().unwrap_or(false);
            let fc = agg_fclauses.get(j).copied().unwrap_or(0);
            let map_dist_ok = map_each
                && nparts == 1
                && has_entity_month
                && !is_km
                && j < 32
                && ((map_agg_mask >> j) & 1) != 0
                && fc == FCLAUSE_DIST_NOTNULL;
            if (has_dim_usage && !map_dist_ok) || (nparts > 1 && is_km) {
                return false;
            }
        }
    }
    !counts || (!has_dim_usage && (nparts == 1 || by_key || (keys_bound && !keys_listed)))
}

/// Result of [`run_distinct_count`]: `(slot, fclause, vartype, aggtype)`.
pub(crate) type DistinctCountOut = (i32, i32, u32, u32);

/// Matches `sift_agg_scope_distinct_count` returning `(slot, fclause, vartype, aggtype)`.
pub fn run_distinct_count<H: ScopeHost>(
    h: &H,
    p: u64,
    a: u64,
) -> Result<Option<DistinctCountOut>, H::Error> {
    let af = h.snode(a, SN_AGGREF)?;
    let args = af[0];
    let aggfilter = af[1];
    let aggtype = (af[2] & 0xFFFF_FFFF) as u32;
    let incoll = (af[2] >> 32) as u32;
    if h.slist_len(args)? != 1 {
        return Ok(None);
    }
    let ak = h.ext0(KY_AGG_KIND, a, 0, 1)?;
    if ak[0] == 0 || ak[1] as i32 != AGG_COUNT_DISTINCT {
        return Ok(None);
    }
    let te0 = h.slist_nth(args, 0)?;
    let (_, mut arg) = h.strip_relabel(h.snode(te0, SN_TLE)?[0])?;
    let mut flt = 0u64;
    if aggfilter == 0 && arg != 0 && h.stag(arg)? == ST_CASEEXPR {
        let cf = h.snode(arg, SN_CASEEXPR)?;
        if cf[0] != 0 || h.slist_len(cf[1])? != 1 {
            return Ok(None);
        }
        if cf[2] != 0 && (h.stag(cf[2])? != ST_CONST || h.sconst(cf[2])?[0] == 0) {
            return Ok(None);
        }
        let cw = h.snode(h.slist_nth(cf[1], 0)?, SN_CASEWHEN)?;
        flt = h.strip_relabel(cw[0])?.1;
        arg = h.strip_relabel(cw[1])?.1;
    } else if aggfilter != 0 {
        flt = h.strip_relabel(aggfilter)?.1;
    }
    if arg == 0 || h.stag(arg)? != ST_VAR {
        return Ok(None);
    }
    let col = h.ext0(KY_INDEX_COL, p, arg, 0)?[0] as i32;
    if col <= 0 {
        return Ok(None);
    }
    let arg_ty = h.sexpr_type(arg)?.0;
    let ti = h.sexpr_u64(SE_TYPE_INFO, u64::from(arg_ty), 0)?;
    // bit 0: type_is_collatable
    if (ti & 1) != 0 && incoll != 0 && !h.sexpr_bool(SE_COLL_IS_DET, u64::from(incoll), 0)? {
        return Ok(None);
    }
    let pi = h.ext0(KY_PLAN_INFO, p, 0, 0)?;
    let member_col = pi[0] as i32;
    let flags = pi[1];
    let map_each = (flags & 1) != 0;
    let has_leaf = (flags & 2) != 0;
    let has_dsets = (flags & 4) != 0;
    let (slot, fclause) = if col != member_col {
        if flt != 0 || map_each || has_leaf {
            return Ok(None);
        }
        let s = h.ext0(KY_SCALAR_DIM, p, arg, 0)?[0] as i32;
        if s < 0 {
            return Ok(None);
        }
        (s, FCLAUSE_DIST_DIM)
    } else if !has_dsets {
        return Ok(None);
    } else if flt != 0 {
        if h.stag(flt)? != ST_NULLTEST {
            return Ok(None);
        }
        let nt = h.snode(flt, SN_NULLTEST)?;
        // IS_NOT_NULL == 1, !argisrow
        if nt[1] != 1 || nt[2] != 0 {
            return Ok(None);
        }
        let (_, nt_arg) = h.strip_relabel(nt[0])?;
        let s = h.ext0(KY_MEASURE_OF, p, nt_arg, 0)?[0] as i32;
        if s < 0 {
            return Ok(None);
        }
        (s, FCLAUSE_DIST_NOTNULL)
    } else {
        (0, 0)
    };
    let vtype = h.svar_type(arg)?[0] as u32;
    Ok(Some((slot, fclause, vtype, aggtype)))
}

fn runtime_stable<H: ScopeHost>(h: &H, r: u64) -> Result<bool, H::Error> {
    Ok(!h.sexpr_bool(SE_CONTAIN_VAR, r, 0)?
        && !h.sexpr_bool(SE_CONTAIN_VOLATILE, r, 0)?
        && !h.sexpr_bool(SE_CONTAIN_SUBPLANS, r, 0)?
        && !h.sexpr_bool(SE_CONTAIN_AGG_WIN, r, 0)?)
}

fn key_args<H: ScopeHost>(
    h: &H,
    p: u64,
    key_type: u32,
    leg_key: i16,
    args: u64,
    mut opno: u32,
    inputcollid: u32,
    inner: bool,
    array: bool,
) -> Result<Option<u64>, H::Error> {
    if h.slist_len(args)? != 2 {
        return Ok(None);
    }
    let (mut ltag, mut l) = h.strip_relabel(h.slist_nth(args, 0)?)?;
    let (mut rtag, mut r) = h.strip_relabel(h.slist_nth(args, 1)?)?;
    if !array && ltag != ST_VAR && rtag == ST_VAR {
        core::mem::swap(&mut l, &mut r);
        core::mem::swap(&mut ltag, &mut rtag);
        opno = h.sexpr_u64(SE_COMMUTATOR, u64::from(opno), 0)? as u32;
    }
    if opno == 0
        || h.ext(
            KY_KEY_EQUALITY,
            u64::from(key_type),
            u64::from(opno),
            inputcollid as i32,
            &[],
            &[],
            &mut [],
        )?[0]
            == 0
    {
        return Ok(None);
    }
    let lhs_ok = if inner {
        ltag == ST_VAR && h.svar(l)?[1] as i16 == leg_key
    } else {
        ltag == ST_VAR && h.ext0(KY_PAIRS_ATTNO, p, l, 0)?[0] as i16 == leg_key
    };
    if !lhs_ok {
        return Ok(None);
    }
    if (rtag == ST_CONST && h.sconst(r)?[0] != 0) || !runtime_stable(h, r)? {
        return Ok(None);
    }
    let rtype = h.sexpr_type(r)?.0;
    let cmp_type = if array {
        h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(rtype), 0)? as u32
    } else {
        rtype
    };
    if h.ext(
        KY_KEY_CODES,
        p,
        u64::from(key_type),
        cmp_type as i32,
        &[],
        &[],
        &mut [],
    )?[0]
        == 0
    {
        return Ok(None);
    }
    Ok(Some(r))
}

fn key_clause<H: ScopeHost>(
    h: &H,
    p: u64,
    key_type: u32,
    leg_key: i16,
    clause: u64,
    inner: bool,
) -> Result<Option<u64>, H::Error> {
    let tag = h.stag(clause)?;
    if tag == ST_OPEXPR {
        let op = h.snode(clause, SN_OPEXPR)?;
        let incoll = (op[3] >> 32) as u32;
        return key_args(
            h,
            p,
            key_type,
            leg_key,
            op[0],
            op[1] as u32,
            incoll,
            inner,
            false,
        );
    }
    if tag == ST_SCALAR_ARRAY_OP {
        let sa = h.snode(clause, SN_SCALAR_ARRAY_OP)?;
        if sa[2] != 0 {
            return key_args(
                h,
                p,
                key_type,
                leg_key,
                sa[0],
                sa[1] as u32,
                sa[3] as u32,
                inner,
                true,
            );
        }
    }
    Ok(None)
}

/// Matches `sift_agg_scope_key_filter` in `src/agg/scope/keys.c`.
pub fn run_key_filter<H: ScopeHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let kf = h.ext0(KY_PLAN_INFO, p, 0, 1)?;
    let (outer, pairs_query, pairs_joininfo, packed) = (kf[0], kf[1], kf[2], kf[3]);
    let key_type = (packed & 0xFFFF_FFFF) as u32;
    let leg_key = ((packed >> 32) & 0xFFFF) as i16;
    let by_key = (packed & (1u64 << 48)) != 0;
    let is_outer = (packed & (1u64 << 49)) != 0;
    let is_route = (packed & (1u64 << 50)) != 0;

    let inner = if pairs_query != 0 {
        let jt = h.squery(pairs_query, 0)?[2];
        let q = h.snode(jt, 13)?[1];
        if q == 0 {
            0
        } else if h.stag(q)? == crate::scope_plan::ST_LIST {
            q
        } else {
            h.sexpr_u64(SE_ANDS_IMPLICIT, q, 0)?
        }
    } else {
        0
    };

    let mut rest_outer = 0u64;
    let mut rest_inner = 0u64;
    let mut rhs = 0u64;
    let mut nkeys = 0i32;
    let mut other = false;

    let no = h.slist_len(outer)?;
    for i in 0..no {
        let clause = h.snode(h.slist_nth(outer, i)?, SN_RESTRICTINFO)?[0];
        if let Some(r) = key_clause(h, p, key_type, leg_key, clause, false)? {
            rhs = r;
            nkeys += 1;
        } else {
            rest_outer = h.slist_append(rest_outer, clause)?;
            if h.ext0(KY_READS_OTHER, p, clause, 0)?[0] != 0 {
                other = true;
            }
        }
    }
    let ni = h.slist_len(inner)?;
    for i in 0..ni {
        let q = h.slist_nth(inner, i)?;
        if let Some(r) = key_clause(h, p, key_type, leg_key, q, true)? {
            rhs = r;
            nkeys += 1;
        } else {
            rest_inner = h.slist_append(rest_inner, q)?;
            if h.ext0(KY_READS_OTHER, p, q, 1)?[0] != 0 {
                other = true;
            }
        }
    }
    if rhs == 0 && !by_key && !other {
        let _ = h.ext0(KY_REFUSE, p, 0, 1)?;
    }
    if nkeys > 1 {
        let _ = h.ext0(KY_REFUSE, p, 0, 2)?;
        return Ok(false);
    }
    if pairs_joininfo != 0 && !is_outer && !is_route {
        let c0 = h.snode(h.slist_nth(pairs_joininfo, 0)?, SN_RESTRICTINFO)?[0];
        let _ = h.ext0(KY_REFUSE, p, c0, 3)?;
        return Ok(false);
    }
    if pairs_query != 0 && rest_outer != 0 {
        let _ = h.ext0(KY_REFUSE, p, 0, 4)?;
        return Ok(false);
    }
    let pred_ok = if pairs_query != 0 {
        h.ext0(KY_PAIRS_PRED_OK, p, rest_inner, 1)?[0] != 0
    } else {
        h.ext0(KY_PAIRS_PRED_OK, p, rest_outer, 0)?[0] != 0
    };
    if !pred_ok {
        return Ok(false);
    }
    if rhs == 0 {
        return Ok(true);
    }
    let rtype = h.sexpr_type(rhs)?.0;
    let is_arr = h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(rtype), 1)? != 0;
    let _ = h.ext0(KY_SET_KEY_EXPR, p, rhs, i32::from(is_arr))?;
    Ok(true)
}

/// Matches `sift_agg_scope_bin_filter` in `src/agg/scope/keys.c`.
pub fn run_bin_filter<H: ScopeHost>(h: &H, p: u64, n: u64) -> Result<Option<(i32, i32)>, H::Error> {
    let tag = h.stag(n)?;
    if tag == ST_NULLTEST {
        let nt = h.snode(n, SN_NULLTEST)?;
        if nt[2] != 0 {
            return Ok(None);
        }
        let m = h.ext0(KY_MEASURE_OF, p, nt[0], 0)?[0] as i32;
        if m < 0 || h.ext0(KY_BIN_CUT, p, 0, m)?[0] == 0 {
            return Ok(None);
        }
        // IS_NULL == 0 -> 32, IS_NOT_NULL == 1 -> 31
        return Ok(Some((m, if nt[1] == 0 { 32 } else { 31 })));
    }
    if tag == ST_OPEXPR {
        let op = h.snode(n, SN_OPEXPR)?;
        let args = op[0];
        if h.slist_len(args)? != 2 {
            return Ok(None);
        }
        let mut l = h.slist_nth(args, 0)?;
        let mut r = h.slist_nth(args, 1)?;
        let mut swapped = false;
        if h.stag(l)? == ST_CONST {
            core::mem::swap(&mut l, &mut r);
            swapped = true;
        }
        if h.stag(r)? != ST_CONST {
            return Ok(None);
        }
        let cd = h.ext0(KY_CONST_DOUBLE, r, 0, 0)?;
        if cd[0] == 0 {
            return Ok(None);
        }
        let v = f64::from_bits(cd[1]);
        let m = h.ext0(KY_MEASURE_OF, p, l, 0)?[0] as i32;
        if m < 0 {
            return Ok(None);
        }
        let bc = h.ext0(KY_BIN_CUT, p, 0, m)?;
        if bc[0] == 0 {
            return Ok(None);
        }
        let c0 = f64::from_bits(bc[1]);
        let c1 = f64::from_bits(bc[2]);
        let ci = if v == c0 {
            0
        } else if v == c1 {
            1
        } else {
            -1
        };
        let ltype = h.sexpr_type(l)?.0;
        let st = h.sexpr_u64(SE_AGG_ACT_STRAT, op[1], u64::from(ltype))? as i32;
        let Some(mask) = bin_filter_op_mask(ci, st, swapped) else {
            return Ok(None);
        };
        return Ok(Some((m, mask)));
    }
    if tag == ST_BOOLEXPR {
        let be = h.snode(n, SN_BOOLEXPR)?;
        let boolop = be[1] as i32;
        // AND_EXPR == 0, OR_EXPR == 1
        if boolop != 0 && boolop != 1 {
            return Ok(None);
        }
        let mut acc = if boolop == 0 { 63 } else { 0 };
        let mut m0 = -1i32;
        let narg = h.slist_len(be[0])?;
        for i in 0..narg {
            let Some((m, bm)) = run_bin_filter(h, p, h.slist_nth(be[0], i)?)? else {
                return Ok(None);
            };
            if m0 >= 0 && m != m0 {
                return Ok(None);
            }
            m0 = m;
            acc = if boolop == 0 { acc & bm } else { acc | bm };
        }
        if m0 < 0 {
            return Ok(None);
        }
        return Ok(Some((m0, acc)));
    }
    Ok(None)
}

/// Matches `sift_agg_scope_scan_by_key_ok` eligibility checks.
pub fn run_scan_by_key_ok<H: ScopeHost>(
    h: &H,
    p: u64,
    out_rel: u64,
    extra: u64,
) -> Result<(bool, bool, u64), H::Error> {
    let info = h.ext0(KY_SCAN_BY_KEY_CHECK, p, out_rel, 0)?;
    let kv = info[0];
    if kv == 0 {
        return Ok((true, false, 0));
    }
    let flags = info[1];
    let key_expr = info[2];
    let key_type = info[3] as u32;
    let key_array = (flags & 1) != 0;
    let const_keys = ((flags >> 8) & 0xFFFF_FFFF) as i32;
    let kv_type = h.svar_type(kv)?[0] as u32;
    let ti = h.sexpr_u64(SE_TYPE_INFO, u64::from(kv_type), 0)?;
    let typbyval = (ti & 2) != 0;
    let key_arr_type = h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(key_type), 2)? as u32;
    if !key_array
        || kv_type != key_type
        || !typbyval
        || h.sexpr_type(key_expr)?.0 != key_arr_type
        || (h.stag(key_expr)? == ST_CONST && const_keys > TOPK_MAX_KEYS)
    {
        return Ok((false, false, 0));
    }
    if h.ext(
        KY_SCAN_BY_KEY_CHECK,
        p,
        out_rel,
        1,
        &[kv, extra],
        &[],
        &mut [],
    )?[0]
        == 0
    {
        return Ok((false, false, 0));
    }
    Ok((true, true, kv))
}
