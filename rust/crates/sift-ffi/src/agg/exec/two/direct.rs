//! Direct Rust implementations of PG-AST/executor helpers moved out of
//! `src/host_pg/agg_exec_pg_b.c`:
//! - `sift_two_fold_direct_inputs`
//! - `sift_two_fold_arm_projection_raises`
//! - `sift_agg_pct_cont_of`, `sift_agg_pct_disc_of`
//! - `sift_agg_rows_given_k`, `sift_agg_offset_value`, `sift_agg_rows_totals_new`
//! - `sift_two_hash_unique_for_exprs`

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{DATEOID, FLOAT8OID, JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::agg::exec::abi::pg_leaves::{
    c_try, fast, mcxt_alloc_aligned, mcxt_alloc0, mcxt_create_small, mcxt_cur, mcxt_switch, p_u64,
    pg_op, plan_op, pwt_pg_entry, u64_p,
};
use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::leaf::{sift_r3_th_spine_rows_eq, sift_r3_th_store_slot};
use crate::agg::exec::topn::rows::SIFT_AGG_ROWS_ALL;
use crate::agg::exec::two::fold::{SiftVec, TwoDirectInput, TwoDirectTest, TwoFold, TwoIn};
use crate::agg::exec::two::hash::CTwoHash;
use crate::agg_core::consts::TAG_VAR;
use crate::agg_core::plan::consts::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST,
    TAG_OPEXPR,
};
use crate::agg_core::plan::pb::gsets::F_FLOAT8EQ;
use crate::agg_core::plan::qual_jsonb::{TAG_CASEEXPR, TAG_COALESCE, TAG_COERCEVIAIO};
use crate::guard::host_try;
use crate::ile::pg_leaf::sift_ile_pg_op;
use crate::sys::crt::host::runtime_ext::sift_mem_allocset_create;
use crate::sys::crt::host_cb::sift_agg_pg_host_op;
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_sys::{
        CreateTemplateTupleDesc, ExecInitExpr, FunctionCall1Coll, FunctionCall2Coll,
        TupleDescInitEntry, datumCopy, exprType, get_equality_op_for_ordering_op, get_opcode,
        get_typlenbyval, getBaseType,
    },
    pg::externs::MemoryContextReset,
};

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

const BOP_IS_NULL: i32 = 0;
const BOP_NOT_NULL: i32 = 1;
const BOP_LT: i32 = 2;
const BOP_LE: i32 = 3;
const BOP_EQ: i32 = 4;
const BOP_GE: i32 = 5;
const BOP_GT: i32 = 6;
const BOP_NE: i32 = 7;

// Node tag code returned by `sift_agg_pg_host_op(9, ...)` for SubqueryScan:
const HTAG_SUBQUERY_SCAN: u64 = 81;

#[inline]
fn host_op(op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    host_try(|eb| unsafe { sift_agg_pg_host_op(op, a, b, c, &raw mut out, eb) })?;
    Ok(out)
}

#[inline]
fn ile_op(op: u32, args: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut inp = [0u64; 8];
    let n = args.len().min(8);
    inp[..n].copy_from_slice(&args[..n]);
    let mut out = [0u64; 8];
    host_try(|eb| unsafe { sift_ile_pg_op(op, inp.as_ptr(), out.as_mut_ptr(), eb) })?;
    Ok(out)
}

#[inline]
fn node_tag(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    host_op(9, n, 0, 0)
}

#[inline]
fn strip_relabel(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    host_op(5, n, 0, 0)
}

#[inline]
fn var_fields(v: u64) -> Result<(i32, i32, u32), SiftError> {
    let r = plan_op(0, &[0, v])?;
    Ok((r[0] as u32 as i32, r[1] as i32, r[3] as u32))
}

#[inline]
fn const_fields(c: u64) -> Result<(u32, bool, u64), SiftError> {
    let r = plan_op(0, &[1, c])?;
    Ok((r[0] as u32, r[1] != 0, r[2]))
}

#[inline]
fn pg_list_len(l: u64) -> i32 {
    if l == 0 { 0 } else { fast(7, l, 0, 0) as i32 }
}

#[inline]
fn pg_list_nth(l: u64, idx: i32) -> u64 {
    fast(8, l, idx as u64, 0)
}

/* ---- 1. sift_two_fold_direct_inputs ---- */

fn direct_test(t: &mut TwoDirectTest, n: u64, natts: i32) -> Result<bool, SiftError> {
    let tag = node_tag(n)?;
    let (mut val, op, cutoff);
    if tag == TAG_NULLTEST {
        let meta = host_op(15, n, 0, 0)?;
        let argisrow = ((meta >> 8) & 1) != 0;
        if argisrow {
            return Ok(false);
        }
        val = host_op(15, n, 0, 1)?;
        op = if (meta & 0xff) == 0 {
            BOP_IS_NULL
        } else {
            BOP_NOT_NULL
        };
        cutoff = 0.0;
    } else if tag == TAG_OPEXPR {
        let args = host_op(12, n, 0, 1)?;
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
        let meta = host_op(12, n, 0, 0)?;
        let opno = meta as u32;
        let opfuncid = (meta >> 32) as u32;
        let foid = if l_is_const {
            let comm = host_op(25, u64::from(opno), 0, 12)? as u32;
            unsafe { c_try(|| get_opcode(comm)) }?
        } else {
            opfuncid
        };
        op = match foid {
            F_FLOAT8LT => BOP_LT,
            F_FLOAT8LE => BOP_LE,
            F_FLOAT8GT => BOP_GT,
            F_FLOAT8GE => BOP_GE,
            x if x == F_FLOAT8EQ as u32 => BOP_EQ,
            F_FLOAT8NE => BOP_NE,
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
    let carg = host_op(17, c, 0, 0)?;
    let cargs = host_op(17, c, 0, 1)?;
    let defres = host_op(17, c, 0, 2)?;
    if carg != 0 || pg_list_len(cargs) != 1 || node_tag(defres)? != TAG_CONST {
        return Ok(0);
    }
    let (_, def_null, _) = const_fields(defres)?;
    if !def_null {
        return Ok(0);
    }
    let when = pg_list_nth(cargs, 0);
    let cond = host_op(17, when, 0, 4)?;
    if node_tag(cond)? == TAG_BOOLEXPR {
        let bop = host_op(14, cond, 0, 0)?;
        let bargs = host_op(14, cond, 0, 1)?;
        let n = pg_list_len(bargs);
        if (bop != 0 && bop != 1) || n as usize > inp.tests.len() {
            return Ok(0);
        }
        inp.any = bop == 1;
        for i in 0..n {
            let idx = inp.ntests as usize;
            inp.ntests += 1;
            if !direct_test(&mut inp.tests[idx], pg_list_nth(bargs, i), natts)? {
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
    strip_relabel(host_op(17, when, 0, 5)?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_direct_inputs(
    inputs: *mut c_void,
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
            for i in 0..len {
                let inp = &mut *out.add(i as usize);
                let mut n = strip_relabel(pg_list_nth(p_u64(inputs), i))?;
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
                    let fid = host_op(13, n, 0, 0)? as u32;
                    let fargs = host_op(13, n, 0, 1)?;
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
                    let cr = ile_op(18, &[n])?;
                    let arg = cr[0];
                    let rty = cr[1] as u32;
                    if (rty != DATEOID && rty != JSONBOID)
                        || node_tag(arg)? != TAG_VAR
                        || var_fields(arg)?.0 != PG_OUTER_VAR
                        || host_op(6, arg, 0, 0)? as u32 != TEXTOID
                    {
                        return Ok(ptr::null_mut());
                    }
                    inp.spine_expr = true;
                    n = arg;
                }
                if node_tag(n)? == TAG_COALESCE {
                    let cargs = host_op(26, n, 0, 0)?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_arm_projection_raises(arm: *mut c_void) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let plan = ile_op(41, &[p_u64(arm), 2])?[0];
            let tl = ile_op(41, &[plan, 0])?[0];
            if host_op(8, tl, 0, 3)? != 0 {
                return Ok(true);
            }
            if node_tag(plan)? == HTAG_SUBQUERY_SCAN {
                let sub = ile_op(41, &[plan, 1])?[0];
                let stl = ile_op(41, &[sub, 0])?[0];
                return Ok(host_op(8, stl, 0, 3)? != 0);
            }
            Ok(false)
        })
    }
}

/* ---- 3. sift_agg_pct_cont_of, sift_agg_pct_disc_of ---- */

fn pct_frac_ok(a: u64) -> Result<bool, SiftError> {
    let r = ile_op(37, &[a, 9])?;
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
    a: *const c_void,
    expected_fnoid: u32,
    require_float8: bool,
    desc: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let fnoid = host_op(16, p_u64(a), 0, 0)? as u32;
        if fnoid != expected_fnoid || !pct_frac_ok(p_u64(a))? {
            return Ok(false);
        }
        let ord = ile_op(37, &[p_u64(a), 9])?[1];
        let sgc = pg_list_nth(ord, 0);
        let sortop = ile_op(37, &[sgc, 8])?[0] as u32;
        let mut is_desc = false;
        if !require_float8 || sortop != PG_FLOAT8_LESS_OP {
            let eqop = c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut is_desc))?;
            if eqop == 0 || (require_float8 && c_try(|| get_opcode(eqop))? != F_FLOAT8EQ as u32) {
                return Ok(false);
            }
        }
        if !desc.is_null() {
            *desc = is_desc;
        }
        Ok(true)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pct_cont_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe { pwt_pg_entry(|| agg_pct_of(a, F_PERCENTILE_CONT_FLOAT8_FLOAT8, true, desc)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pct_disc_of(a: *const c_void, desc: *mut bool) -> bool {
    unsafe { pwt_pg_entry(|| agg_pct_of(a, F_PERCENTILE_DISC_FLOAT8_ANYELEMENT, false, desc)) }
}

/* ---- 4. sift_agg_rows_given_k, sift_agg_offset_value, sift_agg_rows_totals_new ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_given_k(count: *const c_void, ec: *mut c_void) -> u32 {
    unsafe {
        pwt_pg_entry(|| {
            let l0 = pg_list_nth(p_u64(count), 0);
            let off = pg_list_nth(p_u64(count), 1);
            let e0 = c_try(|| ExecInitExpr(u64_p(l0), ptr::null_mut()))?;
            let r0 = plan_op(10, &[p_u64(e0), p_u64(ec)])?;
            let limit = r0[0] as i64;
            let limit_null = r0[1] != 0;
            let (skip, off_null) = if off == 0 {
                (0i64, true)
            } else {
                let e1 = c_try(|| ExecInitExpr(u64_p(off), ptr::null_mut()))?;
                let r1 = plan_op(10, &[p_u64(e1), p_u64(ec)])?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_totals_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            let totals = mcxt_alloc0(cx, size_of::<CSiftAggSpec>())?.cast::<CSiftAggSpec>();
            ptr::copy_nonoverlapping(spec, totals, 1);
            (*totals).nkeys = 0;
            (*totals).rows = false;
            (*totals).topk = 0;
            let naggs = (*spec).naggs;
            let desc = c_try(|| CreateTemplateTupleDesc(naggs))?;
            for j in 0..naggs {
                let rty = (*(*spec).agg.add(j as usize)).restype;
                c_try(|| TupleDescInitEntry(desc, (j + 1) as i16, ptr::null(), rty, -1, 0))?;
            }
            let _ = pg_op(13, &[0, p_u64(desc)])?;
            c_try(|| {
                crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                    totals.cast(),
                    cx.cast(),
                    desc,
                )
            })
            .map(|p| p.cast())
        })
    }
}

/* ---- 5. sift_two_hash_unique_for_exprs ---- */

#[repr(C)]
struct R3TwoHashPgHead {
    _cell_key: *mut c_void,
    _spine_key: *mut c_void,
    _eq: *mut c_void,
    _spine_eq: *mut c_void,
    _cell_hash: *mut c_void,
    _spine_hash: *mut c_void,
    _match: *mut c_void,
    econtext: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_unique_for_exprs(
    h_in: *mut CTwoHash,
    exprs: *mut c_void,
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
            let ectx = (*h.pg_keys.cast::<R3TwoHashPgHead>()).econtext;
            let tmp_cx = mcxt_create_small(h.cx, c"sift spine unique")?;
            let old = mcxt_switch(h.eval_cx);
            let res = (|| -> Result<bool, SiftError> {
                let mut es = Vec::with_capacity(n as usize);
                let mut eq_fn = Vec::with_capacity(n as usize);
                let mut h_fn = Vec::with_capacity(n as usize);
                let mut coll = Vec::with_capacity(n as usize);
                let mut len = Vec::with_capacity(n as usize);
                let mut byval = Vec::with_capacity(n as usize);
                for k in 0..n {
                    let e = pg_list_nth(p_u64(exprs), k);
                    let typid = host_op(6, e, 0, 0)? as u32;
                    // TYPECACHE_EQ_OPR_FINFO (0x20) | TYPECACHE_HASH_PROC_FINFO (0x80) = 0xA0
                    let tc = pg_op(4, &[u64::from(typid), 0xA0, 0, 0, 0])?;
                    let eq_oid = tc[1] as u32;
                    let hash_fi = u64_p::<c_void>(tc[5]);
                    if eq_oid == 0
                        || hash_fi.is_null()
                        || (*hash_fi.cast::<*const c_void>()).is_null()
                    {
                        continue;
                    }
                    let eq_copy = mcxt_alloc0(h.eval_cx, 64)?;
                    let _ = pg_op(
                        4,
                        &[u64::from(typid), 0x20, p_u64(eq_copy), p_u64(h.eval_cx), 1],
                    )?;
                    if (*eq_copy.cast::<*const c_void>()).is_null() {
                        continue;
                    }
                    let mut tl = 0i16;
                    let mut bv = false;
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
                let mut uniq = true;
                let mut eb = SiftErrBuf::zeroed();
                let mut brows = Vec::new();
                let mut chash = Vec::new();
                let mut vals = Vec::new();
                let mut nulls = Vec::new();
                let mut ht = Vec::new();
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
                    if m == 2 {
                        let mut eq = false;
                        let st = sift_r3_th_spine_rows_eq(
                            h_in.cast(),
                            h.row.add(brows[0] as usize).cast(),
                            h.row.add(brows[1] as usize).cast(),
                            &raw mut eq,
                            &raw mut eb,
                        );
                        if !st.is_ok() {
                            return Err(SiftError::from_err_buf(st, &eb));
                        }
                        if !eq {
                            continue;
                        }
                    }
                    mcxt_switch(tmp_cx);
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
                        let slot = sift_r3_th_store_slot(h_in.cast(), r.tuple);
                        let mut eh = 0u64;
                        for k in 0..nv {
                            let mut d = 0usize;
                            let mut isn = false;
                            let st = crate::agg::exec::leaf::sift_r3_tf_eval_expr(
                                ectx,
                                ptr::null_mut(),
                                slot,
                                es[k],
                                false,
                                &raw mut d,
                                &raw mut isn,
                                &raw mut eb,
                            );
                            if !st.is_ok() {
                                return Err(SiftError::from_err_buf(st, &eb));
                            }
                            nulls[p * nv + k] = isn;
                            let du = d as u64;
                            let v = if isn {
                                0
                            } else if byval[k] {
                                du
                            } else {
                                c_try(|| datumCopy(du, false, i32::from(len[k])))?
                            };
                            vals[p * nv + k] = v;
                            let hv = if isn {
                                0u64
                            } else {
                                u64::from(c_try(|| FunctionCall1Coll(h_fn[k], coll[k], v))? as u32)
                            };
                            eh = fold64(eh, hv);
                        }
                        let _ = plan_op(11, &[0, p_u64(ectx)])?;
                        chash[p] = fmix64(fold64(r.hash, eh));
                        let mut q = ht[(chash[p] as usize) & hm];
                        while q >= 0 {
                            let qu = q as usize;
                            let mut same = chash[qu] == chash[p];
                            if same {
                                let st = sift_r3_th_spine_rows_eq(
                                    h_in.cast(),
                                    ptr::from_ref(r).cast(),
                                    h.row.add(brows[qu] as usize).cast(),
                                    &raw mut same,
                                    &raw mut eb,
                                );
                                if !st.is_ok() {
                                    return Err(SiftError::from_err_buf(st, &eb));
                                }
                            }
                            let mut k = 0usize;
                            while same && k < nv {
                                let np = nulls[p * nv + k];
                                let nq = nulls[qu * nv + k];
                                same = if np || nq {
                                    np == nq
                                } else {
                                    c_try(|| {
                                        FunctionCall2Coll(
                                            eq_fn[k],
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
                    let _ = c_try(|| MemoryContextReset(tmp_cx.cast()));
                    mcxt_switch(h.eval_cx);
                }
                Ok(uniq)
            })();
            let _ = fast(6, p_u64(h.slot), 0, 0);
            mcxt_switch(old);
            let _ = c_try(|| MemoryContextReset(h.eval_cx.cast()));
            let _ = c_try(|| MemoryContextDelete(tmp_cx.cast()));
            res
        })
    }
}

/// Direct Rust C-ABI replacement for `sift_two_fold_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_new(
    spec: *const CSiftAggSpec,
    inputs: *mut c_void,
    econtext: *mut c_void,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
) -> *mut TwoFold {
    use crate::agg::exec::abi::vec::{
        CSiftBatchSel, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
        SVEC_NUM64, SVEC_NUM256,
    };
    use crate::agg::exec::{
        common::spec_nvec,
        consts::{SAGG_COUNT_STAR, SAGG_GROUPING},
    };
    use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD};

    unsafe {
        pwt_pg_entry(|| {
            let old = mcxt_switch(cx);
            let res = (|| -> Result<*mut TwoFold, SiftError> {
                let f = mcxt_alloc0(cx, size_of::<TwoFold>())?.cast::<TwoFold>();
                let sp = &*spec;
                let ninputs = fast(7, p_u64(inputs), 0, 0) as i32;
                (*f).group = c_try(|| {
                    crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                        spec.cast(),
                        cx.cast(),
                        desc,
                    )
                })?
                .cast();
                (*f).econtext = econtext;
                (*f).bcx =
                    c_try(|| sift_mem_allocset_create(cx.cast(), c"sift agg two cells".as_ptr()))?
                        .cast();
                (*f).ninputs = ninputs;
                let nin = ninputs.max(1) as usize;
                (*f).inp = mcxt_alloc0(cx, nin * size_of::<TwoIn>())?.cast::<TwoIn>();
                (*f).vec = mcxt_alloc0(cx, nin * size_of::<SiftVec>())?.cast::<SiftVec>();
                for idx in 0..(ninputs.max(0) as usize) {
                    let e = u64_p::<c_void>(fast(8, p_u64(inputs), idx as u64, 0));
                    let inp = &mut *(*f).inp.add(idx);
                    let typid = c_try(|| getBaseType(exprType(e)))?;
                    let vtype = crate::r3_apv_ffi::core_a::datum::sift_agg_vec_type_of(typid);
                    inp.typid = typid;
                    inp.vtype = vtype as i32;
                    c_try(|| get_typlenbyval(typid, &raw mut inp.typlen, &raw mut inp.typbyval))?;
                    inp.expr = c_try(|| ExecInitExpr(e, ptr::null_mut()))?;
                    let cell_sz = match vtype {
                        SVEC_BOOL => 1usize,
                        SVEC_I32 | SVEC_DICT32 => 4,
                        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
                        SVEC_NUM256 => 32,
                        _ => 16,
                    };
                    inp.data =
                        mcxt_alloc_aligned(cx, VEC_LEN * cell_sz + VEC_PAD, VEC_ALIGN, true)?;
                }
                let nk = sp.nkeys.max(1) as usize;
                let nv = spec_nvec(spec.cast()).max(1) as usize;
                (*f).keyvec = mcxt_alloc0(cx, nk * size_of::<*mut c_void>())?.cast();
                (*f).argvec = mcxt_alloc0(cx, nv * size_of::<*mut c_void>())?.cast();
                for i in 0..(sp.nkeys.max(0) as usize) {
                    let att = (*sp.key.add(i)).attno;
                    *(*f).keyvec.add(i) = (*f).vec.add((att - 1) as usize).cast();
                }
                for j in 0..(sp.naggs.max(0) as usize) {
                    let a = &*sp.agg.add(j);
                    if a.kind != SAGG_COUNT_STAR && a.kind != SAGG_GROUPING {
                        *(*f).argvec.add(j) = (*f).vec.add((a.arg.attno - 1) as usize).cast();
                    }
                }
                (*f).bs = mcxt_alloc_aligned(cx, size_of::<CSiftBatchSel>(), 64, true)?;
                Ok(f)
            })();
            mcxt_switch(old);
            res
        })
    }
}
