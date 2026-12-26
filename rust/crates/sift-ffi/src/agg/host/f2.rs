//! `sift-ffi` targets of the aggregate planner's host table: f2.

use sift_pg_agg_plan::hooks::F2Hooks;

pub const PLAN_F2: F2Hooks = F2Hooks {
    sift_host_pg_mcxt_delete: crate::f2::agg::common::sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset: crate::f2::agg::common::sift_host_pg_mcxt_reset,
    sift_agg_price_preagg: crate::f2::agg::leaf::trampolines::sift_agg_price_preagg,
    sift_agg_pgexpr_item: crate::f2::agg::map::kmap::sift_agg_pgexpr_item,
    sift_arr_query_add: {
        unsafe extern "C" fn sift_arr_query_add(
            a0: *mut core::ffi::c_void,
            a1: *const u8,
            a2: u32,
            a3: i64,
            a4: *mut usize,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::f2::agg::source::pred_ext::sift_arr_query_add(a0.cast(), a1, a2, a3, a4)
            }
        }
        sift_arr_query_add
    },
    sift_agg_proj_sort_offered:
        crate::f2::agg::source::store_ops_prefetch::sift_agg_proj_sort_offered,
    sift_agg_preagg_granule_cells:
        crate::f2::agg::stats::card_mstats::sift_agg_preagg_granule_cells,
    sift_agg_preagg_has_elem_distinct:
        crate::f2::agg::two::preagg::sift_agg_preagg_has_elem_distinct,
    sift_derived_plan_base_oid: crate::f2::preagg::pdl_pg::derived_bind::sift_derived_plan_base_oid,
    sift_derived_predicate_ok: crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_ok,
    sift_rs_scope_spec_pack_extra: {
        unsafe extern "C" fn sift_rs_scope_spec_pack_extra(
            a0: *const core::ffi::c_void,
            a1: *mut i32,
            a2: core::ffi::c_int,
        ) -> core::ffi::c_int {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_pack_extra(a0.cast(), a1, a2)
            }
        }
        sift_rs_scope_spec_pack_extra
    },
    sift_rs_scope_spec_pack_prim: {
        unsafe extern "C" fn sift_rs_scope_spec_pack_prim(
            a0: *const core::ffi::c_void,
            a1: *mut i32,
            a2: core::ffi::c_int,
        ) -> core::ffi::c_int {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_pack_prim(a0.cast(), a1, a2)
            }
        }
        sift_rs_scope_spec_pack_prim
    },
    sift_rs_scope_spec_unpack_extra_body: {
        unsafe extern "C" fn sift_rs_scope_spec_unpack_extra_body(
            a0: *const i32,
            a1: core::ffi::c_int,
            a2: core::ffi::c_int,
            a3: *mut core::ffi::c_void,
            a4: *mut core::ffi::c_void,
            a5: *mut core::ffi::c_void,
            a6: *mut core::ffi::c_void,
            a7: *mut core::ffi::c_void,
            a8: *mut core::ffi::c_void,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_unpack_extra_body(
                    a0,
                    a1,
                    a2,
                    a3.cast(),
                    a4.cast(),
                    a5.cast(),
                    a6.cast(),
                    a7.cast(),
                    a8.cast(),
                )
            }
        }
        sift_rs_scope_spec_unpack_extra_body
    },
    sift_rs_scope_spec_unpack_extra_counts:
        crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_unpack_extra_counts,
    sift_rs_scope_spec_unpack_prim_body:
        crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_unpack_prim_body,
    sift_rs_scope_spec_unpack_prim_hdr: {
        unsafe extern "C" fn sift_rs_scope_spec_unpack_prim_hdr(
            a0: *const i32,
            a1: core::ffi::c_int,
            a2: *mut core::ffi::c_void,
            a3: *mut core::ffi::c_int,
        ) -> *const core::ffi::c_char {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::f2::scope::exec::spec_pack::sift_rs_scope_spec_unpack_prim_hdr(
                    a0,
                    a1,
                    a2.cast(),
                    a3,
                )
            }
        }
        sift_rs_scope_spec_unpack_prim_hdr
    },
    caches_sift_cache_adopt_in: crate::f2::scope::store::caches::sift_cache_adopt_in,
    caches_sift_cache_commit: crate::f2::scope::store::caches::sift_cache_commit,
    sift_cache_cx_bytes: crate::f2::scope::store::caches::sift_cache_cx_bytes,
    caches_sift_cache_delete_context: crate::f2::scope::store::caches::sift_cache_delete_context,
    caches_sift_cache_limit_bytes: crate::f2::scope::store::caches::sift_cache_limit_bytes,
    caches_sift_cache_room: crate::f2::scope::store::caches::sift_cache_room,
    caches_sift_cache_tick: crate::f2::scope::store::caches::sift_cache_tick,
    sift_agg_budget_release: crate::f2::scope::unnest::run::host::sift_agg_budget_release,
    sift_agg_budget_reserve_force:
        crate::f2::scope::unnest::run::host::sift_agg_budget_reserve_force,
    sift_f2d_granule_rows: crate::f2::storage::build::hooks::sift_f2d_granule_rows,
    pg_alloc_cur: crate::f2::storage::common::pg_alloc_cur,
    pg_alloc_in: crate::f2::storage::common::pg_alloc_in,
    pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
    pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
    sift_mstats_hash_bytes: crate::f2::storage::meta::mstats::sift_mstats_hash_bytes,
    sift_table_scope_option: crate::f2::storage::store::sift_table_scope_option,
};
