use crate::pg::NodeOpt;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;
use super::{bridge, u2p};
use crate::guard;
use crate::plan::host::client::{arr_rw, list_length, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use crate::plan::node::explain::sift_agg_deparse_planning;

use crate::plan::pb::core::{scope_legs_rs, scope_specs_rs};
use crate::plan::scope::dim_map::pack_dimensions;
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys::pg as sys;

pub fn is_marker(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let np = n.as_ptr();
    if node_tags(np, false).1 != 10 {
        return Ok(false);
    }
    let np_func_expr = planner_node::<pg_type::FuncExpr>(&np);
    let args = np_func_expr.and_then(|v| Child::node_opt(v.args())).as_ptr();
    let fid = np_func_expr.map(|v| v.funcid()).unwrap_or_default() as u64;
    if list_length(args.cast()) != 4 {
        return Ok(false);
    }
    let fa = pg::function_info(fid)?;
    if fa.name.is_null() || unsafe { CStr::from_ptr(fa.name.cast()) }.to_bytes() != b"in_scope" {
        return Ok(false);
    }
    let ns = pg::namespace(c"sift".as_ptr() as *mut PgNode)?;
    Ok(fa.namespace == ns)
}
pub unsafe extern "C" fn holds_marker_walk(
    n: *mut c_void,
    _ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if n.is_null() {
            return false;
        }
        let mut hit = false;
        let rc = guard::run_ffi(err, || {
            if is_marker(PgRef::from_raw(n.cast()))? {
                hit = true;
                return Ok(());
            }
            hit = pg::walk_expr(n.cast(), holds_marker_walk, ptr::null_mut())? != 0;
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return true;
        }
        hit
    }
}
fn collect_legs(index: &sift_abi::HostRel, out: &mut Vec<(u32, u32, i16)>) -> Result<bool, SiftError> {
    use sift_pg_base::zero::FromZeros;
    let Some(specs) = scope_specs_rs(index)? else { return Ok(false) };
    let count = unsafe { (*specs.as_ptr().cast::<super::abi::ScopeDeclarations>()).n };
    for ord in 0..count {
        let mut legs = FromZeros::new_zeroed();
        let n = scope_legs_rs(index, ord, &mut legs)?;
        out.extend(legs.iter().take(n as usize).map(|leg| (leg.rel, leg.via_rel, leg.key)));
    }
    Ok(true)
}
pub(crate) fn union_column(query: Option<PgRef<'_, sys::Query>>, group: NodeOpt<'_>) -> i64 {
    let Some(query) = query else {
        return 0;
    };
    let Some(so) = query.set_operations().and_then(PgRef::cast::<sys::SetOperationStmt>) else {
        return 0;
    };
    let Some(rtr) = so.larg().and_then(PgRef::cast::<sys::RangeTblRef>) else {
        return 0;
    };
    let Some(aq) = query
        .rtable()
        .get((rtr.rtindex() as usize).wrapping_sub(1))
        .and_then(PgRef::cast::<sys::RangeTblEntry>)
        .and_then(|rte| rte.subquery())
    else {
        return 0;
    };
    let Some(leg) = (unsafe { group.as_ptr().cast::<crate::plan::abi::scope::CSiftScopeLeg>().as_ref() }) else {
        return 0;
    };
    let (lkey, lrel) = (leg.key, leg.rel);
    let art = aq.rtable();
    for te in aq.target_list().of::<sys::TargetEntry>() {
        if let Some(v) = te.expr().and_then(PgRef::cast::<sys::Var>)
            && v.varattno() == lkey
            && let Some(vr) = art.get((v.varno() as usize).wrapping_sub(1)).and_then(PgRef::cast::<sys::RangeTblEntry>)
            && vr.relid() == lrel
        {
            return i64::from(te.resno());
        }
    }
    0
}
use crate::pg::planner_node;
use crate::plan::fields::Child;

use sift_pg_sys::pg as pg_type;
