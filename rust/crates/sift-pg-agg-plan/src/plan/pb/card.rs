//! Replaces `src/host_pg/plan_bridge_card.c` (sections 1-6):
//! relation clause -> `SiftCardQuery` lowering, cardinality replacement,
//! granule pruning, undecided column decoding, and `sift_agg_rel_paths`.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{is_widening_int_cast, pb_op1, pb_op2};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

use sift_cost::card_real_pred_bound;
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;

use crate::plan::cost::model::{SiftCardPred, SiftCardQuery};

use super::cost::{card_leaf_rs, card_leaf_value_rs};
use super::{
    PB_TAG_SAOP as TAG_SAOP, SiftPbLeafArgs, list_len, list_nth, node_tag, pg_cat_oid, pg_cat_str,
    pg_lappend, pg_pfree,
};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR};

use crate::plan::consts::{
    IS_NULL, PARAM_EXTERN_WORD as PARAM_EXTERN, PG_CATALOG_NAMESPACE, SCP_EQ, SCP_IN, SCP_RANGE,
};
const SCP_IS_NULL: c_int = 0;
const SCP_IS_NOT_NULL: c_int = 1;
const SCP_KEY_EXISTS: c_int = 2;
const SCP_KEY_ABSENT: c_int = 3;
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

#[derive(Debug)]
pub struct CardQueryBuf {
    pub preds: [SiftCardPred; CARD_MAX_PREDS],
    pub npreds: usize,
    pub vals: Vec<u64>,
    pub val_offsets: [[usize; 2]; CARD_MAX_PREDS],
    pub rest: *mut c_void,
    pub eq: [*const c_void; CARD_MAX_PREDS],
}

impl CardQueryBuf {
    pub fn new(cap: usize) -> Self {
        Self {
            preds: [zero_pred(); CARD_MAX_PREDS],
            npreds: 0,
            vals: Vec::with_capacity(cap.max(1)),
            val_offsets: [[0, 0]; CARD_MAX_PREDS],
            rest: ptr::null_mut(),
            eq: [ptr::null(); CARD_MAX_PREDS],
        }
    }

    pub fn as_query(&mut self) -> SiftCardQuery {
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

    fn compare_pred_code(&mut self, mut op_code: u8, leaf: i32, c: i64, swapped: bool) -> bool {
        if swapped {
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

pub fn strip_relabel(e: *const c_void) -> Result<*mut c_void, SiftError> {
    let a = pb_op1(backend::sift_range::op_sift_call, 5, e.cast_mut())?;
    Ok(a.p[0])
}

pub fn int_order_kept(e: *const c_void) -> Result<*const c_void, SiftError> {
    if !e.is_null() && node_tag(e) == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(e.cast_mut());
        if list_len(fi.args) == 1 && is_widening_int_cast(fi.function, false) {
            return Ok(strip_relabel(list_nth(fi.args, 0))?);
        }
    }
    Ok(strip_relabel(e)?)
}

pub fn leaf_of(ix: *const c_void, relid: u32, e: *const c_void) -> Result<i32, SiftError> {
    if e.is_null() || node_tag(e) != TAG_VAR {
        return Ok(-1);
    }
    let vi = query::var_info(e.cast_mut());
    if vi.varno as u32 != relid || vi.levelsup != 0 {
        return Ok(-1);
    }
    let vartype = vi.typid as u32;
    let varattno = vi.attno as i16;
    if vartype == NUMERICOID {
        return Ok(-1);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 26; // sift_agg_class(vartype) + agg_index_col(ix, varattno)
    ca.u[1] = vartype as u64;
    ca.p[0] = ix.cast_mut();
    ca.i[0] = varattno as i64;
    backend::sift_range::op_sift_call(&mut ca)?;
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
    swapped: bool,
) -> Result<bool, SiftError> {
    let ci = query::const_info(k.cast_mut());
    let c = match ci.typid as u32 {
        FLOAT8OID | FLOAT4OID => ci.float,
        NUMERICOID => {
            let da = pb_op1(backend::core_ops::tail::datum_op, 1, k.cast_mut())?;
            da.d[0]
        }
        _ => return Ok(false),
    };
    let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, swapped) else {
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
    let oi = query::tail::op_func_info(op.cast_mut());
    if list_len(oi.args) != 2 {
        return Ok(false);
    }
    let opcode = pg_cat_oid(0, oi.op_or_result_type, 0, 0, 0)?;
    let ns = pg_cat_oid(10, opcode, 0, 0, 0)? as u32;
    if ns != PG_CATALOG_NAMESPACE {
        return Ok(false);
    }
    let name_p = pg_cat_str(0, oi.op_or_result_type, 0, ptr::null())?; // get_opname
    if name_p.is_null() {
        return Ok(false);
    }
    // SAFETY: `get_opname` returns NUL-terminated string.
    let op_code = op_name_to_code(unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or(""));
    if op_code == 255 {
        return Ok(false);
    }
    let mut l: *const c_void = list_nth(oi.args, 0);
    let mut r: *const c_void = list_nth(oi.args, 1);
    let swapped = node_tag(l) == TAG_CONST;
    if swapped {
        core::mem::swap(&mut l, &mut r);
    }
    l = int_order_kept(l)?;
    if node_tag(r) != TAG_CONST {
        return Ok(false);
    }
    let rci = query::const_info(r.cast_mut());
    if rci.is_null != 0 {
        return Ok(false);
    }
    let rtype = rci.typid as u32;
    let leaf = leaf_of(ix, relid, l)?;
    if leaf >= 0 {
        let lvi = query::var_info(l.cast_mut());
        if let Some(c) = card_leaf_value_rs(rtype, rci.integer) {
            return Ok(leaf_units(rtype) == leaf_units(lvi.typid as u32)
                && o.compare_pred_code(op_code, leaf, c, swapped));
        }
        return real_pred(o, op_code, leaf, r, swapped);
    }
    if op_code == 0 && node_tag(l) == TAG_VAR && (rtype == TEXTOID || rtype == VARCHAROID) {
        let lvi = query::var_info(l.cast_mut());
        let ltype = lvi.typid as u32;
        if lvi.varno as u32 == relid
            && lvi.levelsup == 0
            && (ltype == TEXTOID || ltype == VARCHAROID)
        {
            let mut ca = SiftPbLeafArgs::default();
            ca.u[0] = 27; // text mstats eq hash check
            ca.p[0] = ix.cast_mut();
            ca.p[1] = r.cast_mut();
            ca.i[0] = lvi.attno;
            backend::sift_range::op_sift_call(&mut ca)?;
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
    let oi = query::tail::op_func_info(e.cast_mut());
    if node_tag(list_nth(oi.args, 1)) != TAG_PARAM {
        return Ok(false);
    }
    let ca = pb_op1(backend::sift_range::op_sift_call, 28, list_nth(oi.args, 0))?;
    Ok(ca.u[0] == 0)
}

fn in_pred(
    o: &mut CardQueryBuf,
    sa: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let oi = query::tail::op_func_info(sa.cast_mut());
    if oi.use_or == 0 || list_len(oi.args) != 2 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, list_nth(oi.args, 0))?;
    if leaf < 0 {
        return Ok(false);
    }
    let name_p = pg_cat_str(0, oi.op_or_result_type, 0, ptr::null())?;
    if name_p.is_null() {
        return Ok(false);
    }
    // SAFETY: `get_opname` returns NUL-terminated string.
    if unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("") != "=" {
        return Ok(false);
    }
    let arr = list_nth(oi.args, 1);
    if node_tag(arr) == TAG_PARAM {
        if query::node_fields::param_kind(arr) == PARAM_EXTERN {
            if let Some(idx) = o.add_pred(SCP_IN, leaf) {
                o.preds[idx].unknown_len = true;
                return Ok(true);
            }
            return Ok(false);
        }
    }
    if node_tag(arr) == TAG_CONST {
        let ci = query::const_info(arr);
        if ci.is_null == 0 {
            let da = pb_op1(backend::core_ops::tail::datum_op, 2, arr)?;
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
    let mi = query::node_fields::null_test(nt.cast_mut());
    if mi.row != 0 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, mi.arg)?;
    if leaf < 0 {
        return Ok(false);
    }
    let kind = if mi.kind == IS_NULL {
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
    backend::sift_range::op_sift_call(&mut ka)?;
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

pub fn const_array_len_rs(e: *const c_void) -> Result<u32, SiftError> {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return Ok(0);
    }
    let ci = query::const_info(e.cast_mut());
    if ci.is_null != 0 {
        return Ok(0);
    }
    let da = pb_op1(backend::core_ops::tail::datum_op, 3, e.cast_mut())?;
    Ok(da.u[0] as u32)
}

pub fn card_expr_pred(
    out: &mut CardQueryBuf,
    e: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<bool, SiftError> {
    let ep = pb_op1(backend::sift_range::op_sift_call, 28, e.cast_mut())?;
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

pub fn build_card_query(
    clauses: *const c_void,
    relid: u32,
    ix: *const c_void,
) -> Result<CardQueryBuf, SiftError> {
    let n = list_len(clauses);
    let mut out = CardQueryBuf::new(n.max(1) as usize);
    for i in 0..n {
        let ri = list_nth(clauses, i);
        let rii = query::restrict_info(ri);
        if !card_expr_pred(&mut out, rii.clause, relid, ix)? {
            out.rest = pg_lappend(out.rest, ri)?;
        }
    }
    Ok(out)
}

pub fn fill_c_card_query(buf: &CardQueryBuf, out_c: *mut c_void) -> Result<(), SiftError> {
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
    backend::sift_range::op_sift_call(&mut a)
}

pub fn may_leak(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);
    if (qi.flags & (1 << 5)) != 0 {
        return Ok(true);
    }
    let ri = query::rel_info(rel);
    let rta = query::planner_rt(root, ri.relid);
    let ca = pb_op2(backend::sift_range::op_sift_call, 31, root, rta)?;
    Ok(ca.u[0] != 0)
}
