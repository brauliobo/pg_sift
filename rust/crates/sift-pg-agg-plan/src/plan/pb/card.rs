use super::backend::query;
use super::cost::{card_leaf_rs, card_leaf_value_rs};
use super::is_widening_int_cast;
use super::{PB_TAG_SAOP as TAG_SAOP, backend};
use super::{list_first, list_len, list_nth, node_tag, pg_lappend_ref};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRootOpt};
use crate::plan::consts::{
    PARAM_EXTERN_WORD as PARAM_EXTERN, PG_CATALOG_NAMESPACE, SCP_EQ, SCP_IN, SCP_RANGE, TAG_CONST, TAG_FUNCEXPR,
    TAG_PARAM, TAG_VAR,
};
use crate::plan::cost::model::{SiftCardPred, SiftCardQuery};
use crate::plan::host::pg;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID};
use sift_cost::card_real_pred_bound;
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
const SCP_IS_NULL: c_int = 0;
const SCP_IS_NOT_NULL: c_int = 1;
const SCP_KEY_EXISTS: c_int = 2;
const SCP_KEY_ABSENT: c_int = 3;
#[derive(Debug)]
pub struct CardQueryBuf<'a> {
    pub preds: [SiftCardPred; CARD_MAX_PREDS],
    pub npreds: usize,
    pub vals: Vec<u64>,
    pub val_offsets: [[usize; 2]; CARD_MAX_PREDS],
    pub rest: PgListRef<'a, sys::Node>,
    pub eq: [NodeOpt<'a>; CARD_MAX_PREDS],
}
impl CardQueryBuf<'_> {
    pub fn new(cap: usize) -> Self {
        Self {
            preds: [zero_pred(); CARD_MAX_PREDS],
            npreds: 0,
            vals: Vec::with_capacity(cap.max(1)),
            val_offsets: [[0, 0]; CARD_MAX_PREDS],
            rest: PgListRef::NIL,
            eq: [None; CARD_MAX_PREDS],
        }
    }
    pub fn as_query(&mut self) -> SiftCardQuery {
        let base = self.vals.as_ptr();
        for i in 0..self.npreds {
            let [off, n] = self.val_offsets[i];
            if n > 0 {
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
            has_uncovered: !self.rest.is_empty(),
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
pub fn strip_relabel(e: *const PgNode) -> Result<*mut PgNode, SiftError> {
    let a = backend::sift_range::strip_operands(e.cast_mut(), core::ptr::null_mut())?;
    Ok(a.left.cast())
}
pub fn int_order_kept(e: *const PgNode) -> Result<*const PgNode, SiftError> {
    if !e.is_null() && node_tag(e.cast()) == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(e.cast());
        if list_len(fi.args) == 1 && is_widening_int_cast(fi.function, false) {
            return Ok(strip_relabel(list_first(fi.args).cast())?);
        }
    }
    Ok(strip_relabel(e.cast())?)
}
pub fn leaf_of(ix: PlanIndexOpt<'_>, relid: u32, e: *const PgNode) -> Result<i32, SiftError> {
    if e.is_null() || node_tag(e.cast()) != TAG_VAR {
        return Ok(-1);
    }
    let vi = query::var_info(e.cast());
    if vi.varno as u32 != relid || vi.levelsup != 0 {
        return Ok(-1);
    }
    let (vartype, varattno) = (vi.typid as u32, vi.attno as i16);
    if vartype == NUMERICOID {
        return Ok(-1);
    }
    let ca = backend::sift_range::index_column(ix, varattno as i64, vartype as u64)?;
    let (cls, icol) = (ca.class as u32, ca.column as i32);
    if (cls == SAGG_C_I32 || cls == SAGG_C_I64) && icol >= 0 { card_leaf_rs(ix.as_ptr(), icol) } else { Ok(-1) }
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
    o: &mut CardQueryBuf<'_>,
    op_code: u8,
    leaf: i32,
    k: *const sys::Const,
    swapped: bool,
) -> Result<bool, SiftError> {
    let ci = query::const_info(k.cast());
    let c = match ci.typid as u32 {
        FLOAT8OID | FLOAT4OID => ci.float,
        NUMERICOID => {
            let (_, number) = backend::run::constant_double(k as *mut PgNode)?;
            number
        }
        _ => return Ok(false),
    };
    let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, swapped) else {
        return Ok(false);
    };
    Ok(o.compare_pred_code(adj_op, leaf, bound, keep_flip))
}
fn op_pred(o: &mut CardQueryBuf<'_>, op: *const PgNode, relid: u32, ix: PlanIndexOpt<'_>) -> Result<bool, SiftError> {
    let oi = query::tail::op_func_info(op.cast());
    if list_len(oi.args) != 2 {
        return Ok(false);
    }
    let opcode = pg::operator_info(oi.op_or_result_type)?.function;
    let ns = pg::function_info(opcode)?.namespace as u32;
    if ns != PG_CATALOG_NAMESPACE {
        return Ok(false);
    }
    let name_p = pg::operator_info(oi.op_or_result_type)?.name.cast::<core::ffi::c_char>(); // get_opname
    if name_p.is_null() {
        return Ok(false);
    }
    let op_code = op_name_to_code(unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or(""));
    if op_code == 255 {
        return Ok(false);
    }
    let mut l: *const PgNode = list_first(oi.args);
    let mut r: *const PgNode = list_nth(oi.args, 1);
    let swapped = node_tag(l.cast()) == TAG_CONST;
    if swapped {
        core::mem::swap(&mut l, &mut r);
    }
    l = int_order_kept(l.cast())?.cast();
    if node_tag(r.cast()) != TAG_CONST {
        return Ok(false);
    }
    let rci = query::const_info(r.cast());
    if rci.is_null != 0 {
        return Ok(false);
    }
    let rtype = rci.typid as u32;
    let leaf = leaf_of(ix, relid, l.cast())?;
    if leaf >= 0 {
        let lvi = query::var_info(l.cast());
        if let Some(c) = card_leaf_value_rs(rtype, rci.integer) {
            return Ok(
                leaf_units(rtype) == leaf_units(lvi.typid as u32) && o.compare_pred_code(op_code, leaf, c, swapped)
            );
        }
        return real_pred(o, op_code, leaf, r.cast(), swapped);
    }
    if op_code == 0 && node_tag(l.cast()) == TAG_VAR && (rtype == TEXTOID || rtype == VARCHAROID) {
        let lvi = query::var_info(l.cast());
        let ltype = lvi.typid as u32;
        if lvi.varno as u32 == relid && lvi.levelsup == 0 && (ltype == TEXTOID || ltype == VARCHAROID) {
            let ca = backend::sift_range::hashed_column(ix, r.cast_mut(), lvi.attno)?;
            if ca.matched != 0 {
                let tleaf = ca.leaf as i32;
                let hash = ca.hash;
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
fn is_param_list(e: *const PgNode) -> Result<bool, SiftError> {
    if node_tag(e.cast()) != TAG_SAOP {
        return Ok(false);
    }
    let oi = query::tail::op_func_info(e.cast());
    if node_tag(list_nth(oi.args, 1).cast()) != TAG_PARAM {
        return Ok(false);
    }
    let ca = backend::sift_range::external_param(list_first(oi.args).cast())?;
    Ok(ca == 0)
}
fn in_pred(
    o: &mut CardQueryBuf<'_>,
    sa: *const sys::ScalarArrayOpExpr,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    let oi = query::tail::op_func_info(sa.cast());
    if oi.use_or == 0 || list_len(oi.args) != 2 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, list_first(oi.args).cast())?;
    if leaf < 0 {
        return Ok(false);
    }
    let name_p = pg::operator_info(oi.op_or_result_type)?.name.cast::<core::ffi::c_char>();
    if name_p.is_null() {
        return Ok(false);
    }
    if unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("") != "=" {
        return Ok(false);
    }
    let arr = list_nth(oi.args, 1);
    if node_tag(arr.cast()) == TAG_PARAM {
        if query::node_fields::param_kind(arr) == PARAM_EXTERN {
            if let Some(idx) = o.add_pred(SCP_IN, leaf) {
                o.preds[idx].unknown_len = true;
                return Ok(true);
            }
            return Ok(false);
        }
    }
    if node_tag(arr.cast()) == TAG_CONST {
        let ci = query::const_info(arr.cast());
        if ci.is_null == 0 {
            if let Some(values) = backend::run::constant_array(arr, None)? {
                let Some(idx) = o.add_pred(SCP_IN, leaf) else {
                    return Ok(false);
                };
                o.val_offsets[idx] = [o.vals.len(), values.len()];
                o.vals.extend(values.into_iter().map(|v| v as u64));
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn null_pred(
    o: &mut CardQueryBuf<'_>,
    nt: PgRef<'_, sys::NullTest>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    if nt.argisrow() {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, nt.arg().as_ptr().cast())?;
    if leaf < 0 {
        return Ok(false);
    }
    let kind = if nt.nulltesttype() == sys::NullTestType::IS_NULL { SCP_IS_NULL } else { SCP_IS_NOT_NULL };
    Ok(o.add_pred(kind, leaf).is_some())
}
fn key_pred(o: &mut CardQueryBuf<'_>, e: NodeOpt<'_>, relid: u32, ix: PlanIndexOpt<'_>) -> Result<bool, SiftError> {
    let ka = backend::sift_range::json_column(e, ix, relid as u64)?;
    if ka.matched == 0 {
        return Ok(false);
    }
    let absent = ka.absent != 0;
    let leaf = ka.leaf as i32;
    Ok(leaf >= 0 && o.add_pred(if absent { SCP_KEY_ABSENT } else { SCP_KEY_EXISTS }, leaf).is_some())
}
pub fn const_array_len_rs(e: *const PgNode) -> Result<u32, SiftError> {
    if e.is_null() || node_tag(e.cast()) != TAG_CONST {
        return Ok(0);
    }
    let ci = query::const_info(e.cast());
    if ci.is_null != 0 {
        return Ok(0);
    }
    let count = backend::run::array_count(e.cast_mut())?;
    Ok(count)
}
pub fn card_expr_pred<'a>(
    out: &mut CardQueryBuf<'a>,
    expr: Option<PgRef<'a, sys::Node>>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    let e = expr.as_ptr().cast();
    if backend::sift_range::external_param(e)? != 0 && !is_param_list(e)? {
        return Ok(false);
    }
    let taken = if let Some(op) = expr.and_then(PgRef::cast::<sys::OpExpr>) {
        let taken = op_pred(out, op.as_ptr().cast(), relid, ix)?;
        if taken && out.npreds > 0 && out.preds[out.npreds - 1].kind == SCP_EQ {
            out.eq[out.npreds - 1] = crate::pg::opt_abi(expr);
        }
        taken
    } else if let Some(op) = expr.and_then(PgRef::cast::<sys::ScalarArrayOpExpr>) {
        in_pred(out, op.as_ptr().cast(), relid, ix)?
    } else if let Some(test) = expr.and_then(PgRef::cast::<sys::NullTest>) {
        null_pred(out, test, relid, ix)?
    } else {
        false
    };
    Ok(taken || key_pred(out, crate::pg::opt_abi(expr), relid, ix)?)
}
pub fn build_card_query<'a>(
    clauses: PgListRef<'a, sys::Node>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<CardQueryBuf<'a>, SiftError> {
    let mut out = CardQueryBuf::new(clauses.len());
    for ri in clauses.iter() {
        let clause = ri.and_then(PgRef::cast::<sys::RestrictInfo>).and_then(|r| r.clause()).map(PgRef::node);
        if !card_expr_pred(&mut out, clause, relid, ix)? {
            out.rest = pg_lappend_ref(out.rest, ri)?;
        }
    }
    Ok(out)
}
pub fn may_leak(root: PlanRootOpt<'_>, rel: *mut sift_abi::HostRelOptInfo) -> Result<bool, SiftError> {
    let pi = query::planner_info(root.as_ptr());
    let qi = query::query_info(pi.parse.cast());
    if (qi.flags & (1 << 5)) != 0 {
        return Ok(true);
    }
    let ri = query::rel_info(rel.cast());
    let rta = query::planner_rt(root.as_ptr(), ri.relid);
    let ca = backend::sift_range::rte_has_rls(root, rta.cast())?;
    Ok(ca != 0)
}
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
pub fn fill_c_card_query(buf: &CardQueryBuf<'_>, out_c: NodeOpt<'_>) -> Result<(), SiftError> {
    backend::sift_range::write_card_query(
        out_c,
        buf.preds.as_ptr() as *mut PgNode,
        buf.vals.as_ptr() as *mut PgNode,
        buf.rest.as_ptr().cast(),
        buf.eq.as_ptr() as *mut PgNode,
        buf.val_offsets.as_ptr() as *mut PgNode,
        buf.npreds as u64,
        buf.vals.len() as u64,
    )?;
    Ok(())
}
