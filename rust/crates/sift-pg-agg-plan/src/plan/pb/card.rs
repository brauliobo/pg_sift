use super::cost::{card_leaf_rs, card_leaf_value_rs};
use super::is_widening_int_cast;
use super::{Expr, backend, pg_lappend_ref, sys_ref};
use crate::ile::safety::{node_has_extern_param_impl, root_rte_has_rls_impl};
use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{PARAM_EXTERN_WORD as PARAM_EXTERN, PG_CATALOG_NAMESPACE, SCP_EQ, SCP_IN, SCP_RANGE};
use crate::plan::cost::model::{SiftCardPred, SiftCardQuery};
use crate::plan::host::client::{fd_addr, fd_set, fd_set_ptr, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_cost::card_real_pred_bound;
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::exprs::unrelabeled;
use sift_pg_sys::pg::{self as sys, NodeTag};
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
pub fn int_order_kept(e: Expr<'_>) -> Expr<'_> {
    let widened = e
        .and_then(PgRef::cast::<sys::FuncExpr>)
        .filter(|call| call.args().len() == 1 && is_widening_int_cast(call.funcid().into(), false));
    widened.map_or(e, |call| call.args().get(0)).and_then(unrelabeled)
}
fn var_of(e: Expr<'_>, relid: u32) -> Option<PgRef<'_, sys::Var>> {
    e.and_then(PgRef::cast::<sys::Var>).filter(|var| var.varno() as u32 == relid && var.varlevelsup() == 0)
}
pub fn leaf_of(ix: PlanIndexOpt<'_>, relid: u32, e: Expr<'_>) -> Result<i32, SiftError> {
    let Some(var) = var_of(e, relid).filter(|var| var.vartype() != NUMERICOID) else {
        return Ok(-1);
    };
    let ca = backend::sift_range::index_column(ix, var.varattno().into(), var.vartype().into())?;
    let (cls, icol) = (ca.class as u32, ca.column as i32);
    if (cls == SAGG_C_I32 || cls == SAGG_C_I64) && icol >= 0 { card_leaf_rs(ix, icol) } else { Ok(-1) }
}
/// The integer that a constant of an integer, date or timestamp type holds; 0 for any other.
pub(super) fn const_integer(k: PgRef<'_, sys::Const>) -> i64 {
    match k.consttype() {
        INT2OID => i64::from(k.constvalue() as i16),
        INT4OID | DATEOID => i64::from(k.constvalue() as i32),
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => k.constvalue() as i64,
        _ => 0,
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
pub(super) fn const_float(k: PgRef<'_, sys::Const>) -> f64 {
    match k.consttype() {
        FLOAT8OID => f64::from_bits(k.constvalue() as u64),
        FLOAT4OID => f64::from(f32::from_bits(k.constvalue() as u32)),
        _ => 0.0,
    }
}
fn real_pred(
    o: &mut CardQueryBuf<'_>,
    op_code: u8,
    leaf: i32,
    k: PgRef<'_, sys::Const>,
    swapped: bool,
) -> Result<bool, SiftError> {
    let c = match k.consttype() {
        FLOAT8OID | FLOAT4OID => const_float(k),
        NUMERICOID => backend::run::constant_double(k)?.1,
        _ => return Ok(false),
    };
    let Some((adj_op, bound, keep_flip)) = card_real_pred_bound(c, op_code, swapped) else {
        return Ok(false);
    };
    Ok(o.compare_pred_code(adj_op, leaf, bound, keep_flip))
}
/// The name of an operator; empty when it has none or it is no text.
fn operator_name<'a>(opno: u64) -> Result<&'a str, SiftError> {
    let name = pg::operator_info(opno)?.name.cast::<core::ffi::c_char>();
    // SAFETY: the name is NULL or a string that the planner context keeps.
    Ok((!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_str().ok()).flatten().unwrap_or(""))
}
fn op_pred(
    o: &mut CardQueryBuf<'_>,
    op: PgRef<'_, sys::OpExpr>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    let args = op.args();
    if args.len() != 2 {
        return Ok(false);
    }
    let opno = u64::from(op.opno());
    let function = pg::operator_info(opno)?.function;
    if pg::function_info(function)?.namespace as u32 != PG_CATALOG_NAMESPACE {
        return Ok(false);
    }
    let op_code = op_name_to_code(operator_name(opno)?);
    if op_code == 255 {
        return Ok(false);
    }
    let (mut l, mut r) = (args.get(0), args.get(1));
    let swapped = l.is_some_and(|l| l.tag() == NodeTag::T_Const);
    if swapped {
        core::mem::swap(&mut l, &mut r);
    }
    l = int_order_kept(l);
    let Some(constant) = r.and_then(PgRef::cast::<sys::Const>).filter(|k| !k.constisnull()) else {
        return Ok(false);
    };
    let rtype = constant.consttype();
    let leaf = leaf_of(ix, relid, l)?;
    if leaf >= 0 {
        if let Some(c) = card_leaf_value_rs(rtype, const_integer(constant)) {
            let ltype = l.and_then(PgRef::cast::<sys::Var>).map_or(0, |var| var.vartype());
            return Ok(leaf_units(rtype) == leaf_units(ltype) && o.compare_pred_code(op_code, leaf, c, swapped));
        }
        return real_pred(o, op_code, leaf, constant, swapped);
    }
    if op_code == 0
        && (rtype == TEXTOID || rtype == VARCHAROID)
        && let Some(var) = var_of(l, relid)
        && (var.vartype() == TEXTOID || var.vartype() == VARCHAROID)
    {
        let ca = backend::sift_range::hashed_column(ix, constant.node(), var.varattno().into())?;
        if ca.matched != 0
            && let Some(idx) = o.add_pred(SCP_EQ, ca.leaf as i32)
        {
            let off = o.vals.len();
            o.vals.push(ca.hash);
            o.val_offsets[idx] = [off, 1];
            o.preds[idx].is_hash = true;
            return Ok(true);
        }
    }
    Ok(false)
}
fn is_param_list(e: Expr<'_>) -> Result<bool, SiftError> {
    let Some(saop) = e.and_then(PgRef::cast::<sys::ScalarArrayOpExpr>) else {
        return Ok(false);
    };
    let args = saop.args();
    if !args.get(1).is_some_and(|array| array.tag() == NodeTag::T_Param) {
        return Ok(false);
    }
    Ok(!node_has_extern_param_impl(planner_node(&args.get(0).as_ptr().cast()))?)
}
fn in_pred(
    o: &mut CardQueryBuf<'_>,
    sa: PgRef<'_, sys::ScalarArrayOpExpr>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    let args = sa.args();
    if !sa.use_or() || args.len() != 2 {
        return Ok(false);
    }
    let leaf = leaf_of(ix, relid, args.get(0))?;
    if leaf < 0 || operator_name(sa.opno().into())? != "=" {
        return Ok(false);
    }
    let Some(array) = args.get(1) else {
        return Ok(false);
    };
    if let Some(param) = array.cast::<sys::Param>()
        && u64::from(param.paramkind().0) == PARAM_EXTERN
    {
        let Some(idx) = o.add_pred(SCP_IN, leaf) else {
            return Ok(false);
        };
        o.preds[idx].unknown_len = true;
        return Ok(true);
    }
    if let Some(k) = array.cast::<sys::Const>().filter(|k| !k.constisnull())
        && let Some(values) = backend::run::constant_array(k, None)?
    {
        let Some(idx) = o.add_pred(SCP_IN, leaf) else {
            return Ok(false);
        };
        o.val_offsets[idx] = [o.vals.len(), values.len()];
        o.vals.extend(values.into_iter().map(|v| v as u64));
        return Ok(true);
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
    let leaf = leaf_of(ix, relid, nt.arg())?;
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
pub fn const_array_len_rs(e: Expr<'_>) -> Result<u32, SiftError> {
    match e.and_then(PgRef::cast::<sys::Const>).filter(|k| !k.constisnull()) {
        Some(array) => backend::run::array_count(array),
        None => Ok(0),
    }
}
pub fn card_expr_pred<'a>(
    out: &mut CardQueryBuf<'a>,
    expr: Option<PgRef<'a, sys::Node>>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
) -> Result<bool, SiftError> {
    if node_has_extern_param_impl(planner_node(&expr.as_ptr().cast()))? && !is_param_list(expr)? {
        return Ok(false);
    }
    let taken = if let Some(op) = expr.and_then(PgRef::cast::<sys::OpExpr>) {
        let taken = op_pred(out, op, relid, ix)?;
        if taken && out.npreds > 0 && out.preds[out.npreds - 1].kind == SCP_EQ {
            out.eq[out.npreds - 1] = crate::pg::opt_abi(expr);
        }
        taken
    } else if let Some(op) = expr.and_then(PgRef::cast::<sys::ScalarArrayOpExpr>) {
        in_pred(out, op, relid, ix)?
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
pub fn may_leak(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    let planner = sys_ref(root);
    if planner.and_then(|p| p.parse()).is_some_and(|parse| parse.has_row_security()) {
        return Ok(true);
    }
    let rte = planner.zip(sys_ref(rel)).and_then(|(p, rel)| p.rte(rel.relid()));
    Ok(root_rte_has_rls_impl(planner_node(&root.as_ptr().cast()), rte.as_ptr().cast())?)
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
    let (query, count, length) = (out_c.as_ptr(), buf.npreds, buf.vals.len());
    // SAFETY: `out_c` is the query that C allocated.
    unsafe { sift_pg_base::guard::opt_slice_mut(query.cast::<u8>(), struct_size(SZ_SIFTAGGCARDQUERY) as usize) }
        .fill(0);
    let preds = fd_addr(query, FD_SIFTAGGCARDQUERY_PREDS);
    // SAFETY: `query` has room for `count` equality pointers.
    let equalities = unsafe {
        sift_pg_base::guard::opt_slice_mut(fd_addr(query, FD_SIFTAGGCARDQUERY_EQ).cast::<*mut PgNode>(), count)
    };
    let values = if length > 0 {
        let copy = pg::alloc((length * 8) as u64)?;
        // SAFETY: the copy has room for the values.
        unsafe { sift_pg_base::guard::copy_opt(buf.vals.as_ptr().cast::<u8>(), copy.cast::<u8>(), length * 8) };
        copy
    } else {
        ptr::null_mut()
    };
    let rest = buf.rest.as_ptr().cast::<PgNode>();
    fd_set_ptr(query, FD_SIFTAGGCARDQUERY_Q_PREDS, preds);
    fd_set(query, FD_SIFTAGGCARDQUERY_Q_NPREDS, count as u64);
    fd_set(query, FD_SIFTAGGCARDQUERY_Q_LEAD_COL, (-1i64) as u64);
    fd_set(query, FD_SIFTAGGCARDQUERY_Q_HAS_UNCOVERED, u64::from(!rest.is_null()));
    fd_set_ptr(query, FD_SIFTAGGCARDQUERY_REST, rest);
    fd_set_ptr(query, FD_SIFTAGGCARDQUERY_VALS, values);
    fd_set(query, FD_SIFTAGGCARDQUERY_NVALS, length as u64);
    fd_set(query, FD_SIFTAGGCARDQUERY_CAP, length as u64);
    let size = struct_size(SZ_SIFTCARDPRED) as usize;
    for (i, pred) in buf.preds.iter().enumerate().take(count) {
        let to = preds.cast::<u8>().wrapping_add(i * size);
        // SAFETY: the query has room for `count` predicates of the buffer.
        unsafe { sift_pg_base::guard::copy_opt(ptr::from_ref(pred).cast::<u8>(), to, size) };
        equalities[i] = buf.eq[i].as_ptr();
        let [offset, found] = buf.val_offsets[i];
        if found > 0 {
            let to = to.cast::<PgNode>();
            fd_set_ptr(to, FD_SIFTCARDPRED_VALS, values.cast::<u64>().wrapping_add(offset).cast::<PgNode>());
            fd_set(to, FD_SIFTCARDPRED_NVALS, found as u64);
        }
    }
    Ok(())
}
