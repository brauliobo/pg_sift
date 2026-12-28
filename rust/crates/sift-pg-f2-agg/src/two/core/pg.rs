use super::abi::CSiftPreaggStored;
pub(crate) use crate::common::{sift_f2agg_mcxt_create, two_preagg_try_granule};
pub(crate) use crate::leaf::ops::{
    SiftF2pgTwoDerivedMetaArgs, SiftF2pgTwoEvalExprArgs, SiftF2pgTwoGranReadArgs,
    SiftF2pgTwoJexprFinishArgs, SiftF2pgTwoJexprPrepArgs, SiftF2pgTwoQualRangeDaysArgs,
    SiftF2pgTwoSlotOpArgs, sift_f2pg_two_acc_combine, sift_f2pg_two_agg_force,
    sift_f2pg_two_agg_par_meta, sift_f2pg_two_bind_filter_clause, sift_f2pg_two_cache_close,
    sift_f2pg_two_chunk_cx, sift_f2pg_two_col_def_is_wide, sift_f2pg_two_cube_skipped_grans,
    sift_f2pg_two_derived_meta, sift_f2pg_two_derived_open_query, sift_f2pg_two_dist_span_read,
    sift_f2pg_two_drop_slot_cx, sift_f2pg_two_eev_cols, sift_f2pg_two_err_op,
    sift_f2pg_two_eval_expr, sift_f2pg_two_exact_float, sift_f2pg_two_gran_dist_read,
    sift_f2pg_two_gran_nulls_read, sift_f2pg_two_gran_read, sift_f2pg_two_init_expr,
    sift_f2pg_two_jexpr_finish, sift_f2pg_two_jexpr_prep, sift_f2pg_two_list_copy,
    sift_f2pg_two_list_expr_type, sift_f2pg_two_list_free, sift_f2pg_two_list_lappend,
    sift_f2pg_two_list_nth_ptr, sift_f2pg_two_make_ecxt, sift_f2pg_two_make_slot,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_mcxt_reg_cb,
    sift_f2pg_two_mcxt_switch, sift_f2pg_two_misc_op, sift_f2pg_two_note_elem_hit,
    sift_f2pg_two_open_eev, sift_f2pg_two_par_pool_wait, sift_f2pg_two_part_cube_stats,
    sift_f2pg_two_part_dict_load, sift_f2pg_two_pfree, sift_f2pg_two_preagg_record_open,
    sift_f2pg_two_ps_inspect, sift_f2pg_two_qual_range_days, sift_f2pg_two_quals_eval_pg,
    sift_f2pg_two_rdep_check, sift_f2pg_two_rel_close, sift_f2pg_two_rel_has_emb_preagg,
    sift_f2pg_two_rel_id, sift_f2pg_two_rel_index_heap_oid, sift_f2pg_two_rel_nblocks,
    sift_f2pg_two_rel_open, sift_f2pg_two_rel_tuples, sift_f2pg_two_rstat_inc,
    sift_f2pg_two_set_covers_i64, sift_f2pg_two_slot_op, sift_f2pg_two_sort_stored,
    sift_f2pg_two_stored_can_open, sift_f2pg_two_stored_candidates,
    sift_f2pg_two_stored_elem_record, sift_f2pg_two_stored_open, sift_f2pg_two_stored_open_shared,
    sift_f2pg_two_stored_residual, sift_f2pg_two_tupdesc_atttypid, sift_f2pg_two_type_info,
    sift_f2pg_two_validation_open, sift_f2pg_two_validation_visit, sift_f2pg_two_work_mem_budget,
};
use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{SiftAggStarRun, SiftPreaggPart};
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_f2_scope::preagg::decl::SiftColDef;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
pub(crate) use sift_pg_f2_storage::storage::build::hooks::sift_f2d_granule_rows;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
unsafe extern "C" {
    pub(crate) fn sift_f2pg_two_solo_probe_cb(arg: *mut c_void, o: *const CSiftF2GranOffer);
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_f2pg_two_shared_probe_cb(arg: *mut c_void, o: *const CSiftF2GranOffer);
    pub(crate) fn sift_f2pg_two_shared_try_whole_cb(arg: *mut c_void, o: *const CSiftF2GranOffer) -> bool;
    pub(crate) fn sift_f2pg_two_shared_try_gran_cb(arg: *mut c_void, o: *const CSiftF2GranOffer) -> bool;
    pub(crate) fn sift_f2pg_two_shared_flush_all_cb(arg: *mut c_void);
}
pub(crate) use crate::source::totals::{sift_agg_preagg_rows_known, sift_f2e_pg_read_sec_in_cx};
pub(crate) use sift_pg_agg_plan::plan::node::datum::sift_agg_vec_type_of;
pub(crate) use sift_pg_f2_scope::preagg::lookup::read_api::sift_derived_list_granule_dependent;
#[inline]
pub(crate) unsafe fn sift_agg_star_dim_try(
    star: *const SiftAggStarRun,
    d: c_int,
) -> *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim {
    unsafe { sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_try(star.cast(), d) }
}
#[inline]
pub(crate) unsafe fn sift_agg_cells_attr_input_ok(col: *const CSiftAggCol) -> bool {
    unsafe { sift_pg_agg_plan::plan::unnest::cells::sift_agg_cells_attr_input_ok(col) }
}
#[inline]
pub(crate) unsafe fn sift_preagg_part_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_f2_storage::storage::abi::structs::CSiftPart,
) -> *const SiftPreaggPart {
    unsafe { sift_pg_f2_scope::preagg::api::engine_v2::sift_preagg_part_open(rel, part).cast() }
}
#[inline]
pub(crate) unsafe fn sift_preagg_dist_values(
    r: *const CSiftPreaggDistRef,
    payload: *const u8,
    out: *mut i64,
    cap: u32,
) -> u32 {
    unsafe {
        sift_pg_f2_scope::preagg::api::am::sift_preagg_dist_values(r.cast(), payload, out, cap)
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_def_top_key(
    d: *const SiftColDef,
    name_out: *mut *const c_char,
    len_out: *mut c_int,
) -> bool {
    unsafe {
        sift_pg_f2_storage::storage::root::rel::rel::sift_f2_def_top_key(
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
    unsafe { crate::preagg::core::source_live::sift_preagg_record_section(st, rec, o) }
}
#[inline]
pub(crate) unsafe fn sift_preagg_bind_same_layout(
    layout: *const CSiftPreaggBindLayout,
    pp: *const CPreaggPart,
) -> bool {
    unsafe { crate::preagg::core::source::sift_preagg_bind_same_layout(layout, pp.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_preagg_bind_save_layout(
    layout: *mut CSiftPreaggBindLayout,
    pp: *const CPreaggPart,
) {
    unsafe { crate::preagg::core::source::sift_preagg_bind_save_layout(layout, pp.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const sift_pg_f2_storage::storage::abi::SiftPartDesc,
    part_id: u32,
) -> *mut sift_pg_f2_storage::storage::abi::structs::CSiftPart {
    unsafe {
        sift_pg_f2_storage::storage::part::base::api::sift_part_open_desc(rel, d.cast(), part_id)
    }
}
