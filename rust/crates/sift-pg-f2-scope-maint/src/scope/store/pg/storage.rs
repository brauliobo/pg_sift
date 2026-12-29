use core::ffi::c_void;
use sift_abi::handles::{
    ArrayType, ColView, ExprState, ScanKeyData, SiftByteRange, SiftCDict, SiftChunk,
    SiftColDeltaChain, SiftColDeltaPartMap, SiftColDeltaPatchIter, SiftColPred, SiftConnKeys,
    SiftConnPred, SiftDeltaReader, SiftDerivedLinkHeader, SiftDictPredCache, SiftF2ColMap,
    SiftF2ScopeCell, SiftF2ScopeParts, SiftF2Store, SiftGranuleView, SiftIxScan, SiftKeyMap,
    SiftKeyStore, SiftListLookupDecl, SiftPairIter, SiftParBarrier, SiftParLeader, SiftParMember,
    SiftPart, SiftPartDict, SiftPartTailView, SiftPartitionEntry, SiftPreaggGroupHdr,
    SiftPreaggPart, SiftScopeOptions, SiftScopeSpec, SiftU64Set, SiftVariantExcEntry, SiftXidCache,
    SiftXlog, Tuplesortstate,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
#[inline]
unsafe fn try_out<T>(out: *mut T, error: *mut SiftErrBuf, f: impl FnOnce() -> T) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(v) => {
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(e) => crate::status_of(unsafe { &mut *error }, Err(e)),
    }
}
#[inline]
unsafe fn try_void(error: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    crate::status_of(unsafe { &mut *error }, unsafe {
        sift_pg_base::pg::pg_try_call(f)
    })
}
#[cfg(feature = "testing")]
pub(super) unsafe extern "C" fn sift_f2s_pg_relation_open(
    u1: u64,
    out_p0: *mut *mut HostRel,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_out(out_p0, error, || {
            sift_pg_base::pg::server::relation_open(
                u1 as u32,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            )
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_try_relation_open(
    u1: u64,
    out_p0: *mut *mut HostRel,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_out(out_p0, error, || {
            sift_pg_base::pg::externs::try_relation_open(u1 as u32, 0)
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_index_open(
    u1: u64,
    out_p0: *mut *mut HostRel,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_out(out_p0, error, || {
            sift_pg_base::pg::server::index_open(
                u1 as u32,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            )
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_pull_var_clause(
    p0: *mut sift_abi::PgNode,
    out_p1: *mut *mut sift_abi::PgList,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_out(out_p1, error, || {
            sift_pg_base::pg::server::pull_var_clause(p0, 0)
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_lappend_int(
    i0: i64,
    p0: *mut sift_abi::PgList,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    let slot = p0.cast::<*mut sift_abi::PgList>();
    unsafe {
        try_void(error, || {
            *slot = sift_pg_base::pg::server::lappend_int(*slot, i0 as core::ffi::c_int);
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_lappend(
    p0: *mut sift_abi::PgList,
    p1: *mut c_void,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    let slot = p0.cast::<*mut sift_abi::PgList>();
    unsafe {
        try_void(error, || {
            *slot = sift_pg_base::pg::server::lappend(*slot, p1);
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_lappend_oid(
    p0: *mut sift_abi::PgList,
    u1: u64,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    let slot = p0.cast::<*mut sift_abi::PgList>();
    unsafe {
        try_void(error, || {
            *slot = sift_pg_base::pg::server::lappend_oid(*slot, u1 as u32);
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_dsa_free(
    p0: *mut sift_abi::PgDsaArea,
    u1: u64,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { try_void(error, || sift_pg_base::pg::server::dsa_free(p0, u1)) }
}
pub(super) unsafe fn sift_f2s_pg_tuplesort_performsort(
    p0: *mut Tuplesortstate,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_void(error, || {
            sift_pg_base::pg::server::tuplesort_performsort(p0)
        })
    }
}
pub(super) unsafe fn sift_f2s_pg_tuplesort_end(
    p0: *mut Tuplesortstate,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { try_void(error, || sift_pg_base::pg::server::tuplesort_end(p0)) }
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s_pg_table_open_w4_table_open_fact(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_f2s_table_open_fact_nowait(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_f2s_lock_heap_nowait(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::HostRel, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_table_open_collect_derived_vec(u1: u64, out_p0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_try_index_open_nowait(u1: u64, out_p0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_fact_oid(p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_f2s_lock_oid_nowait(u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_conn_relation_oid(p0: *mut core::ffi::c_char, p1: *mut core::ffi::c_char, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_relid_relam(u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_derived_base_oid(p0: *mut sift_abi::HostRel, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_am_oid_is_derived(u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_list_lookup_option(p0: *mut sift_abi::HostRel, out_p1: *mut *mut SiftListLookupDecl);
    pub(super) fn sift_f2s_pg_relation_get_index_list(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::PgList);
    pub(super) fn sift_f2s_pg_catalog_ams(out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_relation_get_index_predicate(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::PgList);
    pub(super) fn sift_f2s_pg_relation_get_index_expressions(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::PgList);
    pub(super) fn sift_f2s_pg_predicate_implied_by(p0: *mut sift_abi::PgList, p1: *mut sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_derived_predicate_ok(p0: *mut sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_resolve(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_scope_journals_validate();
    pub(super) fn sift_f2s_pg_scope_keystores(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_take(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut HostSnap, p2: *mut sift_abi::ffi::CSiftConnStamp, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_vouch(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftConnStamp, p2: *mut HostSnap, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_changed(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftConnStamp, p2: *mut HostSnap, p3: *mut i64, p4: *mut sift_pg_base::abi::engine::CSiftKeyMap, p5: *mut SiftConnKeys, u1: u64, u2: u64, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_has_journal(i0: i64, p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_relation(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut SiftScopeSpec, out_i1: *mut i64, out_i2: *mut i64, out_p3: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_relation_index(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut SiftScopeSpec, out_i1: *mut i64, out_i2: *mut i64, out_p3: *mut *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_hop_index(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut SiftScopeSpec, out_i1: *mut i64, out_i2: *mut i64, out_p3: *mut *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_split_identifier_string(p0: *mut core::ffi::c_char, out_p1: *mut *mut sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_is_in_parallel_mode_register_latest_snap(out_p0: *mut *mut HostSnap);
    pub(super) fn sift_f2s_pg_get_latest_snapshot(out_p0: *mut *mut HostSnap);
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_latest_snapshot(out_p0: *mut *mut HostSnap);
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_tx_snapshot(out_p0: *mut *mut sift_abi::HostSnap);
    pub(super) fn sift_f2s_pg_vacuum_maint_snap(u1: u64, out_p0: *mut *mut HostSnap);
    pub(super) fn sift_f2s_pg_stage_has_pending(p0: *mut sift_abi::HostRel, p1: *mut HostSnap, out_i0: *mut i64);
    pub(super) fn sift_f2s_pg_derived_request_delayed(p0: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_tbl_f2_fold_col_deltas(p0: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_part_granule_dir(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, out_p2: *mut *mut sift_abi::ffi::CSiftGranuleDesc);
    pub(super) fn sift_f2s_pg_part_read_granule_cols(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut bool, p3: *mut sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p4: *mut *mut core::ffi::c_char);
    pub(super) fn sift_f2s_pg_part_read_granule_into(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, want: *const bool, gd: *const sift_abi::ffi::CSiftGranuleDesc, rec: *mut core::ffi::c_char, u1: u64);
    pub(super) fn sift_f2s_pg_part_read_ranges(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut SiftByteRange, p3: *mut core::ffi::c_char);
    pub(super) fn sift_f2s_pg_part_read_nonnull_rows(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut sift_abi::ffi::CSiftGranuleDesc, p3: *mut u16, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_part_read_vers(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p3: *mut *mut sift_abi::ffi::CSiftRowVer);
    pub(super) fn sift_f2s_pg_part_read_tstride(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, u1: u64, out_i0: *mut i64, out_p2: *mut *mut sift_abi::ffi::CSiftTimeStride);
    pub(super) fn sift_f2s_pg_part_read_tids(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p3: *mut *mut u64);
    pub(super) fn sift_f2s_pg_part_dict_load(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, out_p2: *mut *mut SiftPartDict);
    pub(super) fn sift_f2s_pg_tier_host_prime(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_pg_base::abi::CSiftPartDesc);
    pub(super) fn sift_f2s_pg_granule_open_part(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, rec: *const core::ffi::c_char, gd: *const sift_abi::ffi::CSiftGranuleDesc, view: *mut crate::scope::store::cfg::structs::CGranuleView, u1: u64);
    pub(super) fn sift_f2s_pg_granule_tids(p0: *mut SiftGranuleView, p1: *mut u64);
    pub(super) fn sift_f2s_pg_granule_ints(i0: i64, p0: *mut SiftGranuleView, p1: *mut i64, p2: *mut bool);
    pub(super) fn sift_f2s_pg_granule_f8(i0: i64, p0: *mut SiftGranuleView, p1: *mut f64, p2: *mut bool);
    pub(super) fn sift_f2s_pg_granule_strs(i0: i64, p0: *mut SiftGranuleView, p1: *mut sift_pg_base::abi::CSiftStrCell);
    pub(super) fn sift_f2s_pg_granule_str_codes(i0: i64, p0: *mut SiftGranuleView, p1: *mut u32, p2: *mut bool, p3: *mut sift_pg_base::abi::SiftGranuleDict, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_granule_point_strs(i0: i64, p0: *mut SiftGranuleView, p1: *mut u16, p2: *mut sift_pg_base::abi::CSiftStrCell, u1: u64);
    pub(super) fn sift_f2s_pg_granule_point_ints(i0: i64, p0: *mut SiftGranuleView, p1: *mut u16, p2: *mut i64, p3: *mut bool, u1: u64);
    pub(super) fn sift_f2s_pg_granule_point_f8(i0: i64, p0: *mut SiftGranuleView, p1: *mut u16, p2: *mut f64, p3: *mut bool, u1: u64);
    pub(super) fn sift_f2s_pg_granule_tags(i0: i64, p0: *mut SiftGranuleView, p1: *mut u8);
    pub(super) fn sift_f2s_pg_build_col_map(p0: *mut SiftF2Store, p1: *mut sift_abi::HostRel, p2: *mut sift_pg_col::host::types::CSiftPart, out_p3: *mut *mut SiftF2ColMap);
    pub(super) fn sift_f2s_pg_derived_part_id(p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_pag_group(i0: i64, p0: *mut SiftPreaggPart, p1: *mut core::ffi::c_char, u1: u64, out_i1: *mut i64, out_p2: *mut *mut SiftPreaggGroupHdr, out_u2: *mut u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_pag_measure(i0: i64, i1: i64, p0: *mut SiftPreaggPart, p1: *mut SiftPreaggGroupHdr, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_dict_pred_prepare(p0: *mut SiftColPred, p1: *mut SiftPartDict, out_p2: *mut *mut SiftDictPredCache, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_col_delta_data_head(p0: *mut sift_abi::HostRel, p1: *mut SiftPartTailView, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_col_delta_disk_reader(p0: *mut sift_abi::HostRel, u1: u64, u2: u64, u3: u64, out_u4: *mut u64, out_u5: *mut u64, out_u6: *mut u64, out_u7: *mut u64);
    pub(super) fn sift_f2s_pg_palloc(p0: *mut sift_abi::HostRel, p1: *mut SiftColDeltaChain, u1: u64, u2: u64, u3: u64, out_p2: *mut *mut SiftColDeltaPartMap);
    pub(super) fn sift_f2s_pg_col_delta_patch_next(p0: *mut SiftColDeltaPatchIter, out_i0: *mut i64, out_p1: *mut *mut sift_pg_base::abi::CSiftColDeltaPatch, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_cdi_snapshot_map(p0: *mut sift_abi::HostRel, p1: *mut SiftPartitionEntry, p2: *mut SiftPartTailView, p3: *mut sift_pg_col::host::types::CSiftPart, p4: *mut SiftXidCache, u1: u64, out_p6: *mut *mut SiftColDeltaPartMap);
    pub(super) fn sift_f2s_pg_open(i0: i64, p0: *mut SiftF2ScopeParts, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *mut c_void, p3: *mut SiftDeltaReader, out_p4: *mut *mut c_void);
    pub(super) fn sift_f2s_pg_next(p0: *mut SiftDeltaReader, out_p1: *mut *mut c_void);
    pub(super) fn sift_f2s_pg_col_delta_page_hdr(i0: i64, p0: *mut SiftColDeltaChain, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_rowbuf_cell(i0: i64, i1: i64, p0: *mut sift_abi::HostRowBuf, p1: *mut SiftF2ScopeCell);
    pub(super) fn sift_f2s_pg_keystore_open(u1: u64, out_p0: *mut *mut SiftKeyStore);
    pub(super) fn sift_f2s_pg_keystore_close(p0: *mut SiftKeyStore);
    pub(super) fn sift_f2s_pg_keymap_bytes(i0: i64, p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, p1: *mut SiftKeyStore, out_p2: *mut *mut core::ffi::c_char, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_keystore_find_code(p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, p1: *mut SiftKeyStore, p2: *mut core::ffi::c_char, u1: u64, out_i0: *mut i64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_keystore_word_codes(p0: *mut SiftKeyStore, p1: *mut i64, p2: *mut i64, p3: *mut u32, p4: *mut u32, p5: *mut bool, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_keystore_find(i0: i64, p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_cdict_intern(p0: *mut SiftCDict, p1: *mut core::ffi::c_char, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_pair_iter_close(p0: *mut SiftPairIter);
    pub(super) fn sift_f2s_pg_uncommitted_guard_track_part(p0: *mut sift_abi::HostBuildGuard, p1: *mut sift_pg_base::abi::CSiftPartDesc, u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_derived_identity(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_table::types::CSiftF2Store, p2: *mut sift_abi::HostRel, p3: *mut SiftDerivedLinkHeader);
    pub(super) fn sift_f2s_pg_col_meta_read_transform_find_lineage_ref(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftManifestScopeRef, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_run_in_subxact(p0: *mut c_void, p1: *mut sift_abi::HostRel, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_u64set_init(p0: *mut SiftU64Set, u1: u64);
    pub(super) fn sift_f2s_pg_u64set_add(p0: *mut SiftU64Set, u1: u64);
    pub(super) fn sift_f2s_pg_u64set_free(p0: *mut SiftU64Set);
    pub(super) fn sift_f2s_pg_par_pool_start(i0: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void);
    pub(super) fn sift_f2s_pg_dsa_allocate(p0: *mut sift_abi::PgDsaArea, p1: *mut c_void, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_par_barrier_await(i0: i64, i1: i64, p0: *mut SiftParMember, p1: *mut SiftParBarrier, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_par_enter(out_p0: *mut *mut SiftParLeader);
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_par_setup(i0: i64, p0: *mut SiftParLeader, p1: *mut HostSnap, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_par_launch(i0: i64, p0: *mut SiftParLeader, p1: *mut core::ffi::c_char, p2: *mut sift_abi::HostRel, p3: *mut SiftParMember, out_i1: *mut i64, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_am_options(p0: *mut sift_abi::HostRel, p1: *mut SiftScopeOptions);
    pub(super) fn sift_f2s_pg_null_test(p0: *mut sift_abi::PgList, out_i0: *mut i64, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_create_executor_state(p0: *mut sift_abi::PgList, p1: *mut sift_abi::PgTupleDesc, out_p2: *mut *mut sift_abi::PgExecutorState, out_p3: *mut *mut ExprState, out_p4: *mut *mut sift_abi::PgExprContext, out_p5: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_f2s_pg_exec_clear_tuple(p0: *mut sift_abi::HostSlot, p1: *mut sift_abi::PgExprContext, out_p2: *mut *mut HostMemCtx);
    pub(super) fn sift_f2s_pg_pred_match(i0: i64, i1: i64, i2: i64, i3: i64, p0: *mut SiftF2ScopeParts, p1: *mut sift_abi::HostSlot, p2: *mut SiftGranuleView, p3: *mut ColView);
    pub(super) fn sift_f2s_pg_exec_store_virtual_tuple(p0: *mut sift_abi::HostSlot, p1: *mut ExprState, p2: *mut sift_abi::PgExprContext, p3: *mut HostMemCtx, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_chunk_open_col(i0: i64, p0: *mut SiftGranuleView, p1: *mut SiftChunk, out_i1: *mut i64, out_p2: *mut *mut SiftVariantExcEntry, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_chunk_row_valid(p0: *mut SiftChunk, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_chunk_close(p0: *mut SiftChunk);
    pub(super) fn sift_f2s_pg_tuplesort_begin_datum(i0: i64, out_p0: *mut *mut Tuplesortstate);
    pub(super) fn sift_f2s_pg_scope_note_map_sort_put(p0: *mut Tuplesortstate, p1: *mut c_void, u1: u64);
    pub(super) fn sift_f2s_pg_tuplesort_getdatum(p0: *mut Tuplesortstate, p1: *mut c_void, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_ixscan_init2(i0: i64, i1: i64, i2: i64, p0: *mut SiftIxScan, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, p3: *mut HostSnap);
    pub(super) fn sift_f2s_pg_ixscan_rescan(p0: *mut SiftIxScan, p1: *mut ScanKeyData);
    pub(super) fn sift_f2s_pg_ixscan_next(p0: *mut SiftIxScan, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_ixscan_end(p0: *mut SiftIxScan);
    pub(super) fn sift_f2s_pg_scope_key_eq_init(i0: i64, p0: *mut ScanKeyData, u1: u64, u2: u64, u3: u64);
    pub(super) fn sift_f2s_pg_construct_array(i0: i64, i1: i64, i2: i64, p0: *mut ScanKeyData, p1: *mut u64, u1: u64, u2: u64, out_p2: *mut *mut ArrayType);
    pub(super) fn sift_f2s_pg_scope_key_datum(i0: i64, p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_scope_key_code(p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, u1: u64, u2: u64, out_i0: *mut i64);
    pub(super) fn sift_f2s_pg_transaction_id_precedes(i0: i64, p0: *mut sift_abi::HostRel, u1: u64, u2: u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_f2s_pred_with_nonnull(i0: i64, i1: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_ix_att_pos(i0: i64, p0: *mut sift_abi::HostRel, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_probe_key(p0: *mut ScanKeyData, u1: u64);
    pub(super) fn sift_f2s_pg_w5b_key_index(p0: *mut ScanKeyData, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_conn_probe_begin_on(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut HostSnap, p2: *mut SiftKeyMap, p3: *mut SiftConnPred, p4: *mut i64, p5: *mut c_void, u1: u64, u2: u64, u3: u64);
    pub(super) fn sift_f2s_pg_conn_pred_test(p0: *mut SiftConnPred, p1: *mut sift_abi::HostSlot, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_slot_getattr(i0: i64, i1: i64, p0: *mut sift_abi::HostSlot, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64, out_u5: *mut u64);
    pub(super) fn sift_f2s_pg_xlog_start(p0: *mut sift_abi::HostRel, p1: *mut SiftXlog);
    pub(super) fn sift_f2s_pg_xlog_register(p0: *mut SiftXlog, p1: *mut sift_abi::HostRel, u1: u64, out_p2: *mut *mut core::ffi::c_char, out_p3: *mut *mut core::ffi::c_char);
    pub(super) fn sift_f2s_pg_page_expect(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, p2: *mut SiftPart, u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_page_sum_ok(p0: *mut core::ffi::c_char, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_page_seal(p0: *mut core::ffi::c_char);
    pub(super) fn sift_f2s_pg_xlog_done(p0: *mut SiftXlog);
    pub(super) fn sift_f2s_pg_xlog_catch_release(p0: *mut SiftXlog, u1: u64);
    pub(super) fn sift_f2s_pg_part_page_block(p0: *mut SiftPart, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_page_get_data(p0: *mut core::ffi::c_char, out_p1: *mut *mut core::ffi::c_char, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_buffer_get_block_number(i0: i64, p0: *mut SiftXlog, out_p1: *mut *mut core::ffi::c_char, out_p2: *mut *mut core::ffi::c_char, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_mem_allocset_create(p0: *mut sift_abi::HostRel, u1: u64, u2: u64, u3: u64);
}
