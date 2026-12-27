//! Rust implementation of `agg_exec_call_raises.c` (builtin/extension function
//! raise safety, user-compared types, regex/jsonb/calendar safety, hashed-test
//! and op-support checks, and `agg_inner_quals`).

use super::native;
use crate::ile::leaf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{BOOLOID, FIRST_NORMAL_OID, INT4OID, TEXTOID};
use sift_agg_vexpr::agg_root::is_raising_builtin_name as call_is_raising_name;
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::hooks::pg_op;
use crate::ile_pg_entry;

use super::bounds::append_and_quals_impl;
use super::safety::planned_support_call_may_raise_impl;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_LIST;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::children_of;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

use crate::abi::consts::BTEQUAL_STRATEGY;

use crate::plan::consts::F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4;
use crate::plan::consts::F_INT4_INT2_OID as F_INT4_INT2;
use crate::plan::consts::F_INT8_INT2_OID as F_INT8_INT2;
use crate::plan::consts::F_INT8_INT4_OID as F_INT8_INT4;
const F_INT4_NUMERIC: u32 = 1744;
use crate::plan::consts::F_INT8_NUMERIC;
const F_INT2_NUMERIC: u32 = 1783;

const TAG_AGGREG_OR_WINDOW: [i32; 9] = [1, 3, 12, 13, 14, 21, 23, 24, 60];
const CALL_RAISES_OPS_TAG_FROM_EXPR: i32 = 59;
const CALL_RAISES_OPS_TAG_JOIN_EXPR: i32 = 16;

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

pub(crate) fn unplanned_const_call_impl(fid: u32, args: *mut c_void) -> Result<bool, SiftError> {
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
}

pub unsafe fn agg_unplanned_const_call(fid: u32, args: *mut c_void) -> bool {
    ile_pg_entry!(false, { unplanned_const_call_impl(fid, args) })
}

pub fn sublink_accumulates_arrays_impl(kind: u32, coltype: u32) -> Result<bool, SiftError> {
    Ok(kind == ARRAY_SUBLINK && native::type_info_bool(5, u64::from(coltype))?)
}

pub unsafe fn agg_sublink_accumulates_arrays(kind: u32, coltype: u32) -> bool {
    ile_pg_entry!(false, { sublink_accumulates_arrays_impl(kind, coltype) })
}

pub type AggSupportRaisesFn = unsafe extern "C" fn(u32, *mut c_void, u32, u32, *mut c_void) -> bool;

pub fn hashed_test_raises_with(
    testexpr: *mut c_void,
    mut raises: impl FnMut(u32, *mut c_void, u32, u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let list = if native::expression_bool(ptr_u64(testexpr), 14, 0)? {
        u64_ptr::<c_void>(pg_op(14, ptr_u64(testexpr), 0, 1)?)
    } else {
        native::expression_ptr(ptr_u64(testexpr), 12, 0)?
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
        let hw = native::operators_raw(0, u64::from(opno), 0, 0, 0)?;
        if hw[0] == 0 {
            continue;
        }
        let cw = native::operators_raw(1, u64::from(opno), 0, 0, 0)?;
        if cw[0] == 0 {
            continue;
        }
        let icoll = pg_op(12, ptr_u64(t), 0, 2)? as u32;
        let a0 = list_nth(args, 0)?;
        let a1 = list_nth(args, 1)?;
        let l1 = native::expression_ptr(ptr_u64(a0), 12, 0)?;
        let r1 = native::expression_ptr(ptr_u64(a1), 12, 0)?;
        let r2 = native::expression_ptr(ptr_u64(a1), 13, ptr_u64(a1))?;
        let rhs_op = leaf::operator_function(cw[1])? as u32;
        r = r
            || raises(hw[1] as u32, l1, INT4OID, icoll)?
            || raises(hw[2] as u32, r1, INT4OID, icoll)?
            || raises(rhs_op, r2, BOOLOID, icoll)?;
    }
    Ok(r)
}

pub unsafe fn agg_hashed_test_raises(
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

pub fn hashed_test_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sp: *mut c_void,
) -> Result<bool, SiftError> {
    let te = u64_ptr::<c_void>(fields::subplan(ptr_u64(sp))[4]);
    hashed_test_raises_with(te, |fid, args, ty, ic| {
        planned_support_call_may_raise_impl(root, fid, args, ty, ic)
    })
}

pub unsafe fn agg_hashed_test_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    sp: *mut c_void,
) -> bool {
    ile_pg_entry!(true, { hashed_test_may_raise_impl(root, sp) })
}

pub fn op_support_raises_with(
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
    let hw = native::operators_raw(0, u64::from(opno), 0, 0, 0)?;
    if hw[0] != 0 {
        let l1 = native::expression_ptr(ptr_u64(l), 12, 0)?;
        let r1 = native::expression_ptr(ptr_u64(r), 12, 0)?;
        raising =
            raises(hw[1] as u32, l1, INT4OID, icoll)? || raises(hw[2] as u32, r1, INT4OID, icoll)?;
    }
    let tw = native::operators_raw(2, u64::from(opno), 0, 0, 0)?;
    let (lt, rt) = (tw[0], tw[1]);
    let fams = native::operators_ptr(3, u64::from(opno), 0, 0, 0)?;
    for i in 0..list_len(fams)? {
        let opf = crate::plan::host::client::list_oid(fams.cast(), i as i64);
        if !native::populated_bool(1, opf, 0)? {
            continue;
        }
        let p_lr = leaf::family_proc(opf, lt, rt, BTORDER_PROC)? as u32;
        let p_ll = leaf::family_proc(opf, lt, lt, BTORDER_PROC)? as u32;
        let p_rr = leaf::family_proc(opf, rt, rt, BTORDER_PROC)? as u32;
        let a_lr = native::expression_ptr(ptr_u64(l), 13, ptr_u64(r))?;
        let a_ll = native::expression_ptr(ptr_u64(l), 13, ptr_u64(l))?;
        let a_rr = native::expression_ptr(ptr_u64(r), 13, ptr_u64(r))?;
        raising = raising
            || raises(p_lr, a_lr, INT4OID, icoll)?
            || raises(p_ll, a_ll, INT4OID, icoll)?
            || raises(p_rr, a_rr, INT4OID, icoll)?;
    }
    Ok(raising)
}

pub unsafe fn agg_op_support_raises(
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

fn collect_merge_ops(
    n: *mut sift_abi::PgList,
    ops: &mut Vec<*mut sift_abi::PgList>,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n.cast())? {
        CALL_RAISES_OPS_TAG_FROM_EXPR => {
            let w = fields::from_expr(ptr_u64(n));
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl)? {
                collect_merge_ops(list_nth(fl, i)?.cast(), ops)?;
            }
            collect_merge_ops(u64_ptr(w[1]), ops)?;
        }
        CALL_RAISES_OPS_TAG_JOIN_EXPR => {
            let w = fields::join_expr(ptr_u64(n));
            collect_merge_ops(u64_ptr(w[1]), ops)?;
            collect_merge_ops(u64_ptr(w[2]), ops)?;
            collect_merge_ops(u64_ptr(w[3]), ops)?;
        }
        TAG_LIST => {
            for i in 0..list_len(n.cast())? {
                collect_merge_ops(list_nth(n.cast(), i)?.cast(), ops)?;
            }
        }
        _ if native::expression_bool(ptr_u64(n), 14, 0)? => {
            let args = u64_ptr::<c_void>(pg_op(14, ptr_u64(n), 0, 1)?);
            for i in 0..list_len(args)? {
                collect_merge_ops(list_nth(args, i)?.cast(), ops)?;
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

pub fn query_derives_raising_impl(q: *const c_void) -> Result<bool, SiftError> {
    let jt = u64_ptr::<c_void>(fields::query(ptr_u64(q))[3]);
    let mut ops = Vec::new();
    collect_merge_ops(jt.cast(), &mut ops)?;
    if ops.len() < 2 {
        return Ok(false);
    }
    let mut user = 0usize;
    for op in ops {
        let opno = pg_op(12, ptr_u64(op), 0, 0)? as u32;
        let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(op), 0, 1)?);
        let lt = expr_type(list_nth(args, 0)?)?;
        let rt = expr_type(list_nth(args, 1)?)?;
        let fams = native::operators_ptr(3, u64::from(opno), 0, 0, 0)?;
        for i in 0..list_len(fams)? {
            let opf = crate::plan::host::client::list_oid(fams.cast(), i as i64);
            if native::catalog_check_bool(3, opf)? || user_compared(lt, 0)? || user_compared(rt, 0)?
            {
                user += 1;
                break;
            }
        }
    }
    Ok(user >= 2)
}

pub unsafe extern "C" fn agg_query_derives_raising(q: *const c_void) -> bool {
    ile_pg_entry!(true, { query_derives_raising_impl(q) })
}

pub(crate) fn type_user_compared_impl(typid: u32) -> Result<bool, SiftError> {
    user_compared(typid, 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_type_user_compared(typid: u32) -> bool {
    ile_pg_entry!(true, { type_user_compared_impl(typid) })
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
    native::regex_bool(p as *mut _, u64::from(op_idx >= 4), u64::from(inputcollid))
}

pub unsafe fn agg_call_is_raising_name(name: *const c_char) -> bool {
    // SAFETY: `name` is nullable or a valid C string.
    call_is_raising_name(unsafe { cstr_or_empty(name) })
}

pub(crate) fn type_user_range_impl(typid: u32) -> Result<bool, SiftError> {
    user_range(typid)
}

pub unsafe fn agg_type_user_range(typid: u32) -> bool {
    ile_pg_entry!(true, { type_user_range_impl(typid) })
}

pub fn builtin_call_raises_queries_impl(
    name: &str,
    src: &str,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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

pub fn ext_call_raises_impl(
    fid: u32,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    fixed_args: bool,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
    ignore_bc_trunc: bool,
) -> Result<c_int, SiftError> {
    let cat_jbo = native::catalog_raw()?[2] as u32;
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

pub unsafe fn agg_ext_call_raises(
    fid: u32,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    fixed_args: bool,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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

pub fn inner_quals_impl(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut q: *mut sift_abi::PgList = ptr::null_mut();
    match node_tag(n)? {
        CALL_RAISES_OPS_TAG_FROM_EXPR => {
            let w = fields::from_expr(ptr_u64(n));
            q = append_and_quals_impl(q, u64_ptr(w[1]))?.cast();
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl)? {
                let iq = inner_quals_impl(list_nth(fl, i)?)?;
                q = append_and_quals_impl(q, iq)?.cast();
            }
        }
        CALL_RAISES_OPS_TAG_JOIN_EXPR => {
            let w = fields::join_expr(ptr_u64(n));
            if w[0] == 0 {
                let lq = inner_quals_impl(u64_ptr(w[1]))?;
                let rq = inner_quals_impl(u64_ptr(w[2]))?;
                q = append_and_quals_impl(q, lq)?.cast();
                q = append_and_quals_impl(q, rq)?.cast();
                q = append_and_quals_impl(q, u64_ptr(w[3]))?.cast();
            }
        }
        _ => {}
    }
    if q.is_null() {
        Ok(ptr::null_mut())
    } else if list_len(q.cast())? == 1 {
        list_nth(q.cast(), 0)
    } else {
        native::boolean_ptr(0, q as *mut _)
    }
}

pub unsafe extern "C" fn agg_inner_quals(n: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), { inner_quals_impl(n) })
}

pub(crate) fn btree_pair_user_proc_impl(opf: u32, lt: u32, rt: u32) -> Result<bool, SiftError> {
    if !native::populated_bool(1, u64::from(opf), 0)? {
        return Ok(false);
    }
    let eq = native::opfamily_member(
        u64::from(opf),
        u64::from(lt),
        u64::from(rt),
        BTEQUAL_STRATEGY,
    )? as u32;
    let (mut lhash, mut rhash) = (0u32, 0u32);
    if eq != 0 {
        let hw = native::operators_raw(0, u64::from(eq), 0, 0, 0)?;
        if hw[0] != 0 {
            lhash = hw[1] as u32;
            rhash = hw[2] as u32;
        }
    }
    let eq_code = if eq != 0 {
        leaf::operator_function(u64::from(eq))? as u32
    } else {
        0
    };
    let ord_proc = native::operators(
        4,
        u64::from(opf),
        u64::from(lt),
        u64::from(rt),
        BTORDER_PROC,
    )? as u32;
    Ok((eq != 0 && eq_code >= FIRST_NORMAL_OID)
        || lhash >= FIRST_NORMAL_OID
        || rhash >= FIRST_NORMAL_OID
        || ord_proc >= FIRST_NORMAL_OID)
}

pub unsafe extern "C" fn agg_btree_pair_user_proc(opf: u32, lt: u32, rt: u32) -> bool {
    ile_pg_entry!(true, { btree_pair_user_proc_impl(opf, lt, rt) })
}
