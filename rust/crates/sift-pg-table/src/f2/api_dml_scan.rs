use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::{
    BulkInsertStateData, ParallelTableScanDescData, ScanKeyData, TableScanDescData, TmFailureData,
    ValidateIndexState,
};
#[inline]
pub fn item_ptr_bound_pack(t: CItemPointerData) -> u64 {
    (u64::from(t.block()) << 16) | u64::from(t.ip_posid)
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStageBy {
    pub xid: u32,
    pub cid: u32,
    pub sub: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub _pad: [u8; 2],
    pub row_bounds: *const c_void,
}
use crate::leaf::aux::scan_rel as sift_pg_tbl_scan_rel;
macro_rules! dml_tramp {
    (void $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] => $body:expr;)*) => {
        $(
            $(#[$attr])*
            #[allow(clippy::too_many_arguments)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid relation/scan and FFI pointers.
                unsafe { crate::common::tbl_pg_void($rel, || $body) }
            }
        )*
    };
    (val $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] -> $ret:ty => $body:expr;)*) => {
        $(
            $(#[$attr])*
            #[allow(clippy::too_many_arguments)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid relation/scan and FFI pointers.
                unsafe { crate::common::tbl_pg_val($rel, || $body) }
            }
        )*
    };
}

dml_tramp! { void
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_set_new_filelocator(rel: *mut sift_abi::HostRel, newloc: *const sift_abi::ffi::CRelFileLocator, persistence: c_char, freeze_xid: *mut u32, minmulti: *mut u32) [rel = rel] =>
        crate::am::entry::sift_rs_tbl_f2_relation_set_new_filelocator(rel, newloc.cast(), persistence, freeze_xid, minmulti);
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_nontransactional_truncate(rel: *mut sift_abi::HostRel) [rel = rel] =>
        crate::leaf::am::am_truncate_try(rel);
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_copy_data(rel: *mut sift_abi::HostRel, newloc: *const sift_abi::ffi::CRelFileLocator) [rel = rel] =>
        crate::leaf::am::am_copy_data_try(rel, newloc.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_estimate_size(rel: *mut sift_abi::HostRel, attr_widths: *mut i32, pages: *mut u32, tuples: *mut f64, allvisfrac: *mut f64) [rel = rel] =>
        crate::leaf::am::am_estimate_size_try(rel, attr_widths, pages, tuples, allvisfrac);
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_validate_scan(tbl: *mut sift_abi::HostRel, idx: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, snap: *mut sift_abi::HostSnap, state: *mut ValidateIndexState) [rel = tbl.cast()] =>
        crate::am::entry::sift_rs_tbl_f2_index_validate_scan(tbl.cast(), idx, info.cast(), snap, state.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_insert(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, cid: u32, options: c_int, _bistate: *mut BulkInsertStateData) [rel = rel] =>
        crate::leaf::dml::dml_tuple_insert_try(rel, slot, cid, options);
    #[unsafe(no_mangle)]
    sift_tbl_f2_multi_insert(rel: *mut sift_abi::HostRel, slots: *mut *mut sift_abi::HostSlot, nslots: c_int, cid: u32, options: c_int, _bistate: *mut BulkInsertStateData) [rel = rel] =>
        crate::leaf::dml::dml_multi_insert_try(rel, slots.cast(), nslots, cid, options);
    #[unsafe(no_mangle)]
    sift_tbl_f2_finish_bulk_insert(rel: *mut sift_abi::HostRel, _options: c_int) [rel = rel] =>
        crate::leaf::dml::dml_finish_bulk_try(rel);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_insert_speculative(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, cid: u32, _options: c_int, _bistate: *mut BulkInsertStateData, token: u32) [rel = rel] =>
        crate::leaf::dml::dml_insert_spec_try(rel, slot, cid, token);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_complete_speculative(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, _token: u32, succeeded: bool) [rel = rel] =>
        crate::leaf::dml::dml_complete_spec_try(rel, slot, succeeded);
    #[unsafe(no_mangle)]
    sift_tbl_f2_scan_end(scan: *mut sift_abi::HostScan) [rel = sift_pg_tbl_scan_rel(scan).cast()] =>
        crate::leaf::scan::sc_end_try(scan);
}

dml_tramp! { val
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_build_range_scan(tbl: *mut sift_abi::HostRel, idx: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, allow_sync: bool, _anyvisible: bool, progress: bool, start_blk: u32, numblks: u32, cb: *const c_void, cb_state: *mut c_void, scan: *mut sift_abi::HostScan) [rel = tbl.cast()] -> f64 =>
        crate::leaf::am::am_index_build_try((tbl.cast(), idx.cast(), info.cast()), (allow_sync, progress), (start_blk, numblks), (cb, cb_state), scan);
    #[unsafe(no_mangle)]
    sift_tbl_f2_parallelscan_initialize(rel: *mut sift_abi::HostRel, pscan: *mut ParallelTableScanDescData) [rel = rel] -> usize =>
        crate::leaf::scan::sc_par_init_try(rel, pscan.cast());
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_tid_valid(scan: *mut sift_abi::HostScan, tid: *const CItemPointerData) [rel = sift_pg_tbl_scan_rel(scan).cast()] -> bool => {
        let t = *tid;
        crate::leaf::scan::sc_tid_valid_try(scan, t.block(), t.ip_posid)
    };
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_copy_for_cluster_rs(
    old_tbl: *mut sift_abi::HostRel,
    new_tbl: *mut sift_abi::HostRel,
    oldest: u32,
    xid_cutoff: *mut u32,
    multi_cutoff: *mut u32,
    num_tuples: *mut f64,
    tups_vac: *mut f64,
    tups_dead: *mut f64,
) {
    // SAFETY: caller passes valid cluster copy handles.
    unsafe {
        crate::common::tbl_pg_void(old_tbl.cast(), || {
            crate::leaf::am::am_copy_for_cluster_try(
                old_tbl.cast(),
                new_tbl.cast(),
                oldest,
                (xid_cutoff, multi_cutoff),
                (num_tuples, tups_vac, tups_dead),
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_delete(
    rel: *mut sift_abi::HostRel,
    tid: *mut sift_abi::ffi::CItemPointerData,
    cid: u32,
    snap: *mut sift_abi::HostSnap,
    cross: *mut sift_abi::HostSnap,
    wait: bool,
    tmfd: *mut TmFailureData,
    moving: bool,
) -> c_int {
    // SAFETY: caller passes valid tuple delete arguments.
    unsafe {
        crate::common::tbl_pg_val(rel, || {
            crate::leaf::dml::dml_tuple_delete_try(
                rel,
                tid,
                cid,
                snap.cast(),
                cross,
                (wait, moving),
                tmfd.cast(),
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_update(
    rel: *mut sift_abi::HostRel,
    otid: *mut sift_abi::ffi::CItemPointerData,
    slot: *mut sift_abi::HostSlot,
    cid: u32,
    snap: *mut sift_abi::HostSnap,
    cross: *mut sift_abi::HostSnap,
    wait: bool,
    tmfd: *mut TmFailureData,
    lockmode: *mut c_int,
    upd_idx: *mut c_int,
) -> c_int {
    // SAFETY: caller passes valid tuple update arguments.
    unsafe {
        crate::common::tbl_pg_val(rel, || {
            crate::leaf::dml::dml_tuple_update_try(
                rel,
                otid,
                slot,
                cid,
                (snap.cast(), cross),
                wait,
                (tmfd.cast(), lockmode, upd_idx),
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_estimate(rel: *mut sift_abi::HostRel) -> usize {
    // SAFETY: caller passes valid relation handle.
    unsafe { crate::common::tbl_pg_val(rel, || crate::leaf::scan::sc_par_estimate_try(rel)) }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_rescan(
    scan: *mut sift_abi::HostScan,
    _key: *mut ScanKeyData,
    _set_params: bool,
    _allow_strat: bool,
    _allow_sync: bool,
    _allow_pagemode: bool,
) {
    // SAFETY: caller passes valid scan handle.
    unsafe {
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(scan).cast(), || {
            crate::leaf::scan::sc_rescan_try(scan)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_getnextslot(
    scan: *mut sift_abi::HostScan,
    dir: c_int,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: caller passes valid scan and slot handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).cast(), || {
            crate::leaf::scan::sc_next_try(scan, dir, slot)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_set_tidrange(
    scan: *mut sift_abi::HostScan,
    mintid: *const CItemPointerData,
    maxtid: *const CItemPointerData,
) {
    // SAFETY: caller passes valid scan and tid range bounds.
    unsafe {
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(scan).cast(), || {
            crate::leaf::scan::sc_set_tidrange_try(
                scan,
                item_ptr_bound_pack(*mintid),
                item_ptr_bound_pack(*maxtid),
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_analyze_next_block(
    scan: *mut sift_abi::HostScan,
    stream: *mut sift_abi::HostReadStream,
) -> bool {
    // SAFETY: caller passes valid scan and read stream handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).cast(), || {
            crate::leaf::scan::sc_analyze_next_block_try(scan, stream.cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_analyze_next_tuple_rs(
    scan: *mut sift_abi::HostScan,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: caller passes valid scan, counters, and slot handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).cast(), || {
            crate::leaf::scan::sc_analyze_next_tuple_try(scan, liverows, deadrows, slot)
        })
    }
}

pub unsafe extern "C" fn sift_tbl_f2_rewrite_rows(
    old_tbl: *mut sift_abi::HostRel,
    new_tbl: *mut sift_abi::HostRel,
    oldest: u32,
) -> f64 {
    // SAFETY: caller passes valid old/new table relations.
    unsafe {
        crate::common::tbl_pg_out(old_tbl.cast(), 0.0f64, |out| {
            crate::leaf::am::am_rewrite_rows_try(old_tbl.cast(), new_tbl.cast(), oldest, out)
        })
    }
}
pub unsafe fn sift_tbl_f2_publish_staged(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    by: CSiftStageBy,
    token: u32,
) {
    // SAFETY: caller passes valid relation and store pointers.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::leaf::dml::dml_publish_staged_try(
                rel,
                &*store,
                tid,
                (&raw const by).cast(),
                token,
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fetch_row_scoped(
    rel: *mut sift_abi::HostRel,
    tid: *mut sift_abi::ffi::CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: caller passes valid relation, tid, snapshot, and slot pointers.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::leaf::dml::dml_fetch_row_scoped_try(rel, tid, snap, slot, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_reinitialize(
    _rel: *mut sift_abi::HostRel,
    pscan: *mut ParallelTableScanDescData,
) {
    // SAFETY: `pscan` is a valid parallel scan descriptor.
    unsafe { crate::f2::scan_prune::sift_rs_tbl_f2_parallelscan_reinitialize(pscan.cast()) }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_begin(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    nkeys: c_int,
    key: *mut ScanKeyData,
    pscan: *mut ParallelTableScanDescData,
    flags: u32,
) -> *mut TableScanDescData {
    // SAFETY: caller passes valid scan_begin arguments.
    unsafe {
        crate::common::tbl_pg_ptr(rel, || {
            crate::leaf::scan::sc_begin_try(rel, snap, nkeys, key.cast(), pscan.cast(), flags)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_getnextslot_tidrange(
    scan: *mut sift_abi::HostScan,
    dir: c_int,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: delegates to `sift_tbl_f2_scan_getnextslot`.
    unsafe { sift_tbl_f2_scan_getnextslot(scan, dir, slot) }
}
