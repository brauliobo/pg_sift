//! `extern "C"` imports for `src/host_pg/f2_agg_pg_two_preagg.c` and non-Rust C helpers.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2pg_two_acc_combine, sift_f2pg_two_agg_force, sift_f2pg_two_agg_par_meta,
    sift_f2pg_two_bind_filter_clause, sift_f2pg_two_cache_close, sift_f2pg_two_chunk_cx,
    sift_f2pg_two_col_def_is_wide, sift_f2pg_two_cube_skipped_grans, sift_f2pg_two_derived_meta,
    sift_f2pg_two_derived_open_query, sift_f2pg_two_dist_span_read, sift_f2pg_two_drop_slot_cx,
    sift_f2pg_two_eev_cols, sift_f2pg_two_err_op, sift_f2pg_two_eval_expr,
    sift_f2pg_two_exact_float, sift_f2pg_two_gran_dist_read, sift_f2pg_two_gran_nulls_read,
    sift_f2pg_two_gran_read, sift_f2pg_two_init_expr, sift_f2pg_two_jexpr_finish,
    sift_f2pg_two_jexpr_prep, sift_f2pg_two_list_copy, sift_f2pg_two_list_expr_type,
    sift_f2pg_two_list_free, sift_f2pg_two_list_lappend, sift_f2pg_two_list_nth_ptr,
    sift_f2pg_two_make_ecxt, sift_f2pg_two_make_slot, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_mcxt_current, sift_f2pg_two_mcxt_reg_cb, sift_f2pg_two_mcxt_switch,
    sift_f2pg_two_misc_op, sift_f2pg_two_note_elem_hit, sift_f2pg_two_open_eev,
    sift_f2pg_two_par_pool_wait, sift_f2pg_two_part_cube_stats, sift_f2pg_two_part_dict_load,
    sift_f2pg_two_pfree, sift_f2pg_two_preagg_record_open, sift_f2pg_two_ps_inspect,
    sift_f2pg_two_qual_range_days, sift_f2pg_two_quals_eval_pg, sift_f2pg_two_rdep_check,
    sift_f2pg_two_rel_close, sift_f2pg_two_rel_has_emb_preagg, sift_f2pg_two_rel_id,
    sift_f2pg_two_rel_index_heap_oid, sift_f2pg_two_rel_nblocks, sift_f2pg_two_rel_open,
    sift_f2pg_two_rel_tuples, sift_f2pg_two_repalloc, sift_f2pg_two_rstat_inc,
    sift_f2pg_two_set_covers_i64, sift_f2pg_two_slot_op, sift_f2pg_two_sort_stored,
    sift_f2pg_two_stored_can_open, sift_f2pg_two_stored_candidates,
    sift_f2pg_two_stored_elem_record, sift_f2pg_two_stored_open, sift_f2pg_two_stored_open_shared,
    sift_f2pg_two_stored_residual, sift_f2pg_two_tupdesc_atttypid, sift_f2pg_two_type_info,
    sift_f2pg_two_validation_open, sift_f2pg_two_validation_visit, sift_f2pg_two_work_mem_budget,
};
use core::ffi::{c_char, c_int, c_void};

use crate::agg_core::exec::expr_str::CSiftAggCol;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::preagg_decl::SiftColDef;
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggDistRef;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::preagg_source_preds::CSiftPreaggBindLayout;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;
use sift_abi::{HostMemCtx, SiftErrBuf};

pub(crate) use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;

use super::abi::CSiftPreaggStored;
pub(crate) use crate::f2_source::common::{sift_f2agg_mcxt_create, two_preagg_try_granule};

unsafe extern "C" {
    // ---- Callback trampolines in host_pg/f2_agg_pg_two_preagg.c ----
    pub(crate) fn sift_f2pg_two_solo_probe_cb(arg: *mut c_void, o: *const CSiftF2GranOffer);
    pub(crate) fn sift_f2pg_two_shared_probe_cb(arg: *mut c_void, o: *const CSiftF2GranOffer);
    pub(crate) fn sift_f2pg_two_shared_try_whole_cb(
        arg: *mut c_void,
        o: *const CSiftF2GranOffer,
    ) -> bool;
    pub(crate) fn sift_f2pg_two_shared_try_gran_cb(
        arg: *mut c_void,
        o: *const CSiftF2GranOffer,
    ) -> bool;
    pub(crate) fn sift_f2pg_two_shared_flush_all_cb(arg: *mut c_void);

    // ---- Core PG MemoryContext, List, Relation, Error & Rstat leaves ----

    // ---- Cohort / Derived / PlanState / Spine PG leaves ----

    // ---- F2AGG_TRY wrappers for throwing C storage / preagg calls ----

    // ---- Existing host_pg & pure non-throwing C helpers (NOT in sift-ffi!) ----

}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_read_sec_in_cx(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    cx: *mut HostMemCtx,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    (unsafe {
        crate::f2::agg::map_helpers::sift_f2e_pg_read_sec_in_cx(
            rel.cast(),
            part.cast(),
            tag,
            cx.cast(),
            len_out,
            err,
        )
    })
    .cast()
}

#[inline]
pub(crate) unsafe fn sift_agg_preagg_rows_known(
    vet: *const c_void,
    vis: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    unsafe { crate::f2::agg::source::totals::sift_agg_preagg_rows_known(vet, vis, o) }
}

pub(crate) use crate::f2c_preagg_derived_ffi::lookup_read_api::sift_derived_list_granule_dependent;
pub(crate) use crate::r3_apv_ffi::core_a::datum::sift_agg_vec_type_of;

#[inline]
pub(crate) unsafe fn sift_agg_star_dim_try(
    star: *const c_void,
    d: c_int,
) -> *const crate::agg_core::plan::star_abi::CSiftStarDim {
    unsafe { crate::agg_core::plan::star_run_exports::sift_agg_star_dim_try(star.cast(), d) }
}

#[inline]
pub(crate) unsafe fn sift_agg_cells_attr_input_ok(col: *const CSiftAggCol) -> bool {
    unsafe { crate::unnest_pg::cells::sift_agg_cells_attr_input_ok(col.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_preagg_part_open(
    rel: *mut c_void,
    part: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
) -> *const c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_part_open(
            rel,
            part.cast(),
        )
        .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_preagg_dist_values(
    r: *const CSiftPreaggDistRef,
    payload: *const u8,
    out: *mut i64,
    cap: u32,
) -> u32 {
    unsafe {
        crate::f2c_preagg_derived_ffi::preagg_api::am_bridge::sift_preagg_dist_values(
            r.cast(),
            payload,
            out,
            cap,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_def_top_key(
    d: *const SiftColDef,
    name_out: *mut *const c_char,
    len_out: *mut c_int,
) -> bool {
    // SAFETY: forwards directly to `f2_root_rel_ffi::rel::sift_f2_def_top_key`.
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_def_top_key(
            d.cast(),
            name_out,
            len_out,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_preagg_record_section(
    st: *const CSiftPreaggStored,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> u16 {
    // SAFETY: forwards to `preagg_core_ffi::source_live::sift_preagg_record_section`.
    unsafe {
        crate::f2e_f2agg_ffi::preagg_core_ffi::source_live::sift_preagg_record_section(
            st.cast(),
            rec,
            o,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_preagg_bind_same_layout(
    layout: *const CSiftPreaggBindLayout,
    pp: *const CPreaggPart,
) -> bool {
    // SAFETY: forwards to `preagg_core_ffi::source::sift_preagg_bind_same_layout`.
    unsafe {
        crate::f2e_f2agg_ffi::preagg_core_ffi::source::sift_preagg_bind_same_layout(
            layout.cast(),
            pp.cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_preagg_bind_save_layout(
    layout: *mut CSiftPreaggBindLayout,
    pp: *const CPreaggPart,
) {
    // SAFETY: forwards to `preagg_core_ffi::source::sift_preagg_bind_save_layout`.
    unsafe {
        crate::f2e_f2agg_ffi::preagg_core_ffi::source::sift_preagg_bind_save_layout(
            layout.cast(),
            pp.cast(),
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    d: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    part_id: u32,
) -> *mut crate::f2d_storage_ffi::abi_structs::CSiftPart {
    // SAFETY: forwards to canonical `f2_part_ffi::api::sift_part_open_desc`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, d.cast(), part_id).cast()
    }
}
