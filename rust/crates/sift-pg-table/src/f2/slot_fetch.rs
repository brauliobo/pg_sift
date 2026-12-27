//! Live C-ABI cutover for `src/table/f2/slot.c` and `src/table/f2/fetch.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap};

use crate::common::{TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, raise_pg_err};

const SIFT_POINT_FETCH_MAX_RETRIES: c_int = 8;

use crate::leaf::slot_fetch::ft_attempt_locked_try;
use crate::leaf::slot_fetch::ft_attempt_try;
use crate::leaf::slot_fetch::ft_index_finish_try;
use crate::leaf::slot_fetch::ft_materialize_slot_try;
use crate::leaf::slot_fetch::ft_prepare_one_try;
use crate::leaf::slot_fetch::ft_store_locked_step_try;
use crate::leaf::slot_fetch::ft_tx_for_try;
use crate::leaf::slot_fetch::sl_gbuf_tid_pin_gran;
use crate::leaf::slot_fetch::sl_patch_datum_try;
use crate::leaf::slot_fetch::sl_store_source_try;

/// Entrypoint for `sift_f2_slot_patch_datum`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_slot_patch_datum(
    store: *const crate::types::CSiftF2Store,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut c_void,
    out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { sl_patch_datum_try(store.cast(), att, kind, scale, patch, cx, out) }
}

/// Entrypoint for `sift_f2_slot_store`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_slot_store(
    slot: *mut HostSlot,
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    gb: *mut c_void,
    row: u16,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut HostMemCtx,
    frames: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut pin = ptr::null_mut();
    let mut gran = 0u32;
    let mut tid = 0u64;
    // SAFETY: reads `gb->pin`, `gb->granule_id`, and `tids[row]`.
    unsafe { sl_gbuf_tid_pin_gran(gb, row, &mut pin, &mut gran, &mut tid) };
    unsafe {
        sl_store_source_try(
            slot.cast(),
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
    slot: *mut HostSlot,
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    granule_id: u32,
    row: u16,
    blk: *const c_void,
    blk_row: u32,
    tid: u64,
    gb: *mut c_void,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: stores row-pack backed tuple into slot inside `SIFT_HOST_TRY`.
    unsafe {
        sl_store_source_try(
            slot.cast(),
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
    }
}

/* =========================================================================
 * table/f2/fetch.c
 * ========================================================================= */

fn fetch_one_rs(
    f: *mut c_void,
    tid: u64,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
) -> Result<bool, sift_host::SiftError> {
    let mut rel = ptr::null_mut();
    unsafe { ft_prepare_one_try(f, tid, snap.cast(), slot, &mut rel) }?;
    for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
        let mut res: c_int = -1;
        unsafe { ft_attempt_try(f, tid, snap.cast(), slot, false, &mut res) }?;
        if res >= 0 {
            return Ok(res > 0);
        }
        sift_pg_base::pg::check_interrupts()?;
    }
    let mut res: c_int = 0;
    unsafe { ft_attempt_locked_try(f, tid, snap.cast(), slot, &mut res) }?;
    Ok(res > 0)
}

/// Entrypoint for `sift_tbl_f2_index_fetch_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_index_fetch_tuple(
    scan: *mut c_void,
    packed: u64,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let found = fetch_one_rs(scan, packed, snap, slot)?;
        *call_again = false;
        ft_index_finish_try(scan, packed, snap.cast(), found, all_dead)?;
        *found_out = found;
        Ok(())
    }
}

/// Entrypoint for `sift_tbl_f2_tuple_fetch_row_version`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_tuple_fetch_row_version(
    rel: *mut HostRel,
    packed: u64,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut f = ptr::null_mut();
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
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *mut c_void,
    slot: *mut HostSlot,
    stored_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut f = ptr::null_mut();
        ft_tx_for_try(rel, &mut f)?;
        // state_out: 1 = stored, 0 = absent, -1 = retry
        for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
            let mut state: c_int = -1;
            ft_store_locked_step_try(f, rel, store, loc, slot, false, &mut state)?;
            if state >= 0 {
                *stored_out = state > 0;
                return Ok(());
            }
        }
        let mut state: c_int = -1;
        ft_store_locked_step_try(f, rel, store, loc, slot, true, &mut state)?;
        if state >= 0 {
            *stored_out = state > 0;
            return Ok(());
        }
        let rname = cstr_str(sift_r3_host_rel_name(rel));
        Err(raise_pg_err(
            TABLE_ERR_SERIALIZATION_FAILURE,
            &format!("sift table \"{rname}\": row moved repeatedly during materialization"),
            None,
            None,
        ))
    }
}
