//! Live C-ABI cutover for `src/table/f2/slot.c` and `src/table/f2/fetch.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::{R3_ERR_SERIALIZATION_FAILURE, cstr_str, raise_pg_err};

const SIFT_POINT_FETCH_MAX_RETRIES: c_int = 8;

use crate::r3_tbl2_ffi::pg_leaf::slot_fetch::{
    ft_attempt_locked_try as sift_r3_ft_attempt_locked_try,
    ft_attempt_try as sift_r3_ft_attempt_try, ft_fetch_order_try as sift_r3_ft_fetch_order_try,
    ft_filter_page_try as sift_r3_ft_filter_page_try,
    ft_flush_host_pending_try as sift_r3_ft_flush_host_pending_try,
    ft_index_begin_try as sift_r3_ft_index_begin_try, ft_index_end_try as sift_r3_ft_index_end_try,
    ft_index_finish_try as sift_r3_ft_index_finish_try,
    ft_index_reset_try as sift_r3_ft_index_reset_try,
    ft_materialize_slot_try as sift_r3_ft_materialize_slot_try,
    ft_prepare_one_try as sift_r3_ft_prepare_one_try,
    ft_store_locked_step_try as sift_r3_ft_store_locked_step_try,
    ft_tx_for_try as sift_r3_ft_tx_for_try, sl_gbuf_tid_pin_gran as sift_r3_sl_gbuf_tid_pin_gran,
    sl_getattr_single_try as sift_r3_sl_getattr_single_try,
    sl_patch_datum_try as sift_r3_sl_patch_datum_try,
    sl_store_source_try as sift_r3_sl_store_source_try,
};

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Entrypoint for `sift_f2_slot_patch_datum`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2_slot_patch_datum(
    store: *const c_void,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: decodes patch datum in `cx` inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_sl_patch_datum_try(store, att, kind, scale, patch, cx, out, eb) }
        })
    })
}

/// Entrypoint for `sift_f2_slot_getattr_single`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2_slot_getattr_single(
    slot: *mut c_void,
    attnum: c_int,
    isnull: *mut bool,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: decodes single attribute on demand inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_sl_getattr_single_try(slot, attnum, isnull, out, eb)
        })
    }
}

/// Entrypoint for `sift_f2_slot_store`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2_slot_store(
    slot: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    gb: *mut c_void,
    row: u16,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut c_void,
    frames: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut pin: *mut c_void = ptr::null_mut();
        let mut gran = 0u32;
        let mut tid = 0u64;
        // SAFETY: reads `gb->pin`, `gb->granule_id`, and `tids[row]`.
        unsafe { sift_r3_sl_gbuf_tid_pin_gran(gb, row, &mut pin, &mut gran, &mut tid) };
        crate::guard::host_try(|eb| {
            // SAFETY: populates lazy or virtual slot inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_sl_store_source_try(
                    slot,
                    rel,
                    store,
                    pin,
                    gran,
                    row,
                    ptr::null(),
                    0,
                    tid,
                    gb,
                    map,
                    gm,
                    rowcx,
                    frames,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_f2_slot_store_packed`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2_slot_store_packed(
    slot: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    granule_id: u32,
    row: u16,
    blk: *const c_void,
    blk_row: u32,
    tid: u64,
    gb: *mut c_void,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: stores row-pack backed tuple into slot inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_sl_store_source_try(
                slot,
                rel,
                store,
                pin,
                granule_id,
                row,
                blk,
                blk_row,
                tid,
                gb,
                map,
                gm,
                rowcx,
                ptr::null_mut(),
                eb,
            )
        })
    }
}

/* =========================================================================
 * table/f2/fetch.c
 * ========================================================================= */

/// Entrypoint for `sift_tbl_f2_flush_host_pending`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_flush_host_pending(
    rel: *mut c_void,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes staged host pending deltas inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_ft_flush_host_pending_try(rel, any_out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_index_fetch_begin`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_index_fetch_begin(
    rel: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes host pending and allocates `SiftTblF2Fetch` inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ft_index_begin_try(rel, out, eb)) }
}

/// Entrypoint for `sift_tbl_f2_index_fetch_reset`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_index_fetch_reset(
    data: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: drops held granule and pdel context inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ft_index_reset_try(data, eb)) }
}

/// Entrypoint for `sift_tbl_f2_index_fetch_end`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_index_fetch_end(
    data: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: drops granule and deletes fetch context inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ft_index_end_try(data, eb)) }
}

/// Entrypoint for `sift_tbl_f2_fetch_filter_page`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_fetch_filter_page(
    data: *mut c_void,
    snap: *mut c_void,
    vblock: u32,
    offmask: *mut u64,
    left_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: runs page visibility filter inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_ft_filter_page_try(data, snap, vblock, offmask, left_out, eb)
        })?;
        Ok(())
    })
}

fn fetch_one_rs(
    f: *mut c_void,
    tid: u64,
    snap: *mut c_void,
    slot: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let mut rel: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: flushes host pending if reset, updates snapshot, locks predicate, clears slot.
        unsafe { sift_r3_ft_prepare_one_try(f, tid, snap, slot, &mut rel, eb) }
    })?;
    for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
        let mut res: c_int = -1;
        crate::guard::host_try(|eb| {
            // SAFETY: runs one unlocked point fetch attempt inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_ft_attempt_try(f, tid, snap, slot, false, &mut res, eb) }
        })?;
        if res >= 0 {
            return Ok(res > 0);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: checks for PG query cancel inside `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
    }
    let mut res: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: runs final locked point fetch under shared manifest publish lock inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_ft_attempt_locked_try(f, tid, snap, slot, &mut res, eb) }
    })?;
    Ok(res > 0)
}

/// Entrypoint for `sift_tbl_f2_index_fetch_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_index_fetch_tuple(
    scan: *mut c_void,
    packed: u64,
    snap: *mut c_void,
    slot: *mut c_void,
    call_again: *mut bool,
    all_dead: *mut bool,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let found = fetch_one_rs(scan, packed, snap, slot)?;
        // SAFETY: caller provides writable `call_again`.
        unsafe { *call_again = false };
        // SAFETY: records EPQ ack and computes `all_dead` inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_ft_index_finish_try(scan, packed, snap, found, all_dead, eb)
        })?;
        // SAFETY: caller provides writable `found_out`.
        unsafe { *found_out = found };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_fetch_order`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_fetch_order(
    scan: *mut c_void,
    packed: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: computes physical order for `tid` inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_r3_ft_fetch_order_try(scan, packed, out, eb))
    }
}

/// Entrypoint for `sift_tbl_f2_tuple_fetch_row_version`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_fetch_row_version(
    rel: *mut c_void,
    packed: u64,
    snap: *mut c_void,
    slot: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut f: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: gets/initializes per-xact fetch handle inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_ft_tx_for_try(rel, &mut f, eb) }
        })?;
        let found = fetch_one_rs(f, packed, snap, slot)?;
        if found {
            crate::guard::host_try(|eb| {
                // SAFETY: materializes slot inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_ft_materialize_slot_try(slot, eb) }
            })?;
        }
        // SAFETY: caller provides writable `found_out`.
        unsafe { *found_out = found };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_store_locked_row`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_store_locked_row(
    rel: *mut c_void,
    store: *mut c_void,
    loc: *mut c_void,
    slot: *mut c_void,
    stored_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut f: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: gets/initializes per-xact fetch handle inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_ft_tx_for_try(rel, &mut f, eb) }
        })?;
        // state_out: 1 = stored, 0 = absent, -1 = retry
        for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
            let mut state: c_int = -1;
            crate::guard::host_try(|eb| {
                // SAFETY: attempts materializing locked row inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_ft_store_locked_step_try(
                        f, rel, store, loc, slot, false, &mut state, eb,
                    )
                }
            })?;
            if state >= 0 {
                // SAFETY: caller provides writable `stored_out`.
                unsafe { *stored_out = state > 0 };
                return Ok(());
            }
        }
        let mut state: c_int = -1;
        crate::guard::host_try(|eb| {
            // SAFETY: final locked attempt under shared publish lock inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_ft_store_locked_step_try(f, rel, store, loc, slot, true, &mut state, eb)
            }
        })?;
        if state >= 0 {
            // SAFETY: caller provides writable `stored_out`.
            unsafe { *stored_out = state > 0 };
            return Ok(());
        }
        // SAFETY: returns valid NUL-terminated relation name.
        let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
        Err(raise_pg_err(
            R3_ERR_SERIALIZATION_FAILURE,
            &format!("sift table \"{rname}\": row moved repeatedly during materialization"),
            None,
            None,
        ))
    })
}
