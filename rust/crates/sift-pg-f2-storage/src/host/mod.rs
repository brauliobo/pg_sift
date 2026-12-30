#[cfg(feature = "host-pg")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use std::sync::OnceLock;
#[cfg(feature = "host-pg")]
pub mod pg_hash;
#[cfg(feature = "host-pg")]
mod trampoline;
#[cfg(feature = "host-pg")]
pub use trampoline::host_try_unit;
mod agg_types;
pub use agg_types::*;
#[cfg(feature = "host-pg")]
mod f2_types;
#[cfg(feature = "host-pg")]
pub use f2_types::*;
mod f1_types;
pub use f1_types::*;
#[cfg(feature = "host-pg")]
mod cube_types;
#[cfg(feature = "host-pg")]
pub use cube_types::*;
#[cfg(feature = "host-pg")]
mod preagg_types;
#[cfg(feature = "host-pg")]
pub use preagg_types::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::externs::{sift_format_version, sift_format_write_ceiling};
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_read_stats: SiftPreaggReadStats;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_refresh_stats: SiftPreaggRefreshStats;
}
#[cfg(feature = "host-pg")]
mod scope_types;
#[cfg(feature = "host-pg")]
pub use scope_types::*;
mod crt_types;
pub use crt_types::*;
mod csys_types;
pub use csys_types::*;
mod maint_types;
pub use maint_types::*;
mod root_types;
pub use root_types::*;
mod shm_types;
pub use shm_types::*;
mod table_types;
pub use table_types::*;
#[cfg(feature = "host-pg")]
mod agg;
#[cfg(feature = "host-pg")]
pub use agg::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
#[cfg(feature = "host-pg")]
mod f1;
#[cfg(feature = "host-pg")]
pub use f1::*;
#[cfg(feature = "host-pg")]
mod cube;
#[cfg(feature = "host-pg")]
pub use cube::*;
#[cfg(feature = "host-pg")]
mod preagg;
#[cfg(feature = "host-pg")]
pub use preagg::*;
#[cfg(feature = "host-pg")]
mod scope;
#[cfg(feature = "host-pg")]
pub use scope::*;
#[cfg(feature = "host-pg")]
mod crt;
#[cfg(feature = "host-pg")]
pub use crt::*;
#[cfg(feature = "host-pg")]
mod csys;
#[cfg(feature = "host-pg")]
pub use csys::*;
#[cfg(feature = "host-pg")]
mod maint;
#[cfg(feature = "host-pg")]
pub use maint::*;
#[cfg(feature = "host-pg")]
mod root;
#[cfg(feature = "host-pg")]
pub use root::*;
#[cfg(feature = "host-pg")]
mod runtime;
#[cfg(feature = "host-pg")]
pub use runtime::*;
#[cfg(feature = "host-pg")]
mod shm;
#[cfg(feature = "host-pg")]
pub use shm::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::{
    am::tramps_b::sift_col_rel_private,
    am::tramps_c::sift_col_plan_memo,
    compress::{
        sift_colz_available, sift_colz_bound, sift_colz_cctx_release, sift_colz_compress,
        sift_colz_compress_zdict, sift_colz_decompress, sift_colz_decompress_prefix,
        sift_colz_decompress_zdict, sift_colz_zstd_create_cdict, sift_colz_zstd_free_cdict,
        sift_colz_zstd_train_dict,
    },
    f2::gpu_plan_ops::sift_rs_gpu_f2_drop_priv,
    f2::kll::{
        sift_f2_kll_add_col, sift_f2_kll_add_granule, sift_f2_kll_add_section, sift_f2_kll_begin,
        sift_f2_kll_free, sift_f2_kll_load, sift_f2_kll_merge_col, sift_f2_kll_type_ok,
        sift_rs_f2_kll_add_section, sift_rs_f2_kll_begin, sift_rs_f2_kll_load,
        sift_rs_f2_kll_merge_part,
    },
    f2::kll_sql::sift_rs_approx_quantile,
    f2::prefetch::sift_f2_prefetch_spans,
    gran::host::{
        sift_f2d_gran_bss_decode_f8, sift_f2d_gran_bss_encode_f8,
        sift_f2d_gran_cc_decode_range_try, sift_f2d_gran_cc_decode_sel_try,
        sift_f2d_gran_cc_decode_strs_dict_try, sift_f2d_gran_cc_decode_strs_into_try,
        sift_f2d_gran_cc_decode_try, sift_f2d_gran_cc_decode_u32_try, sift_f2d_gran_cc_min_max,
        sift_f2d_gran_cc_strs_bytes_try, sift_f2d_gran_cfilt_blocks_skipped,
        sift_f2d_gran_cfilt_framed_begin, sift_f2d_gran_cfilt_framed_end,
        sift_f2d_gran_chunk_put_tids_try, sift_f2d_gran_chunk_tids_head_try,
        sift_f2d_gran_col_range_span, sift_f2d_gran_dict_stat_code_u32,
        sift_f2d_gran_double_shortest, sift_f2d_gran_part_buf_pad8, sift_f2d_gran_part_buf_reset,
        sift_f2d_gran_part_buf_zero, sift_f2d_gran_part_desc_crc, sift_f2d_gran_part_dict_load_fn,
        sift_f2d_gran_part_dicts_of, sift_f2d_gran_prefix_get_head_try,
        sift_f2d_gran_prefix_put_head_try, sift_f2d_gran_range_zone_types, sift_f2d_gran_sb_append,
        sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces,
        sift_f2d_gran_xid_to_fxid, sift_f2d_scope_alloc, sift_f2d_scope_alloc_huge,
        sift_f2d_scope_free, sift_r3_alloc_aligned, sift_r3_alp_put_try, sift_r3_arena_enter,
        sift_r3_arena_fill_err, sift_r3_arena_leave, sift_r3_arena_scoped, sift_r3_bytes_to_bits,
        sift_r3_cc_decode_strs_dict_try, sift_r3_cc_open_rows_try, sift_r3_cfilt_shm_ensure,
        sift_r3_cfilt_stat_add, sift_r3_count_nonzero_u8, sift_r3_ctest_make_try,
        sift_r3_ctype_is_c, sift_r3_f2_icontains_utf8_try, sift_r3_f2_iin_dict_try,
        sift_r3_f2_str_pred_try, sift_r3_f2_str_verdict_try, sift_r3_fsst_put_table_try,
        sift_r3_granule_part_dict_try, sift_r3_mask_to_sel16, sift_r3_memo_owns,
        sift_r3_part_buf_append, sift_r3_sb_char,
    },
    gran::host_ops::{
        sift_r3_gp_cache_stats_dict, sift_r3_gp_chunk_context, sift_r3_gp_count_gdir_load,
        sift_r3_gp_fsst_read_table, sift_r3_gp_phase_visit, sift_r3_gp_visit_read_ranges_try,
        sift_r3_gp_visit_tids_cb_try, sift_r3_gp_zstd_create_ddict_try,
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
        sift_r3_gpw_key_marks_finish_try, sift_r3_gpw_kll_build_sec_try,
        sift_r3_gpw_meta_minor_try, sift_r3_gpw_mstats_begin_try, sift_r3_gpw_mstats_finish_try,
        sift_r3_gpw_mstats_granule_try, sift_r3_gpw_part_zones_time_bounds,
        sift_r3_gpw_phase_visit, sift_r3_gpw_point_dir_build_try, sift_r3_gpw_preagg_add_try,
        sift_r3_gpw_preagg_begin_for_rows_try, sift_r3_gpw_preagg_finish_try,
        sift_r3_gpw_promo_infer_try, sift_r3_gpw_promo_zone_try,
        sift_r3_gpw_put_str_dict_chunk_try, sift_r3_gpw_range_zone_types_try,
        sift_r3_gpw_row_pack_build_try, sift_r3_gpw_skip_join_try, sift_r3_gpw_tid_hash_add_try,
        sift_r3_gpw_tid_hash_begin_try, sift_r3_gpw_tid_hash_build_try,
        sift_r3_gpw_tid_hash_end_try, sift_r3_gpw_tstride_check, sift_r3_gpw_uniq_filter_sec_try,
        sift_r3_gpw_vers_maybe_compact_try, sift_r3_gpw_xid_to_fxid,
    },
    gran::tramps::{
        sift_cfilt_compile, sift_dict_pred_prepare, sift_exc_reader_open, sift_fsst_pred_prepare,
        sift_granule_exc_payload, sift_granule_filter_compressed_live_ex, sift_granule_tids_head,
        sift_lazy_granule_load, sift_lazy_granule_open_desc, sift_part_read_gdesc,
        sift_put_cc_ints,
    },
    gran::tramps_b::{
        sift_cc_blob_ints, sift_cfstr_memo_strs_in, sift_chunk_open, sift_chunk_strs_own,
        sift_chunk_validity_len, sift_dict_code, sift_granule_chunk_len, sift_granule_encode_buf,
        sift_granule_exc_payload_in, sift_granule_f8, sift_granule_ints, sift_granule_open,
        sift_granule_open_part, sift_granule_point_f8, sift_granule_point_ints,
        sift_granule_point_str_codes, sift_granule_point_strs, sift_granule_str_codes,
        sift_granule_str_codes_cap, sift_granule_strs, sift_granule_tags,
        sift_part_add_tstride_section, sift_part_codec_dicts, sift_part_dict_load, sift_part_dicts,
        sift_part_granule_dir, sift_part_read_granule, sift_part_read_granule_cols,
        sift_part_read_granule_into, sift_part_read_nonnull_rows, sift_part_read_tids,
        sift_part_read_tstride, sift_part_read_vers, sift_part_write_rows, sift_promo_literal,
        sift_range_zone_build, sift_range_zone_read, sift_rows_granule_len,
        sift_vec_cursor_key_present, sift_vec_cursor_open_key_present,
    },
};
#[cfg(feature = "host-pg")]
pub use sift_pg_table::am::col_opts::sift_rs_col_sketch_validate;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::am::vm_clear_orphan::sift_tbl_vm_clear_ranges;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::am::vm_clear_orphan::sift_tbl_vm_note_orphans;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::am::wal::sift_tbl_check_publication;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::am::wal::sift_tbl_decoded;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api::sift_par_cdview_attach;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_ext::sift_col_delta_walk_reverse;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_gc;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_load_chain;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_point;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_scan_attach;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_scan_begin;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_scan_granule;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::sift_col_delta_stage_event;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::api_io::{SiftColDeltaFoldGensArgs, sift_col_delta_fold_gens};
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::scan::sift_col_delta_scan_set_attnums;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::scan::sift_col_delta_scan_set_tail;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::scan::sift_col_delta_scan_set_view;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::cd::scan::sift_col_delta_scan_view;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_f2_gcache_get;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_pending_index_head;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_predicate_scan;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_vis_begin;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_vis_granule;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_vis_row;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::blob::sift_rs_tbl_blob_read;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::ddl::sift_rs_tbl_f2_schema_identities;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::gcache::sift_rs_f2_gcache_get;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::f2::gcache::sift_rs_f2_gcache_has;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::cd_disk::sift_col_delta_view_tail;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::cd_disk::{
    SiftColDeltaLoadChainViewArgs, sift_col_delta_load_chain_view,
};
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::cd_exec::sift_col_delta_disk_reader;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::cd_exec::sift_col_delta_ops_make;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::cd_fold::sift_col_delta_patch_widened;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::leaf::vac::{SiftVacSettleArgs, sift_vac_settle};
#[cfg(feature = "host-pg")]
pub use sift_pg_table::row::orch::row_pack_check_rs;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::row::pack_read::sift_row_pack_cell;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::row::pack_read::sift_rs_row_pack_row;
#[derive(Debug)]
#[cfg(feature = "host-pg")]
pub struct F2StorageHost {
    pub agg: AggHost,
    pub f1: F1Host,
    pub cube: CubeHost,
    pub preagg: PreaggHost,
    pub scope: ScopeHost,
    pub crt: CrtHost,
    pub csys: CsysHost,
    pub maint: MaintHost,
    pub root: RootHost,
    pub runtime: RuntimeHost,
    pub shm: ShmHost,
}
#[cfg(feature = "host-pg")]
static HOST: OnceLock<&'static F2StorageHost> = OnceLock::new();
#[cfg(feature = "host-pg")]
pub fn register_host(table: &'static F2StorageHost) {
    HOST.get_or_init(|| table);
}
#[cfg(feature = "host-pg")]
fn host() -> &'static F2StorageHost {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("F2StorageHost"),
    }
}
#[cfg(feature = "host-pg")]
use crate::consts::*;
use sift_abi::format::SIFT_BOUND_BYTES;
#[cfg(feature = "host-pg")]
use sift_f2_scope_store::list_meas::{LIST_MAX, LIST_VAL_BYTES};
#[cfg(feature = "host-pg")]
use sift_f2_wire::synopses::spsy::SIFT_SCOPE_SYNOPSIS_MAX_HOT_KEYS;
pub const SIFT_PREAGG_MAX_SKETCHES: usize = 16;
pub const SIFT_COMB_SHARDS: usize = 16;
pub const SIFT_SCOPE_MEAS_CAP: usize = 128;
mod methods;
pub use methods::CRefreshPolicy;
#[cfg(feature = "host-pg")]
mod scan_types;
#[cfg(feature = "host-pg")]
pub use scan_types::*;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn input_ptr<T, U>(input: *const T) -> *mut U {
    input.cast::<U>().cast_mut()
}
