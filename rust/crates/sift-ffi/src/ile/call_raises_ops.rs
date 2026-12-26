//! Rust implementation of `agg_exec_call_raises.c` (builtin/extension function
//! raise safety, user-compared types, regex/jsonb/calendar safety, hashed-test
//! and op-support checks, and `agg_inner_quals`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{BOOLOID, FIRST_NORMAL_OID, INT4OID, TEXTOID};
use sift_agg_vexpr::agg_root::is_raising_builtin_name as call_is_raising_name;
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::ile_pg_entry;
use crate::r3_core_ffi::host_cb::pg_op;

use super::bounds::append_and_quals_impl;
use super::pg_leaf::{
    TAG_CONST, TAG_LIST, TAG_OPEXPR, children_of, expr_type, ile_op, ile_op_bool, ile_op_ptr,
    ile_op_raw, list_len, list_nth, node_tag, ptr_u64, u64_ptr,
};
use super::safety::planned_support_call_may_raise_impl;

#[allow(unused_imports)]
use crate::abi::consts::BTEQUAL_STRATEGY;

const F_FLOAT8_FLOAT4: u32 = 311;
const F_INT4_INT2: u32 = 313;
const F_INT8_INT4: u32 = 481;
const F_INT8_INT2: u32 = 754;
const F_INT4_NUMERIC: u32 = 1744;
const F_INT8_NUMERIC: u32 = 1779;
const F_INT2_NUMERIC: u32 = 1783;

const TAG_AGGREG_OR_WINDOW: [i32; 9] = [1, 3, 12, 13, 14, 21, 23, 24, 60];
const TAG_FROM_EXPR: i32 = 59;
const TAG_JOIN_EXPR: i32 = 16;

use super::call_raises::*;
use crate::abi::consts::{ARRAY_SUBLINK, BTORDER_PROC};
fn nonconst_walk(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if TAG_AGGREG_OR_WINDOW.contains(&node_tag(n)?) {
        return Ok(true);
    }
    for ch in children_of(n, 0, 0)? {
        if nonconst_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_unplanned_const_call(fid: u32, args: *mut c_void) -> bool {
    ile_pg_entry!(false, {
        if nonconst_walk(args)? {
            return Ok(false);
        }
        let widen = list_len(args)? == 1
            && node_tag(list_nth(args, 0)?)? == TAG_CONST
            && matches!(
                fid,
                F_INT8_INT4
                    | F_INT8_INT2
                    | F_INT4_INT2
                    | F_INT2_NUMERIC
                    | F_INT4_NUMERIC
                    | F_INT8_NUMERIC
                    | F_FLOAT8_FLOAT4
            );
        Ok(!widen)
    })
}

pub(crate) fn sublink_accumulates_arrays_impl(kind: u32, coltype: u32) -> Result<bool, SiftError> {
    Ok(kind == ARRAY_SUBLINK && ile_op_bool(111, &[5, u64::from(coltype)])?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_sublink_accumulates_arrays(kind: u32, coltype: u32) -> bool {
    ile_pg_entry!(false, { sublink_accumulates_arrays_impl(kind, coltype) })
}

pub type AggSupportRaisesFn = unsafe extern "C" fn(u32, *mut c_void, u32, u32, *mut c_void) -> bool;

pub(crate) fn hashed_test_raises_with(
    testexpr: *mut c_void,
    mut raises: impl FnMut(u32, *mut c_void, u32, u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let list = if ile_op_bool(38, &[ptr_u64(testexpr), 14])? {
        u64_ptr::<c_void>(pg_op(14, ptr_u64(testexpr), 0, 1)?)
    } else {
        ile_op_ptr(38, &[ptr_u64(testexpr), 12])?
    };
    let mut r = false;
    for i in 0..list_len(list)? {
        let t = list_nth(list, i)?;
        if node_tag(t)? != TAG_OPEXPR {
            continue;
        }
        let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(t), 0, 1)?);
        if list_len(args)? != 2 {
            continue;
        }
        let opno = pg_op(12, ptr_u64(t), 0, 0)? as u32;
        let hw = ile_op_raw(114, &[0, u64::from(opno)])?;
        if hw[0] == 0 {
            continue;
        }
        let cw = ile_op_raw(114, &[1, u64::from(opno)])?;
        if cw[0] == 0 {
            continue;
        }
        let icoll = pg_op(12, ptr_u64(t), 0, 2)? as u32;
        let a0 = list_nth(args, 0)?;
        let a1 = list_nth(args, 1)?;
        let l1 = ile_op_ptr(38, &[ptr_u64(a0), 12])?;
        let r1 = ile_op_ptr(38, &[ptr_u64(a1), 12])?;
        let r2 = ile_op_ptr(38, &[ptr_u64(a1), 13, ptr_u64(a1)])?;
        let rhs_op = ile_op(122, &[cw[1]])? as u32;
        r = r
            || raises(hw[1] as u32, l1, INT4OID, icoll)?
            || raises(hw[2] as u32, r1, INT4OID, icoll)?
            || raises(rhs_op, r2, BOOLOID, icoll)?;
    }
    Ok(r)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_hashed_test_raises(
    testexpr: *mut c_void,
    raises: AggSupportRaisesFn,
    cx: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        hashed_test_raises_with(testexpr, |fid, args, ty, ic| {
            // SAFETY: caller provides valid callback `raises` and `cx`.
            Ok(unsafe { raises(fid, args, ty, ic, cx) })
        })
    })
}

pub(crate) fn hashed_test_may_raise_impl(
    root: *mut c_void,
    sp: *mut c_void,
) -> Result<bool, SiftError> {
    let te = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(sp), 13])?[4]);
    hashed_test_raises_with(te, |fid, args, ty, ic| {
        planned_support_call_may_raise_impl(root, fid, args, ty, ic)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_hashed_test_may_raise(root: *mut c_void, sp: *mut c_void) -> bool {
    ile_pg_entry!(true, { hashed_test_may_raise_impl(root, sp) })
}

pub(crate) fn op_support_raises_with(
    op: *const c_void,
    mut raises: impl FnMut(u32, *mut c_void, u32, u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let opno = pg_op(12, ptr_u64(op), 0, 0)? as u32;
    let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(op), 0, 1)?);
    if opno < FIRST_NORMAL_OID || list_len(args)? != 2 {
        return Ok(false);
    }
    let l = list_nth(args, 0)?;
    let r = list_nth(args, 1)?;
    let icoll = pg_op(12, ptr_u64(op), 0, 2)? as u32;
    let mut raising = false;
    let hw = ile_op_raw(114, &[0, u64::from(opno)])?;
    if hw[0] != 0 {
        let l1 = ile_op_ptr(38, &[ptr_u64(l), 12])?;
        let r1 = ile_op_ptr(38, &[ptr_u64(r), 12])?;
        raising =
            raises(hw[1] as u32, l1, INT4OID, icoll)? || raises(hw[2] as u32, r1, INT4OID, icoll)?;
    }
    let tw = ile_op_raw(114, &[2, u64::from(opno)])?;
    let (lt, rt) = (tw[0], tw[1]);
    let fams = ile_op_ptr(114, &[3, u64::from(opno)])?;
    for i in 0..list_len(fams)? {
        let opf = ile_op(38, &[ptr_u64(fams), 10, i as u64])?;
        if !ile_op_bool(115, &[1, opf])? {
            continue;
        }
        let p_lr = ile_op(114, &[4, opf, lt, rt, BTORDER_PROC])? as u32;
        let p_ll = ile_op(114, &[4, opf, lt, lt, BTORDER_PROC])? as u32;
        let p_rr = ile_op(114, &[4, opf, rt, rt, BTORDER_PROC])? as u32;
        let a_lr = ile_op_ptr(38, &[ptr_u64(l), 13, ptr_u64(r)])?;
        let a_ll = ile_op_ptr(38, &[ptr_u64(l), 13, ptr_u64(l)])?;
        let a_rr = ile_op_ptr(38, &[ptr_u64(r), 13, ptr_u64(r)])?;
        raising = raising
            || raises(p_lr, a_lr, INT4OID, icoll)?
            || raises(p_ll, a_ll, INT4OID, icoll)?
            || raises(p_rr, a_rr, INT4OID, icoll)?;
    }
    Ok(raising)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_op_support_raises(
    op: *const c_void,
    raises: AggSupportRaisesFn,
    cx: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        op_support_raises_with(op, |fid, args, ty, ic| {
            // SAFETY: caller provides valid `raises` and `cx`.
            Ok(unsafe { raises(fid, args, ty, ic, cx) })
        })
    })
}

fn collect_merge_ops(n: *mut c_void, ops: &mut Vec<*mut c_void>) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_FROM_EXPR => {
            let w = ile_op_raw(37, &[ptr_u64(n), 0])?;
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl)? {
                collect_merge_ops(list_nth(fl, i)?, ops)?;
            }
            collect_merge_ops(u64_ptr(w[1]), ops)?;
        }
        TAG_JOIN_EXPR => {
            let w = ile_op_raw(37, &[ptr_u64(n), 1])?;
            collect_merge_ops(u64_ptr(w[1]), ops)?;
            collect_merge_ops(u64_ptr(w[2]), ops)?;
            collect_merge_ops(u64_ptr(w[3]), ops)?;
        }
        TAG_LIST => {
            for i in 0..list_len(n)? {
                collect_merge_ops(list_nth(n, i)?, ops)?;
            }
        }
        _ if ile_op_bool(38, &[ptr_u64(n), 14])? => {
            let args = u64_ptr::<c_void>(pg_op(14, ptr_u64(n), 0, 1)?);
            for i in 0..list_len(args)? {
                collect_merge_ops(list_nth(args, i)?, ops)?;
            }
        }
        TAG_OPEXPR => {
            let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(n), 0, 1)?);
            if list_len(args)? == 2 {
                let opno = pg_op(12, ptr_u64(n), 0, 0)? as u32;
                let lt = expr_type(list_nth(args, 0)?)?;
                if pg_op(25, u64::from(opno), u64::from(lt), 4)? != 0 {
                    ops.push(n);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn query_derives_raising_impl(q: *const c_void) -> Result<bool, SiftError> {
    let jt = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(q), 17])?[3]);
    let mut ops = Vec::new();
    collect_merge_ops(jt, &mut ops)?;
    if ops.len() < 2 {
        return Ok(false);
    }
    let mut user = 0usize;
    for op in ops {
        let opno = pg_op(12, ptr_u64(op), 0, 0)? as u32;
        let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(op), 0, 1)?);
        let lt = expr_type(list_nth(args, 0)?)?;
        let rt = expr_type(list_nth(args, 1)?)?;
        let fams = ile_op_ptr(114, &[3, u64::from(opno)])?;
        for i in 0..list_len(fams)? {
            let opf = ile_op(38, &[ptr_u64(fams), 10, i as u64])?;
            if ile_op_bool(115, &[3, opf])? || user_compared(lt, 0)? || user_compared(rt, 0)? {
                user += 1;
                break;
            }
        }
    }
    Ok(user >= 2)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_query_derives_raising(q: *const c_void) -> bool {
    ile_pg_entry!(true, { query_derives_raising_impl(q) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_type_user_compared(typid: u32) -> bool {
    ile_pg_entry!(true, { user_compared(typid, 0) })
}

fn constant_pattern_match(
    name: &str,
    args: *mut c_void,
    inputcollid: u32,
) -> Result<bool, SiftError> {
    let Some(op_idx) = REGEX_OPS.iter().position(|&s| s == name) else {
        return Ok(false);
    };
    if list_len(args)? != 2 || inputcollid == 0 || pg_op(25, u64::from(inputcollid), 0, 15)? == 0 {
        return Ok(false);
    }
    let p = list_nth(args, 1)?;
    if node_tag(p)? != TAG_CONST {
        return Ok(false);
    }
    let kv = pg_op(11, ptr_u64(p), 0, 0)?;
    if kv as u32 != TEXTOID {
        return Ok(false);
    }
    if (kv >> 32) != 0 {
        return Ok(true);
    }
    ile_op_bool(
        118,
        &[
            2,
            ptr_u64(p),
            u64::from(op_idx >= 4),
            u64::from(inputcollid),
        ],
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_call_is_raising_name(name: *const c_char) -> bool {
    // SAFETY: `name` is nullable or a valid C string.
    call_is_raising_name(unsafe { cstr_or_empty(name) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_type_user_range(typid: u32) -> bool {
    ile_pg_entry!(true, { user_range(typid) })
}

pub(crate) fn builtin_call_raises_queries_impl(
    name: &str,
    src: &str,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    let mut raises = !constant_pattern_match(src, args, inputcollid)?
        && (user_range(result)?
            || name_raises(name, args, quals, rtable, queries, ignore_bc_trunc)?
            || (name != src && name_raises(src, args, quals, rtable, queries, ignore_bc_trunc)?));
    for i in 0..list_len(args)? {
        let et = expr_type(list_nth(args, i)?)?;
        raises |= user_compared(et, 0)?;
    }
    Ok(raises)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_builtin_call_raises_queries(
    name: *const c_char,
    src: *const c_char,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> bool {
    ile_pg_entry!(true, {
        // SAFETY: `name` and `src` are valid C strings.
        let (nm, sr) = unsafe { (cstr_or_empty(name), cstr_or_empty(src)) };
        builtin_call_raises_queries_impl(
            nm,
            sr,
            args,
            result,
            inputcollid,
            quals,
            rtable,
            queries,
            ignore_bc_trunc,
        )
    })
}

pub(crate) fn ext_call_raises_impl(
    fid: u32,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    fixed_args: bool,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> Result<c_int, SiftError> {
    let cat_jbo = ile_op_raw(107, &[])?[2] as u32;
    if cat_jbo == 0 || fid != cat_jbo {
        return Ok(-1);
    }
    if !fixed_args {
        return Ok(1);
    }
    Ok(c_int::from(builtin_call_raises_queries_impl(
        "json_build_object",
        "json_build_object",
        args,
        result,
        inputcollid,
        quals,
        rtable,
        queries,
        ignore_bc_trunc,
    )?))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_ext_call_raises(
    fid: u32,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    fixed_args: bool,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> c_int {
    ile_pg_entry!(1, {
        ext_call_raises_impl(
            fid,
            args,
            result,
            inputcollid,
            fixed_args,
            quals,
            rtable,
            queries,
            ignore_bc_trunc,
        )
    })
}

pub(crate) fn inner_quals_impl(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut q: *mut c_void = ptr::null_mut();
    match node_tag(n)? {
        TAG_FROM_EXPR => {
            let w = ile_op_raw(37, &[ptr_u64(n), 0])?;
            q = append_and_quals_impl(q, u64_ptr(w[1]))?;
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl)? {
                let iq = inner_quals_impl(list_nth(fl, i)?)?;
                q = append_and_quals_impl(q, iq)?;
            }
        }
        TAG_JOIN_EXPR => {
            let w = ile_op_raw(37, &[ptr_u64(n), 1])?;
            if w[0] == 0 {
                let lq = inner_quals_impl(u64_ptr(w[1]))?;
                let rq = inner_quals_impl(u64_ptr(w[2]))?;
                q = append_and_quals_impl(q, lq)?;
                q = append_and_quals_impl(q, rq)?;
                q = append_and_quals_impl(q, u64_ptr(w[3]))?;
            }
        }
        _ => {}
    }
    if q.is_null() {
        Ok(ptr::null_mut())
    } else if list_len(q)? == 1 {
        list_nth(q, 0)
    } else {
        ile_op_ptr(34, &[0, ptr_u64(q)])
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_inner_quals(n: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { inner_quals_impl(n) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_btree_pair_user_proc(opf: u32, lt: u32, rt: u32) -> bool {
    ile_pg_entry!(true, {
        if !ile_op_bool(115, &[1, u64::from(opf)])? {
            return Ok(false);
        }
        let eq = ile_op(
            123,
            &[
                u64::from(opf),
                u64::from(lt),
                u64::from(rt),
                BTEQUAL_STRATEGY,
            ],
        )? as u32;
        let (mut lhash, mut rhash) = (0u32, 0u32);
        if eq != 0 {
            let hw = ile_op_raw(114, &[0, u64::from(eq)])?;
            if hw[0] != 0 {
                lhash = hw[1] as u32;
                rhash = hw[2] as u32;
            }
        }
        let eq_code = if eq != 0 {
            ile_op(122, &[u64::from(eq)])? as u32
        } else {
            0
        };
        let ord_proc = ile_op(
            114,
            &[
                4,
                u64::from(opf),
                u64::from(lt),
                u64::from(rt),
                BTORDER_PROC,
            ],
        )? as u32;
        Ok((eq != 0 && eq_code >= FIRST_NORMAL_OID)
            || lhash >= FIRST_NORMAL_OID
            || rhash >= FIRST_NORMAL_OID
            || ord_proc >= FIRST_NORMAL_OID)
    })
}
