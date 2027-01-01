use crate::common::{TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, raise_pg_err};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
pub(crate) const SIFT_POINT_FETCH_MAX_RETRIES: c_int = 8;
use crate::leaf::slot_fetch::{
    KeptFrames, SlStoreSourceReq, fetch_one, ft_store_locked_step_try, sl_gbuf_tid_pin_gran, sl_store_source_try,
    with_tx_fetch,
};
#[derive(Copy, Clone, Debug)]
pub struct SlotStoreTarget<'a> {
    pub slot: &'a HostSlot,
    pub rel: &'a HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub rowcx: sift_pg_base::pg::McxtRef<'a>,
}
#[derive(Copy, Clone, Debug)]
pub struct SlotDeltaCtx {
    pub gb: *mut c_void,
    pub map: *mut c_void,
    pub gm: *const c_void,
}
pub unsafe fn sift_rs_f2_slot_store(
    target: SlotStoreTarget<'_>,
    delta: SlotDeltaCtx,
    row: u16,
    frames: Option<KeptFrames<'_>>,
) -> Result<(), sift_host::SiftError> {
    let mut pin = ptr::null_mut();
    let mut gran = 0u32;
    let mut tid = 0u64;
    unsafe { sl_gbuf_tid_pin_gran(delta.gb.cast(), row, &mut pin, &mut gran, &mut tid) };
    unsafe {
        sl_store_source_try(SlStoreSourceReq {
            slot: target.slot,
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
            frames,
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
    target: SlotStoreTarget<'_>,
    delta: SlotDeltaCtx,
    src: PackedRowSource,
) -> Result<(), sift_host::SiftError> {
    let SlotStoreTarget { slot, rel, store, rowcx } = target;
    let SlotDeltaCtx { gb, map, gm } = delta;
    let PackedRowSource { pin, granule_id, row, blk, blk_row, tid } = src;
    unsafe {
        sl_store_source_try(SlStoreSourceReq {
            slot,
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
            frames: None,
        })
    }
}
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_fetch_row_version(
    rel: &HostRel,
    packed: u64,
    snap: &HostSnap,
    slot: &HostSlot,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let found = with_tx_fetch(rel, |f| fetch_one(f, packed, snap, slot))?;
        if found {
            crate::leaf::slot_materialize(slot)?;
        }
        Ok(found)
    }
}
pub(crate) unsafe fn sift_rs_tbl_f2_store_locked_row(
    rel: &HostRel,
    store: sift_pg_base::pg::borrow::PgRef<'_, crate::types::CSiftF2Store>,
    loc: &mut crate::types::CSiftF2Loc,
    slot: &HostSlot,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        with_tx_fetch(rel, |f| {
            for _ in 0..SIFT_POINT_FETCH_MAX_RETRIES {
                if let Some(found) = ft_store_locked_step_try(f, rel, store, loc, slot, false)? {
                    return Ok(found);
                }
            }
            if let Some(found) = ft_store_locked_step_try(f, rel, store, loc, slot, true)? {
                return Ok(found);
            }
            let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
            Err(raise_pg_err(
                TABLE_ERR_SERIALIZATION_FAILURE,
                &format!("sift table \"{rname}\": row moved repeatedly during materialization"),
                None,
                None,
            ))
        })
    }
}
