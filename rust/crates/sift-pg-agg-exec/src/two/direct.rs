use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    c_try, fast_clear, fast_item, fast_length, mcxt_alloc_aligned, mcxt_alloc0, mcxt_create_small,
    mcxt_cur, node_fields, p_u64, plan_eval, pwt_pg_entry, pwt_type, sift_plan_reset,
    sift_pwt_finalize, u64_p,
};
use crate::abi::pg_sys::{
    CreateTemplateTupleDesc, ExecInitExpr, FunctionCall1Coll, FunctionCall2Coll,
    TupleDescInitEntry, datum_copy_try, exprType, get_equality_op_for_ordering_op, get_opcode,
    get_typlenbyval, getBaseType,
};
use crate::abi::spec::CSiftAggSpec;
use crate::guard::call_host;
use crate::host::sift_mem_allocset_create;
use crate::leaf::{sift_r3_th_store_slot, spine_rows_equal};
use crate::pg::externs::MemoryContextReset;
use crate::shared::externs::{sift_ile_coercion, sift_ile_cost_params, sift_ile_state};
use crate::shared::plan::consts::{
    TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_VAR,
};
use crate::shared::plan::pb_gsets::F_FLOAT8EQ;
use crate::shared::plan::qual_jsonb::{TAG_CASEEXPR, TAG_COALESCE, TAG_COERCEVIAIO};
use crate::topn::rows::SIFT_AGG_ROWS_ALL;
use crate::two::fold::{SiftVec, TwoDirectInput, TwoDirectTest, TwoFold, TwoIn};
use crate::two::hash::CTwoHash;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::{DATEOID, FLOAT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ};
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_FLOAT8NE: u32 = 294;
const F_FLOAT8LT: u32 = 295;
const F_FLOAT8LE: u32 = 296;
const F_FLOAT8GT: u32 = 297;
const F_FLOAT8GE: u32 = 298;
const F_PERCENTILE_DISC_FLOAT8_ANYELEMENT: u32 = 3972;
const F_PERCENTILE_CONT_FLOAT8_FLOAT8: u32 = 3974;
const PG_FLOAT8_LESS_OP: u32 = 672;
const PG_INNER_VAR: i32 = -1;
const PG_OUTER_VAR: i32 = -2;
const BIN_PRED_IS_NULL: i32 = 0;
const BIN_PRED_NOT_NULL: i32 = 1;
const BIN_PRED_LT: i32 = 2;
const BIN_PRED_LE: i32 = 3;
const BIN_PRED_EQ: i32 = 4;
const BIN_PRED_GE: i32 = 5;
const BIN_PRED_GT: i32 = 6;
const BIN_PRED_NE: i32 = 7;
const HTAG_SUBQUERY_SCAN: u64 = 81;
#[inline]
pub(super) fn granule_rows() -> Result<f64, SiftError> {
    let mut costs = [0; 6];
    call_host(|_| unsafe { sift_ile_cost_params(costs.as_mut_ptr()) })?;
    Ok(f64::from_bits(costs[3]))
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
    let r = node_fields(0, u64_p(v))?;
    Ok((r[0] as u32 as i32, r[1] as i32, r[3] as u32))
}
#[inline]
fn const_fields(c: u64) -> Result<(u32, bool, u64), SiftError> {
    let r = node_fields(1, u64_p(c))?;
    Ok((r[0] as u32, r[1] != 0, r[2]))
}
#[inline]
fn pg_list_len(l: u64) -> i32 {
    if l == 0 {
        0
    } else {
        fast_length(u64_p(l)) as i32
    }
}
#[inline]
fn pg_list_nth(l: u64, idx: i32) -> u64 {
    fast_item(u64_p(l), idx as u64)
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
        op = if (meta & 0xff) == 0 {
            BIN_PRED_IS_NULL
        } else {
            BIN_PRED_NOT_NULL
        };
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
            F_FLOAT8LT => BIN_PRED_LT,
            F_FLOAT8LE => BIN_PRED_LE,
            F_FLOAT8GT => BIN_PRED_GT,
            F_FLOAT8GE => BIN_PRED_GE,
            x if x == F_FLOAT8EQ as u32 => BIN_PRED_EQ,
            F_FLOAT8NE => BIN_PRED_NE,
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
    if vartype != FLOAT8OID
        || varno == PG_OUTER_VAR
        || varno == PG_INNER_VAR
        || varattno <= 0
        || varattno > natts
    {
        return Ok(false);
    }
    *t = TwoDirectTest {
        varno,
        varattno,
        cutoff,
        op,
    };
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
pub unsafe extern "C" fn sift_two_fold_direct_inputs(
    inputs: *mut u8,
    natts: c_int,
) -> *mut TwoDirectInput {
    unsafe {
        pwt_pg_entry(|| {
            let len = pg_list_len(p_u64(inputs));
            let out = mcxt_alloc0(
                mcxt_cur(),
                (len.max(1) as usize) * size_of::<TwoDirectInput>(),
            )?
            .cast::<TwoDirectInput>();
            for (i, inp_node) in crate::abi::pg_leaves::list_iter_ptr::<u8>(inputs.cast())
                .take(len as usize)
                .enumerate()
            {
                let inp = &mut *out.add(i);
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
                    if (fid != F_DATE_TIMESTAMP && fid != F_DATE_TIMESTAMPTZ)
                        || pg_list_len(fargs) != 1
                    {
                        return Ok(ptr::null_mut());
                    }
                    let a0 = pg_list_nth(fargs, 0);
                    if node_tag(a0)? != TAG_VAR || var_fields(a0)?.0 != PG_OUTER_VAR {
                        return Ok(ptr::null_mut());
                    }
                    inp.spine_expr = true;
                    n = a0;
                } else if t == TAG_COERCEVIAIO {
                    let mut coercion = [0; 3];
                    call_host(|_| sift_ile_coercion(u64_p(n), coercion.as_mut_ptr()))?;
                    let [arg, result_type, _] = coercion;
                    let rty = result_type as u32;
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
                    let last = if pg_list_len(cargs) == 2 {
                        strip_relabel(pg_list_nth(cargs, 1))?
                    } else {
                        0
                    };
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
pub unsafe extern "C" fn sift_two_fold_arm_projection_raises(arm: *mut c_void) -> bool {
    pwt_pg_entry(|| {
        let plan = plan_field(p_u64(arm), 2)?;
        let tl = plan_field(plan, 0)?;
        if native_ast::raises(tl as *const _)? != 0 {
            return Ok(true);
        }
        if node_tag(plan)? == HTAG_SUBQUERY_SCAN {
            let sub = plan_field(plan, 1)?;
            let stl = plan_field(sub, 0)?;
            return Ok(native_ast::raises(stl as *const _)? != 0);
        }
        Ok(false)
    })
}
/* ---- 3. sift_agg_pct_cont_of, sift_agg_pct_disc_of ---- */
fn pct_frac_ok(a: u64) -> Result<bool, SiftError> {
    let r = crate::shared::fields::aggregate((a as *const u8).cast());
    let dargs = r[0];
    let ord = r[1];
    if pg_list_len(dargs) != 1 || pg_list_len(ord) != 1 {
        return Ok(false);
    }
    let c = pg_list_nth(dargs, 0);
    if node_tag(c)? != TAG_CONST {
        return Ok(false);
    }
    let (_, cnull, cval) = const_fields(c)?;
    if cnull {
        return Ok(false);
    }
    let f = f64::from_bits(cval);
    Ok((0.0..=1.0).contains(&f))
}
unsafe fn agg_pct_of(
    a: *const u8,
    expected_fnoid: u32,
    require_float8: bool,
    desc: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let fnoid = native_ast::agg_info(a as *const _) as u32;
        if fnoid != expected_fnoid || !pct_frac_ok(p_u64(a))? {
            return Ok(false);
        }
        let ord = crate::shared::fields::aggregate(a.cast())[1];
        let sgc = pg_list_nth(ord, 0);
        let sortop = crate::shared::fields::sort_group((sgc as *const u8).cast())[0] as u32;
        let mut is_desc = false;
        if !require_float8 || sortop != PG_FLOAT8_LESS_OP {
            let eqop = c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut is_desc))?;
            if eqop == 0 || (require_float8 && c_try(|| get_opcode(eqop))? != F_FLOAT8EQ as u32) {
                return Ok(false);
            }
        }
        sift_pg_base::guard::write_opt(desc, is_desc);
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_agg_pct_cont_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe { pwt_pg_entry(|| agg_pct_of(a.cast(), F_PERCENTILE_CONT_FLOAT8_FLOAT8, true, desc)) }
}
pub unsafe extern "C" fn sift_agg_pct_disc_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe {
        pwt_pg_entry(|| agg_pct_of(a.cast(), F_PERCENTILE_DISC_FLOAT8_ANYELEMENT, false, desc))
    }
}
/* ---- 4. sift_agg_rows_given_k, sift_agg_offset_value, sift_agg_rows_totals_new ---- */
pub unsafe extern "C" fn sift_agg_rows_given_k(count: *const c_void, ec: *mut c_void) -> u32 {
    unsafe {
        pwt_pg_entry(|| {
            let l0 = pg_list_nth(p_u64(count), 0);
            let off = pg_list_nth(p_u64(count), 1);
            let e0 = c_try(|| ExecInitExpr(u64_p(l0), ptr::null_mut()))?;
            let r0 = plan_eval(e0.cast(), ec.cast())?;
            let limit = r0[0] as i64;
            let limit_null = r0[1] != 0;
            let (skip, off_null) = if off == 0 {
                (0i64, true)
            } else {
                let e1 = c_try(|| ExecInitExpr(u64_p(off), ptr::null_mut()))?;
                let r1 = plan_eval(e1.cast(), ec.cast())?;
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
pub unsafe extern "C" fn sift_agg_rows_totals_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            let totals = mcxt_alloc0(cx, size_of::<CSiftAggSpec>())?.cast::<CSiftAggSpec>();
            sift_pg_base::guard::copy_opt(spec, totals, 1);
            let totals = &mut *totals;
            totals.nkeys = 0;
            totals.rows = false;
            totals.topk = 0;
            let spec = &*spec;
            let naggs = spec.naggs;
            let desc = c_try(|| CreateTemplateTupleDesc(naggs))?;
            for j in 0..naggs {
                let rty = (*spec.agg.add(j as usize)).restype;
                c_try(|| TupleDescInitEntry(desc, (j + 1) as i16, ptr::null(), rty, -1, 0))?;
            }
            c_try(|| sift_pwt_finalize(desc))?;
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
pub unsafe fn sift_two_hash_unique_for_exprs(
    h_in: *mut CTwoHash,
    exprs: *mut sift_abi::PgList,
    colls: *const u32,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let h = &*h_in;
            let n = pg_list_len(p_u64(exprs));
            if !h.spill.is_null() || n <= 0 {
                return Ok(false);
            }
            if h.unique_keys {
                return Ok(true);
            }
            let ectx = (*h.pg_keys.cast::<TwoHashPgHead>()).econtext;
            let tmp_cx = mcxt_create_small(h.cx, c"sift spine unique")?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.eval_cx);
            let res = (|| -> Result<bool, SiftError> {
                let mut es = Vec::with_capacity(n as usize);
                let mut eq_fn = Vec::with_capacity(n as usize);
                let mut h_fn = Vec::with_capacity(n as usize);
                let mut coll = Vec::with_capacity(n as usize);
                let mut len = Vec::with_capacity(n as usize);
                let mut byval = Vec::with_capacity(n as usize);
                for (k, e_ptr) in crate::abi::pg_leaves::list_iter_ptr::<u8>(exprs.cast())
                    .take(n as usize)
                    .enumerate()
                {
                    let e = p_u64(e_ptr);
                    let typid = native_ast::expr_type(e as *const _)? as u32;
                    let tc = pwt_type(typid, 0xA0, ptr::null_mut(), ptr::null_mut(), false)?;
                    let eq_oid = tc[1] as u32;
                    let hash_fi = u64_p::<c_void>(tc[5]);
                    if eq_oid == 0 || hash_fi.is_null() || (*hash_fi.cast::<*const u8>()).is_null()
                    {
                        continue;
                    }
                    let eq_copy = mcxt_alloc0(h.eval_cx, 64)?;
                    let _ = pwt_type(typid, 0x20, eq_copy.cast(), h.eval_cx, true)?;
                    if (*eq_copy.cast::<*const u8>()).is_null() {
                        continue;
                    }
                    let (mut tl, mut bv) = (0i16, false);
                    c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut bv))?;
                    let ex = c_try(|| ExecInitExpr(u64_p(e), ptr::null_mut()))?;
                    es.push(ex);
                    eq_fn.push(eq_copy);
                    h_fn.push(hash_fi);
                    coll.push(*colls.add(k as usize));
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
                for b in 0..=h.mask {
                    if !uniq {
                        break;
                    }
                    let head = *h.bucket.add(b as usize);
                    if head < 0 || (*h.row.add(head as usize)).next < 0 {
                        continue;
                    }
                    brows.clear();
                    let mut cur = head;
                    while cur >= 0 {
                        brows.push(cur);
                        cur = (*h.row.add(cur as usize)).next;
                    }
                    let m = brows.len();
                    if m == 2
                        && !spine_rows_equal(
                            h,
                            &*h.row.add(brows[0] as usize),
                            &*h.row.add(brows[1] as usize),
                        )?
                    {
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
                        let r = &*h.row.add(brows[p] as usize);
                        let slot = sift_r3_th_store_slot(h_in, r.tuple.cast());
                        let mut eh = 0u64;
                        for k in 0..nv {
                            let (d, isn) = crate::leaf::eval_fold_expr(
                                ectx,
                                ptr::null_mut(),
                                slot,
                                es[k].cast(),
                                false,
                            )?;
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
                                u64::from(
                                    c_try(|| FunctionCall1Coll(h_fn[k].cast(), coll[k], v))? as u32
                                )
                            };
                            eh = fold64(eh, hv);
                        }
                        c_try(|| sift_plan_reset(ectx))?;
                        chash[p] = fmix64(fold64(r.hash, eh));
                        let mut q = ht[(chash[p] as usize) & hm];
                        while q >= 0 {
                            let qu = q as usize;
                            let mut same = chash[qu] == chash[p]
                                && spine_rows_equal(h, r, &*h.row.add(brows[qu] as usize))?;
                            let mut k = 0usize;
                            while same && k < nv {
                                let np = nulls[p * nv + k];
                                let nq = nulls[qu * nv + k];
                                same = if np || nq {
                                    np == nq
                                } else {
                                    c_try(|| {
                                        FunctionCall2Coll(
                                            eq_fn[k].cast(),
                                            coll[k],
                                            vals[p * nv + k],
                                            vals[qu * nv + k],
                                        )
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
                    let _ = c_try(|| MemoryContextReset(tmp_cx));
                    drop(_tmp_mcxt);
                }
                Ok(uniq)
            })();
            let _ = fast_clear(opaque(h.slot));
            drop(_old_mcxt);
            let _ = c_try(|| MemoryContextReset(h.eval_cx));
            let _ = c_try(|| MemoryContextDelete(tmp_cx));
            res
        })
    }
}
pub unsafe extern "C" fn sift_two_fold_new(
    spec: *const CSiftAggSpec,
    inputs: *mut sift_abi::PgList,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
) -> *mut TwoFold {
    unsafe { pwt_pg_entry(|| new_fold(spec, inputs, econtext, cx, desc.cast())) }
}
pub(super) unsafe fn new_fold(
    spec: *const CSiftAggSpec,
    inputs: *mut sift_abi::PgList,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    desc: *mut u8,
) -> Result<*mut TwoFold, SiftError> {
    use crate::abi::vec::{
        CSiftBatchSel, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
        SVEC_NUM64, SVEC_NUM256,
    };
    use crate::common::spec_nvec;
    use crate::consts::{SAGG_COUNT_STAR, SAGG_GROUPING};
    use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD};
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<*mut TwoFold, SiftError> {
            let f = mcxt_alloc0(cx, size_of::<TwoFold>())?.cast::<TwoFold>();
            let sp = &*spec;
            let ninputs = fast_length(opaque(inputs)) as i32;
            let f = &mut *f;
            f.group = c_try(|| crate::host::sift_agg_group_new(spec, cx, desc.cast()))?.cast();
            f.econtext = econtext;
            f.bcx = c_try(|| sift_mem_allocset_create(cx, c"sift agg two cells".as_ptr()))?;
            f.ninputs = ninputs;
            let nin = ninputs.max(1) as usize;
            f.inp = mcxt_alloc0(cx, nin * size_of::<TwoIn>())?.cast::<TwoIn>();
            f.vec = mcxt_alloc0(cx, nin * size_of::<SiftVec>())?.cast::<SiftVec>();
            for idx in 0..(ninputs.max(0) as usize) {
                let e = u64_p::<c_void>(fast_item(opaque(inputs), idx as u64));
                let inp = &mut *f.inp.add(idx);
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
                inp.data = mcxt_alloc_aligned(cx, VEC_LEN * cell_sz + VEC_PAD, VEC_ALIGN, true)?;
            }
            let nk = sp.nkeys.max(1) as usize;
            let nv = spec_nvec(sp).max(1) as usize;
            f.keyvec = mcxt_alloc0(cx, nk * size_of::<*mut u8>())?.cast();
            f.argvec = mcxt_alloc0(cx, nv * size_of::<*mut u8>())?.cast();
            for i in 0..(sp.nkeys.max(0) as usize) {
                let att = (*sp.key.add(i)).attno;
                *f.keyvec.add(i) = f.vec.add((att - 1) as usize).cast();
            }
            for j in 0..(sp.naggs.max(0) as usize) {
                let a = &*sp.agg.add(j);
                if a.kind != SAGG_COUNT_STAR && a.kind != SAGG_GROUPING {
                    *f.argvec.add(j) = f.vec.add((a.arg.attno - 1) as usize).cast();
                }
            }
            f.bs = mcxt_alloc_aligned(cx, size_of::<CSiftBatchSel>(), 64, true)?.cast();
            Ok(f)
        })();
        drop(_old_mcxt);
        res
    }
}
