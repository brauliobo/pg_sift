use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod range_win;
#[cfg(feature = "host-pg")]
pub mod scope_summary;
use super::{bridge, u2p};
use crate::guard;
use crate::hooks::{sift_derived_plan_base_oid, sift_store_ops_may_own, store_ops_for_oid};
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, node_tags, read};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::{invoke, pg};
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::join::sift_scope_read_indexes;
use crate::plan::pb::exports::{sift_scope_legs, sift_scope_specs};
use crate::plan::rewrites::partition::sift_agg_index_as_parent;
use crate::plan::scope::dim_map::{sift_agg_scope_dim_pack, sift_agg_scope_dim_unpack};
use crate::plan::scope::keys_cube::keys::sift_agg_scope_bin_filter;
use crate::plan::scope::lookup_map::map_each::sift_agg_scope_const_lists_equal;
use crate::plan::scope::map_summary::sift_agg_scope_map_bin_filter;
use crate::plan::scope::periods::period_slot;
use crate::plan::scope::plan_path::sift_agg_scope_index_col;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type IndexOpt<'a> = Option<PgRef<'a, sys::IndexOptInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

pub fn is_marker(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let np = n.as_ptr();
    if node_tags(np, false).1 != 10 {
        return Ok(false);
    }
    let args = fd_ptr(np, FD_FUNCEXPR_ARGS);
    let fid = fd_get(np, FD_FUNCEXPR_FUNCID);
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
            hit = pg::walk_expr(n.cast(), holds_marker_walk as *mut PgNode, ptr::null_mut())? != 0;
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return true;
        }
        hit
    }
}
pub fn collect_legs_buf(ix: NodeOpt<'_>, out: &mut [[u64; 3]], cnt: &mut usize) -> Result<bool, SiftError> {
    let ix = ptr_of(ix);
    let ss = unsafe { pg_try_call(|| (sift_scope_specs(ix.cast())).cast::<PgNode>()) }?;
    if ss.is_null() {
        return Ok(false);
    }
    let nsp = fd_get(ss, FD_SIFTSCOPESPECS_N) as i64;
    let mut leg_buf = [0u64; 32]; // 2 * SiftScopeLeg (each <= 128 bytes)
    for o in 0..nsp {
        unsafe {
            let n = pg_try_call(|| sift_scope_legs(ix.cast(), o as i32, leg_buf.as_mut_ptr().cast()) as i64)?;
            for l in 0..n {
                if *cnt >= out.len() {
                    break;
                }
                let lg = leg_buf.as_mut_ptr().cast::<u8>().add((l as usize) * 48).cast::<PgNode>();
                out[*cnt] = [
                    fd_get(lg, FD_SIFTSCOPELEG_REL),
                    fd_get(lg, FD_SIFTSCOPELEG_VIA_REL),
                    fd_get(lg, FD_SIFTSCOPELEG_KEY),
                ];
                *cnt += 1;
            }
        }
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
    let group_p = ptr_of(group);
    let lrel = fd_get(group_p, FD_SIFTSCOPELEG_REL) as u32;
    let lkey = fd_get(group_p, FD_SIFTSCOPELEG_KEY) as i16;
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
