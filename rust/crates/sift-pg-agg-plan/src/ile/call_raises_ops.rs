use super::bounds::append_and_quals_impl;
use super::native;
use super::safety::planned_support_call_may_raise_impl;
use crate::abi::consts::BTEQUAL_STRATEGY;
use crate::guard::cstr_or_empty;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_CONST, TAG_LIST, TAG_OPEXPR, children_of, expr_type, list_len, list_nth, node_tag, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::consts::{
    F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4, F_INT4_INT2_OID as F_INT4_INT2,
    F_INT8_INT2_OID as F_INT8_INT2, F_INT8_INT4_OID as F_INT8_INT4,
};
use crate::plan::host::client;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{BOOLOID, FIRST_NORMAL_OID, INT4OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_INT4_NUMERIC: u32 = 1744;
use crate::plan::consts::F_INT8_NUMERIC;
const F_INT2_NUMERIC: u32 = 1783;
const TAG_AGGREG_OR_WINDOW: [i32; 9] = [1, 3, 12, 13, 14, 21, 23, 24, 60];
const CALL_RAISES_OPS_TAG_FROM_EXPR: i32 = 59;
const CALL_RAISES_OPS_TAG_JOIN_EXPR: i32 = 16;
use super::call_raises::*;
use crate::abi::consts::{ARRAY_SUBLINK, BTORDER_PROC};
fn nonconst_walk(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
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
pub(crate) fn unplanned_const_call_impl(
    fid: u32,
    args: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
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
pub fn sublink_accumulates_arrays_impl(kind: u32, coltype: u32) -> Result<bool, SiftError> {
    Ok(kind == ARRAY_SUBLINK && native::type_info_bool(5, u64::from(coltype))?)
}
pub fn hashed_test_raises_with(
    testexpr: *mut sift_abi::PgNode,
    mut raises: impl FnMut(u32, *mut sift_abi::PgNode, u32, u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let list = if native::expression_bool(testexpr, 14, 0)? {
        u64_ptr::<c_void>(native_ast::bool_args(testexpr.cast()))
    } else {
        (native::expression_ptr(testexpr, 12, 0)?).cast()
    };
    let mut r = false;
    for i in 0..list_len(list.cast())? {
        let t = list_nth(list.cast(), i)?;
        if node_tag(t)? != TAG_OPEXPR {
            continue;
        }
        let args = pg_fields::op_args(t.cast()).cast::<sift_abi::PgNode>();
        if list_len(args)? != 2 {
            continue;
        }
        let opno = pg_fields::operator(t.cast()) as u32;
        let hw = native::operators_raw(0, u64::from(opno), 0, 0, 0)?;
        if hw[0] == 0 {
            continue;
        }
        let cw = native::operators_raw(1, u64::from(opno), 0, 0, 0)?;
        if cw[0] == 0 {
            continue;
        }
        let icoll = pg_fields::op_collation(t.cast()) as u32;
        let a0 = list_nth(args, 0)?;
        let a1 = list_nth(args, 1)?;
        let l1 = native::expression_ptr(a0, 12, 0)?;
        let r1 = native::expression_ptr(a1, 12, 0)?;
        let r2 = native::expression_ptr(a1, 13, a1)?;
        let rhs_op = leaf::operator_function(cw[1])? as u32;
        r = r
            || raises(hw[1] as u32, l1, INT4OID, icoll)?
            || raises(hw[2] as u32, r1, INT4OID, icoll)?
            || raises(rhs_op, r2, BOOLOID, icoll)?;
    }
    Ok(r)
}
pub fn hashed_test_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sp: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let te = u64_ptr::<c_void>(fields::subplan((sp).cast())[4]);
    hashed_test_raises_with(te.cast(), |fid, args, ty, ic| {
        planned_support_call_may_raise_impl(root, fid, args, ty, ic)
    })
}
pub fn op_support_raises_with(
    op: *const sift_abi::PgNode,
    mut raises: impl FnMut(u32, *mut sift_abi::PgNode, u32, u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let opno = pg_fields::operator(op.cast()) as u32;
    let args = pg_fields::op_args(op.cast()).cast::<sift_abi::PgNode>();
    if opno < FIRST_NORMAL_OID || list_len(args)? != 2 {
        return Ok(false);
    }
    let l = list_nth(args, 0)?;
    let r = list_nth(args, 1)?;
    let icoll = pg_fields::op_collation(op.cast()) as u32;
    let mut raising = false;
    let hw = native::operators_raw(0, u64::from(opno), 0, 0, 0)?;
    if hw[0] != 0 {
        let l1 = native::expression_ptr(l, 12, 0)?;
        let r1 = native::expression_ptr(r, 12, 0)?;
        raising =
            raises(hw[1] as u32, l1, INT4OID, icoll)? || raises(hw[2] as u32, r1, INT4OID, icoll)?;
    }
    let tw = native::operators_raw(2, u64::from(opno), 0, 0, 0)?;
    let (lt, rt) = (tw[0], tw[1]);
    let fams = native::operators_ptr(3, u64::from(opno), 0, 0, 0)?;
    for i in 0..list_len(fams)? {
        let opf = client::list_oid(fams.cast(), i as i64);
        if !native::populated_bool(1, opf, 0)? {
            continue;
        }
        let p_lr = leaf::family_proc(opf, lt, rt, BTORDER_PROC)? as u32;
        let p_ll = leaf::family_proc(opf, lt, lt, BTORDER_PROC)? as u32;
        let p_rr = leaf::family_proc(opf, rt, rt, BTORDER_PROC)? as u32;
        let a_lr = native::expression_ptr(l, 13, r)?;
        let a_ll = native::expression_ptr(l, 13, l)?;
        let a_rr = native::expression_ptr(r, 13, r)?;
        raising = raising
            || raises(p_lr, a_lr, INT4OID, icoll)?
            || raises(p_ll, a_ll, INT4OID, icoll)?
            || raises(p_rr, a_rr, INT4OID, icoll)?;
    }
    Ok(raising)
}
fn collect_merge_ops(n: *mut PgList, ops: &mut Vec<*mut PgList>) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n.cast())? {
        CALL_RAISES_OPS_TAG_FROM_EXPR => {
            let w = fields::from_expr((n).cast());
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl.cast_const().cast())? {
                collect_merge_ops(list_nth(fl.cast_const().cast(), i)?.cast(), ops)?;
            }
            collect_merge_ops(u64_ptr(w[1]), ops)?;
        }
        CALL_RAISES_OPS_TAG_JOIN_EXPR => {
            let w = fields::join_expr((n).cast());
            collect_merge_ops(u64_ptr(w[1]), ops)?;
            collect_merge_ops(u64_ptr(w[2]), ops)?;
            collect_merge_ops(u64_ptr(w[3]), ops)?;
        }
        TAG_LIST => {
            for i in 0..list_len(n.cast())? {
                collect_merge_ops(list_nth(n.cast(), i)?.cast(), ops)?;
            }
        }
        _ if native::expression_bool(n.cast(), 14, 0)? => {
            let args = u64_ptr::<c_void>(native_ast::bool_args(n.cast()));
            for i in 0..list_len(args.cast_const().cast())? {
                collect_merge_ops(list_nth(args.cast_const().cast(), i)?.cast(), ops)?;
            }
        }
        TAG_OPEXPR => {
            let args = pg_fields::op_args(n.cast()).cast::<sift_abi::PgNode>();
            if list_len(args)? == 2 {
                let opno = pg_fields::operator(n.cast()) as u32;
                let lt = expr_type(list_nth(args, 0)?)?;
                if native_ast::mergeable(u32::from(opno), u32::from(lt))? != 0 {
                    ops.push(n);
                }
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn query_derives_raising_impl(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let jt = u64_ptr::<c_void>(fields::query((q.cast_mut()).cast())[3]);
    let mut ops = Vec::new();
    collect_merge_ops(jt.cast(), &mut ops)?;
    if ops.len() < 2 {
        return Ok(false);
    }
    let mut user = 0usize;
    for op in ops {
        let opno = pg_fields::operator(op.cast()) as u32;
        let args = pg_fields::op_args(op.cast()).cast::<sift_abi::PgNode>();
        let lt = expr_type(list_nth(args, 0)?)?;
        let rt = expr_type(list_nth(args, 1)?)?;
        let fams = native::operators_ptr(3, u64::from(opno), 0, 0, 0)?;
        for i in 0..list_len(fams)? {
            let opf = client::list_oid(fams.cast(), i as i64);
            if native::catalog_check_bool(3, opf)? || user_compared(lt, 0)? || user_compared(rt, 0)?
            {
                user += 1;
                break;
            }
        }
    }
    Ok(user >= 2)
}
pub unsafe fn agg_query_derives_raising(q: *const sift_abi::PgNode) -> bool {
    ile_pg_entry!(true, { query_derives_raising_impl(q) })
}
pub(crate) fn type_user_compared_impl(typid: u32) -> Result<bool, SiftError> {
    user_compared(typid, 0)
}
pub unsafe extern "C" fn agg_type_user_compared(typid: u32) -> bool {
    ile_pg_entry!(true, { type_user_compared_impl(typid) })
}
fn constant_pattern_match(
    name: &str,
    args: *mut sift_abi::PgNode,
    inputcollid: u32,
) -> Result<bool, SiftError> {
    let Some(op_idx) = REGEX_OPS.iter().position(|&s| s == name) else {
        return Ok(false);
    };
    if list_len(args)? != 2
        || inputcollid == 0
        || native_ast::deterministic(u32::from(inputcollid))? == 0
    {
        return Ok(false);
    }
    let p = list_nth(args, 1)?;
    if node_tag(p)? != TAG_CONST {
        return Ok(false);
    }
    let kv = pg_fields::const_info(p.cast());
    if kv as u32 != TEXTOID {
        return Ok(false);
    }
    if (kv >> 32) != 0 {
        return Ok(true);
    }
    native::regex_bool(p as *mut _, u64::from(op_idx >= 4), u64::from(inputcollid))
}
pub(crate) fn type_user_range_impl(typid: u32) -> Result<bool, SiftError> {
    user_range(typid)
}
#[derive(Debug)]
pub struct BuiltinCallRaisesQueriesImplArgs<'a0, 'a1> {
    pub name: &'a0 str,
    pub src: &'a1 str,
    pub args: *mut sift_abi::PgNode,
    pub result: u32,
    pub inputcollid: u32,
    pub quals: *mut sift_abi::PgNode,
    pub rtable: *mut PgList,
    pub queries: *mut PgList,
    pub ignore_bc_trunc: bool,
}
pub fn builtin_call_raises_queries_impl(
    BuiltinCallRaisesQueriesImplArgs {
        name,
        src,
        args,
        result,
        inputcollid,
        quals,
        rtable,
        queries,
        ignore_bc_trunc,
    }: BuiltinCallRaisesQueriesImplArgs<'_, '_>,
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
pub unsafe extern "C" fn agg_builtin_call_raises_queries(
    name: *const c_char,
    src: *const c_char,
    args: *mut sift_abi::PgNode,
    result: u32,
    inputcollid: u32,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
    ignore_bc_trunc: bool,
) -> bool {
    ile_pg_entry!(true, {
        let (nm, sr) = unsafe { (cstr_or_empty(name), cstr_or_empty(src)) };
        builtin_call_raises_queries_impl(BuiltinCallRaisesQueriesImplArgs {
            name: nm,
            src: sr,
            args,
            result,
            inputcollid,
            quals,
            rtable,
            queries,
            ignore_bc_trunc,
        })
    })
}
#[derive(Debug)]
pub struct ExtCallRaisesImplArgs {
    pub fid: u32,
    pub args: *mut sift_abi::PgNode,
    pub result: u32,
    pub inputcollid: u32,
    pub fixed_args: bool,
    pub quals: *mut sift_abi::PgNode,
    pub rtable: *mut PgList,
    pub queries: *mut PgList,
    pub ignore_bc_trunc: bool,
}
pub fn ext_call_raises_impl(
    ExtCallRaisesImplArgs {
        fid,
        args,
        result,
        inputcollid,
        fixed_args,
        quals,
        rtable,
        queries,
        ignore_bc_trunc,
    }: ExtCallRaisesImplArgs,
) -> Result<c_int, SiftError> {
    let cat_jbo = native::catalog_raw()?[2] as u32;
    if cat_jbo == 0 || fid != cat_jbo {
        return Ok(-1);
    }
    if !fixed_args {
        return Ok(1);
    }
    Ok(c_int::from(builtin_call_raises_queries_impl(
        BuiltinCallRaisesQueriesImplArgs {
            name: "json_build_object",
            src: "json_build_object",
            args,
            result,
            inputcollid,
            quals,
            rtable,
            queries,
            ignore_bc_trunc,
        },
    )?))
}
pub fn inner_quals_impl(n: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut q: *mut PgList = ptr::null_mut();
    match node_tag(n)? {
        CALL_RAISES_OPS_TAG_FROM_EXPR => {
            let w = fields::from_expr((n).cast());
            q = append_and_quals_impl(q, u64_ptr(w[1]))?.cast();
            let fl = u64_ptr::<c_void>(w[0]);
            for i in 0..list_len(fl.cast_const().cast())? {
                let iq = inner_quals_impl(list_nth(fl.cast_const().cast(), i)?)?;
                q = append_and_quals_impl(q, iq)?.cast();
            }
        }
        CALL_RAISES_OPS_TAG_JOIN_EXPR => {
            let w = fields::join_expr((n).cast());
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
pub unsafe extern "C" fn agg_inner_quals(n: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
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
pub unsafe fn agg_btree_pair_user_proc(opf: u32, lt: u32, rt: u32) -> bool {
    ile_pg_entry!(true, { btree_pair_user_proc_impl(opf, lt, rt) })
}
