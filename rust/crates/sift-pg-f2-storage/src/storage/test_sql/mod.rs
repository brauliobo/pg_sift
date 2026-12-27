pub mod alloc;
pub mod check;
pub mod check_preagg;
pub mod check_rewrite;
pub mod common;
pub mod common_capi;
pub mod core;
pub mod core_leaves;
pub mod decoders;
pub mod enc;
pub mod enc_fsst;
pub mod format_vis_zone;
pub mod host;
pub mod l0_pack;
pub mod pull_prune;
pub mod reclaim_tests;
pub mod stats;
pub mod wide;
pub mod zone_point;
use crate::f2::storage::test_sql::host::{SqlRet, err_msg};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
fn dispatch_sql(id: i32, fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    match id {
        0 => alloc::sql_f2_alloc(fcinfo),
        1 => alloc::sql_f2_pin_scale(fcinfo),
        2 => alloc::sql_f2_pin_codec(fcinfo),
        3 => alloc::sql_f2_pack_tails(fcinfo),
        4 => alloc::sql_f2_state_flags(fcinfo),
        5 => alloc::sql_f2_pack_info(fcinfo),
        6 => alloc::sql_f2_alloc_stream(fcinfo),
        7 => alloc::sql_f2_alloc_below(fcinfo),
        8 => alloc::sql_f2_release(fcinfo),
        9 => alloc::sql_f2_release_retry(fcinfo),
        10 => alloc::sql_f2_epoch_unwind(fcinfo),
        11 => alloc::sql_f2_reclaim(fcinfo),
        12 => alloc::sql_f2_reclaim_batch(fcinfo),
        13 => alloc::sql_f2_sweep(fcinfo),
        14 => alloc::sql_f2_extend_file(fcinfo),
        15 => alloc::sql_f2_bulk_extent(fcinfo),
        16 => alloc::sql_f2_tail_shrink(fcinfo),
        17 => alloc::sql_f2_tail_relocate(fcinfo),
        18 => alloc::sql_f2_part_blocks(fcinfo),
        19 => alloc::sql_f2_meta_inline(fcinfo),
        20 => alloc::sql_f2_fsm(fcinfo),
        21 => alloc::sql_f2_fsm_recycle_stats(fcinfo),
        22 => alloc::sql_f2_meta_alloc(fcinfo),
        23 => alloc::sql_f2_lease_evict(fcinfo),
        24 => alloc::sql_f2_dump(fcinfo),
        25 => alloc::sql_f2_encs(fcinfo),
        26 => alloc::sql_f2_leaf_zones(fcinfo),
        27 => alloc::sql_f2_stage(fcinfo),
        28 => alloc::sql_f2_stage_flush(fcinfo),
        29 => alloc::sql_f2_stage_rows(fcinfo),
        30 => alloc::sql_f2_slab(fcinfo),
        31 => alloc::sql_f2_slab_flush(fcinfo),
        32 => alloc::sql_f2_delete(fcinfo),
        33 => alloc::sql_f2_dv_append(fcinfo),
        34 => alloc::sql_f2_pending(fcinfo),
        35 => alloc::sql_f2_dv(fcinfo),
        36 => alloc::sql_f2_visible(fcinfo),
        37 => stats::sql_build_unique_stats(fcinfo),
        38 => stats::sql_build_stats(fcinfo),
        39 => check::sql_check_flip(fcinfo),
        40 => check::sql_check_legacy_delvec(fcinfo),
        41 => check::sql_check_rewrite(fcinfo),
        42 => stats::sql_compact_stats(fcinfo),
        43 => stats::sql_partition_lock(fcinfo),
        44 => stats::sql_partition_lock_tag(fcinfo),
        45 => core::sql_f2_init(fcinfo),
        46 => core::sql_meta_resize(fcinfo),
        47 => core::sql_scan_counters(fcinfo),
        48 => core::sql_prune_counters(fcinfo),
        49 => core::sql_plan_cache(fcinfo),
        50 => core::sql_plan_snapshot(fcinfo),
        51 => core::sql_scan_owns_cddir(fcinfo),
        52 => core::sql_f2_meta(fcinfo),
        53 => core::sql_f2_scopes(fcinfo),
        54 => core::sql_plan_cache_shm(fcinfo),
        55 => core::sql_plan_cache_drop(fcinfo),
        56 => core::sql_f2_scope_dir(fcinfo),
        57 => core::sql_f2_sections(fcinfo),
        58 => core::sql_f2_add_part(fcinfo),
        59 => core::sql_f2_drop_part(fcinfo),
        60 => core::sql_f2_split(fcinfo),
        61 => core::sql_f2_split_many(fcinfo),
        62 => core::sql_f2_merge(fcinfo),
        63 => core::sql_f2_partitions(fcinfo),
        64 => core::sql_f2_parts(fcinfo),
        65 => core::sql_f2_range(fcinfo),
        66 => core::sql_stage_flushes(fcinfo),
        67 => core::sql_pend_del_reads(fcinfo),
        68 => core::sql_f2_check(fcinfo),
        69 => core::sql_f2_check_keys(fcinfo),
        70 => core::sql_f2_leaves(fcinfo),
        71 => core::sql_f2_pending_dead(fcinfo),
        72 => core::sql_f2_array_layout(fcinfo),
        73 => decoders::sql_dec_row_pack(fcinfo),
        74 => decoders::sql_dec_row_pack_check(fcinfo),
        75 => decoders::sql_dec_blob(fcinfo),
        76 => decoders::sql_dec_chunk(fcinfo),
        77 => decoders::sql_dec_schema_nsort(fcinfo),
        78 => decoders::sql_dec_tid_hash(fcinfo),
        79 => decoders::sql_dec_preagg(fcinfo),
        80 => decoders::sql_dec_meta_totals(fcinfo),
        81 => decoders::sql_dec_own(fcinfo),
        82 => decoders::sql_dec_damage(fcinfo),
        83 => decoders::sql_dec_section(fcinfo),
        84 => enc::sql_f2_enc(fcinfo),
        85 => enc::sql_f2_sparse(fcinfo),
        86 => enc::sql_f2_key(fcinfo),
        87 => enc::sql_f2_fsst(fcinfo),
        88 => enc::sql_f2_fsst_len_decoded(fcinfo),
        89 => enc::sql_f2_col_codec_stats(fcinfo),
        90 => enc::sql_f2_zstd_dict_count(fcinfo),
        91 => format_vis_zone::sql_upgrade_format(fcinfo),
        92 => format_vis_zone::sql_meta_caps(fcinfo),
        93 => format_vis_zone::sql_unallocated_compat_bit(fcinfo),
        94 => format_vis_zone::sql_part_versions(fcinfo),
        95 => format_vis_zone::sql_f23_section_known(fcinfo),
        96 => format_vis_zone::sql_f23_part_meta(fcinfo),
        97 => format_vis_zone::sql_set_meta_flags(fcinfo),
        98 => format_vis_zone::sql_clear_meta_flags(fcinfo),
        99 => format_vis_zone::sql_corrupt_cost_synopsis(fcinfo),
        100 => format_vis_zone::sql_source_pages(fcinfo),
        101 => l0_pack::sql_spec_owns_declarations(fcinfo),
        102 => l0_pack::sql_stage_spec_abort(fcinfo),
        103 => l0_pack::sql_l0_hot_dirs(fcinfo),
        104 => l0_pack::sql_l0_hot_hold_fatal(fcinfo),
        105 => l0_pack::sql_l0_hot_holders(fcinfo),
        106 => l0_pack::sql_l0_hot_promote(fcinfo),
        107 => l0_pack::sql_l0_totals(fcinfo),
        108 => l0_pack::sql_stage_sub_scans(fcinfo),
        109 => l0_pack::sql_stage_routes(fcinfo),
        110 => stats::sql_l0_stats(fcinfo),
        111 => stats::sql_l0_plan_probe(fcinfo),
        112 => l0_pack::sql_pack_drain(fcinfo),
        113 => l0_pack::sql_pack_pending(fcinfo),
        114 => l0_pack::sql_pack_stats(fcinfo),
        115 => l0_pack::sql_pack_rehome(fcinfo),
        116 => stats::sql_pend_loop(fcinfo),
        117 => stats::sql_poke_sealed(fcinfo),
        118 => format_vis_zone::sql_s55_point_dir(fcinfo),
        119 => format_vis_zone::sql_point_keys(fcinfo),
        120 => pull_prune::sql_f2_pull(fcinfo),
        121 => stats::sql_part_stream_abort_holdoff(fcinfo),
        122 => stats::sql_tail_snapshot(fcinfo),
        123 => stats::sql_tail_read(fcinfo),
        124 => stats::sql_rehome_stats(fcinfo),
        125 => format_vis_zone::sql_tid_offsets(fcinfo),
        126 => format_vis_zone::sql_tid_hash_stats(fcinfo),
        127 => stats::sql_hold_track_meta(fcinfo),
        128 => stats::sql_track_read(fcinfo),
        129 => stats::sql_unique_partial_insert(fcinfo),
        130 => format_vis_zone::sql_f2_seal(fcinfo),
        131 => format_vis_zone::sql_f2_vis_count(fcinfo),
        132 => format_vis_zone::sql_f2_part_xids(fcinfo),
        133 => format_vis_zone::sql_f2_vers(fcinfo),
        134 => wide::sql_wide_io_stats(fcinfo),
        135 => wide::sql_wide_part_bytes(fcinfo),
        136 => wide::sql_meta_compat_flags(fcinfo),
        137 => wide::sql_part_dyn_inspect(fcinfo),
        138 => wide::sql_part_desc_flags(fcinfo),
        139 => wide::sql_part_corrupt(fcinfo),
        140 => wide::sql_blocked_sec_stats(fcinfo),
        141 => wide::sql_blocked_sec_info(fcinfo),
        142 => format_vis_zone::sql_zone_verdict_f8(fcinfo),
        143 => format_vis_zone::sql_zone_verdict_i8(fcinfo),
        144 => format_vis_zone::sql_zone_dump(fcinfo),
        145 => format_vis_zone::sql_zone_census(fcinfo),
        146 => alloc::sql_f2_release_uncommitted(fcinfo),
        _ => Err(err_msg(format!("unknown f2 test SQL id {id}"))),
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_test_sql(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let ret = dispatch_sql(id, fcinfo)?;
                match ret {
                    SqlRet::Void => {
                        *out = 0;
                        *isnull = false;
                    }
                    SqlRet::Null => {
                        *out = 0;
                        *isnull = true;
                    }
                    SqlRet::Datum(d) => {
                        *out = d;
                        *isnull = false;
                    }
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_test_subxact(
    kind: i32,
    rel: *mut HostRel,
    mode: i32,
    check: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || decoders::dispatch_subxact(kind, rel, mode, check);
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_test_sql: sift_pg_base::FnTable<8> =
    sift_pg_base::FnTable([
        common_capi::f2t_arg_bound as *const ::core::ffi::c_void,
        common_capi::f2t_open_col_index as *const ::core::ffi::c_void,
        common_capi::f2t_open_index as *const ::core::ffi::c_void,
        stats::sift_f2_build_add_derived_temp as *const ::core::ffi::c_void,
        stats::sift_f2_build_set_stats as *const ::core::ffi::c_void,
        stats::sift_f2_build_stats_monotonic as *const ::core::ffi::c_void,
        stats::sift_f2_build_stats_reset as *const ::core::ffi::c_void,
        stats::sift_f2_build_unique_stats_error as *const ::core::ffi::c_void,
    ]);
