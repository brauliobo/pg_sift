use crate::common::{TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, raise_pg_err};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
const SIFT_POINT_FETCH_MAX_RETRIES: c_int = 8;
use crate::leaf::slot_fetch::{
    SlStoreSourceReq, ft_attempt_locked_try, ft_attempt_try, ft_index_finish_try,
    ft_materialize_slot_try, ft_prepare_one_try, ft_store_locked_step_try, ft_tx_for_try,
    sl_gbuf_tid_pin_gran, sl_patch_datum_try, sl_store_source_try,
};
pub unsafe fn sift_rs_f2_slot_patch_datum(
    store: *const crate::types::CSiftF2Store,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { sl_patch_datum_try(store.cast(), att, kind, scale, patch.cast(), cx, out) }
}
#[derive(Copy, Clone, Debug)]
pub struct SlotStoreTarget {
    pub slot: *mut HostSlot,
    pub rel: *mut HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub rowcx: *mut HostMemCtx,
}
#[derive(Copy, Clone, Debug)]
pub struct SlotDeltaCtx {
    pub gb: *mut c_void,
    pub map: *mut c_void,
    pub gm: *const c_void,
}
pub unsafe fn sift_rs_f2_slot_store(
    target: SlotStoreTarget,
    delta: SlotDeltaCtx,
    row: u16,
    frames: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut pin = ptr::null_mut();
    let mut gran = 0u32;
    let mut tid = 0u64;
    unsafe { sl_gbuf_tid_pin_gran(delta.gb.cast(), row, &mut pin, &mut gran, &mut tid) };
    unsafe {
        sl_store_source_try(SlStoreSourceReq {
            s: target.slot.cast(),
            rel: target.rel,
            store: target.store,
            pin,
            gid: gran,
            rw: row,
            blk: ptr::null(),
            br: 0,
            tid,
            gb: delta.gb.cast(),
            map: delta.map,
            gm: delta.gm,
            rcx: target.rowcx,
            fr: frames,
        })
    }?;
    Ok(())
}
#[derive(Copy, Clone, Debug)]
pub struct PackedRowSource {
    pub pin: *mut c_void,
    pub granule_id: u32,
    pub row: u16,
    pub blk: *const c_void,
    pub blk_row: u32,
    pub tid: u64,
}
pub unsafe fn sift_rs_f2_slot_store_packed(
    target: SlotStoreTarget,
    delta: SlotDeltaCtx,
    src: PackedRowSource,
) -> Result<(), sift_host::SiftError> {
    let SlotStoreTarget {
        slot,
        rel,
        store,
        rowcx,
    } = target;
    let SlotDeltaCtx { gb, map, gm } = delta;
    let PackedRowSource {
        pin,
        granule_id,
        row,
        blk,
        blk_row,
        tid,
    } = src;
    unsafe {
        sl_store_source_try(SlStoreSourceReq {
            s: slot.cast(),
            rel,
            store,
            pin,
            gid: granule_id,
            rw: row,
            blk,
            br: blk_row,
            tid,
            gb: gb.cast(),
            map,
            gm,
            rcx: rowcx,
            fr: ptr::null_mut(),
        })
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
    unsafe {
        let mut rel = ptr::null_mut();
        (ft_prepare_one_try(f, tid, snap.cast(), slot, &mut rel))?;
        for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
            let mut res: c_int = -1;
            (ft_attempt_try(f, tid, snap.cast(), slot, false, &mut res))?;
            if res >= 0 {
                return Ok(res > 0);
            }
            sift_pg_base::pg::check_interrupts()?;
        }
        let mut res: c_int = 0;
        (ft_attempt_locked_try(f, tid, snap.cast(), slot, &mut res))?;
        Ok(res > 0)
    }
}
pub unsafe fn sift_rs_tbl_f2_index_fetch_tuple(
    scan: *mut sift_abi::HostIndexScan,
    packed: u64,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let found = fetch_one_rs(scan.cast(), packed, snap, slot)?;
        *call_again = false;
        ft_index_finish_try(scan.cast(), packed, snap.cast(), found, all_dead)?;
        *found_out = found;
        Ok(())
    }
}
pub unsafe fn sift_rs_tbl_f2_tuple_fetch_row_version(
    rel: *mut HostRel,
    packed: u64,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut f = ptr::null_mut();
        (ft_tx_for_try(rel, &mut f))?;
        let found = fetch_one_rs(f, packed, snap, slot)?;
        if found {
            ft_materialize_slot_try(slot)?;
        }
        *found_out = found;
        Ok(())
    }
}
pub unsafe fn sift_rs_tbl_f2_store_locked_row(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *mut c_void,
    slot: *mut HostSlot,
    stored_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut f = ptr::null_mut();
        ft_tx_for_try(rel, &mut f)?;
        for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
            let mut state: c_int = -1;
            ft_store_locked_step_try(f, rel, store, loc.cast(), slot, false, &mut state)?;
            if state >= 0 {
                *stored_out = state > 0;
                return Ok(());
            }
        }
        let mut state: c_int = -1;
        ft_store_locked_step_try(f, rel, store, loc.cast(), slot, true, &mut state)?;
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
