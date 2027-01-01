use crate::common::CSiftF2ColMap as CSiftF2ColMapPrefix;
use crate::host::{sift_cache_commit, sift_f2_gbuf_unhold, sift_f2_pin_hold_ref, sift_f2_pin_unhold};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
mod fetch;
mod ops;
use crate::cd::delta_events::sift_epq_ack_on_mvcc_fetch;
use crate::cd::epq::sift_epq_ack_drop_unscoped;
use crate::cd::mapcache::sift_col_delta_part_map_unref;
use crate::cd::scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_rs_col_delta_scan_begin, sift_rs_col_delta_scan_point,
};
use crate::common::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC, SUBXACT_EVENT_ABORT_SUB, XACT_EVENT_PRE_COMMIT,
};
use crate::f2::api_cache::{sift_f2_gcache_frame_free, sift_f2_gcache_frame_new, sift_f2_gcache_get};
use crate::f2::blob::sift_rs_tbl_blob_read;
use crate::f2::gcache_fb::{FrameCell, frame_cell};
use crate::f2::mvcc::SiftTblPagePdelRs;
use crate::f2::slot_fetch::{
    PackedRowSource, SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store, sift_rs_f2_slot_store_packed,
};
use crate::host::{
    entry_current_inner, pg_mcxt_delete, pg_mcxt_reset, sift_col_delta_find_row, sift_f2_gbuf_row_of,
    sift_f2_gbuf_unref, sift_f2_locate_order, sift_r3_gbuf_cell, sift_r3_gbuf_tids, sift_r3_mcxt_current,
    sift_r3_pin_dv_granule, sift_r3_stage_flush, sift_r3_stage_flush_host_pending, sift_r3_stage_holds_in,
    sift_stage_peek, sift_subxact_callback, sift_vis_f2_manifest_now, sift_vis_part_inserts_settled,
    sift_xact_callback, sift_xact_touch, sift_xid_cache_status, store_open_impl,
};
use crate::leaf::mvcc::{RowDeletes, locate_visible_res, pend_dead_res, row_vis_res};
pub use crate::leaf::slot_fetch::fetch::*;
pub use crate::leaf::slot_fetch::ops::*;
use crate::leaf::{
    CSiftF2PackedTry, CSiftF2PgIo, FIRST_NORMAL_XID, SIFT_TBL_OFFMASK_WORDS, SIFT_XSTAT_COMMITTED, SIFT_XSTAT_SELF,
    active_snap_state, c_op, cur_xid_sub_trigs, datum_copy_for_slot, datum_from_bytes, datum_from_f8, datum_from_int,
    global_vis_test_for, granule_exc_payload, hold_gbuf_try, lazy_granule_load, rel_close_raw, rel_get_by_oid,
    sift_f2_pg_point, sift_f2_pg_snap_info, sift_f2_pg_top_xact_cx, sift_f2_pg_xid_flags, sift_f2_pg_xid_nonmvcc_sees,
    slot_getattr, slot_inspect, slot_mark_nonempty, slot_set_f2_rs, slot_set_nvalid, slot_set_tid,
    slot_store_virtual_tuple, slot_virtual_clear, slot_virtual_getsysattr, slot_virtual_materialize, snap_details,
    snapshot_any, with_manifest_publish_shared,
};
use crate::row::orch::{sift_row_dead_to_all, sift_row_pack_row, sift_row_sysattr_read};
use crate::row::pack_read::sift_row_pack_cell;
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftF2Store, CSiftPartitionEntry, CSiftTblVis,
    sift_host_mcxt_register_cb,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COLTAG_UNSURE, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CDCOL_IS_NULL;
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
use sift_table_am::ddl_vac_engine::{F2SnapKey, snap_key_matches};
const SIFT_RPACK_EXTERNAL: c_int = 2;
const SIFT_ROW_PACK_ROWS: u32 = 64;
use crate::common::{SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT};
const MAX_TUPLE_ATTS: usize = 1664;
const WANT_WORDS: usize = (MAX_TUPLE_ATTS + 63) / 64;
const MIN_XID_ATT: c_int = -2;
const MIN_CID_ATT: c_int = -3;
const MAX_XID_ATT: c_int = -4;
const MAX_CID_ATT: c_int = -5;
use crate::common::XACT_EVENT_PARALLEL_PRE_COMMIT;
use crate::leaf::lock::staged_stub as sift_tbl_f2_staged_stub;
use sift_pg_base::abi::consts::XACT_EVENT_PRE_PREPARE;
#[repr(C)]
struct CSiftF2Cell {
    isnull: bool,
    tag: u8,
    _pad: [u8; 6],
    i: i64,
    f: f64,
    s_p: *const c_char,
    s_len: u32,
    _pad2: [u8; 4],
}
sift_pg_base::from_zeros!(CSiftF2Cell);
#[repr(C)]
struct CSiftTidHashHit {
    row_idx: u32,
    granule_id: u32,
}
#[derive(Default)]
struct SlotStateRs {
    rel: *mut HostRel,
    store: *mut CSiftF2Store,
    gb: *mut CSiftF2GranuleBuf,
    row: u16,
    gm: *const c_void,
    part_map: *mut c_void,
    rowcx: *mut HostMemCtx,
    rp: *const c_void,
    pin: *mut CSiftF2PartPin,
    granule_id: u32,
    frames: Vec<*mut c_void>,
    sys_found: bool,
    sys_xmin: u32,
    sys_cmin: u32,
    sys_xmax: u32,
    sys_cmax: u32,
    sys_snap: *mut c_void,
    sys_cid: u32,
    epq_acked: bool,
    epq_loc: RelFileLocator,
    epq_tid: u64,
    epq_cid: u32,
    decoded_any: bool,
    decoded_ahead: [u64; WANT_WORDS],
    has_want: bool,
    want_mask: [u64; WANT_WORDS],
    owner: *mut c_void,
}
impl Drop for SlotStateRs {
    fn drop(&mut self) {
        self.drop_part_map();
        for f in self.frames.drain(..) {
            if !f.is_null() {
                unsafe { sift_f2_gcache_frame_free(f.cast()) };
            }
        }
    }
}
impl SlotStateRs {
    fn drop_part_map(&mut self) {
        if !self.part_map.is_null() {
            let old = self.part_map;
            self.part_map = ptr::null_mut();
            unsafe { sift_col_delta_part_map_unref(old.cast()) };
        }
    }
    fn drop_loc(&mut self) {
        if !self.gb.is_null() {
            unsafe { sift_f2_gbuf_unhold(self.gb.cast()) };
            self.gb = ptr::null_mut();
        }
        if !self.pin.is_null() {
            unsafe { sift_f2_pin_unhold(self.pin.cast()) };
            self.pin = ptr::null_mut();
        }
        self.rp = ptr::null();
    }
    fn drop_epq(&mut self) {
        if self.epq_acked {
            sift_epq_ack_drop_unscoped(&self.epq_loc, self.epq_tid, self.epq_cid);
            self.epq_acked = false;
        }
    }
}
#[derive(Debug)]
pub struct KeptFrames<'a> {
    pub slots: &'a mut [*mut c_void],
    pub cx: sift_pg_base::pg::McxtRef<'a>,
}
struct CellSource<'a> {
    gb: &'a mut *mut CSiftF2GranuleBuf,
    held: bool,
    pin: *mut CSiftF2PartPin,
    granule_id: u32,
    row: u16,
    rp: *const c_void,
    frames: Option<KeptFrames<'a>>,
}
pub unsafe fn fetch_rel(d: *mut c_void) -> *mut c_void {
    unsafe { *d.cast::<*mut c_void>() }
}
unsafe fn fill_att(
    rel: &HostRel,
    store: &crate::types::CSiftF2Store,
    src: &mut CellSource<'_>,
    mut gm: *const c_void,
    slot: &sift_abi::HostSlot,
    a: c_int,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<bool, SiftError> {
    let store_p = ptr::from_ref(store).cast_mut();
    unsafe {
        let si = slot_inspect(slot);
        let copy_all = !si.is_f2;
        let natts = (si.natts as usize).max(1);
        let vals = sift_pg_base::guard::opt_slice_mut(si.values, natts);
        let nulls = sift_pg_base::guard::opt_slice_mut(si.isnull, natts);
        let au = (a - 1) as usize;
        nulls[au] = true;
        vals[au] = 0;
        if a > store.natts {
            return Ok(false);
        }
        let lf = sift_pg_base::guard::opt_slice(store.att_first, (store.natts + 1) as usize)[a as usize];
        if lf < 0 {
            return Ok(false);
        }
        let lfu = lf as usize;
        let pin = &*src.pin;
        let map = sift_pg_base::view::opt_ref(pin.col_map.cast::<CSiftF2ColMapPrefix>());
        let ph = match map {
            Some(m) => c_int::from(sift_pg_base::guard::opt_slice(m.phys_col, lfu + 1)[lfu]),
            None => lf,
        };
        let store_kind = sift_pg_base::guard::opt_slice(store.kinds, lfu + 1)[lfu];
        let map_kind = map.map(|m| sift_pg_base::guard::opt_slice(m.phys_kind, lfu + 1)[lfu]);
        if gm.is_null()
            && let Some(gb) = sift_pg_base::view::opt_ref(*src.gb)
            && !(ph >= 0 && map_kind.is_none_or(|mk| i32::from(mk) == store_kind))
        {
            gm = gb.patch_arg;
        }
        if !gm.is_null() {
            let p = sift_col_delta_find_row(gm.cast(), a as i16, src.row);
            if let Some(pr) = sift_pg_base::view::opt_ref(p) {
                let isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
                nulls[au] = isnull;
                if !isnull {
                    let sc = match map {
                        Some(m) => sift_pg_base::guard::opt_slice(m.old_scale, lfu + 1)[lfu],
                        None => sift_pg_base::guard::opt_slice(store.scales, lfu + 1)[lfu],
                    };
                    let k = c_int::from((pr.flags & 0x06) >> 1);
                    let dv = patch_datum(store, crate::leaf::slot_attribute(slot, a as u32)?, k, sc, pr, cx)?;
                    vals[au] = dv;
                }
                return Ok(false);
            }
        }
        if ph < 0 {
            let Some(m) = map else {
                return Ok(false);
            };
            let mnull = sift_pg_base::guard::opt_slice(m.missing_null, lfu + 1)[lfu];
            let mval = sift_pg_base::guard::opt_slice(m.missing_val, lfu + 1)[lfu];
            nulls[au] = mnull;
            if copy_all && !mnull {
                vals[au] = datum_copy_for_slot(slot, a as u32, mval)?;
            } else {
                vals[au] = mval;
            }
            return Ok(false);
        }
        let k = match map_kind {
            Some(mk) => u32::from(mk),
            None => store_kind as u32,
        };
        let mut cell: CSiftF2Cell = FromZeros::new_zeroed();
        let dec;
        if !src.rp.is_null()
            && (sift_row_pack_cell(src.rp.cast(), ph, ptr::from_mut(&mut cell).cast()) as c_int) != SIFT_RPACK_EXTERNAL
        {
            dec = false;
        } else {
            if (*src.gb).is_null() {
                let got = sift_f2_gcache_get(rel.as_ptr(), store_p, src.pin.cast(), src.granule_id);
                *src.gb = if src.held { hold_gbuf_try(got)?.cast() } else { got.cast() };
            }
            let g = &**src.gb;
            let lazy_ptr = g.lazy;
            let mut framed = false;
            let phu = ph as usize;
            if k != SIFT_CELL_INT && !lazy_ptr.is_null() && !sift_pg_base::guard::opt_slice(g.col_decoded, phu + 1)[phu]
            {
                lazy_granule_load(rel, *src.gb, (ph + 1) as u32)?;
                let kp = if let Some(frames) = &mut src.frames {
                    let fslot = &mut frames.slots[au];
                    if fslot.is_null() {
                        *fslot = sift_f2_gcache_frame_new(frames.cx);
                    }
                    *fslot
                } else {
                    ptr::null_mut()
                };
                if let Some(value) = frame_cell(
                    &*rel,
                    g,
                    ph,
                    k == SIFT_CELL_F8,
                    src.row,
                    kp.cast::<crate::f2::gcache::SiftF2FrameRs>().as_mut(),
                )? {
                    match value {
                        FrameCell::Float(value) => cell.f = value,
                        FrameCell::Text(value) => {
                            cell.s_p = value.p;
                            cell.s_len = value.len;
                        }
                    }
                    framed = true;
                }
            }
            dec = if framed {
                false
            } else {
                let mut dec_out = false;
                sift_r3_gbuf_cell(
                    rel.as_ptr(),
                    (*src.gb).cast(),
                    ph,
                    k as c_int,
                    src.row,
                    ptr::from_mut(&mut cell).cast(),
                    &mut dec_out,
                )?;
                dec_out
            };
        }
        if cell.isnull && cell.tag != SIFT_COLTAG_WIDE_BLOB && !(k == SIFT_CELL_INT && cell.tag == SIFT_COLTAG_UNSURE) {
            return Ok(dec);
        }
        nulls[au] = false;
        let datum = if k == SIFT_CELL_INT && cell.isnull {
            let (_, _, d) = granule_exc_payload(&**src.gb, ph, i32::from(src.row), Some(cx))?;
            d
        } else if k == SIFT_CELL_INT {
            let sc = match map {
                Some(m) => sift_pg_base::guard::opt_slice(m.old_scale, lfu + 1)[lfu],
                None => sift_pg_base::guard::opt_slice(store.scales, lfu + 1)[lfu],
            };
            datum_from_int(crate::leaf::slot_attribute(slot, a as u32)?, cell.i, sc)?
        } else if k == SIFT_CELL_F8 {
            datum_from_f8(crate::leaf::slot_attribute(slot, a as u32)?, cell.f)?
        } else if cell.tag == SIFT_COLTAG_WIDE_BLOB {
            let (pay, l, _) = granule_exc_payload(&**src.gb, ph, i32::from(src.row), None)?;
            let bytes = (!pay.is_null()).then(|| sift_pg_base::guard::opt_slice(pay.cast(), l as usize));
            sift_rs_tbl_blob_read(rel, bytes, cx)?
        } else {
            let lazy_ptr = sift_pg_base::view::opt_ref(*src.gb).map_or(ptr::null_mut(), |g| g.lazy);
            let stable = !copy_all && lazy_ptr.is_null();
            datum_from_bytes(
                store,
                crate::leaf::slot_attribute(slot, a as u32)?,
                cell.s_p.cast(),
                cell.s_len,
                cx,
                stable,
            )?
        };
        vals[au] = datum;
        Ok(dec)
    }
}
pub unsafe fn patch_datum(
    store: &CSiftF2Store,
    att: &sift_abi::handles::FormDataPgAttribute,
    kind: c_int,
    scale: u8,
    patch: &CSiftColDeltaPatch,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<usize, SiftError> {
    if kind == SIFT_CELL_INT as c_int {
        datum_from_int(att, patch.val_bits as i64, scale)
    } else if kind == SIFT_CELL_F8 as c_int {
        datum_from_f8(att, f64::from_bits(patch.val_bits))
    } else {
        let bytes = core::ptr::with_exposed_provenance(patch.val_bits as usize);
        unsafe { datum_from_bytes(store, att, bytes, u32::from(patch.vlen), cx, false) }
    }
}
fn fill_atts(slot: &sift_abi::HostSlot, ss: &mut SlotStateRs, from: c_int, to: c_int) -> Result<(), SiftError> {
    if from > to {
        return Ok(());
    }
    let si = slot_inspect(slot);
    let natts = (si.natts as usize).max(1);
    if ss.frames.len() < natts {
        ss.frames.resize(natts, ptr::null_mut());
    }
    let pin = if !ss.pin.is_null() { ss.pin } else { unsafe { (&*ss.gb).pin } };
    let mut ctx = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe { crate::host::sift_errctx_push(&mut ctx, crate::leaf::rel_id(&*ss.rel)) };
    let mut dec = false;
    let res = (|| -> Result<(), SiftError> {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ss.rowcx) };
        let mut src = CellSource {
            gb: &mut ss.gb,
            held: true,
            pin,
            granule_id: ss.granule_id,
            row: ss.row,
            rp: ss.rp,
            frames: Some(KeptFrames { slots: &mut ss.frames, cx: unsafe { &*si.mcxt } }),
        };
        let (vals, nulls) = unsafe {
            (sift_pg_base::guard::opt_slice_mut(si.values, natts), sift_pg_base::guard::opt_slice_mut(si.isnull, natts))
        };
        for a in from..=to {
            let au = (a - 1) as usize;
            if ss.has_want && (ss.want_mask[au / 64] & (1u64 << (au % 64))) == 0 {
                nulls[au] = true;
                vals[au] = 0;
                continue;
            }
            if (ss.decoded_ahead[au / 64] & (1u64 << (au % 64))) == 0 {
                dec |= unsafe { fill_att(&*ss.rel, &*ss.store, &mut src, ss.gm, slot, a, &*ss.rowcx) }?;
            }
        }
        Ok(())
    })();
    unsafe {
        crate::common::tbl_pg_void(ss.rel, || res);
        crate::host::sift_errctx_pop(&mut ctx);
    }
    if dec && unsafe { sift_pg_base::view::opt_ref(ss.gb) }.is_some_and(|g| g.cached) {
        let _ = unsafe { sift_cache_commit() };
    }
    Ok(())
}
/* ---- TupleTableSlotOps callbacks ---- */
