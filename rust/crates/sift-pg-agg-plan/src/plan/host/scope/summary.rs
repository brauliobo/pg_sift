use crate::hooks::sift_scope_fact_oid;
use crate::hooks::sift_scope_pairs_multiset;
use crate::hooks::{sift_agg_join_has_custom_path, sift_store_ops_require};
use crate::ile::host_spec;
use crate::ile::util::sift_agg_force_price;
use crate::plan::fuse::show::sift_agg_scope_const_keys;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get};
use crate::plan::host::fields::*;
use crate::plan::host::{invoke, pg};
use crate::plan::join::pg::p_u64;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::card::{
    sift_agg_card_group_estimate, sift_agg_dim_cost, sift_agg_quals_sel,
    sift_agg_scope_index_advice, sift_agg_scope_join_cost,
};
use crate::plan::pb::exports::join::{
    sift_agg_scope_candidate, sift_agg_scope_close, sift_agg_scope_compile_member_rollup,
    sift_agg_scope_count, sift_agg_scope_index_usable, sift_agg_scope_open,
    sift_agg_scope_out_float_sum_has_nan, sift_agg_scope_spec_pack, sift_agg_scope_spec_unpack,
    sift_agg_scope_union_key_col, sift_scope_read_indexes,
};
use crate::plan::pb::exports::{
    sift_agg_arm_priced, sift_agg_const_array_len, sift_agg_group_exprs_of, sift_agg_normal_cost,
    sift_scope_legs, sift_scope_specs,
};
use crate::plan::rewrites::offset_sums::sift_agg_distinct_key_of_row;
use crate::plan::rewrites::partition::{sift_agg_leaf_attno_of, sift_agg_top_attno_of};
use crate::plan::s1::exports::{sift_vn_rewrite_aggs_opts, sift_vn_rewrite_tlist_opts};
use crate::plan::scope::route_cache::sift_agg_scope_route_free;
use core::ffi::c_void;
use sift_host::SiftError;
unsafe extern "C" {
    static sift_agg_scope_why_subselect: *const core::ffi::c_char;
}
pub fn scope_compile_member_rollup(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(
        sift_agg_scope_compile_member_rollup as *mut sift_abi::PgNode,
        target,
        value0,
    )
}
pub fn scope_const_keys(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::int_ptr(sift_agg_scope_const_keys as *mut sift_abi::PgNode, target)
}
pub fn scope_legs(
    target: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::int_ptr_int_ptr(
        sift_scope_legs as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
    )
}
pub fn spec_pairs_multiset(target: *mut sift_abi::PgNode, value0: u64) -> Result<u64, SiftError> {
    let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, target)?;
    let sp = arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, value0, false, 0) as usize
        as *mut sift_abi::PgNode;
    invoke::bool_ptr_ptr(
        sift_scope_pairs_multiset as *mut sift_abi::PgNode,
        target,
        sp,
    )
}
pub fn scope_open(target: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_scope_open as *mut sift_abi::PgNode, target)?;
    Ok(())
}
pub fn scope_count(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::int_ptr(sift_agg_scope_count as *mut sift_abi::PgNode, target)
}
pub fn scope_close(target: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_scope_close as *mut sift_abi::PgNode, target)?;
    Ok(())
}
pub fn scope_index_usable(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(
        sift_agg_scope_index_usable as *mut sift_abi::PgNode,
        target,
        value0,
    )
}
pub fn scope_candidate(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr_ptr(
        sift_agg_scope_candidate as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
    )
}
pub fn dim_cost(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::f64_ptr_ptr_ptr(
        sift_agg_dim_cost as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
    )
}
pub fn why_subselect() -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe { sift_agg_scope_why_subselect.cast_mut().cast() })
}
pub fn scope_union_key_col(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::i16_ptr_ptr(
        sift_agg_scope_union_key_col as *mut sift_abi::PgNode,
        target,
        value0,
    )
}
pub fn spec_count(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, target)?;
    Ok(if ss.is_null() {
        0
    } else {
        fd_get(ss, FD_SIFTSCOPESPECS_N)
    })
}
pub fn const_array_len(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::int_ptr(sift_agg_const_array_len as *mut sift_abi::PgNode, target)
}
pub fn card_group_estimate(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: u64,
) -> Result<u64, SiftError> {
    invoke::f64_ptr_ptr_ptr_ptr_f64(
        sift_agg_card_group_estimate as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
        value2,
        value3,
    )
}
pub fn group_exprs_of(target: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_agg_group_exprs_of as *mut sift_abi::PgNode, target)
}
pub fn quals_sel(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::f64_ptr_ptr_int(
        sift_agg_quals_sel as *mut sift_abi::PgNode,
        target,
        value0,
        0,
    )
}
pub fn scope_spec_pack(target: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_agg_scope_spec_pack as *mut sift_abi::PgNode, target)
}
pub fn spec_pack(target: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    host_spec::spec_pack_impl(target.cast())
}
pub fn force_price(target: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_force_price as *mut sift_abi::PgNode, target)?;
    Ok(())
}
pub fn normal_cost(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::f64_ptr_f64(
        sift_agg_normal_cost as *mut sift_abi::PgNode,
        target,
        (-1.0f64).to_bits(),
    )
}
pub fn arm_priced(
    target: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_f64_f64(
        sift_agg_arm_priced as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
    )?;
    Ok(())
}
pub fn scope_spec_unpack(
    target: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_agg_scope_spec_unpack as *mut sift_abi::PgNode, target)
}
pub fn vn_rewrite_tlist_opts(
    target: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_bool(
        sift_vn_rewrite_tlist_opts as *mut sift_abi::PgNode,
        target,
        1,
    )
}
pub fn vn_rewrite_aggs_opts(
    target: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_bool(
        sift_vn_rewrite_aggs_opts as *mut sift_abi::PgNode,
        target,
        1,
    )
}
pub fn store_ops_require(target: u64, value0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_u32_bool(
        sift_store_ops_require as *mut sift_abi::PgNode,
        target,
        u64::from(value0 != 0),
    )
}
pub fn join_has_custom_path(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::bool_ptr(
        sift_agg_join_has_custom_path as *mut sift_abi::PgNode,
        target,
    )
}
pub fn scope_out_float_sum_has_nan(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(
        sift_agg_scope_out_float_sum_has_nan as *mut sift_abi::PgNode,
        target,
        value0,
    )
}
pub fn scope_join_cost(target: *mut sift_abi::PgNode, value0: u64) -> Result<u64, SiftError> {
    invoke::f64_ptr_u32(
        sift_agg_scope_join_cost as *mut sift_abi::PgNode,
        target,
        value0,
    )
}
pub fn leaf_attno_of(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    invoke::i16_ptr_ptr_u32_i16(
        sift_agg_leaf_attno_of as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
        value2,
    )
}
pub fn top_attno_of(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    invoke::i16_ptr_ptr_u32_i16(
        sift_agg_top_attno_of as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
        value2,
    )
}
pub fn scope_index_advice(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_i16_i16(
        sift_agg_scope_index_advice as *mut sift_abi::PgNode,
        target,
        value0,
        value1,
        value2,
    )?;
    Ok(())
}
pub fn spec_key_name(target: *mut sift_abi::PgNode, value0: u64) -> Result<u64, SiftError> {
    let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, target)?;
    let sp = p_u64::<c_void>(arr_rw(
        fd_addr(ss, FD_SIFTSCOPESPECS_S),
        8,
        value0,
        false,
        0,
    ));
    Ok(fd_get(sp.cast_const().cast(), FD_SIFTSCOPESPEC_KEY_NAME))
}
pub fn spec_unpack(
    target: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(host_spec::spec_unpack_impl(target.cast(), value0)?
        .cast::<c_void>()
        .cast())
}
pub fn free_spec(target: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if !target.is_null() {
        let ext = fd_ptr(target, FD_SIFTAGGSPEC_EXT);
        let rt = fd_ptr(target, FD_SIFTAGGSPEC_ROUTE);
        if !ext.is_null() {
            let _ = pg::free(ext)?;
        }
        if !rt.is_null() {
            invoke::void_ptr(sift_agg_scope_route_free as *mut sift_abi::PgNode, rt)?;
        }
        let _ = pg::free(target)?;
    }
    Ok(())
}
pub fn scope_read_indexes(
    target: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_scope_read_indexes as *mut sift_abi::PgNode, target)
}
pub fn scope_fact_oid(target: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::u32_ptr(sift_scope_fact_oid as *mut sift_abi::PgNode, target)
}
pub fn distinct_key_of_row(
    target: *mut sift_abi::PgNode,
    row: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(
        sift_agg_distinct_key_of_row as *mut sift_abi::PgNode,
        target,
        row,
    )
}
pub fn deparse_planning(
    target: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    pretty: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_ptr_bool(
        sift_agg_deparse_planning as *mut sift_abi::PgNode,
        target,
        context,
        u64::from(pretty),
    )
}
