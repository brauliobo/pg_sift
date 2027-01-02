use crate::abi::inline::sift_f2_granule_rows;
use crate::abi::pg_leaves::{
    c_try, mcxt_alloc_aligned, mcxt_alloc0, mcxt_create_small, mcxt_cur, node_fields, p_u64, plan_eval, pwt_pg_entry,
    pwt_type, sift_plan_reset, u64_p,
};
use crate::abi::pg_sys::{
    ExecInitExpr, FunctionCall1Coll, FunctionCall2Coll, TupleDescInitEntry, datum_copy_try, exprType,
    get_equality_op_for_ordering_op, get_opcode, getBaseType,
};
use crate::abi::spec::CSiftAggSpec;
use crate::host::sift_mem_allocset_create;
use crate::leaf::{sift_r3_th_store_slot, spine_rows_equal};
use crate::pg::externs::MemoryContextReset;
use crate::shared::externs::sift_ile_state;
use crate::shared::plan::consts::{TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_VAR};
use crate::shared::plan::pb_gsets::F_FLOAT8EQ;
use crate::shared::plan::qual_jsonb::{TAG_CASEEXPR, TAG_COALESCE, TAG_COERCEVIAIO};
use crate::topn::rows::SIFT_AGG_ROWS_ALL;
use crate::two::fold::{SiftVec, TwoDirectInput, TwoDirectTest, TwoFold, TwoIn};
use crate::two::hash::CTwoHash;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::PgList;
use sift_abi::agg::{
    STWO_PRED_EQ, STWO_PRED_GE, STWO_PRED_GT, STWO_PRED_IS_NULL, STWO_PRED_LE, STWO_PRED_LT, STWO_PRED_NE,
    STWO_PRED_NOT_NULL,
};
use sift_abi::pg::{DATEOID, FLOAT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ};
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::planner::live;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::get_typlenbyval;
use sift_pg_sys::pg::{F_FLOAT8GT, F_FLOAT8LT, F_PERCENTILE_CONT_FLOAT8_FLOAT8, F_PERCENTILE_DISC_FLOAT8_ANYELEMENT};
const F_FLOAT8NE: u32 = 294;
const F_FLOAT8LE: u32 = 296;
const F_FLOAT8GE: u32 = 298;
const PG_FLOAT8_LESS_OP: u32 = 672;
const PG_INNER_VAR: i32 = -1;
const PG_OUTER_VAR: i32 = -2;
const HTAG_SUBQUERY_SCAN: u64 = 81;
#[inline]
pub(super) fn granule_rows() -> Result<f64, SiftError> {
    Ok(f64::from(sift_f2_granule_rows()))
}
fn plan_field(node: u64, field: u64) -> Result<u64, SiftError> {
    let mut fields = [0; 4];
    unsafe {
        sift_pg_base::host_result!(sift_ile_state(
            crate::abi::pg_leaves::u64_p(node),
            field,
            0,
            core::ptr::null_mut(),
            0,
            fields.as_mut_ptr()
        ))
    }?;
    Ok(fields[0])
}
#[inline]
fn node_tag(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    Ok(native_ast::tag(n as *const _))
}
#[inline]
fn strip_relabel(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    Ok(native_ast::strip(n as *const _))
}
#[inline]
fn var_fields(v: u64) -> Result<(i32, i32, u32), SiftError> {
    let r = node_fields::var(unsafe { live(u64_p::<u8>(v)) }?);
    Ok((r[0] as u32 as i32, r[1] as i32, r[3] as u32))
}
#[inline]
fn const_fields(c: u64) -> Result<(u32, bool, u64), SiftError> {
    let r = node_fields::constant(unsafe { live(u64_p::<u8>(c)) }?);
    Ok((r[0] as u32, r[1] != 0, r[2]))
}
#[inline]
fn pg_list_len(l: u64) -> i32 {
    if l == 0 { 0 } else { crate::abi::pg_leaves::list_len(unsafe { u64_p::<PgList>(l).as_ref() }) }
}
#[inline]
fn pg_list_nth(l: u64, idx: i32) -> u64 {
    crate::abi::pg_leaves::p_u64(crate::abi::pg_leaves::list_nth_ptr(unsafe { u64_p::<PgList>(l).as_ref() }, idx))
}
/* ---- 1. sift_two_fold_direct_inputs ---- */
fn direct_test(t: &mut TwoDirectTest, n: u64, natts: i32) -> Result<bool, SiftError> {
    let tag = node_tag(n)?;
    let (mut val, op, cutoff);
    if tag == TAG_NULLTEST {
        let meta = native_ast::null_test(n as *const _);
        let argisrow = ((meta >> 8) & 1) != 0;
        if argisrow {
            return Ok(false);
        }
        val = native_ast::null_arg(n as *const _);
        op = if (meta & 0xff) == 0 { STWO_PRED_IS_NULL } else { STWO_PRED_NOT_NULL };
        cutoff = 0.0;
    } else if tag == TAG_OPEXPR {
        let args = native_ast::op_args(n as *const _);
        if pg_list_len(args) != 2 {
            return Ok(false);
        }
        let l = strip_relabel(pg_list_nth(args, 0))?;
        let r = strip_relabel(pg_list_nth(args, 1))?;
        let l_is_const = node_tag(l)? == TAG_CONST;
        let arg = if l_is_const { l } else { r };
        if node_tag(arg)? != TAG_CONST {
            return Ok(false);
        }
        let (cty, cnull, cval) = const_fields(arg)?;
        if cty != FLOAT8OID || cnull {
            return Ok(false);
        }
        let meta = native_ast::operator(n as *const _);
        let opno = meta as u32;
        let opfuncid = (meta >> 32) as u32;
        let foid = if l_is_const {
            let comm = native_ast::commutator(u32::from(opno))? as u32;
            unsafe { c_try(|| get_opcode(comm)) }?
        } else {
            opfuncid
        };
        op = match foid {
            F_FLOAT8LT => STWO_PRED_LT,
            F_FLOAT8LE => STWO_PRED_LE,
            F_FLOAT8GT => STWO_PRED_GT,
            F_FLOAT8GE => STWO_PRED_GE,
            x if x == F_FLOAT8EQ as u32 => STWO_PRED_EQ,
            F_FLOAT8NE => STWO_PRED_NE,
            _ => return Ok(false),
        };
        val = if l_is_const { r } else { l };
        cutoff = f64::from_bits(cval);
    } else {
        return Ok(false);
    }
    val = strip_relabel(val)?;
    if node_tag(val)? != TAG_VAR {
        return Ok(false);
    }
    let (varno, varattno, vartype) = var_fields(val)?;
    if vartype != FLOAT8OID || varno == PG_OUTER_VAR || varno == PG_INNER_VAR || varattno <= 0 || varattno > natts {
        return Ok(false);
    }
    *t = TwoDirectTest { varno, varattno, cutoff, op };
    Ok(true)
}
fn direct_case(inp: &mut TwoDirectInput, c: u64, natts: i32) -> Result<u64, SiftError> {
    let carg = native_ast::case_arg(c as *const _);
    let cargs = native_ast::case_arms(c as *const _);
    let defres = native_ast::case_default(c as *const _);
    if carg != 0 || pg_list_len(cargs) != 1 || node_tag(defres)? != TAG_CONST {
        return Ok(0);
    }
    let (_, def_null, _) = const_fields(defres)?;
    if !def_null {
        return Ok(0);
    }
    let when = pg_list_nth(cargs, 0);
    let cond = native_ast::when_expr(when as *const _);
    if node_tag(cond)? == TAG_BOOLEXPR {
        let bop = native_ast::bool_kind(cond as *const _);
        let bargs = native_ast::bool_args(cond as *const _);
        let n = pg_list_len(bargs);
        if (bop != 0 && bop != 1) || n as usize > inp.tests.len() {
            return Ok(0);
        }
        inp.any = bop == 1;
        for b_arg in unsafe { crate::abi::pg_leaves::list_iter_ptr::<u8>(u64_p(bargs)) } {
            let idx = inp.ntests as usize;
            inp.ntests += 1;
            if !direct_test(&mut inp.tests[idx], p_u64(b_arg), natts)? {
                return Ok(0);
            }
        }
    } else {
        let idx = inp.ntests as usize;
        inp.ntests += 1;
        if !direct_test(&mut inp.tests[idx], cond, natts)? {
            return Ok(0);
        }
    }
    strip_relabel(native_ast::when_result(when as *const _))
}
pub unsafe extern "C" fn sift_two_fold_direct_inputs(inputs: *mut u8, natts: c_int) -> *mut TwoDirectInput {
    unsafe {
        pwt_pg_entry(|| {
            let len = pg_list_len(p_u64(inputs));
            let out = mcxt_alloc0(&*mcxt_cur().cast(), (len.max(1) as usize) * size_of::<TwoDirectInput>())?
                .cast::<TwoDirectInput>();
            for (inp, inp_node) in opt_slice_mut(out, len as usize)
                .iter_mut()
                .zip(crate::abi::pg_leaves::list_iter_ptr::<u8>(inputs.cast()))
            {
                let mut n = strip_relabel(p_u64(inp_node))?;
                if node_tag(n)? == TAG_CASEEXPR {
                    n = direct_case(inp, n, natts)?;
                    if n == 0 {
                        return Ok(ptr::null_mut());
                    }
                    let nt = node_tag(n)?;
                    if nt != TAG_CONST {
                        if nt != TAG_VAR || var_fields(n)?.0 == PG_OUTER_VAR {
                            return Ok(ptr::null_mut());
                        }
                    }
                }
                let t = node_tag(n)?;
                if t == TAG_FUNCEXPR {
                    let fid = native_ast::function(n as *const _) as u32;
                    let fargs = native_ast::func_args(n as *const _);
                    if (fid != F_DATE_TIMESTAMP && fid != F_DATE_TIMESTAMPTZ) || pg_list_len(fargs) != 1 {
                        return Ok(ptr::null_mut());
                    }
                    let a0 = pg_list_nth(fargs, 0);
                    if node_tag(a0)? != TAG_VAR || var_fields(a0)?.0 != PG_OUTER_VAR {
                        return Ok(ptr::null_mut());
                    }
                    inp.spine_expr = true;
                    n = a0;
                } else if t == TAG_COERCEVIAIO {
                    let c = &*u64_p::<sift_pg_base::sys::pg::CoerceViaIO>(n);
                    let arg = p_u64(c.arg);
                    let rty = c.resulttype;
                    if (rty != DATEOID && rty != JSONBOID)
                        || node_tag(arg)? != TAG_VAR
                        || var_fields(arg)?.0 != PG_OUTER_VAR
                        || native_ast::expr_type(arg as *const _)? as u32 != TEXTOID
                    {
                        return Ok(ptr::null_mut());
                    }
                    inp.spine_expr = true;
                    n = arg;
                }
                if node_tag(n)? == TAG_COALESCE {
                    let cargs = native_ast::coalesce_args(n as *const _);
                    let last = if pg_list_len(cargs) == 2 { strip_relabel(pg_list_nth(cargs, 1))? } else { 0 };
                    if last == 0 || node_tag(last)? != TAG_CONST {
                        return Ok(ptr::null_mut());
                    }
                    let (_, cnull, cval) = const_fields(last)?;
                    inp.otherwise_node = u64_p(last);
                    inp.otherwise_val = cval as usize;
                    inp.otherwise_null = cnull;
                    n = strip_relabel(pg_list_nth(cargs, 0))?;
                }
                let ft = node_tag(n)?;
                if ft == TAG_VAR {
                    let (vno, vatt, _) = var_fields(n)?;
                    inp.has_var = true;
                    inp.varno = vno;
                    inp.varattno = vatt;
                    if vno == PG_INNER_VAR || vatt <= 0 || (vno != PG_OUTER_VAR && vatt > natts) {
                        return Ok(ptr::null_mut());
                    }
                } else if ft == TAG_CONST && inp.otherwise_node.is_null() {
                    let (_, cnull, cval) = const_fields(n)?;
                    inp.otherwise_node = u64_p(n);
                    inp.otherwise_val = cval as usize;
                    inp.otherwise_null = cnull;
                } else {
                    return Ok(ptr::null_mut());
                }
            }
            Ok(out)
        })
    }
}
/* ---- 2. sift_two_fold_arm_projection_raises ---- */
pub extern "C" fn sift_two_fold_arm_projection_raises(arm: Option<&sift_pg_base::sys::pg::PlanState>) -> bool {
    let Some(arm) = arm else { return false };
    pwt_pg_entry(|| {
        let plan = plan_field(p_u64(ptr::from_ref(arm)), 2)?;
        let raises_node = |node: u64| unsafe {
            crate::abi::pg_leaves::c_try(|| {
                crate::host::agg_node_may_raise(sift_pg_base::pg::borrow::PgRef::from_raw(node as *const _))
            })
        };
        let tl = plan_field(plan, 0)?;
        if raises_node(tl)? {
            return Ok(true);
        }
        if node_tag(plan)? == HTAG_SUBQUERY_SCAN {
            let sub = plan_field(plan, 1)?;
            let stl = plan_field(sub, 0)?;
            return raises_node(stl);
        }
        Ok(false)
    })
}
/* ---- 3. sift_agg_pct_cont_of, sift_agg_pct_disc_of ---- */
type Aggref<'a> = PgRef<'a, sys::Aggref>;
/// The descending flag of a percentile with a constant fraction from 0 to 1, `None` for any other aggregate.
fn agg_pct_of(agg: Aggref<'_>, function: u32, float8_only: bool) -> Result<Option<bool>, SiftError> {
    let (fractions, order) = (agg.aggdirectargs(), agg.aggorder());
    if agg.aggfnoid() != function || fractions.len() != 1 || order.len() != 1 {
        return Ok(None);
    }
    let fraction = fractions.get(0).and_then(PgRef::cast::<sys::Const>).and_then(PgRef::value);
    if !fraction.is_some_and(|value| (0.0..=1.0).contains(&f64::from_bits(value as u64))) {
        return Ok(None);
    }
    let Some(sort) = order.get(0).and_then(PgRef::cast::<sys::SortGroupClause>) else {
        return Ok(None);
    };
    let mut desc = false;
    if !float8_only || sort.sortop() != PG_FLOAT8_LESS_OP {
        // SAFETY: both functions read the catalog by OID.
        let same_order = unsafe {
            let equal = c_try(|| get_equality_op_for_ordering_op(sort.sortop(), &raw mut desc))?;
            equal != 0 && (!float8_only || c_try(|| get_opcode(equal))? == F_FLOAT8EQ as u32)
        };
        if !same_order {
            return Ok(None);
        }
    }
    Ok(Some(desc))
}
/// `percentile_cont` over float8: whether its order is descending.
pub fn pct_cont_of(agg: Aggref<'_>) -> Result<Option<bool>, SiftError> {
    agg_pct_of(agg, F_PERCENTILE_CONT_FLOAT8_FLOAT8, true)
}
/// `percentile_disc`: whether its order is descending.
pub fn pct_disc_of(agg: Aggref<'_>) -> Result<Option<bool>, SiftError> {
    agg_pct_of(agg, F_PERCENTILE_DISC_FLOAT8_ANYELEMENT, false)
}
fn pct_entry(
    agg: Option<Aggref<'_>>,
    desc: Option<&mut bool>,
    of: fn(Aggref<'_>) -> Result<Option<bool>, SiftError>,
) -> bool {
    pwt_pg_entry(|| {
        let found = agg.map_or(Ok(None), of)?;
        if let (Some(found), Some(desc)) = (found, desc) {
            *desc = found;
        }
        Ok(found.is_some())
    })
}
pub unsafe fn sift_agg_pct_cont_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe { pct_entry(PgRef::from_raw(a.cast()), desc.as_mut(), pct_cont_of) }
}
pub unsafe fn sift_agg_pct_disc_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe { pct_entry(PgRef::from_raw(a.cast()), desc.as_mut(), pct_disc_of) }
}
/* ---- 4. sift_agg_rows_given_k, sift_agg_offset_value, sift_agg_rows_totals_new ---- */
pub extern "C" fn sift_agg_rows_given_k(count: Option<&PgList>, ec: Option<&sift_abi::PgExprContext>) -> u32 {
    let (Some(count), Some(ec)) = (count, ec) else { return SIFT_AGG_ROWS_ALL };
    unsafe {
        pwt_pg_entry(|| {
            let l0 = pg_list_nth(p_u64(ptr::from_ref(count)), 0);
            let off = pg_list_nth(p_u64(ptr::from_ref(count)), 1);
            let e0 = c_try(|| ExecInitExpr(u64_p(l0), ptr::null_mut()))?;
            let r0 = plan_eval(&mut *e0.cast(), &*ptr::from_ref(ec).cast())?;
            let limit = r0[0] as i64;
            let limit_null = r0[1] != 0;
            let (skip, off_null) = if off == 0 {
                (0i64, true)
            } else {
                let e1 = c_try(|| ExecInitExpr(u64_p(off), ptr::null_mut()))?;
                let r1 = plan_eval(&mut *e1.cast(), &*ptr::from_ref(ec).cast())?;
                (r1[0] as i64, r1[1] != 0)
            };
            if limit_null || limit < 0 {
                return Ok(SIFT_AGG_ROWS_ALL);
            }
            let add = if off_null || skip < 0 { 0 } else { skip };
            match limit.checked_add(add) {
                Some(sum) if (sum as u64) < u64::from(SIFT_AGG_ROWS_ALL) => Ok(sum.max(1) as u32),
                _ => Ok(SIFT_AGG_ROWS_ALL),
            }
        })
    }
}
pub extern "C" fn sift_agg_rows_totals_new(cx: Option<&mut HostMemCtx>, spec: Option<&CSiftAggSpec>) -> *mut c_void {
    let (Some(cx), Some(spec)) = (cx, spec) else { return ptr::null_mut() };
    unsafe {
        pwt_pg_entry(|| {
            let totals = mcxt_alloc0(cx, size_of::<CSiftAggSpec>())?.cast::<CSiftAggSpec>();
            sift_pg_base::guard::copy_opt(spec, totals, 1);
            let totals = &mut *totals;
            totals.keys = Default::default();
            totals.rows = false;
            totals.topk = 0;
            let naggs = spec.calls.count();
            let desc = c_try(|| {
                sift_pg_sys::pg::tuple_desc(naggs, |desc| {
                    for j in 0..naggs {
                        let rty = spec.calls[j as usize].restype;
                        TupleDescInitEntry(desc.cast(), (j + 1) as i16, ptr::null(), rty, -1, 0);
                    }
                })
            })?;
            c_try(|| crate::host::sift_agg_group_new(totals, cx, desc.cast())).map(|p| p.cast())
        })
    }
}
/* ---- 5. sift_two_hash_unique_for_exprs ---- */
#[repr(C)]
struct TwoHashPgHead {
    _cell_key: *mut c_void,
    _spine_key: *mut c_void,
    _eq: *mut c_void,
    _spine_eq: *mut c_void,
    _cell_hash: *mut c_void,
    _spine_hash: *mut c_void,
    _match: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
}
#[inline]
fn fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(b)
}
#[inline]
fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    k ^= k >> 33;
    k = k.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    k ^ (k >> 33)
}
pub fn sift_two_hash_unique_for_exprs(h: &mut CTwoHash, exprs: Option<&sift_abi::PgList>, colls: &[u32]) -> bool {
    let exprs = exprs.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        pwt_pg_entry(|| {
            let n = pg_list_len(p_u64(exprs));
            if !h.spill.is_null() || n <= 0 {
                return Ok(false);
            }
            if h.unique_keys {
                return Ok(true);
            }
            let ectx = (*h.pg_keys.cast::<TwoHashPgHead>()).econtext;
            let tmp_cx = mcxt_create_small(h.cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift spine unique")?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.eval_cx);
            let res = (|| -> Result<bool, SiftError> {
                let mut es = Vec::with_capacity(n as usize);
                let mut eq_fn = Vec::with_capacity(n as usize);
                let mut h_fn = Vec::with_capacity(n as usize);
                let mut coll = Vec::with_capacity(n as usize);
                let mut len = Vec::with_capacity(n as usize);
                let mut byval = Vec::with_capacity(n as usize);
                for (k, e_ptr) in crate::abi::pg_leaves::list_iter_ptr::<u8>(exprs.cast()).take(n as usize).enumerate()
                {
                    let e = p_u64(e_ptr);
                    let typid = native_ast::expr_type(e as *const _)? as u32;
                    let tc = pwt_type(typid, 0xA0, None, None, false)?;
                    let eq_oid = tc[1] as u32;
                    let hash_fi = u64_p::<c_void>(tc[5]);
                    if eq_oid == 0 || hash_fi.is_null() || (*hash_fi.cast::<*const u8>()).is_null() {
                        continue;
                    }
                    let eq_copy = mcxt_alloc0(&*h.eval_cx.cast(), 64)?;
                    let _ = pwt_type(
                        typid,
                        0x20,
                        eq_copy.cast::<sift_pg_base::sys::pg::FmgrInfo>().as_mut(),
                        h.eval_cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                        true,
                    )?;
                    if (*eq_copy.cast::<*const u8>()).is_null() {
                        continue;
                    }
                    let (mut tl, mut bv) = (0i16, false);
                    c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut bv))?;
                    let ex = c_try(|| ExecInitExpr(u64_p(e), ptr::null_mut()))?;
                    es.push(ex);
                    eq_fn.push(eq_copy);
                    h_fn.push(hash_fi);
                    coll.push(colls[k]);
                    len.push(tl);
                    byval.push(bv);
                }
                let nv = es.len();
                if nv == 0 {
                    return Ok(false);
                }
                let (mut uniq, mut brows, mut chash) = (true, Vec::new(), Vec::new());
                let (mut vals, mut nulls, mut ht) = (Vec::new(), Vec::new(), Vec::new());
                let mut next = Vec::new();
                let (buckets, rows) =
                    (opt_slice(h.bucket, (h.mask + 1) as usize), opt_slice(h.row, h.nrows.max(0) as usize));
                for &head in buckets {
                    if !uniq {
                        break;
                    }
                    if head < 0 || rows[head as usize].next < 0 {
                        continue;
                    }
                    brows.clear();
                    let mut cur = head;
                    while cur >= 0 {
                        brows.push(cur);
                        cur = rows[cur as usize].next;
                    }
                    let m = brows.len();
                    if m == 2 && !spine_rows_equal(h, &rows[brows[0] as usize], &rows[brows[1] as usize])? {
                        continue;
                    }
                    let _tmp_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp_cx);
                    let hnb = (m * 2).next_power_of_two();
                    let hm = hnb - 1;
                    ht.clear();
                    ht.resize(hnb, -1i64);
                    next.clear();
                    next.resize(m, -1i64);
                    chash.clear();
                    chash.resize(m, 0u64);
                    vals.clear();
                    vals.resize(m * nv, 0u64);
                    nulls.clear();
                    nulls.resize(m * nv, false);
                    for p in 0..m {
                        if !uniq {
                            break;
                        }
                        let r = &rows[brows[p] as usize];
                        let slot = sift_r3_th_store_slot(h, r);
                        let mut eh = 0u64;
                        for k in 0..nv {
                            let (d, isn) =
                                crate::leaf::eval_fold_expr(&*ectx, None, Some(slot), &mut *es[k].cast(), false)?;
                            nulls[p * nv + k] = isn;
                            let du = d as u64;
                            let v = if isn {
                                0
                            } else if byval[k] {
                                du
                            } else {
                                datum_copy_try(du, false, i32::from(len[k]))?
                            };
                            vals[p * nv + k] = v;
                            let hv = if isn {
                                0u64
                            } else {
                                u64::from(c_try(|| FunctionCall1Coll(h_fn[k].cast(), coll[k], v))? as u32)
                            };
                            eh = fold64(eh, hv);
                        }
                        c_try(|| sift_plan_reset(ectx))?;
                        chash[p] = fmix64(fold64(r.hash, eh));
                        let mut q = ht[(chash[p] as usize) & hm];
                        while q >= 0 {
                            let qu = q as usize;
                            let mut same = chash[qu] == chash[p] && spine_rows_equal(h, r, &rows[brows[qu] as usize])?;
                            let mut k = 0usize;
                            while same && k < nv {
                                let np = nulls[p * nv + k];
                                let nq = nulls[qu * nv + k];
                                same = if np || nq {
                                    np == nq
                                } else {
                                    c_try(|| {
                                        FunctionCall2Coll(eq_fn[k].cast(), coll[k], vals[p * nv + k], vals[qu * nv + k])
                                    })? != 0
                                };
                                k += 1;
                            }
                            if same {
                                uniq = false;
                                break;
                            }
                            q = next[qu];
                        }
                        let slot_b = (chash[p] as usize) & hm;
                        next[p] = ht[slot_b];
                        ht[slot_b] = p as i64;
                    }
                    c_try(|| MemoryContextReset(tmp_cx))?;
                    drop(_tmp_mcxt);
                }
                Ok(uniq)
            })();
            let clear = (&*h.slot.cast::<sift_abi::HostSlot>()).clear();
            drop(_old_mcxt);
            let r1 = c_try(|| MemoryContextReset(h.eval_cx));
            let r2 = c_try(|| MemoryContextDelete(tmp_cx));
            let uniq = res?;
            clear?;
            r1?;
            r2?;
            Ok(uniq)
        })
    }
}
pub extern "C" fn sift_two_fold_new(
    spec: Option<&CSiftAggSpec>,
    inputs: Option<&mut PgList>,
    econtext: Option<&mut sift_abi::PgExprContext>,
    cx: Option<&mut HostMemCtx>,
    desc: Option<&mut sift_abi::PgTupleDesc>,
) -> *mut TwoFold {
    let (Some(spec), Some(cx)) = (spec, cx) else { return ptr::null_mut() };
    pwt_pg_entry(|| new_fold(spec, inputs, econtext, cx, desc))
}
pub(super) fn new_fold(
    spec: &CSiftAggSpec,
    inputs: Option<&mut sift_abi::PgList>,
    econtext: Option<&mut sift_abi::PgExprContext>,
    cx: &mut HostMemCtx,
    desc: Option<&mut sift_abi::PgTupleDesc>,
) -> Result<*mut TwoFold, SiftError> {
    use crate::abi::vec::{
        CSiftBatchSel, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM256,
    };
    use crate::consts::{SAGG_COUNT_STAR, SAGG_GROUPING};
    use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD};
    let inputs = inputs.map_or(ptr::null_mut(), ptr::from_mut);
    let econtext = econtext.map_or(ptr::null_mut(), ptr::from_mut);
    let desc = desc.map_or(ptr::null_mut(), ptr::from_mut);
    let cx = ptr::from_mut(cx);
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<*mut TwoFold, SiftError> {
            let f = mcxt_alloc0(&*cx.cast(), size_of::<TwoFold>())?.cast::<TwoFold>();
            let sp = spec;
            let ninputs = crate::abi::pg_leaves::list_len(inputs.cast::<PgList>().as_ref()) as u64 as i32;
            let f = &mut *f;
            f.group = c_try(|| crate::host::sift_agg_group_new(spec, cx, desc.cast()))?.cast();
            f.econtext = econtext;
            f.bcx = c_try(|| sift_mem_allocset_create(cx, c"sift agg two cells".as_ptr()))?;
            f.ninputs = ninputs;
            let nin = ninputs.max(1) as usize;
            f.inp = mcxt_alloc0(&*cx.cast(), nin * size_of::<TwoIn>())?.cast::<TwoIn>();
            f.vec = mcxt_alloc0(&*cx.cast(), nin * size_of::<SiftVec>())?.cast::<SiftVec>();
            let inps = opt_slice_mut(f.inp, ninputs.max(0) as usize);
            for (idx, inp) in inps.iter_mut().enumerate() {
                let e = u64_p::<c_void>(crate::abi::pg_leaves::p_u64(crate::abi::pg_leaves::list_nth_ptr(
                    inputs.cast::<PgList>().as_ref(),
                    (idx as u64) as i32,
                )));
                let typid = c_try(|| getBaseType(exprType(e.cast())))?;
                let vtype = crate::host::sift_agg_vec_type_of(typid);
                inp.typid = typid;
                inp.vtype = vtype as i32;
                c_try(|| get_typlenbyval(typid, &raw mut inp.typlen, &raw mut inp.typbyval))?;
                inp.expr = c_try(|| ExecInitExpr(e.cast(), ptr::null_mut()))?.cast();
                let cell_sz = match vtype {
                    SVEC_BOOL => 1usize,
                    SVEC_I32 | SVEC_DICT32 => 4,
                    SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
                    SVEC_NUM256 => 32,
                    _ => 16,
                };
                inp.data = mcxt_alloc_aligned(&*cx.cast(), VEC_LEN * cell_sz + VEC_PAD, VEC_ALIGN, true)?;
            }
            let nk = sp.keys.len().max(1);
            let nv = sp.vectors().max(1);
            f.keyvec = mcxt_alloc0(&*cx.cast(), nk * size_of::<*mut u8>())?.cast();
            f.argvec = mcxt_alloc0(&*cx.cast(), nv * size_of::<*mut u8>())?.cast();
            let vecs = opt_slice_mut(f.vec, nin);
            let keyvecs = opt_slice_mut(f.keyvec, sp.keys.len());
            for (dst, key) in keyvecs.iter_mut().zip(&*sp.keys) {
                *dst = (&raw mut vecs[(key.attno - 1) as usize]).cast();
            }
            let argvecs = opt_slice_mut(f.argvec, sp.calls.len());
            for (dst, a) in argvecs.iter_mut().zip(&*sp.calls) {
                if a.kind != SAGG_COUNT_STAR && a.kind != SAGG_GROUPING {
                    *dst = (&raw mut vecs[(a.arg.attno - 1) as usize]).cast();
                }
            }
            f.bs = mcxt_alloc_aligned(&*cx.cast(), size_of::<CSiftBatchSel>(), 64, true)?.cast();
            Ok(f)
        })();
        drop(_old_mcxt);
        res
    }
}
