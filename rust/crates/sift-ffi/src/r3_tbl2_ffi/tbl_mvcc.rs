//! Live C-ABI cutover for `src/table/f2/mvcc.c`.

use crate::r3_core_ffi::cachebudget_evict::sift_cache_scan_bytes;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_free;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_DV_MASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_table_am::gcache::PagePdelLru;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::err_from_buf;
use crate::r3_tbl2_ffi::{SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC};

const SIFT_TBL_OFFMASK_WORDS: usize = 5;

thread_local! {
    static PD_EPOCHS: Cell<u64> = const { Cell::new(0) };
}

#[derive(Debug, Default)]
pub struct SiftTblPagePdelRs {
    cache: PagePdelLru<*mut c_void>,
}

use crate::r3_tbl2_ffi::pg_leaf::mvcc::{
    conflict_in_try as sift_r3_mv_conflict_in_try, delta_visible as sift_r3_mv_delta_visible,
    filter_page_visit_try as sift_r3_mv_filter_page_visit_try,
    gbuf_tid_at as sift_r3_mv_gbuf_tid_at, locate_visible_try as sift_r3_mv_locate_visible_try,
    pdel_build_in_try as sift_r3_mv_pdel_build_in_try,
    pending_dead_try as sift_r3_mv_pending_dead_try, pending_index_head_res,
    predicate_point_try as sift_r3_mv_predicate_point_try,
    predicate_scan_try as sift_r3_mv_predicate_scan_try,
    tuple_satisfies_try as sift_r3_mv_tuple_satisfies_try,
    vis_begin_init as sift_r3_mv_vis_begin_init, vis_deletes_try as sift_r3_mv_vis_deletes_try,
    vis_dirty_point_try as sift_r3_mv_vis_dirty_point_try,
    vis_failed_inserts as sift_r3_mv_vis_failed_inserts,
    vis_inserts_try as sift_r3_mv_vis_inserts_try, vis_row_try as sift_r3_mv_vis_row_try,
    vis_snap_type as sift_r3_mv_vis_snap_type,
};

/// Entrypoint for `sift_tbl_f2_vis_begin`.
///
/// # Safety
/// `v`, `rel`, and `snap` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_begin(v: *mut c_void, rel: *mut c_void, snap: *mut c_void) {
    let next_epoch = PD_EPOCHS.with(|c| {
        let e = c.get().wrapping_add(1);
        c.set(e);
        e
    });
    // SAFETY: initializes `SiftTblVis` fields using PG snapshot and xid cache.
    unsafe { sift_r3_mv_vis_begin_init(v, rel, snap, next_epoch) };
}

/// Entrypoint for `sift_tbl_f2_delta_visible`.
///
/// # Safety
/// `v` must be a valid `*mut SiftTblVis`.
pub(crate) unsafe fn sift_rs_tbl_f2_delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
    // SAFETY: delegates snapshot visibility check to PG xid helpers.
    unsafe { sift_r3_mv_delta_visible(v, xmin, cid) }
}

/// Entrypoint for `sift_tbl_f2_pending_index_head`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_pending_index_head(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let idx = unsafe { pending_index_head_res(rel, part_id, pd_head, snap)? };
        unsafe { *out = idx };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_pending_dead`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_pending_dead(
    v: *mut c_void,
    entry: *const c_void,
    tid: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: inspects snapshot type from `SiftTblVis`.
        if unsafe { sift_r3_mv_vis_snap_type(v) } == SNAPSHOT_ANY {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: checks staged and logged pending deletes inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_mv_pending_dead_try(v, entry, 0, tid, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_vis_row`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_row(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pdel: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks row visibility inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_mv_vis_row_try(v, gb, row, pdel, ptr::null(), out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_vis_point`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_point(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks point row visibility inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_mv_vis_row_try(v, gb, row, ptr::null(), entry, out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_vis_inserts`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_inserts(
    v: *mut c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates granule insert visibility inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_mv_vis_inserts_try(v, gb, sel, out, eb)) }
}

/// Entrypoint for `sift_tbl_f2_vis_failed_inserts`.
///
/// # Safety
/// `gb` and `sel` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_failed_inserts(gb: *const c_void, sel: *const u64) -> u16 {
    // SAFETY: counts aborted/crashed inserts for ANALYZE.
    unsafe { sift_r3_mv_vis_failed_inserts(gb, sel) }
}

/// Entrypoint for `sift_tbl_f2_vis_deletes`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_deletes(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates granule delete visibility inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_mv_vis_deletes_try(v, gb, pdel, sel, out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_vis_granule`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vis_granule(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ins = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates inserts first inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_mv_vis_inserts_try(v, gb, sel, &mut ins, eb) }
        })?;
        if ins == 0 {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = 0 };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates deletes inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_mv_vis_deletes_try(v, gb, pdel, sel, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_vis_scan_dirty_row`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_vis_scan_dirty_row(
    v: *mut c_void,
    rel: *mut c_void,
    store: *mut *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    manifest_ver: u64,
    relocated: *mut c_void,
    use_relocated: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides writable outputs.
        unsafe { *use_relocated = false };
        let mut retry = false;
        let mut vis_ok = false;
        if manifest_ver != 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: checks dirty point visibility inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_mv_vis_dirty_point_try(
                        v,
                        gb,
                        row,
                        entry,
                        manifest_ver,
                        &mut retry,
                        &mut vis_ok,
                        eb,
                    )
                }
            })?;
            if vis_ok {
                // SAFETY: caller provides writable `out`.
                unsafe { *out = true };
                return Ok(());
            }
            if !retry {
                // SAFETY: caller provides writable `out`.
                unsafe { *out = false };
                return Ok(());
            }
        }
        // SAFETY: reads TID of `row` from `gb`.
        let tid = unsafe { sift_r3_mv_gbuf_tid_at(gb, row) };
        let mut waiting = false;
        let mut found = false;
        crate::guard::host_try(|eb| {
            // SAFETY: relocates row on current manifest inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_mv_locate_visible_try(
                    rel,
                    store,
                    tid,
                    v,
                    false,
                    relocated,
                    ptr::null_mut(),
                    &mut waiting,
                    ptr::null_mut(),
                    &mut found,
                    eb,
                )
            }
        })?;
        if found && !waiting {
            // SAFETY: caller provides writable outputs.
            unsafe {
                *use_relocated = true;
                *out = true;
            }
        } else {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = false };
        }
        let _ = (
            SNAPSHOT_MVCC,
            SNAPSHOT_DIRTY,
            SIFT_DV_MASK_WORDS,
            SIFT_TBL_OFFMASK_WORDS,
        );
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_predicate_scan`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_predicate_scan(
    rel: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: acquires relation predicate lock if serializable inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_mv_predicate_scan_try(rel, snap, eb)) }
}

/// Entrypoint for `sift_tbl_f2_predicate_point`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_predicate_point(
    rel: *mut c_void,
    tid: u64,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: acquires page predicate lock if serializable inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_r3_mv_predicate_point_try(rel, tid, snap, eb))
    }
}

/// Entrypoint for `sift_tbl_f2_conflict_in`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_conflict_in(
    rel: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `CheckForSerializableConflictIn` inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_mv_conflict_in_try(rel, tid, eb)) }
}

unsafe extern "C" fn page_pdel_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` was allocated via `Box::into_raw` and registered on `pdel_cx`.
    // PG deletes/resets the context's allocations, so we drop only the Rust container.
    unsafe {
        let _ = Box::from_raw(arg.cast::<SiftTblPagePdelRs>());
    }
}

/// Callback invoked from `r3_cache_pg.c` filter_granule to fetch/cache a partition pending-delete index.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mv_page_pdel_get(
    pdel_ptr: *mut c_void,
    part_id: u64,
    pd_head: u32,
    vis: *mut c_void,
    cx: *mut c_void,
    idx_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pdel_ptr` is a live `SiftTblPagePdelRs`.
        let pdel = unsafe { &mut *pdel_ptr.cast::<SiftTblPagePdelRs>() };
        let key = (part_id, pd_head);
        if let Some(idx) = pdel.cache.touch_get(key) {
            // SAFETY: caller provides writable `idx_out`.
            unsafe { *idx_out = idx };
            return Ok(());
        }
        let mut index: *mut c_void = ptr::null_mut();
        let mut bytes: usize = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: builds `SiftPendDelIndex` in `cx` inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_mv_pdel_build_in_try(vis, part_id, pd_head, cx, &mut index, &mut bytes, eb)
            }
        })?;
        let limit = sift_cache_scan_bytes();
        let evicted = pdel.cache.insert_within_budget(key, index, bytes, limit);
        // SAFETY: frees evicted `SiftPendDelIndex` handles and writes `idx_out`.
        unsafe {
            for old_idx in evicted {
                sift_pdel_idx_free(old_idx.cast());
            }
            *idx_out = index;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_filter_page`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_filter_page(
    vis: *mut c_void,
    vblock: u32,
    offmask: *mut u64,
    pdel_slot: *mut *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads caller's `*pdel_slot`.
        let mut pdel_ptr = unsafe { *pdel_slot };
        if pdel_ptr.is_null() {
            let boxed = Box::into_raw(Box::new(SiftTblPagePdelRs::default())).cast::<c_void>();
            // SAFETY: registers cleanup callback on `cx` inside `SIFT_HOST_TRY`.
            let st = unsafe {
                crate::r3_aex_ffi::sift_host_mcxt_register_cb(
                    cx.cast(),
                    page_pdel_reset_cb,
                    boxed,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                // SAFETY: cleanup not registered, reclaim immediately.
                unsafe { drop(Box::from_raw(boxed.cast::<SiftTblPagePdelRs>())) };
                return Err(err_from_buf(st, &eb));
            }
            pdel_ptr = boxed;
            // SAFETY: writes initialized pointer to caller's slot.
            unsafe { *pdel_slot = pdel_ptr };
        }
        crate::guard::host_try(|eb| {
            // SAFETY: visits granules overlapping `vblock` and filters `offmask` inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_mv_filter_page_visit_try(vis, vblock, offmask, pdel_ptr, cx, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_locate_visible`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_locate_visible(
    rel: *mut c_void,
    store: *mut *mut c_void,
    tid: u64,
    vis: *mut c_void,
    hold_gb: bool,
    loc: *mut c_void,
    manifest_ver: *mut u64,
    waiting: *mut bool,
    packed: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs locate + visibility check + dirty staged wait inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_mv_locate_visible_try(
                rel,
                store,
                tid,
                vis,
                hold_gb,
                loc,
                manifest_ver,
                waiting,
                packed,
                ok_out,
                eb,
            )
        })
    }
}

/// Entrypoint for `sift_tbl_f2_tuple_satisfies_snapshot`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_satisfies_snapshot(
    rel: *mut c_void,
    slot: *mut c_void,
    snap: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes stage, locks predicate, checks visibility inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_mv_tuple_satisfies_try(rel, slot, snap, ok_out, eb)
        })
    }
}
