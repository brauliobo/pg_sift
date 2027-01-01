use crate::hooks::{sift_scope_fact_oid, sift_scope_pairs_multiset, sift_store_ops_require};
use crate::ile::host_spec;
use crate::ile::util::sift_agg_force_price;
use crate::pg::NodeOpt;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use crate::plan::join::pg::p_u64;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::card::{
    sift_agg_card_group_estimate, sift_agg_scope_index_advice, sift_agg_scope_join_cost,
};
use crate::plan::pb::exports::join::{
    sift_agg_scope_out_float_sum_has_nan, sift_agg_scope_spec_pack, sift_agg_scope_union_key_col,
    sift_scope_read_indexes,
};
use crate::plan::pb::exports::{sift_agg_arm_priced, sift_agg_group_exprs_of};
use crate::plan::rewrites::offset_sums::distinct_key_of_row_impl;
use crate::plan::rewrites::partition::sift_agg_leaf_attno_of;
use crate::plan::scope::route_cache::sift_agg_scope_route_free;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
unsafe extern "C" {
    static sift_agg_scope_why_subselect: *const core::ffi::c_char;
}
pub unsafe fn spec_pairs_multiset(target: NodeOpt<'_>, value0: u64) -> Result<u64, SiftError> {
    let ss = (crate::plan::pb::core::scope_specs_rs(unsafe { &*target.as_ptr().cast::<sift_abi::HostRel>() })?)
        .cast::<PgNode>();
    let sp = crate::pg::node_ptr(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, value0, false, 0));
    unsafe { pg_try_call(|| sift_scope_pairs_multiset(&*target.as_ptr().cast(), &*sp.cast())) }.map(u64::from)
}
pub fn spec_count(target: *mut PgNode) -> Result<u64, SiftError> {
    let ss = (crate::plan::pb::core::scope_specs_rs(unsafe { &*target.cast::<sift_abi::HostRel>() })?).cast::<PgNode>();
    Ok(if ss.is_null() { 0 } else { fd_get(ss, FD_SIFTSCOPESPECS_N) })
}
pub fn spec_key_name(target: *mut PgNode, value0: u64) -> Result<*const core::ffi::c_char, SiftError> {
    let ss = (crate::plan::pb::core::scope_specs_rs(unsafe { &*target.cast::<sift_abi::HostRel>() })?).cast::<PgNode>();
    let sp = p_u64::<c_void>(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, value0, false, 0));
    Ok(crate::plan::host::client::fd_ptr(sp.cast_const().cast(), FD_SIFTSCOPESPEC_KEY_NAME).cast())
}
pub fn free_spec(target: *mut PgNode) -> Result<(), SiftError> {
    if !target.is_null() {
        let ext = fd_ptr(target, FD_SIFTAGGSPEC_EXT);
        let rt = fd_ptr(target, FD_SIFTAGGSPEC_ROUTE);
        if !ext.is_null() {
            let _ = pg::free(ext)?;
        }
        if !rt.is_null() {
            unsafe {
                pg_try_call(|| {
                    sift_agg_scope_route_free(rt.cast());
                })
            }?;
        }
        let _ = pg::free(target)?;
    }
    Ok(())
}
pub fn why_subselect() -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_agg_scope_why_subselect as *mut PgNode })
}
pub fn store_ops_require(target: u64, value0: u64) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| sift_store_ops_require(target as u32, value0 != 0) as *mut PgNode) }
}
pub fn scope_legs(target: *mut PgNode, value0: u64, value1: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::core::scope_legs_rs(
        unsafe { &*target.cast::<sift_abi::HostRel>() },
        value0 as i32,
        value1.cast(),
    )? as i64 as u64)
}
pub fn dim_cost(target: *mut PgNode, value0: *mut PgNode, value1: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::read_plan::export_dim_cost(target.cast(), value0.cast(), value1.cast())?.to_bits())
}
pub fn scope_union_key_col(target: *mut PgNode, value0: *mut PgNode) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_union_key_col(PgRef::from_raw(target.cast()), PgRef::from_raw(value0.cast())) }
        .map(|v| i64::from(v) as u64)
}
pub fn const_array_len(target: *mut PgNode) -> Result<u64, SiftError> {
    Ok((crate::plan::pb::card_prune::export_const_array_len(target.cast())? as u32) as i64 as u64)
}
pub fn card_group_estimate(
    target: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: NodeOpt<'_>,
    value3: u64,
) -> Result<u64, SiftError> {
    unsafe {
        sift_agg_card_group_estimate(
            target,
            PgRef::from_raw(value0.as_ptr().cast()),
            PgRef::from_raw(value1.as_ptr().cast()),
            value2,
            f64::from_bits(value3),
        )
    }
    .map(f64::to_bits)
}
pub fn group_exprs_of(target: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| (sift_agg_group_exprs_of(target.as_ptr().cast())).cast::<PgNode>()) }
}
pub fn quals_sel(target: NodeOpt<'_>, value0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_scan::quals_sel_rs(target.as_ptr().cast(), value0.as_ptr().cast(), 0 as i32)?.to_bits())
}
pub fn scope_spec_pack(target: *const PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| (sift_agg_scope_spec_pack(target as *mut _)).cast::<PgNode>()) }
}
pub fn spec_pack(target: *const PgNode) -> Result<*mut PgNode, SiftError> {
    host_spec::spec_pack_impl(target.cast())
}
pub fn force_price(target: *mut PgNode) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_agg_force_price(target.cast());
        })
    }?;
    Ok(())
}
pub fn normal_cost(target: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::rules_cte::export_normal_cost(target.cast(), -1.0f64)?.to_bits())
}
pub fn arm_priced(target: NodeOpt<'_>, value0: u64, value1: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_agg_arm_priced(target.as_ptr().cast(), f64::from_bits(value0), f64::from_bits(value1));
        })
    }?;
    Ok(())
}
pub fn scope_spec_unpack(target: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::pb::range_win::scope_spec_unpack_rs(target.cast_const().cast())?.cast::<PgNode>())
}
pub fn vn_rewrite_tlist_opts(target: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    crate::plan::expr::compile::vn_rewrite_tlist_opts_impl(target.as_ptr().cast(), true)
}
pub fn vn_rewrite_aggs_opts(target: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(target.as_ptr().cast(), true)?.cast::<PgNode>())
}
pub fn scope_out_float_sum_has_nan(target: *mut PgNode, value0: *mut PgNode) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_out_float_sum_has_nan(PgRef::from_raw(target.cast()), PgRef::from_raw(value0.cast())) }
        .map(u64::from)
}
pub fn scope_join_cost(target: *mut PgNode, value0: u64) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_join_cost(PgRef::from_raw(target.cast()), (value0) as u32) }.map(f64::to_bits)
}
pub fn leaf_attno_of(target: *mut PgNode, value0: *mut PgNode, value1: u64, value2: u64) -> Result<u64, SiftError> {
    crate::plan::host::invoke::i16_ptr_ptr_u32_i16(
        sift_agg_leaf_attno_of as *mut PgNode,
        target,
        value0,
        value1,
        value2,
    )
}
pub fn top_attno_of(target: *mut PgNode, value0: *mut PgNode, value1: u64, value2: u64) -> Result<u64, SiftError> {
    Ok(unsafe {
        crate::plan::rewrites::partition::top_attno_of_impl(
            PgRef::from_raw(target.cast()),
            PgRef::from_raw(value0.cast()),
            value1 as u32,
            value2 as i16,
        )
    }? as i64 as u64)
}
pub fn scope_index_advice(target: NodeOpt<'_>, value0: NodeOpt<'_>, value1: u64, value2: u64) -> Result<(), SiftError> {
    unsafe { sift_agg_scope_index_advice(target, value0, (value1) as i16, (value2) as i16) }?;
    Ok(())
}
pub fn spec_unpack(target: *mut PgNode, value0: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(host_spec::spec_unpack_impl(target.cast(), value0)?.cast::<c_void>().cast())
}
pub fn scope_read_indexes(target: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe { sift_scope_read_indexes(&*target.cast::<sift_abi::HostRel>()) }.map(|p| p.cast::<PgNode>())
}
pub fn scope_fact_oid(target: *mut PgNode) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| (sift_scope_fact_oid(target.cast())) as u64) }
}
pub fn distinct_key_of_row(target: NodeOpt<'_>, row: NodeOpt<'_>) -> Result<u64, SiftError> {
    match unsafe { (PgRef::from_raw(target.as_ptr().cast()), PgRef::from_raw(row.as_ptr().cast())) } {
        (Some(a), Some(b)) => distinct_key_of_row_impl(a, b).map(u64::from),
        _ => Ok(0),
    }
}
pub fn deparse_planning(target: *mut PgNode, context: *mut PgNode, pretty: bool) -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| (sift_agg_deparse_planning(target.cast(), context.cast(), pretty)).cast::<PgNode>()) }
}
