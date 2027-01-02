use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::{
    BulkInsertStateData, ParallelTableScanDescData, ScanKeyData, TableScanDescData, ValidateIndexState,
};
#[inline]
pub fn item_ptr_bound_pack(t: CItemPointerData) -> u64 {
    (u64::from(t.block()) << 16) | u64::from(t.ip_posid)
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
        { (*freeze_xid,*minmulti) = crate::leaf::am::am_set_new_filelocator_try(&*rel,&*newloc,persistence)?; Ok(()) };
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_nontransactional_truncate(rel: *mut sift_abi::HostRel) [rel = rel] =>
        crate::leaf::am::am_truncate_try(&*rel);
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_copy_data(rel: *mut sift_abi::HostRel, newloc: *const sift_abi::ffi::CRelFileLocator) [rel = rel] =>
        crate::leaf::am::am_copy_data_try(&*rel, &*newloc);
    #[unsafe(no_mangle)]
    sift_tbl_f2_relation_estimate_size(rel: *mut sift_abi::HostRel, attr_widths: *mut i32, pages: *mut u32, tuples: *mut f64, allvisfrac: *mut f64) [rel = rel] =>
        {
            let widths = if attr_widths.is_null() { None } else {
                Some(sift_pg_base::guard::opt_slice_mut(attr_widths, crate::leaf::aux::rel_natts(&*rel)? as usize))
            };
            (*pages,*tuples,*allvisfrac) = crate::leaf::am::am_estimate_size_try(&*rel,widths)?;
            Ok(())
        };
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_validate_scan(tbl: *mut sift_abi::HostRel, idx: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, snap: *mut sift_abi::HostSnap, state: *mut ValidateIndexState) [rel = tbl.cast()] =>
        crate::leaf::am::am_index_validate_try(&*tbl,&*idx,
            PgRef::from_raw(info).ok_or_else(|| sift_host::SiftError::invariant("missing index metadata"))?, &*snap,
            PgRef::from_raw(state).ok_or_else(|| sift_host::SiftError::invariant("missing validation state"))?);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_insert(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, cid: u32, options: c_int, _bistate: *mut BulkInsertStateData) [rel = rel] =>
        crate::leaf::dml::dml_tuple_insert_try(&*rel, &*slot, cid, options);
    #[unsafe(no_mangle)]
    sift_tbl_f2_multi_insert(rel: *mut sift_abi::HostRel, slots: *mut *mut sift_abi::HostSlot, nslots: c_int, cid: u32, options: c_int, _bistate: *mut BulkInsertStateData) [rel = rel] =>
        crate::leaf::dml::dml_multi_insert_try(&*rel, sift_pg_base::guard::opt_slice(slots.cast(), nslots.max(0) as usize), cid, options);
    #[unsafe(no_mangle)]
    sift_tbl_f2_finish_bulk_insert(rel: *mut sift_abi::HostRel, _options: c_int) [rel = rel] =>
        crate::leaf::dml::dml_finish_bulk_try(&*rel);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_insert_speculative(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, cid: u32, _options: c_int, _bistate: *mut BulkInsertStateData, token: u32) [rel = rel] =>
        crate::leaf::dml::dml_insert_spec_try(&*rel, &*slot, cid, token);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_complete_speculative(rel: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot, _token: u32, succeeded: bool) [rel = rel] =>
        crate::leaf::dml::dml_complete_spec_try(&*rel, &*slot, succeeded);
    #[unsafe(no_mangle)]
    sift_tbl_f2_scan_end(scan: *mut sift_abi::HostScan) [rel = sift_pg_tbl_scan_rel(&*scan).as_ptr()] =>
        crate::leaf::scan::sc_end_try(&mut *scan);
}

dml_tramp! { val
    #[unsafe(no_mangle)]
    sift_tbl_f2_index_build_range_scan(tbl: *mut sift_abi::HostRel, idx: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, allow_sync: bool, _anyvisible: bool, progress: bool, start_blk: u32, numblks: u32, cb: *const c_void, cb_state: *mut c_void, scan: *mut sift_abi::HostScan) [rel = tbl.cast()] -> f64 =>
        crate::leaf::am::am_index_build_try(
            (&*tbl, &*idx, PgRef::from_raw(info).ok_or_else(|| sift_host::SiftError::invariant("missing index metadata"))?),
            (allow_sync, progress), (start_blk, numblks), crate::common::cast_fn_ptr(cb.cast()), core::ptr::NonNull::new(cb_state.cast()), PgRef::from_raw(scan));
    #[unsafe(no_mangle)]
    sift_tbl_f2_parallelscan_initialize(rel: *mut sift_abi::HostRel, pscan: *mut ParallelTableScanDescData) [rel = rel] -> usize =>
        crate::leaf::scan::sc_par_init_try(&*rel, PgRef::from_raw(pscan.cast()).ok_or_else(|| sift_host::SiftError::invariant("missing parallel descriptor"))?);
    #[unsafe(no_mangle)]
    sift_tbl_f2_tuple_tid_valid(scan: *mut sift_abi::HostScan, tid: *const CItemPointerData) [rel = sift_pg_tbl_scan_rel(&*scan).as_ptr()] -> bool => {
        let t = *tid;
        crate::leaf::scan::sc_tid_valid_try(&*scan, t.block(), t.ip_posid)
    };
}

#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_tbl_f2_copy_for_cluster_rs(
    old_tbl: Option<&sift_abi::HostRel>,
    new_tbl: Option<&sift_abi::HostRel>,
    oldest: u32,
    xid_cutoff: Option<&mut u32>,
    multi_cutoff: Option<&mut u32>,
    num_tuples: Option<&mut f64>,
    tups_vac: Option<&mut f64>,
    tups_dead: Option<&mut f64>,
) {
    let (
        Some(old_tbl),
        Some(new_tbl),
        Some(xid_cutoff),
        Some(multi_cutoff),
        Some(num_tuples),
        Some(tups_vac),
        Some(tups_dead),
    ) = (old_tbl, new_tbl, xid_cutoff, multi_cutoff, num_tuples, tups_vac, tups_dead)
    else {
        return;
    };
    // SAFETY: all cluster copy handles and output pointers are valid.
    unsafe {
        crate::common::tbl_pg_void(old_tbl.as_ptr(), || {
            (*multi_cutoff, *num_tuples, *tups_vac, *tups_dead) =
                crate::leaf::am::am_copy_for_cluster_try(old_tbl, new_tbl, oldest)?;
            *xid_cutoff = oldest;
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_tbl_f2_tuple_delete(
    rel: Option<&sift_abi::HostRel>,
    tid: Option<&sift_abi::ffi::CItemPointerData>,
    cid: u32,
    snap: Option<&sift_abi::HostSnap>,
    cross: Option<&sift_abi::HostSnap>,
    wait: bool,
    tmfd: Option<&mut core::mem::MaybeUninit<sift_pg_sys::pg::TM_FailureData>>,
    moving: bool,
) -> c_int {
    let (Some(rel), Some(tid), Some(tmfd)) = (rel, tid, tmfd) else { return 0 };
    // SAFETY: all tuple delete arguments are valid.
    unsafe {
        crate::common::tbl_pg_val(rel.as_ptr(), || {
            crate::leaf::dml::dml_tuple_delete_try(
                rel,
                *tid,
                cid,
                snap,
                cross,
                (wait, moving),
                tmfd.write(crate::leaf::lock::empty_failure()),
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_tbl_f2_tuple_update(
    rel: Option<&sift_abi::HostRel>,
    otid: Option<&sift_abi::ffi::CItemPointerData>,
    slot: Option<&sift_abi::HostSlot>,
    cid: u32,
    snap: Option<&sift_abi::HostSnap>,
    cross: Option<&sift_abi::HostSnap>,
    wait: bool,
    tmfd: Option<&mut core::mem::MaybeUninit<sift_pg_sys::pg::TM_FailureData>>,
    lockmode: Option<&mut core::mem::MaybeUninit<c_int>>,
    upd_idx: Option<&mut core::mem::MaybeUninit<c_int>>,
) -> c_int {
    let (Some(rel), Some(otid), Some(slot), Some(tmfd), Some(lockmode), Some(upd_idx)) =
        (rel, otid, slot, tmfd, lockmode, upd_idx)
    else {
        return 0;
    };
    // SAFETY: all tuple update arguments are valid.
    unsafe {
        crate::common::tbl_pg_val(rel.as_ptr(), || {
            crate::leaf::dml::dml_tuple_update_try(
                rel,
                *otid,
                slot,
                cid,
                (snap, cross),
                wait,
                (tmfd.write(crate::leaf::lock::empty_failure()), lockmode, upd_idx),
            )
        })
    }
}
pub extern "C" fn sift_tbl_f2_parallelscan_estimate(rel: Option<&sift_abi::HostRel>) -> usize {
    let Some(rel) = rel else { return 0 };
    unsafe { crate::common::tbl_pg_val(rel.as_ptr(), || crate::leaf::scan::sc_par_estimate_try(rel)) }
}
pub extern "C" fn sift_tbl_f2_scan_rescan(
    scan: Option<&mut sift_abi::HostScan>,
    _key: Option<&ScanKeyData>,
    _set_params: bool,
    _allow_strat: bool,
    _allow_sync: bool,
    _allow_pagemode: bool,
) {
    let Some(scan) = scan else { return };
    // SAFETY: `scan` is a valid scan handle.
    unsafe {
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(scan).as_ptr(), || crate::leaf::scan::sc_rescan_try(scan))
    }
}
pub extern "C" fn sift_tbl_f2_scan_getnextslot(
    scan: Option<&mut sift_abi::HostScan>,
    dir: c_int,
    slot: Option<&sift_abi::HostSlot>,
) -> bool {
    let (Some(scan), Some(slot)) = (scan, slot) else { return false };
    // SAFETY: `scan` and `slot` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::leaf::scan::sc_next_try(scan, dir, slot)
        })
    }
}
pub extern "C" fn sift_tbl_f2_scan_set_tidrange(
    scan: Option<&mut sift_abi::HostScan>,
    mintid: Option<&CItemPointerData>,
    maxtid: Option<&CItemPointerData>,
) {
    let (Some(scan), Some(mintid), Some(maxtid)) = (scan, mintid, maxtid) else { return };
    // SAFETY: `scan` and tid range bounds are valid handles.
    unsafe {
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::leaf::scan::sc_set_tidrange_try(scan, item_ptr_bound_pack(*mintid), item_ptr_bound_pack(*maxtid))
        })
    }
}
pub extern "C" fn sift_tbl_f2_scan_analyze_next_block(
    scan: Option<&mut sift_abi::HostScan>,
    stream: Option<&sift_abi::HostReadStream>,
) -> bool {
    let (Some(scan), Some(stream)) = (scan, stream) else { return false };
    // SAFETY: `scan` and `stream` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::leaf::scan::sc_analyze_next_block_try(scan, stream)
        })
    }
}
pub extern "C" fn sift_tbl_f2_scan_analyze_next_tuple_rs(
    scan: Option<&mut sift_abi::HostScan>,
    liverows: Option<&mut f64>,
    deadrows: Option<&mut f64>,
    slot: Option<&sift_abi::HostSlot>,
) -> bool {
    let (Some(scan), Some(liverows), Some(deadrows), Some(slot)) = (scan, liverows, deadrows, slot) else {
        return false;
    };
    // SAFETY: `scan`, counters, and `slot` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::leaf::scan::sc_analyze_next_tuple_try(scan, liverows, deadrows, slot)
        })
    }
}

pub extern "C" fn sift_tbl_f2_rewrite_rows(
    old_tbl: Option<&sift_abi::HostRel>,
    new_tbl: Option<&sift_abi::HostRel>,
    oldest: u32,
) -> f64 {
    let (Some(old_tbl), Some(new_tbl)) = (old_tbl, new_tbl) else { return 0.0 };
    // SAFETY: `old_tbl` and `new_tbl` are valid table relations.
    unsafe {
        crate::common::tbl_pg_val(old_tbl.as_ptr(), || crate::leaf::am::am_rewrite_rows_try(old_tbl, new_tbl, oldest))
    }
}
pub extern "C" fn sift_tbl_f2_fetch_row_scoped(
    rel: Option<&sift_abi::HostRel>,
    tid: Option<&sift_abi::ffi::CItemPointerData>,
    snap: Option<&sift_abi::HostSnap>,
    slot: Option<&sift_abi::HostSlot>,
) -> bool {
    let (Some(rel), Some(tid), Some(snap), Some(slot)) = (rel, tid, snap, slot) else { return false };
    // SAFETY: `rel`, `tid`, `snap`, and `slot` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(rel.as_ptr(), || crate::leaf::dml::dml_fetch_row_scoped_try(rel, *tid, snap, slot))
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f2_parallelscan_reinitialize(
    _rel: Option<&sift_abi::HostRel>,
    pscan: Option<&ParallelTableScanDescData>,
) {
    let Some(pscan) = pscan else { return };
    // SAFETY: `pscan` is a valid parallel scan descriptor.
    unsafe { crate::leaf::scan_prune::sp_reinit(&*core::ptr::from_ref(pscan).cast()) }
}
pub extern "C" fn sift_tbl_f2_scan_begin(
    rel: Option<&sift_abi::HostRel>,
    snap: Option<&sift_abi::HostSnap>,
    nkeys: c_int,
    key: Option<&ScanKeyData>,
    pscan: Option<&ParallelTableScanDescData>,
    flags: u32,
) -> *mut TableScanDescData {
    let Some(rel) = rel else { return core::ptr::null_mut() };
    // SAFETY: `rel` and optional scan arguments are valid handles.
    unsafe {
        crate::common::tbl_pg_ptr(rel.as_ptr(), || {
            crate::leaf::scan::sc_begin_try(
                rel,
                snap,
                nkeys,
                key.and_then(|k| PgRef::from_raw(core::ptr::from_ref(k).cast_mut())),
                pscan.and_then(|p| PgRef::from_raw(core::ptr::from_ref(p).cast_mut().cast())),
                flags,
            )
            .map(PgRef::as_ptr)
        })
        .cast()
    }
}
pub extern "C" fn sift_tbl_f2_scan_getnextslot_tidrange(
    scan: Option<&mut sift_abi::HostScan>,
    dir: c_int,
    slot: Option<&sift_abi::HostSlot>,
) -> bool {
    sift_tbl_f2_scan_getnextslot(scan, dir, slot)
}
