use super::*;
pub use crate::f2::storage::granule::core::sift_colin_slice;
pub use crate::f2::storage::granule::enc::f8::sift_cc_policy_tier;
pub use crate::f2::storage::meta::aux_budget::{
    sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks,
};
pub use crate::f2::storage::meta::key_marks::sift_key_marks_aux_bytes;
pub use crate::host::sift_maint_stage;
pub use crate::host::{sift_preagg_decl_dim, sift_preagg_decl_distinct};
#[inline]
pub fn pdesc_key_lo_ptr(d: *const CPartDesc) -> *const u8 {
    unsafe { d.cast::<u8>().add(80) }
}
#[inline]
pub fn pdesc_key_lo_mut(d: *mut CPartDesc) -> *mut u8 {
    unsafe { d.cast::<u8>().add(80) }
}
#[inline]
pub fn pdesc_key_hi_ptr(d: *const CPartDesc) -> *const u8 {
    unsafe { d.cast::<u8>().add(120) }
}
#[inline]
pub fn pdesc_key_hi_mut(d: *mut CPartDesc) -> *mut u8 {
    unsafe { d.cast::<u8>().add(120) }
}
#[inline]
pub(crate) fn sift_r3_gpw_is_testing() -> bool {
    cfg!(feature = "testing")
}
pub use crate::host::{
    sift_r3_gpw_agg_totals_add_try, sift_r3_gpw_agg_totals_begin_try,
    sift_r3_gpw_agg_totals_finish_try, sift_r3_gpw_allow_compact_vers_try,
    sift_r3_gpw_aux_kll_explicit_k, sift_r3_gpw_buf_append_try, sift_r3_gpw_buf_pad8_try,
    sift_r3_gpw_buf_reserve_try, sift_r3_gpw_buf_reset, sift_r3_gpw_buf_zero_try,
    sift_r3_gpw_col_stats_begin_try, sift_r3_gpw_col_stats_finish_try,
    sift_r3_gpw_col_stats_granule_try, sift_r3_gpw_daymask_add_sec_try,
    sift_r3_gpw_daymask_add_try, sift_r3_gpw_daymask_begin_try, sift_r3_gpw_derived_add_try,
    sift_r3_gpw_derived_begin_try, sift_r3_gpw_derived_finish_try,
    sift_r3_gpw_encode_schema_init_try, sift_r3_gpw_f2_granule_rows, sift_r3_gpw_fsst_nsym,
    sift_r3_gpw_granule_tid_end, sift_r3_gpw_indexed_table, sift_r3_gpw_join_fill_fn,
    sift_r3_gpw_key_marks_add_try, sift_r3_gpw_key_marks_begin_try,
    sift_r3_gpw_key_marks_finish_try, sift_r3_gpw_kll_build_sec_try, sift_r3_gpw_meta_minor_try,
    sift_r3_gpw_mstats_begin_try, sift_r3_gpw_mstats_finish_try, sift_r3_gpw_mstats_granule_try,
    sift_r3_gpw_part_zones_time_bounds, sift_r3_gpw_phase_visit, sift_r3_gpw_point_dir_build_try,
    sift_r3_gpw_preagg_add_try, sift_r3_gpw_preagg_begin_for_rows_try,
    sift_r3_gpw_preagg_finish_try, sift_r3_gpw_promo_infer_try, sift_r3_gpw_promo_zone_try,
    sift_r3_gpw_put_str_dict_chunk_try, sift_r3_gpw_range_zone_types_try,
    sift_r3_gpw_row_pack_build_try, sift_r3_gpw_skip_join_try, sift_r3_gpw_tid_hash_add_try,
    sift_r3_gpw_tid_hash_begin_try, sift_r3_gpw_tid_hash_build_try, sift_r3_gpw_tid_hash_end_try,
    sift_r3_gpw_tstride_check, sift_r3_gpw_uniq_filter_sec_try, sift_r3_gpw_vers_maybe_compact_try,
    sift_r3_gpw_xid_to_fxid,
};
sift_pg_base::ptr_field_accessors! {
    pub fn dict_enc_row_codes_slot(d: *mut c_void) -> *mut *mut u32 = @24;
    pub fn pdesc_ext_flags_mut(d: *mut CPartDesc) -> *mut u8 = @9;
    pub fn pdesc_time_min_mut(d: *mut CPartDesc) -> *mut i64 = @160;
    pub fn pdesc_time_max_mut(d: *mut CPartDesc) -> *mut i64 = @176;
}
sift_pg_base::ptr_field_accessors! { val;
    pub fn dict_enc_n(d: *const c_void) -> u32 = @0;
    pub fn pdesc_part_gen(d: *const CPartDesc) -> u64 = @0;
    pub fn pdesc_flags(d: *const CPartDesc) -> u16 = @10;
    pub fn pdesc_time_min(d: *const CPartDesc) -> [i64; 2] = @160;
    pub fn pdesc_time_max(d: *const CPartDesc) -> [i64; 2] = @176;
    pub fn part_granule_rows(p: *const sift_pg_col::host::types::CSiftPart) -> u32 = @52;
    pub fn part_min_xid(p: *const sift_pg_col::host::types::CSiftPart) -> u64 = @56;
    pub fn part_max_xid(p: *const sift_pg_col::host::types::CSiftPart) -> u64 = @64;
}
