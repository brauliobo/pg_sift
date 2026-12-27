//! Live C-ABI cutover for `src/table/f2/slot.c` and `src/table/f2/fetch.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::common::{TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, raise_pg_err};
use sift_pg_base::c_host::sift_host_check_interrupts;

const SIFT_POINT_FETCH_MAX_RETRIES: c_int = 8;

use crate::pg_leaf::slot_fetch::{
    ft_attempt_locked_try, ft_attempt_try, ft_index_finish_try, ft_materialize_slot_try,
    ft_prepare_one_try, ft_store_locked_step_try, ft_tx_for_try, sl_gbuf_tid_pin_gran,
    sl_patch_datum_try, sl_store_source_try,
};

/// Entrypoint for `sift_f2_slot_patch_datum`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_slot_patch_datum(
    store: *const c_void,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut c_void,
    out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { sl_patch_datum_try(store, att, kind, scale, patch, cx, out) }
}

/// Entrypoint for `sift_f2_slot_store`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_slot_store(
    slot: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    gb: *mut c_void,
    row: u16,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut c_void,
    frames: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut pin: *mut c_void = ptr::null_mut();
    let mut gran = 0u32;
    let mut tid = 0u64;
    // SAFETY: reads `gb->pin`, `gb->granule_id`, and `tids[row]`.
    unsafe { sl_gbuf_tid_pin_gran(gb, row, &mut pin, &mut gran, &mut tid) };
    unsafe {
        sl_store_source_try(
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
        )
    }?;
    Ok(())
}

/// Entrypoint for `sift_f2_slot_store_packed`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_slot_store_packed(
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
        crate::guard::run_ffi(err, || {
            sl_store_source_try(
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
            )
        })
    }
}

/* =========================================================================
 * table/f2/fetch.c
 * ========================================================================= */

fn fetch_one_rs(
    f: *mut c_void,
    tid: u64,
    snap: *mut c_void,
    slot: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let mut rel: *mut c_void = ptr::null_mut();
    unsafe { ft_prepare_one_try(f, tid, snap, slot, &mut rel) }?;
    for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
        let mut res: c_int = -1;
        unsafe { ft_attempt_try(f, tid, snap, slot, false, &mut res) }?;
        if res >= 0 {
            return Ok(res > 0);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: checks for PG query cancel inside `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
    }
    let mut res: c_int = 0;
    unsafe { ft_attempt_locked_try(f, tid, snap, slot, &mut res) }?;
    Ok(res > 0)
}

/// Entrypoint for `sift_tbl_f2_index_fetch_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_index_fetch_tuple(
    scan: *mut c_void,
    packed: u64,
    snap: *mut c_void,
    slot: *mut c_void,
    call_again: *mut bool,
    all_dead: *mut bool,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let found = fetch_one_rs(scan, packed, snap, slot)?;
    // SAFETY: caller provides writable `call_again`.
    unsafe { *call_again = false };
    // SAFETY: records EPQ ack and computes `all_dead` inside `SIFT_HOST_TRY`.
    unsafe { ft_index_finish_try(scan, packed, snap, found, all_dead) }?;
    // SAFETY: caller provides writable `found_out`.
    unsafe { *found_out = found };
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_tuple_fetch_row_version`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_tuple_fetch_row_version(
    rel: *mut c_void,
    packed: u64,
    snap: *mut c_void,
    slot: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut f: *mut c_void = ptr::null_mut();
    unsafe { ft_tx_for_try(rel, &mut f) }?;
    let found = fetch_one_rs(f, packed, snap, slot)?;
    if found {
        unsafe { ft_materialize_slot_try(slot) }?;
    }
    // SAFETY: caller provides writable `found_out`.
    unsafe { *found_out = found };
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_store_locked_row`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_store_locked_row(
    rel: *mut c_void,
    store: *mut c_void,
    loc: *mut c_void,
    slot: *mut c_void,
    stored_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut f: *mut c_void = ptr::null_mut();
    unsafe { ft_tx_for_try(rel, &mut f) }?;
    // state_out: 1 = stored, 0 = absent, -1 = retry
    for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
        let mut state: c_int = -1;
        unsafe { ft_store_locked_step_try(f, rel, store, loc, slot, false, &mut state) }?;
        if state >= 0 {
            // SAFETY: caller provides writable `stored_out`.
            unsafe { *stored_out = state > 0 };
            return Ok(());
        }
    }
    let mut state: c_int = -1;
    unsafe { ft_store_locked_step_try(f, rel, store, loc, slot, true, &mut state) }?;
    if state >= 0 {
        // SAFETY: caller provides writable `stored_out`.
        unsafe { *stored_out = state > 0 };
        return Ok(());
    }
    // SAFETY: returns valid NUL-terminated relation name.
    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
    Err(raise_pg_err(
        TABLE_ERR_SERIALIZATION_FAILURE,
        &format!("sift table \"{rname}\": row moved repeatedly during materialization"),
        None,
        None,
    ))
}
