use crate::hooks::{sift_agg_pct_cont_of, sift_agg_pct_disc_of};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::pack;
use crate::plan::host::{invoke, operations, pg};
use core::ptr;
use sift_abi::PgNode;
#[cfg(feature = "host-pg")]
pub mod executor;
#[cfg(feature = "host-pg")]
pub mod star_lazy;
#[cfg(feature = "host-pg")]
pub mod star_leaves;
use super::{op_e, u2p};
use crate::hooks::{
    agg_osa_takes, sift_agg_pipe_finish, sift_approx_fold_vec_row, sift_approx_vec_ok,
    sift_mem_init, sift_mem_release_os, sift_mem_trim_os, sift_mem_used, sift_store_ops_for_oid,
};
use crate::ile::keys_src::sift_agg_source_enter;
use crate::ile::util::sift_agg_rel_open;
use crate::plan::bridge::shells::{
    sift_star_dim_finish, sift_star_dim_free, sift_star_intersect_empty, sift_star_intersect_pushes,
};
use crate::plan::bridge::shells_spill::{
    sift_star_radix_fit, sift_star_radix_free, sift_star_radix_load, sift_star_radix_new,
    sift_star_radix_put, sift_star_radix_spill_dim, sift_star_radix_stream_nulls,
};
use crate::plan::dim::cache::sift_dimcache_stamped;
use crate::plan::dim::keyed_open::{sift_dimcache_keyed_close, sift_dimcache_keyed_open};
use crate::plan::dim::plan::{
    sift_dimcache_find, sift_dimcache_keep, sift_dimcache_read_cx, sift_dimcache_try,
};
use crate::plan::expr::lower::{
    sift_agg_input_add_value, sift_agg_input_bind, sift_agg_input_init_rel,
    sift_agg_input_init_table,
};
use crate::plan::fuse::exec_safety::{agg_lookup_skip_unsafe, sift_agg_subplan_is_quiet};
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, node_tags, read};
use crate::plan::host::externs::sift_ap_s1_cb;
use crate::plan::host::fields::*;
use crate::plan::join::lookup_found::{
    sift_agg_found_flat_map, sift_agg_found_open, sift_agg_found_serves,
};
use crate::plan::join::shared_dim::{
    sift_agg_shared_dim_abort, sift_agg_shared_dim_cx, sift_agg_shared_dim_open,
    sift_agg_shared_dim_publish,
};
use crate::plan::order::osa::{
    agg_mode_finish, agg_mode_free, agg_mode_new, agg_mode_take, agg_osa_hold, agg_osa_put,
    agg_osa_release, agg_osa_take,
};
use crate::plan::pb::exports::join::{
    sift_star_lazy_match_const_col, sift_star_lazy_match_index_keys_at,
    sift_star_lazy_resolve_ios_var, sift_star_lazy_rewrite_ios_expr, sift_star_lazy_set_index,
};
use crate::plan::scope::scan_shell::{sift_star_read_of, sift_star_shape_of, sift_star_take_row};
use crate::plan::star::exec::{sift_star_dim_add, sift_star_dim_add_key};
use core::ffi::{CStr, c_void};
use sift_host::SiftError;
pub fn fake_agg_state(a0: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0], i = [1]);
        Ok(op_e(operations::star_build, 6, ap)?.aggregate.cast())
    };
    Ok(value? as usize as u64)
}
pub fn fold_approx_row(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr_u16(
        sift_approx_fold_vec_row as *mut PgNode,
        a0,
        a1,
        a2 as usize as *mut PgNode,
        a3,
    )?;
    Ok(())
}
pub fn sort_comparator(a0: *mut PgNode, a1: *mut PgNode, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(ap, p = [a0, a1], u[1] = [a2]);
    let r = op_e(operations::star_build, 4, ap)?;
    Ok((r.action, r.final_fn))
}
pub fn osa_takes(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(agg_osa_takes as *mut PgNode, a0, a1)
}
pub fn aggregate_transition_state(a0: *mut PgNode) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut PgNode, SiftError> = {
        let md = fd_get(a0, FD_AGGGENAGG_MODE);
        let ns = fd_get(a0, FD_AGGGENAGG_NSID);
        let iv = fd_get(a0, FD_AGGGENAGG_INITVAL);
        let dr = fd_ptr(a0, FD_AGGGENAGG_DIR);
        out[1..4].copy_from_slice(&[md, ns, iv]);
        Ok(dr)
    };
    out[0] = value? as usize as u64;
    Ok((out[1], out[2], out[3]))
}
pub fn set_current_set(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    fd_set(a0, FD_AGGGENAGG_NSID, (a1) as usize as u64);
    Ok(())
}
pub fn mode_take(a0: *mut PgNode, a1: *mut PgNode, a2: u64) -> Result<u64, SiftError> {
    invoke::bool_ptr_u32_u64(agg_mode_take as *mut PgNode, a0, (a1) as usize as u64, a2)
}
pub fn aggregate_properties(a0: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        let rbv = fd_get(a0, FD_AGGGENAGG_RBYVAL);
        let rl = fd_get(a0, FD_AGGGENAGG_RLEN);
        let inl = fd_get(a0, FD_AGGGENAGG_INITNULL);
        let tt = fd_get(a0, FD_AGGGENAGG_TRANSTYPE);
        let st = fd_get(a0, FD_AGGGENAGG_STRICT);
        let hc = fd_get(a0, FD_AGGGENAGG_HAS_COMBINE);
        let srt = fd_ptr(a0, FD_AGGGENAGG_SORT);
        ap.aggregate = a0.cast();
        let ex = op_e(operations::star_build, 6, ap)?;
        out[1..4].copy_from_slice(&[
            rbv | ((rl as u16 as u64) << 16) | (inl << 32),
            tt,
            st | (ex.action << 1) | (hc << 2) | (ex.final_fn << 3),
        ]);
        Ok(srt)
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn grouping_set_count(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0],
        u[1] = [(a1) as usize as u64, 0, 0],
        i = [(-1_i64)]
    );
    let r = op_e(operations::star_build, 5, ap)?;
    Ok(r.action)
}
pub fn grouping_set_info(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(ap, p = [a0], u[1] = [(a1) as usize as u64, a2, 0], i = [0]);
    let r = op_e(operations::star_build, 5, ap)?;
    out[1..4].copy_from_slice(&[(r.aggregate) as usize as u64, r.final_fn, r.combine_fn]);
    out[0] = r.action;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn next_set_state(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0], u[1] = [(a1) as usize as u64, a2, a3], i = [1]);
        let r = op_e(operations::star_build, 5, ap)?;
        if r.action != 0 {
            out[1] = r.final_fn;
            Ok(r.aggregate.cast())
        } else {
            Ok(ptr::null_mut())
        }
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1]))
}
pub fn mode_finish(a0: *mut PgNode, a1: *mut PgNode, a2: u64, a3: u64) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr_u32(
        agg_mode_finish as *mut PgNode,
        a0,
        a1,
        a2 as usize as *mut PgNode,
        a3,
    )?;
    Ok(())
}
pub fn osa_put(a1: *mut PgNode, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    invoke::bool_ptr_u32_ptr_ptr(
        agg_osa_put as *mut PgNode,
        a1,
        a2,
        a3 as usize as *mut PgNode,
        a4 as usize as *mut PgNode,
    )
}
pub fn osa_hold(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(agg_osa_hold as *mut PgNode, a0, a1)?;
    fd_set(a1, FD_AGGGENAGG_NSID, 0);
    Ok(())
}
pub fn copy_transition_value(a0: *mut PgNode, a1: *mut PgNode, a2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0, a1, a2 as usize as *mut PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [{ a2 }, { 0 }, 0],
        i = [0, 0]
    );
    Ok(op_e(operations::star_build, 1, ap)?.action)
}
pub fn reset_mode_table(a0: *mut PgNode) -> Result<(), SiftError> {
    let md = fd_ptr(a0, FD_AGGGENAGG_MODE);
    if !md.is_null() {
        invoke::void_ptr(agg_mode_free as *mut PgNode, md)?;
    }
    fd_set_ptr(a0, FD_AGGGENAGG_SORT, ptr::null_mut::<PgNode>());
    fd_set_ptr(a0, FD_AGGGENAGG_MODE, ptr::null_mut::<PgNode>());
    Ok(())
}
pub fn open_mode_table(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    fd_set_ptr(a0, FD_AGGGENAGG_SORT, a1);
    let md = invoke::ptr_ptr_ptr_int(
        agg_mode_new as *mut PgNode,
        a0,
        a2 as usize as *mut PgNode,
        a3,
    )?;
    fd_set_ptr(a0, FD_AGGGENAGG_MODE, md);
    Ok(())
}
pub fn set_transition_argument(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0, a1, a2 as usize as *mut PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [{ a2 }, { a3 }, a4],
        i = [1, 0]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn call_transition(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a5: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0, a1, a2 as usize as *mut PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [{ a2 }, { 0 }, 0],
        i = [2, a5 as i64]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn call_combine(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0, a1, a2 as usize as *mut PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [{ a3 }, { a4 }, a4],
        i = [3, a5 as i64]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn begin_final_call(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0, a1, a2 as usize as *mut PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [{ 0 }],
        i = [0]
    );
    let r = op_e(operations::star_build, 2, ap)?;
    out[1..3].copy_from_slice(&[r.final_fn, r.combine_fn]);
    out[0] = r.action;
    Ok((out[0], out[1], out[2]))
}
fn final_step(
    agg: *mut PgNode,
    generic: *mut PgNode,
    target: u64,
    value: u64,
    step: i64,
) -> Result<crate::plan::host::operations::ApStarBuild, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(
        ap,
        p = [agg, generic, u2p(target)],
        u[1] = [value],
        i = [step]
    );
    op_e(operations::star_build, 2, ap)
}
pub fn set_final_argument(
    agg: *mut PgNode,
    generic: *mut PgNode,
    index: u64,
) -> Result<u64, SiftError> {
    Ok(final_step(agg, generic, index, index, 1)?.action)
}
pub fn call_final(
    agg: *mut PgNode,
    generic: *mut PgNode,
    target: u64,
    count: u64,
) -> Result<(u64, u64), SiftError> {
    let result = final_step(agg, generic, target, count, 2)?;
    Ok((result.action, result.final_fn))
}
pub fn expanded(a0: *mut PgNode) -> Result<u64, SiftError> {
    let ap = pg::expanded((a0) as usize as u64)?;
    Ok(ap)
}
pub fn serialize_state(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(ap, p = [a0, a1, u2p(a3)], u[1] = [a2], i = [0]);
    let r = op_e(operations::star_build, 3, ap)?;
    r.aggregate;
    r.action;
    Ok(())
}
pub fn take_ordered_state(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<u64, SiftError> {
    let value: Result<*mut PgNode, SiftError> = invoke::ptr_ptr_ptr_ptr_ptr(
        agg_osa_take as *mut PgNode,
        a0,
        a1,
        a2 as usize as *mut PgNode,
        a3 as usize as *mut PgNode,
    )
    .map(|value| value);
    Ok(value? as usize as u64)
}
pub fn deserialize_state(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(ap, p = [a0, a1, u2p(a2)], u[1] = [a2], i = [1]);
    let r = op_e(operations::star_build, 3, ap)?;
    Ok((r.action, (r.aggregate) as usize as u64))
}
pub fn osa_release(a0: *mut PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    invoke::void_ptr(agg_osa_release as *mut PgNode, a0)?;
    pack!(ap, p = [field_pointer(a0, FD_AGGGENAGG_CX)], i = [5]);
    op_e(operations::star_exec, 1, ap)?;
    Ok(())
}
pub fn open_generic_aggregate(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0, a1], u[1] = [a2, a3]);
        Ok(op_e(operations::star_build, 0, ap)?.aggregate.cast())
    };
    Ok(value? as usize as u64)
}
pub fn set_direct_argument(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    let dr = fd_ptr(a0, FD_AGGGENAGG_DIR);
    let dn = fd_ptr(a0, FD_AGGGENAGG_DIRNULL);
    arr_rw(dr, 8, (a1) as usize as u64, true, a2);
    arr_rw(dn, 1, (a1) as usize as u64, true, u64::from(a3 != 0));
    Ok(())
}
pub fn approx_vec_ok(a0: *mut PgNode) -> Result<(), SiftError> {
    let ok = invoke::bool_ptr(sift_approx_vec_ok as *mut PgNode, a0)?;
    fd_set(a0, FD_AGGGENAGG_HLL_VEC, ok);
    Ok(())
}
pub fn sort_properties(a0: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    let rf = fd_ptr(a0, FD_AGGGENAGG_REF);
    let ord = fd_get(a0, FD_AGGGENAGG_ORDERED);
    let dist = fd_get(a0, FD_AGGGENAGG_DISTINCT);
    let rbv = fd_get(a0, FD_AGGGENAGG_RBYVAL);
    ap.aggregate = a0.cast();
    let ex = op_e(operations::star_build, 6, ap)?;
    let varies = ex.combine_fn != 0;
    let ty0 = ex.serialize_fn;
    let fnoid = fd_get(rf, FD_AGGREF_AGGFNOID);
    let da = fd_ptr(rf, FD_AGGREF_AGGDIRECTARGS);
    let dd = fd_ptr(rf, FD_AGGREF_AGGDISTINCT);
    let ao = fd_get(rf, FD_AGGREF_AGGORDER);
    let mut pd = false;
    let w = fnoid == 3984 && varies; // F_MODE == 3984
    let pc = varies
        && invoke::bool_ptr_ptr(
            sift_agg_pct_cont_of as *mut PgNode,
            rf,
            (&raw mut pd).cast(),
        )? != 0;
    let pdisc = !pc
        && varies
        && invoke::bool_ptr_ptr(
            sift_agg_pct_disc_of as *mut PgNode,
            rf,
            (&raw mut pd).cast(),
        )? != 0;
    let cut = if pc || pdisc || dist != 0 {
        0
    } else {
        let mut ca = crate::plan::host::operations::ApStarBuild::default();
        ca.aggregate = rf.cast();
        ca.kind = 2;
        op_e(operations::star_build, 6, ca)?.action
    };
    Ok((
        u64::from(w)
            | (u64::from(pc) << 1)
            | (u64::from(pdisc) << 2)
            | (u64::from(pd) << 3)
            | (u64::from((pc || pdisc) && ty0 == 701) << 4)
            | (dist << 5)
            | (rbv << 6),
        if pc || pdisc {
            let c0 = list_node(da.cast(), 0);
            read::const_value(c0)
        } else {
            0.0f64.to_bits()
        },
        cut,
        if ord != 0 && !w && !pc && !pdisc {
            0
        } else if !dd.is_null() {
            (dd) as usize as u64
        } else {
            ao
        },
    ))
}
pub fn sort_key(a0: *mut PgNode, a1: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut PgNode, SiftError> = {
        let so = fd_get(a0, FD_SORTGROUPCLAUSE_SORTOP);
        let eo = fd_get(a0, FD_SORTGROUPCLAUSE_EQOP);
        let nf = fd_get(a0, FD_SORTGROUPCLAUSE_NULLS_FIRST);
        let ap = pg::sort_tle(a0, a1)?;
        let tle = ap;
        out[1..4].copy_from_slice(&[
            so | (eo << 32),
            crate::plan::host::client::fd_get(tle, crate::plan::host::fields::FD_TARGETENTRY_EXPR),
            nf,
        ]);
        Ok(tle)
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn operator_info(a0: *mut PgNode) -> Result<u64, SiftError> {
    let ap = pg::operator_info((a0) as usize as u64)?;
    Ok(ap.function)
}
fn scan_state(a0: *mut PgNode, kind: i64) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let args = crate::plan::host::operations::ApStarExec::default()
        .ptrs((a0,))
        .with_i(&[kind]);
    let r = op_e(operations::star_exec, 2, args)?;
    out[1..].copy_from_slice(&[r.state.cast(), r.input.cast(), r.context.cast()]);
    out[0] = (r.action as usize as *mut PgNode).cast();
    Ok(out)
}
