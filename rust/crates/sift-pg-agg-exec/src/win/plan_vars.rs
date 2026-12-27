//! Variable, sort-clause and pathkey tests of the window planner.

use crate::win::plan::WinPlan;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::consts::{INT4OID, INT8OID};
use crate::host::sift_agg_vec_type;

use crate::abi::par::{PWT_TAG_CONST, PWT_TAG_PARAM, PWT_TAG_VAR};
use crate::abi::pg_leaves::{
    c_try, get_equality_op_for_ordering_op, get_sortgroupclause_expr, lappend, list_concat_copy,
    list_len, list_nth_ptr, make_pathkeys_for_sortclauses, node_fields, node_tag, u64_p,
};
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::vexpr::host::sift_agg_col_order_ok;

use crate::win::plan_node::*;

/* ---- Planner ---- */

pub unsafe fn clause_var(
    root: *mut sift_abi::HostPlannerInfo,
    sgc: *mut c_void,
    relid: u32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: reads `root->parse->targetList` and fetches SortGroupClause expr.
    unsafe {
        let rtf = node_fields(19, root.cast())?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        let e = c_try(|| get_sortgroupclause_expr(sgc, u64_p(qf[2])))?;
        if node_tag(e) != PWT_TAG_VAR {
            return Ok(ptr::null_mut());
        }
        let vf = node_fields(0, e.cast())?;
        Ok(if (vf[0] as u32) == relid && vf[2] == 0 {
            e.cast()
        } else {
            ptr::null_mut()
        })
    }
}

pub unsafe fn sort_is(sgc: *const c_void, reverse: bool) -> Result<bool, SiftError> {
    let sf = node_fields(12, sgc)?;
    let sortop = sf[0] as u32;
    let nf = sf[1] != 0;
    let mut desc = false;
    // SAFETY: `get_equality_op_for_ordering_op` runs under `c_try`.
    let eq = unsafe { c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut desc)) }?;
    Ok(eq != 0 && desc == reverse && nf == reverse)
}

pub unsafe fn vars_of(
    p: &WinPlan,
    clauses: *const sift_abi::PgList,
    reverse: bool,
    out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel)?;
    let relid = rf[0] as u32;
    let n = list_len(clauses);
    // SAFETY: validates each clause is a plain Var in expected sort order.
    unsafe {
        for i in 0..n {
            let sgc = list_nth_ptr(clauses, i);
            let v = clause_var(p.root, sgc, relid)?;
            if v.is_null() || !sort_is(sgc, reverse)? {
                return Ok(false);
            }
            let vf = node_fields(0, v)?;
            if !c_try(|| sift_agg_col_order_ok(vf[3] as u32, vf[5] as u32, true))? {
                return Ok(false);
            }
            *out = c_try(|| lappend((*out).cast(), v))?.cast();
        }
    }
    Ok(true)
}

pub unsafe fn streamed_pathkeys(
    root: *mut sift_abi::HostPlannerInfo,
    wc: *const c_void,
    mode: i32,
) -> Result<*mut c_void, SiftError> {
    if mode == WIN_REGROUP {
        return Ok(ptr::null_mut());
    }
    let wcf = node_fields(11, wc)?;
    let pclause: *mut c_void = u64_p(wcf[1]);
    let oclause: *mut c_void = u64_p(wcf[2]);
    let np = list_len(pclause.cast());
    // SAFETY: verifies ascending partition clauses and builds pathkeys.
    unsafe {
        for i in 0..np {
            if !sort_is(list_nth_ptr(pclause.cast(), i), false)? {
                return Ok(ptr::null_mut());
            }
        }
        let rtf = node_fields(19, root.cast())?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        if list_len(u64_p(qf[5])) > 1 {
            let cat = c_try(|| list_concat_copy(pclause.cast(), oclause.cast()))?;
            return c_try(|| make_pathkeys_for_sortclauses(root, cat, u64_p(qf[2])));
        }
        Ok(u64_p(rtf[6]))
    }
}

pub unsafe fn int_vars(vars: *const sift_abi::PgList) -> Result<bool, SiftError> {
    let n = list_len(vars);
    for i in 0..n {
        let v = list_nth_ptr(vars, i);
        let vf = node_fields(0, v)?;
        let mut c: CSiftAggInCol = unsafe { core::mem::zeroed() };
        // SAFETY: `sift_agg_vec_type` is pure Rust.
        if !unsafe { sift_agg_vec_type(vf[3] as u32, vf[4] as i64 as i32, &raw mut c) }
            || !is_key_type(&c)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub unsafe fn count_node(n: *const c_void, plan_val: &mut i64) -> Result<bool, SiftError> {
    *plan_val = 1;
    let tag = node_tag(n.cast());
    if tag == PWT_TAG_PARAM {
        let pf = node_fields(2, n)?;
        let pt = pf[2] as u32;
        return Ok(pf[0] == 0 && (pt == INT4OID || pt == INT8OID));
    }
    if tag != PWT_TAG_CONST {
        return Ok(false);
    }
    let cf = node_fields(1, n)?;
    let ct = cf[0] as u32;
    if cf[1] != 0 || (ct != INT4OID && ct != INT8OID) {
        return Ok(false);
    }
    *plan_val = if ct == INT4OID {
        i64::from(cf[2] as i32)
    } else {
        cf[2] as i64
    };
    Ok(true)
}
