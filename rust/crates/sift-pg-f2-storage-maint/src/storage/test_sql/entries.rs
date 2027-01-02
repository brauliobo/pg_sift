//! SQL test entrypoints and C-exported SRF/record helpers ported from `postgres/test/storage.c`.

use super::SqlRet;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
use sift_pg_base::pg::sql_call::IntoDatum;
use sift_pg_base::pg::{PgError, SqlCall, guard, pg_entry};
use sift_pg_sys::pg as pg_sys;

impl IntoDatum for SqlRet {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        match self {
            Self::Void => Some(0),
            Self::Null => None,
            Self::Datum(d) => Some(d),
        }
    }
}

#[pg_entry(export, abi = "C", entry = f2t_record_result)]
pub unsafe fn f2t_record_result_export(
    fcinfo: *mut pg_sys::FunctionCallInfoBaseData,
    values: *mut pg_sys::Datum,
    nulls: *mut bool,
) -> Result<pg_sys::Datum, PgError> {
    // SAFETY: caller provides a live `FunctionCallInfo` with composite return type and matching arrays.
    let d = guard(|| unsafe { sift_pg_base::pg::server::sift_result_row(fcinfo.cast(), values.cast(), nulls) })?;
    Ok(d as pg_sys::Datum)
}

#[pg_entry(export, abi = "C", entry = f2t_srf_begin)]
pub unsafe fn f2t_srf_begin_export(
    fcinfo: *mut pg_sys::FunctionCallInfoBaseData,
) -> Result<*mut pg_sys::ReturnSetInfo, PgError> {
    // SAFETY: caller passes a live `FunctionCallInfo` for an SRF; `InitMaterializedSRF` validates `resultinfo`.
    let rsi = guard(|| unsafe {
        let rsi = (*fcinfo).resultinfo.cast::<pg_sys::ReturnSetInfo>();
        if rsi.is_null() {
            return ptr::null_mut();
        }
        sift_pg_base::pg::server::InitMaterializedSRF(fcinfo.cast(), 0);
        rsi
    })?;
    if rsi.is_null() {
        return Err(SiftError::unsupported("set-valued function called in context that cannot accept a set", "").into());
    }
    Ok(rsi)
}

#[pg_entry(export, abi = "C", entry = f2t_srf_put)]
pub unsafe fn f2t_srf_put_export(
    rsi: *mut pg_sys::ReturnSetInfo,
    values: *mut pg_sys::Datum,
    nulls: *mut bool,
) -> Result<(), PgError> {
    // SAFETY: caller passes a live `ReturnSetInfo` initialized by `f2t_srf_begin` and matching arrays.
    guard(|| unsafe { pg_sys::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc, values, nulls) })?;
    Ok(())
}

macro_rules! f2t_sql_entries {
    ($($name:ident => $id:expr),* $(,)?) => {
        $(
            #[pg_entry(sql)]
            pub fn $name(call: SqlCall<'_>) -> Result<SqlRet, PgError> {
                // SAFETY: `call.host()` is the active PG `FunctionCallInfo` for this SQL call.
                Ok(super::dispatch_sql($id, unsafe { &mut *call.host().as_ptr() })?)
            }
        )*
    };
}

f2t_sql_entries! {
    sift_test_f2_alloc => 0,
    sift_test_f2_pin_scale => 1,
    sift_test_f2_pin_codec => 2,
    sift_test_f2_pack_tails => 3,
    sift_test_f2_state_flags => 4,
    sift_test_f2_pack_info => 5,
    sift_test_f2_alloc_stream => 6,
    sift_test_f2_alloc_below => 7,
    sift_test_f2_release => 8,
    sift_test_f2_release_retry => 9,
    sift_test_f2_epoch_unwind => 10,
    sift_test_f2_reclaim => 11,
    sift_test_f2_reclaim_batch => 12,
    sift_test_f2_sweep => 13,
    sift_test_f2_extend_file => 14,
    sift_test_f2_bulk_extent => 15,
    sift_test_f2_tail_shrink => 16,
    sift_test_f2_tail_relocate => 17,
    sift_test_f2_part_blocks => 18,
    sift_test_f2_meta_inline => 19,
    sift_test_f2_fsm => 20,
    sift_test_f2_fsm_recycle_stats => 21,
    sift_test_f2_meta_alloc => 22,
    sift_test_f2_lease_evict => 23,
    sift_test_f2_dump => 24,
    sift_test_f2_encs => 25,
    sift_test_f2_leaf_zones => 26,
    sift_test_f2_stage => 27,
    sift_test_f2_stage_flush => 28,
    sift_test_f2_stage_rows => 29,
    sift_test_f2_slab => 30,
    sift_test_f2_slab_flush => 31,
    sift_test_f2_delete => 32,
    sift_test_f2_dv_append => 33,
    sift_test_f2_pending => 34,
    sift_test_f2_dv => 35,
    sift_test_f2_visible => 36,
    sift_test_build_unique_stats => 37,
    sift_test_build_stats => 38,
    sift_test_check_flip => 39,
    sift_test_check_legacy_delvec => 40,
    sift_test_check_rewrite => 41,
    sift_test_f2_compact_stats => 42,
    sift_test_f2_partition_lock => 43,
    sift_test_f2_partition_lock_tag => 44,
    sift_test_f2_init => 45,
    sift_test_f2_meta_resize => 46,
    sift_test_f2_scan_counters => 47,
    sift_test_f2_prune_counters => 48,
    sift_test_f2_plan_cache => 49,
    sift_test_f2_plan_snapshot => 50,
    sift_test_f2_scan_owns_cddir => 51,
    sift_test_f2_meta => 52,
    sift_test_f2_scopes => 53,
    sift_test_f2_plan_cache_shm => 54,
    sift_test_f2_plan_cache_drop => 55,
    sift_test_f2_scope_dir => 56,
    sift_test_f2_sections => 57,
    sift_test_f2_add_part => 58,
    sift_test_f2_drop_part => 59,
    sift_test_f2_split => 60,
    sift_test_f2_split_many => 61,
    sift_test_f2_merge => 62,
    sift_test_f2_partitions => 63,
    sift_test_f2_parts => 64,
    sift_test_f2_range => 65,
    sift_test_stage_flushes => 66,
    sift_test_pend_del_reads => 67,
    sift_test_f2_check => 68,
    sift_test_f2_check_keys => 69,
    sift_test_f2_leaves => 70,
    sift_test_f2_pending_dead => 71,
    sift_test_f2_array_layout => 72,
    sift_test_dec_row_pack => 73,
    sift_test_dec_row_pack_check => 74,
    sift_test_dec_blob => 75,
    sift_test_dec_chunk => 76,
    sift_test_dec_schema_nsort => 77,
    sift_test_dec_tid_hash => 78,
    sift_test_dec_preagg => 79,
    sift_test_dec_meta_totals => 80,
    sift_test_dec_own => 81,
    sift_test_dec_damage => 82,
    sift_test_dec_section => 83,
    sift_test_f2_enc => 84,
    sift_test_f2_sparse => 85,
    sift_test_f2_key => 86,
    sift_test_f2_fsst => 87,
    sift_test_f2_fsst_len_decoded => 88,
    sift_test_f2_col_codec_stats => 89,
    sift_test_f2_zstd_dict_count => 90,
    sift_test_f2_upgrade_format => 91,
    sift_test_f2_meta_caps => 92,
    sift_test_f2_unallocated_compat_bit => 93,
    sift_test_f2_part_versions => 94,
    sift_test_f23_section_known => 95,
    sift_test_f23_part_meta => 96,
    sift_test_f2_set_meta_flags => 97,
    sift_test_f2_clear_meta_flags => 98,
    sift_test_f2_corrupt_cost_synopsis => 99,
    sift_test_source_pages => 100,
    sift_test_f2_spec_owns_declarations => 101,
    sift_test_f2_stage_spec_abort => 102,
    sift_test_f2_l0_hot_dirs => 103,
    sift_test_f2_l0_hot_hold_fatal => 104,
    sift_test_f2_l0_hot_holders => 105,
    sift_test_f2_l0_hot_promote => 106,
    sift_test_f2_l0_totals => 107,
    sift_test_f2_stage_sub_scans => 108,
    sift_test_f2_stage_routes => 109,
    sift_test_f2_l0_stats => 110,
    sift_test_f2_l0_plan_probe => 111,
    sift_test_f2_pack_drain => 112,
    sift_test_f2_pack_pending => 113,
    sift_test_f2_pack_stats => 114,
    sift_test_f2_pack_rehome => 115,
    sift_test_f2_pend_loop => 116,
    sift_test_f2_poke_sealed => 117,
    sift_test_s55_point_dir => 118,
    sift_test_f2_point_keys => 119,
    sift_test_f2_pull => 120,
    sift_test_part_stream_abort_holdoff => 121,
    sift_test_f2_tail_snapshot => 122,
    sift_test_f2_tail_read => 123,
    sift_test_f2_rehome_stats => 124,
    sift_test_f2_tid_offsets => 125,
    sift_test_f2_tid_hash_stats => 126,
    sift_test_f2_hold_track_meta => 127,
    sift_test_f2_track_read => 128,
    sift_test_unique_partial_insert => 129,
    sift_test_f2_seal => 130,
    sift_test_f2_vis_count => 131,
    sift_test_f2_part_xids => 132,
    sift_test_f2_vers => 133,
    sift_test_wide_io_stats => 134,
    sift_test_wide_part_bytes => 135,
    sift_test_meta_compat_flags => 136,
    sift_test_part_dyn_inspect => 137,
    sift_test_part_desc_flags => 138,
    sift_test_part_corrupt => 139,
    sift_test_blocked_sec_stats => 140,
    sift_test_blocked_sec_info => 141,
    sift_test_zone_verdict_f8 => 142,
    sift_test_zone_verdict_i8 => 143,
    sift_test_f2_zone_dump => 144,
    sift_test_f2_zone_census => 145,
    sift_test_f2_release_uncommitted => 146,
    sift_test_part_sections => 147,
}

#[pg_entry(sql)]
pub fn sift_test_fetch_slot_owned(call: SqlCall<'_>) -> Result<bool, PgError> {
    let relid = call.value::<u32>(0);
    let tid1 = ptr::with_exposed_provenance_mut::<pg_sys::ItemPointerData>(call.value::<u64>(1) as usize);
    let tid2 = ptr::with_exposed_provenance_mut::<pg_sys::ItemPointerData>(call.value::<u64>(2) as usize);
    // SAFETY: test-only SQL entrypoint opening a valid table and fetching two TIDs into virtual slots.
    let owned = guard(|| unsafe {
        let rel = pg_sys::table_open(relid, ACCESS_SHARE_LOCK);
        let desc = (*rel).rd_att;
        let slot = pg_sys::MakeSingleTupleTableSlot(desc, &raw const pg_sys::TTSOpsVirtual);
        let next = pg_sys::MakeSingleTupleTableSlot(desc, &raw const pg_sys::TTSOpsVirtual);
        let snap = pg_sys::GetActiveSnapshot();
        let res = if !pg_sys::table_tuple_fetch_row_version(rel, tid1, snap, slot) {
            Err(SiftError::invariant("test row not found"))
        } else {
            let mut isnull = false;
            let body = pg_sys::datumCopy(pg_sys::slot_getattr(slot, 3, &mut isnull), false, -1);
            let doc = pg_sys::datumCopy(pg_sys::slot_getattr(slot, 4, &mut isnull), false, -1);
            if !pg_sys::table_tuple_fetch_row_version(rel, tid2, snap, next) {
                Err(SiftError::invariant("second test row not found"))
            } else {
                const TTS_FLAG_SHOULDFREE: u16 = 1 << 2;
                let shouldfree = ((*slot).tts_flags & TTS_FLAG_SHOULDFREE) != 0;
                let eq_body = pg_sys::datumIsEqual(body, pg_sys::slot_getattr(slot, 3, &mut isnull), false, -1);
                let eq_doc = pg_sys::datumIsEqual(doc, pg_sys::slot_getattr(slot, 4, &mut isnull), false, -1);
                Ok(shouldfree && eq_body && eq_doc)
            }
        };
        pg_sys::ExecDropSingleTupleTableSlot(next);
        pg_sys::ExecDropSingleTupleTableSlot(slot);
        pg_sys::table_close(rel, ACCESS_SHARE_LOCK);
        res
    })??;
    Ok(owned)
}
