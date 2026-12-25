//! Replaces `src/host_pg/plan_bridge_card.c` (sections 1-6):
//! relation clause -> `SiftCardQuery` lowering, cardinality replacement,
//! granule pruning, undecided column decoding, and `sift_agg_rel_paths`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};

use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_cost::{card_real_pred_bound, card_rel_should_apply, card_shape_prune_factor};
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{SiftCardEst, SiftCardPred, SiftCardQuery, SiftCardStatsView};

use super::core_bridge::{card_estimate_rs, card_sample_kept_rs};
use super::cost::{card_leaf_rs, card_leaf_value_rs};
use super::price::ordering_op_rs;
use super::range::range_join_rows_rs;
use super::{
    PB_CALL_CARD_GROUPS, PB_CALL_CARD_QUERY, PB_CALL_CARD_REL, PB_CALL_CONST_ARRAY_LEN,
    PB_CALL_REL_PATHS, PBO_CAT_OID, PBO_CAT_STR, PBO_DATUM_OP, PBO_EXPR_EXTRACT, PBO_PRED,
    PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_STATS, PBQ_CONST_INFO, PBQ_GUC_FLAGS, PBQ_INDEX_INFO,
    PBQ_MISC_NODE_INFO, PBQ_NODE_SET_PTR, PBQ_OP_FUNC_INFO, PBQ_PLANNER_INFO, PBQ_PLANNER_RT,
    PBQ_QUERY_INFO, PBQ_REL_INFO, PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs,
    TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
    bms_membership, list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid, pg_cat_str, pg_lappend,
    pg_list_free, pg_palloc, pg_pfree, pg_pred,
};

const PG_CATALOG_NAMESPACE: u32 = 11;
const SIFT_AGG_CARD_TRUST: f64 = 0.5;
const SIFT_CSTAT_HAS_RANGE: u16 = 1 << 0;
const SIFT_CSTAT_HAS_MSTATS: u16 = 1 << 9;
const SCP_IS_NULL: c_int = 0;
const SCP_IS_NOT_NULL: c_int = 1;
const SCP_KEY_EXISTS: c_int = 2;
const SCP_KEY_ABSENT: c_int = 3;
const SCP_EQ: c_int = 4;
const SCP_IN: c_int = 5;
const SCP_RANGE: c_int = 6;
const PARAM_EXTERN: u64 = 0;
const IS_NULL: u64 = 0;
const AND_EXPR: u64 = 0;
const OR_EXPR: u64 = 1;
const BMS_SINGLETON: u64 = 1;
const RELOPT_BASEREL: u64 = 0;
const F_INT8_INT4: u64 = 481;
const F_INT8_INT2: u64 = 754;
const F_INT4_INT2: u64 = 313;
const F_NUMERIC_INT2: u64 = 1782;
const F_NUMERIC_INT4: u64 = 1740;
const F_NUMERIC_INT8: u64 = 1781;
const F_FLOAT8_INT2: u64 = 235;
const F_FLOAT8_INT4: u64 = 316;
const F_FLOAT8_INT8: u64 = 482;
const F_JSONB_EXISTS: u64 = 4047;

fn zero_pred() -> SiftCardPred {
    SiftCardPred {
        kind: 0,
        col: 0,
        has_lo: false,
        has_hi: false,
        unknown_len: false,
        is_hash: false,
        lo: 0,
        hi: 0,
        vals: ptr::null(),
        nvals: 0,
        dict_absent: false,
        dict_lo: 0,
        dict_hi: 0,
        dict_n: 0,
    }
}

pub(crate) struct CardQueryBuf {
    pub preds: [SiftCardPred; CARD_MAX_PREDS],
    pub npreds: usize,
    pub vals: Vec<u64>,
    pub val_offsets: [[usize; 2]; CARD_MAX_PREDS],
    pub rest: *mut c_void,
    pub eq: [*const c_void; CARD_MAX_PREDS],
}

impl CardQueryBuf {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            preds: [zero_pred(); CARD_MAX_PREDS],
            npreds: 0,
            vals: Vec::with_capacity(cap.max(1)),
            val_offsets: [[0, 0]; CARD_MAX_PREDS],
            rest: ptr::null_mut(),
            eq: [ptr::null(); CARD_MAX_PREDS],
        }
    }

    pub(crate) fn as_query(&mut self) -> SiftCardQuery {
        let base = self.vals.as_ptr();
        for i in 0..self.npreds {
            let [off, n] = self.val_offsets[i];
            if n > 0 {
                // SAFETY: `off + n <= self.vals.len()`.
                self.preds[i].vals = unsafe { base.add(off) };
                self.preds[i].nvals = n as u32;
            }
        }
        SiftCardQuery {
            preds: self.preds.as_ptr(),
            npreds: self.npreds as u32,
            has_window: false,
            win_lo: 0,
            win_hi: 0,
            lead_col: -1,
            payload_cols: ptr::null(),
            npayload: 0,
            has_uncovered: !self.rest.is_null(),
        }
    }

    fn add_pred(&mut self, kind: c_int, leaf: i32) -> Option<usize> {
        if self.npreds >= CARD_MAX_PREDS {
            return None;
        }
        let idx = self.npreds;
        self.npreds += 1;
        let mut p = zero_pred();
        p.kind = kind;
        p.col = leaf as u16;
        self.preds[idx] = p;
        self.val_offsets[idx] = [0, 0];
        Some(idx)
    }

    fn add_range(&mut self, leaf: i32, is_lo: bool, bound: i64) {
        let idx = (0..self.npreds)
            .find(|&i| self.preds[i].kind == SCP_RANGE && self.preds[i].col == leaf as u16)
            .or_else(|| self.add_pred(SCP_RANGE, leaf));
        let Some(i) = idx else {
            return;
        };
        let p = &mut self.preds[i];
        if is_lo {
            p.lo = if p.has_lo { p.lo.max(bound) } else { bound };
            p.has_lo = true;
        } else {
            p.hi = if p.has_hi { p.hi.min(bound) } else { bound };
            p.has_hi = true;
        }
    }

    fn compare_pred_code(&mut self, mut op_code: u8, leaf: i32, c: i64, flipped: bool) -> bool {
        if flipped {
            op_code = match op_code {
                1 => 3,
                2 => 4,
                3 => 1,
                4 => 2,
                x => x,
            };
        }
        if op_code == 0 {
            let Some(i) = self.add_pred(SCP_EQ, leaf) else {
                return false;
            };
            let off = self.vals.len();
            self.vals.push(c as u64);
            self.val_offsets[i] = [off, 1];
            return true;
        }
        match op_code {
            1 if c > i64::MIN => self.add_range(leaf, false, c - 1),
            2 => self.add_range(leaf, false, c),
            3 if c < i64::MAX => self.add_range(leaf, true, c + 1),
            4 => self.add_range(leaf, true, c),
            _ => return false,
        }
        true
    }
}

fn leaf_units(typid: u32) -> i32 {
    match typid {
        DATEOID => 1,
        TIMESTAMPOID => 2,
        TIMESTAMPTZOID => 3,
        _ => 0,
    }
}

pub(crate) fn strip_relabel(e: *const c_void) -> Result<*mut c_void, SiftError> {
    let a = super::pb_op1(PBO_SIFT_PLAN_CALL, 5, e.cast_mut())?;
    Ok(a.p[0])
}

pub(crate) fn int_order_kept(e: *const c_void) -> Result<*const c_void, SiftError> {
    if !e.is_null() && node_tag(e) == TAG_FUNCEXPR {
        let fi = super::pb_q1(PBQ_OP_FUNC_INFO, e.cast_mut());
        if list_len(fi.p[0]) == 1 && super::is_widening_int_cast(fi.u[1], false) {
            return Ok(strip_relabel(list_nth(fi.p[0], 0))?);
        }
    }
    Ok(strip_relabel(e)?)
}

pub(crate) fn leaf_of(ix: *const c_void, relid: u32, e: *const c_void) -> Result<i32, SiftError> {
    if e.is_null() || node_tag(e) != TAG_VAR {
        return Ok(-1);
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, e.cast_mut());
    if vi.u[0] as u32 != relid || vi.u[2] != 0 {
        return Ok(-1);
    }
    let vartype = vi.u[1] as u32;
    let varattno = vi.i[0] as i16;
    if vartype == NUMERICOID {
        return Ok(-1);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 26; // sift_agg_class(vartype) + agg_index_col(ix, varattno)
    ca.u[1] = vartype as u64;
    ca.p[0] = ix.cast_mut();
    ca.i[0] = varattno as i64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    let cls = ca.u[0] as u32;
    let icol = ca.i[0] as i32;
    if (cls == SAGG_C_I32 || cls == SAGG_C_I64) && icol >= 0 {
        card_leaf_rs(ix, icol)
    } else {
        Ok(-1)
    }
}

fn op_name_to_code(name: &str) -> u8 {
    match name {
        "=" => 0,
        "<" => 1,
        "<=" => 2,
        ">" => 3,
        ">=" => 4,
        _ => 255,
    }
}

fn real_pred(
    o: &mut CardQueryBuf,
    op_code: u8,
    leaf: i32,
    k: *const c_void,
    flipped: bool,
) -> Result<bool, SiftError> {
    let ci = super::pb_q1(PBQ_CONST_INFO, k.cast_mut());
    let c = match ci.u[0] as u32 {
        FLOAT8OID | FLOAT4OID => ci.d[0],
        NUMERICOID => {
            let da = super::pb_op1(PBO_DATUM_OP, 1, k.cast_mut())?;
            da.d[0]
        }
        _ => return Ok(false),
    };
    let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, flipped) else {
        return Ok(false);
    };
    Ok(o.compare_pred_code(adj_op, leaf, bound, keep_flip))
}

fn op_pred(
    o: &mut CardQueryBuf,
    op: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, op.cast_mut());
    if list_len(oi.p[0]) != 2 {
        return Ok(false);
    }
    let opcode = pg_cat_oid(0, oi.u[0], 0, 0, 0)?;
    let ns = pg_cat_oid(10, opcode, 0, 0, 0)? as u32;
    if ns != PG_CATALOG_NAMESPACE {
        return Ok(false);
    }
    let name_p = pg_cat_str(0, oi.u[0], 0, ptr::null())?; // get_opname
    if name_p.is_null() {
        return Ok(false);
    }
    // SAFETY: `get_opname` returns NUL-terminated string.
    let op_code = op_name_to_code(unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or(""));
    if op_code == 255 {
        return Ok(false);
    }
    let mut l: *const c_void = list_nth(oi.p[0], 0);
    let mut r: *const c_void = list_nth(oi.p[0], 1);
    let flipped = node_tag(l) == TAG_CONST;
    if flipped {
        core::mem::swap(&mut l, &mut r);
    }
    l = int_order_kept(l)?;
    if node_tag(r) != TAG_CONST {
        return Ok(false);
    }
    let rci = super::pb_q1(PBQ_CONST_INFO, r.cast_mut());
    if rci.u[1] != 0 {
        return Ok(false);
    }
    let rtype = rci.u[0] as u32;
    let leaf = leaf_of(ix, relid, l)?;
    if leaf >= 0 {
        let lvi = super::pb_q1(PBQ_VAR_INFO, l.cast_mut());
        if let Some(c) = card_leaf_value_rs(rtype, rci.i[0]) {
            return Ok(leaf_units(rtype) == leaf_units(lvi.u[1] as u32)
                && o.compare_pred_code(op_code, leaf, c, flipped));
        }
        return real_pred(o, op_code, leaf, r, flipped);
    }
    if op_code == 0 && node_tag(l) == TAG_VAR && (rtype == TEXTOID || rtype == VARCHAROID) {
        let lvi = super::pb_q1(PBQ_VAR_INFO, l.cast_mut());
        let ltype = lvi.u[1] as u32;
        if lvi.u[0] as u32 == relid && lvi.u[2] == 0 && (ltype == TEXTOID || ltype == VARCHAROID) {
            let mut ca = SiftPbLeafArgs::default();
            ca.u[0] = 27; // text mstats eq hash check
            ca.p[0] = ix.cast_mut();
            ca.p[1] = r.cast_mut();
            ca.i[0] = lvi.i[0];
            pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
            if ca.u[0] != 0 {
                let tleaf = ca.i[0] as i32;
                let hash = ca.u[1];
                if let Some(idx) = o.add_pred(SCP_EQ, tleaf) {
                    let off = o.vals.len();
                    o.vals.push(hash);
                    o.val_offsets[idx] = [off, 1];
                    o.preds[idx].is_hash = true;
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn is_param_list(e: *const c_void) -> Result<bool, SiftError> {
    if node_tag(e) != TAG_SAOP {
        return Ok(false);
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, e.cast_mut());
    if node_tag(list_nth(oi.p[0], 1)) != TAG_PARAM {
        return Ok(false);
    }
    let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 28, list_nth(oi.p[0], 0))?;
    Ok(ca.u[0] == 0)
}

fn in_pred(
    o: &mut CardQueryBuf,
    sa: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, sa.cast_mut());
    if oi.u[3] == 0 || list_len(oi.p[0]) != 2 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, list_nth(oi.p[0], 0))?;
    if leaf < 0 {
        return Ok(false);
    }
    let name_p = pg_cat_str(0, oi.u[0], 0, ptr::null())?;
    if name_p.is_null() {
        return Ok(false);
    }
    // SAFETY: `get_opname` returns NUL-terminated string.
    if unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("") != "=" {
        return Ok(false);
    }
    let arr = list_nth(oi.p[0], 1);
    if node_tag(arr) == TAG_PARAM {
        let mut mi = SiftPbLeafArgs::default();
        mi.p[0] = arr;
        mi.u[0] = 10; // Param.paramkind
        if pb_q(PBQ_MISC_NODE_INFO, &mut mi) == PARAM_EXTERN {
            if let Some(idx) = o.add_pred(SCP_IN, leaf) {
                o.preds[idx].unknown_len = true;
                return Ok(true);
            }
            return Ok(false);
        }
    }
    if node_tag(arr) == TAG_CONST {
        let ci = super::pb_q1(PBQ_CONST_INFO, arr);
        if ci.u[1] == 0 {
            let da = super::pb_op1(PBO_DATUM_OP, 2, arr)?;
            if da.u[0] != 0 {
                let n = da.u[1] as usize;
                let buf = da.p[0].cast::<u64>();
                let res = if let Some(idx) = o.add_pred(SCP_IN, leaf) {
                    let first = o.vals.len();
                    if n > 0 && !buf.is_null() {
                        // SAFETY: `buf` holds `n` readable `u64` values.
                        o.vals
                            .extend_from_slice(unsafe { slice::from_raw_parts(buf, n) });
                    }
                    o.val_offsets[idx] = [first, n];
                    true
                } else {
                    false
                };
                pg_pfree(buf.cast())?;
                return Ok(res);
            }
        }
    }
    Ok(false)
}

fn null_pred(
    o: &mut CardQueryBuf,
    nt: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, nt.cast_mut(), 11);
    if mi.u[0] != 0 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, mi.p[0])?;
    if leaf < 0 {
        return Ok(false);
    }
    let kind = if mi.u[1] == IS_NULL {
        SCP_IS_NULL
    } else {
        SCP_IS_NOT_NULL
    };
    Ok(o.add_pred(kind, leaf).is_some())
}

fn key_pred(
    o: &mut CardQueryBuf,
    e: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let mut ka = SiftPbLeafArgs::default();
    ka.u[0] = 29; // jsonb key_pred check -> (matched, absent, leaf)
    ka.p[0] = e.cast_mut();
    ka.p[1] = ix.cast_mut();
    ka.u[1] = relid as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ka)?;
    if ka.u[0] == 0 {
        return Ok(false);
    }
    let absent = ka.u[1] != 0;
    let leaf = ka.i[0] as i32;
    Ok(leaf >= 0
        && o.add_pred(
            if absent {
                SCP_KEY_ABSENT
            } else {
                SCP_KEY_EXISTS
            },
            leaf,
        )
        .is_some())
}

pub(crate) fn const_array_len_rs(e: *const c_void) -> Result<u32, SiftError> {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return Ok(0);
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, e.cast_mut());
    if ci.u[1] != 0 {
        return Ok(0);
    }
    let da = super::pb_op1(PBO_DATUM_OP, 3, e.cast_mut())?;
    Ok(da.u[0] as u32)
}

pub(crate) fn card_expr_pred(
    out: &mut CardQueryBuf,
    e: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let ep = super::pb_op1(PBO_SIFT_PLAN_CALL, 28, e.cast_mut())?;
    if ep.u[0] != 0 && !is_param_list(e)? {
        return Ok(false);
    }
    let taken = match node_tag(e) {
        TAG_OPEXPR => {
            let t = op_pred(out, e, relid, ix)?;
            if t && out.npreds > 0 && out.preds[out.npreds - 1].kind == SCP_EQ {
                out.eq[out.npreds - 1] = e;
            }
            t
        }
        TAG_SAOP => in_pred(out, e, relid, ix)?,
        TAG_NULLTEST => null_pred(out, e, relid, ix)?,
        _ => false,
    };
    Ok(taken || key_pred(out, e, relid, ix)?)
}

pub(crate) fn build_card_query(
    clauses: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<CardQueryBuf, SiftError> {
    let n = list_len(clauses);
    let mut out = CardQueryBuf::new(n.max(1) as usize);
    for i in 0..n {
        let ri = list_nth(clauses, i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        if !card_expr_pred(&mut out, rii.p[0], relid, ix)? {
            out.rest = pg_lappend(out.rest, ri)?;
        }
    }
    Ok(out)
}

pub(crate) fn fill_c_card_query(buf: &CardQueryBuf, out_c: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 30; // copy CardQueryBuf into C SiftAggCardQuery *out_c
    a.p[0] = out_c;
    a.p[1] = buf.preds.as_ptr().cast_mut().cast();
    a.p[2] = buf.vals.as_ptr().cast_mut().cast();
    a.p[3] = buf.rest;
    a.p[4] = buf.eq.as_ptr().cast_mut().cast();
    a.p[5] = buf.val_offsets.as_ptr().cast_mut().cast();
    a.u[1] = buf.npreds as u64;
    a.u[2] = buf.vals.len() as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut a)
}

pub(crate) fn may_leak(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let qi = super::pb_q1(PBQ_QUERY_INFO, pi.p[0]);
    if (qi.u[1] & (1 << 5)) != 0 {
        return Ok(true);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
    let ca = super::pb_op2(PBO_SIFT_PLAN_CALL, 31, root, rta.p[0])?;
    Ok(ca.u[0] != 0)
}
