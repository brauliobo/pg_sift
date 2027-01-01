use crate::abi::par::{PWT_TAG_CONST, PWT_TAG_PARAM, PWT_TAG_VAR};
use crate::abi::pg_leaves::{
    c_try, get_equality_op_for_ordering_op, get_sortgroupclause_expr, lappend, list_concat_copy, list_len,
    make_pathkeys_for_sortclauses, node_fields, node_tag, u64_p,
};
use crate::consts::{INT4OID, INT8OID};
use crate::host::sift_agg_vec_type;
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::vexpr::host::col_order_ok;
use crate::win::plan::WinPlan;
use crate::win::plan_node::*;
use core::ffi::c_void;
use sift_abi::HostPlannerInfo;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::zero::FromZeros;
/* ---- Planner ---- */
pub fn clause_var<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    sgc: PgRef<'a, c_void>,
    relid: u32,
) -> Result<Option<PgRef<'a, c_void>>, SiftError> {
    unsafe {
        let rtf = node_fields(19, root.as_ptr().cast())?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        let e = c_try(|| get_sortgroupclause_expr(sgc.as_ptr().cast(), u64_p(qf[2])))?;
        if node_tag(e) != PWT_TAG_VAR {
            return Ok(None);
        }
        let vf = node_fields(0, e.cast())?;
        Ok(if (vf[0] as u32) == relid && vf[2] == 0 { PgRef::from_raw(e.cast()) } else { None })
    }
}
pub fn sort_is(sgc: PgRef<'_, c_void>, reverse: bool) -> Result<bool, SiftError> {
    let sf = node_fields(12, sgc.as_ptr().cast())?;
    let sortop = sf[0] as u32;
    let nf = sf[1] != 0;
    let mut desc = false;
    let eq = unsafe { c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut desc)) }?;
    Ok(eq != 0 && desc == reverse && nf == reverse)
}
pub fn vars_of<'a>(
    p: &WinPlan<'a>,
    clauses: PgListRef<'a, c_void>,
    reverse: bool,
    out: &mut PgListRef<'a, c_void>,
) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel().as_ptr().cast())?;
    let relid = rf[0] as u32;
    unsafe {
        for sgc in clauses.iter().flatten() {
            let Some(v) = clause_var(p.root(), sgc, relid)? else {
                return Ok(false);
            };
            if !sort_is(sgc, reverse)? {
                return Ok(false);
            }
            let vf = node_fields(0, v.as_ptr().cast())?;
            if !col_order_ok(vf[3] as u32, vf[5] as u32, true)? {
                return Ok(false);
            }
            let next = c_try(|| lappend(out.as_ptr().cast(), v.as_ptr()))?;
            *out = PgListRef::from_raw(next.cast());
        }
    }
    Ok(true)
}
pub fn streamed_pathkeys<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    wc: PgRef<'a, c_void>,
    mode: i32,
) -> Result<PgListRef<'a, c_void>, SiftError> {
    if mode == WIN_REGROUP {
        return Ok(PgListRef::NIL);
    }
    let wcf = node_fields(11, wc.as_ptr().cast())?;
    let pclause: PgListRef<'a, c_void> = unsafe { PgListRef::from_raw(u64_p(wcf[1])) };
    let oclause: *mut sift_abi::PgList = u64_p(wcf[2]);
    unsafe {
        for pc in pclause.iter().flatten() {
            if !sort_is(pc, false)? {
                return Ok(PgListRef::NIL);
            }
        }
        let rtf = node_fields(19, root.as_ptr().cast())?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        if list_len(u64_p(qf[5])) > 1 {
            let cat = c_try(|| list_concat_copy(pclause.as_ptr().cast(), oclause.cast()))?;
            let pks = c_try(|| make_pathkeys_for_sortclauses(root.as_ptr(), cat, u64_p(qf[2])))?;
            return Ok(PgListRef::from_raw(pks.cast()));
        }
        Ok(PgListRef::from_raw(u64_p(rtf[6])))
    }
}
pub fn int_vars(vars: PgListRef<'_, c_void>) -> Result<bool, SiftError> {
    unsafe {
        for v in vars.iter().flatten() {
            let vf = node_fields(0, v.as_ptr().cast())?;
            let mut c: CSiftAggInCol = FromZeros::new_zeroed();
            if !(sift_agg_vec_type(vf[3] as u32, vf[4] as i64 as i32, &raw mut c)) || !is_key_type(&c) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn count_node(n: PgRef<'_, c_void>, plan_val: &mut i64) -> Result<bool, SiftError> {
    *plan_val = 1;
    let tag = node_tag(n.as_ptr().cast());
    if tag == PWT_TAG_PARAM {
        let pf = node_fields(2, n.as_ptr().cast())?;
        let pt = pf[2] as u32;
        return Ok(pf[0] == 0 && (pt == INT4OID || pt == INT8OID));
    }
    if tag != PWT_TAG_CONST {
        return Ok(false);
    }
    let cf = node_fields(1, n.as_ptr().cast())?;
    let ct = cf[0] as u32;
    if cf[1] != 0 || (ct != INT4OID && ct != INT8OID) {
        return Ok(false);
    }
    *plan_val = if ct == INT4OID { i64::from(cf[2] as i32) } else { cf[2] as i64 };
    Ok(true)
}
