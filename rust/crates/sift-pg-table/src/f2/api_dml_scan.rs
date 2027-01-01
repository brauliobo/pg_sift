use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::TmFailureData;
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
            (allow_sync, progress), (start_blk, numblks), |io| {
                io.cp0 = cb;
                io.p0 = cb_state;
                crate::leaf::c_op(19,io)
            }, PgRef::from_raw(scan));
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
            (*multi_cutoff, *num_tuples, *tups_vac, *tups_dead) =
                crate::leaf::am::am_copy_for_cluster_try(&*old_tbl, &*new_tbl, oldest)?;
            *xid_cutoff = oldest;
            Ok(())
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
                &*rel,
                *tid,
                cid,
                snap.as_ref(),
                cross.as_ref(),
                (wait, moving),
                (*tmfd.cast::<core::mem::MaybeUninit<_>>()).write(crate::leaf::lock::empty_failure()),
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
                &*rel,
                *otid,
                &*slot,
                cid,
                (snap.as_ref(), cross.as_ref()),
                wait,
                (
                    (*tmfd.cast::<core::mem::MaybeUninit<_>>()).write(crate::leaf::lock::empty_failure()),
                    &mut *lockmode.cast(),
                    &mut *upd_idx.cast(),
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_estimate(rel: *mut sift_abi::HostRel) -> usize {
    // SAFETY: caller passes valid relation handle.
    unsafe { crate::common::tbl_pg_val(rel, || crate::leaf::scan::sc_par_estimate_try(&*rel)) }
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
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(&*scan).as_ptr(), || {
            crate::leaf::scan::sc_rescan_try(&mut *scan)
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
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(&*scan).as_ptr(), || {
            crate::leaf::scan::sc_next_try(&mut *scan, dir, &*slot)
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
        crate::common::tbl_pg_void(sift_pg_tbl_scan_rel(&*scan).as_ptr(), || {
            crate::leaf::scan::sc_set_tidrange_try(
                &mut *scan,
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
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(&*scan).as_ptr(), || {
            crate::leaf::scan::sc_analyze_next_block_try(&mut *scan, &*stream)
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
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(&*scan).as_ptr(), || {
            crate::leaf::scan::sc_analyze_next_tuple_try(&mut *scan, &mut *liverows, &mut *deadrows, &*slot)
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
        crate::common::tbl_pg_val(old_tbl.cast(), || crate::leaf::am::am_rewrite_rows_try(&*old_tbl, &*new_tbl, oldest))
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
        crate::common::tbl_pg_val(rel, || crate::leaf::dml::dml_fetch_row_scoped_try(&*rel, *tid, &*snap, &*slot))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_reinitialize(
    _rel: *mut sift_abi::HostRel,
    pscan: *mut ParallelTableScanDescData,
) {
    // SAFETY: `pscan` is a valid parallel scan descriptor.
    unsafe { crate::leaf::scan_prune::sp_reinit(&*pscan.cast()) }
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
            crate::leaf::scan::sc_begin_try(
                &*rel,
                snap.as_ref(),
                nkeys,
                PgRef::from_raw(key),
                PgRef::from_raw(pscan.cast()),
                flags,
            )
            .map(PgRef::as_ptr)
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
