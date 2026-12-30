use crate::common::CSiftF2ColMap as CSiftF2ColMapPrefix;
use crate::host::{
    sift_cache_commit, sift_f2_gbuf_unhold, sift_f2_pin_hold_ref, sift_f2_pin_unhold,
};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
mod fetch;
mod ops;
use crate::cd::delta_events::sift_epq_ack_on_mvcc_fetch;
use crate::cd::epq::sift_epq_ack_drop_unscoped;
use crate::cd::mapcache::sift_col_delta_part_map_unref;
use crate::cd::scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_point,
};
use crate::common::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC, SUBXACT_EVENT_ABORT_SUB,
    XACT_EVENT_PRE_COMMIT,
};
use crate::f2::api_cache::{
    sift_f2_gcache_cell_f8, sift_f2_gcache_cell_str, sift_f2_gcache_frame_free,
    sift_f2_gcache_frame_new, sift_f2_gcache_get, sift_f2_gcache_row_pack_block,
};
use crate::f2::blob::sift_rs_tbl_blob_read;
use crate::f2::engines::{F2SnapKeyInput, sift_rs_f2_snap_key_check, sift_rs_f2_snap_key_drop};
use crate::f2::mvcc::{sift_rs_tbl_f2_filter_page, sift_rs_tbl_f2_vis_begin};
use crate::f2::slot_fetch::{
    PackedRowSource, SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store,
    sift_rs_f2_slot_store_packed,
};
use crate::host::{
    entry_current_inner, pg_mcxt_delete, pg_mcxt_reset, sift_col_delta_find_row,
    sift_f2_gbuf_row_of, sift_f2_gbuf_unref, sift_f2_locate_order, sift_r3_gbuf_cell,
    sift_r3_gbuf_tids, sift_r3_mcxt_current, sift_r3_pin_dv_granule, sift_r3_stage_flush,
    sift_r3_stage_flush_host_pending, sift_r3_stage_holds_in, sift_stage_peek,
    sift_subxact_callback, sift_vis_f2_manifest_now, sift_vis_part_inserts_settled,
    sift_xact_callback, sift_xact_touch, sift_xid_cache_status, store_open_impl,
};
use crate::leaf::mvcc::{locate_visible_res, pending_dead_try, vis_row_try};
pub use crate::leaf::slot_fetch::fetch::*;
pub use crate::leaf::slot_fetch::ops::*;
use crate::leaf::{
    CSiftF2PackedTry, CSiftF2PgIo, FIRST_NORMAL_XID, SIFT_TBL_OFFMASK_WORDS, SIFT_XSTAT_COMMITTED,
    SIFT_XSTAT_SELF, c_op, d_op, d2_op, hold_gbuf_try, sift_f2_pg_point, sift_f2_pg_snap_info,
    sift_f2_pg_top_xact_cx, sift_f2_pg_xid_flags, sift_f2_pg_xid_nonmvcc_sees,
};
use crate::row::orch::{
    sift_row_dead_to_all, sift_row_pack_holds, sift_row_pack_row, sift_row_sysattr_read,
};
use crate::row::pack_read::sift_row_pack_cell;
use crate::types::{
    CGranuleDesc, CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftF2Store, CSiftPartitionEntry,
    CSiftTblVis, sift_host_mcxt_register_cb,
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
struct CellSource<'a> {
    gb: &'a mut *mut CSiftF2GranuleBuf,
    held: bool,
    pin: *mut CSiftF2PartPin,
    granule_id: u32,
    row: u16,
    rp: *const c_void,
    frames: *mut *mut c_void,
    frames_cx: *mut HostMemCtx,
}
fn slot_info(s: *mut c_void) -> Result<CSiftF2PgIo, SiftError> {
    let mut io = CSiftF2PgIo {
        p1: s,
        ..Default::default()
    };
    d2_op(1, &mut io)?;
    Ok(io)
}
pub unsafe fn fetch_rel(d: *mut c_void) -> *mut c_void {
    unsafe { *d.cast::<*mut c_void>() }
}
fn fill_att(
    rel: *mut HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    src: &mut CellSource<'_>,
    mut gm: *const c_void,
    slot: *mut sift_abi::HostSlot,
    a: c_int,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let si = slot_info(slot.cast())?;
        let copy_all = !si.b0;
        let natts = (si.a as usize).max(1);
        let vals_ptr = si.p4.cast::<usize>();
        let nulls_ptr = si.cp0.cast_mut().cast::<bool>();
        let vals = sift_pg_base::guard::opt_slice_mut(vals_ptr, natts);
        let nulls = sift_pg_base::guard::opt_slice_mut(nulls_ptr, natts);
        let au = (a - 1) as usize;
        nulls[au] = true;
        vals[au] = 0;
        let store = &*store_p;
        if a > store.natts {
            return Ok(false);
        }
        let lf =
            sift_pg_base::guard::opt_slice(store.att_first, (store.natts + 1) as usize)[a as usize];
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
                    let mut at_io = CSiftF2PgIo {
                        p2: slot.cast(),
                        a: a as u32,
                        ..Default::default()
                    };
                    let mut _unused = &mut at_io;
                    let k = c_int::from((pr.flags & 0x06) >> 1);
                    let dv = sl_patch_datum_slot_try(store_p.cast(), slot, a, k, sc, p.cast(), cx)?;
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
                let mut cio = CSiftF2PgIo {
                    p2: slot.cast(),
                    a: a as u32,
                    b: 4,
                    u0: mval as u64,
                    ..Default::default()
                };
                d2_op(3, &mut cio)?;
                vals[au] = cio.u0 as usize;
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
            && (sift_row_pack_cell(src.rp.cast(), ph, ptr::from_mut(&mut cell).cast()) as c_int)
                != SIFT_RPACK_EXTERNAL
        {
            dec = false;
        } else {
            if (*src.gb).is_null() {
                let got = sift_f2_gcache_get(rel, store_p, src.pin.cast(), src.granule_id);
                *src.gb = if src.held {
                    hold_gbuf_try(got)?.cast()
                } else {
                    got.cast()
                };
            }
            let g = &**src.gb;
            let lazy_ptr = g.lazy;
            let mut framed = false;
            let phu = ph as usize;
            if k != SIFT_CELL_INT
                && !lazy_ptr.is_null()
                && !sift_pg_base::guard::opt_slice(g.col_decoded, phu + 1)[phu]
            {
                d2_op(
                    4,
                    &mut CSiftF2PgIo {
                        p0: rel.cast(),
                        p1: (*src.gb).cast(),
                        a: (ph + 1) as u32,
                        ..Default::default()
                    },
                )?;
                let kp = if !src.frames.is_null() {
                    let fslot = &mut sift_pg_base::guard::opt_slice_mut(src.frames, au + 1)[au];
                    if fslot.is_null() {
                        *fslot = sift_f2_gcache_frame_new(src.frames_cx);
                    }
                    *fslot
                } else {
                    ptr::null_mut()
                };
                framed = if k == SIFT_CELL_F8 {
                    sift_f2_gcache_cell_f8(rel, (*src.gb).cast(), ph, src.row, kp, &mut cell.f)
                } else {
                    let mut sc = crate::f2::gcache::CStrCell::default();
                    let ok =
                        sift_f2_gcache_cell_str(rel, (*src.gb).cast(), ph, src.row, kp, &mut sc);
                    cell.s_p = sc.p;
                    cell.s_len = sc.len;
                    ok
                };
            }
            dec = if framed {
                false
            } else {
                let mut dec_out = false;
                sift_r3_gbuf_cell(
                    rel,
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
        if cell.isnull
            && cell.tag != SIFT_COLTAG_WIDE_BLOB
            && !(k == SIFT_CELL_INT && cell.tag == SIFT_COLTAG_UNSURE)
        {
            return Ok(dec);
        }
        nulls[au] = false;
        let datum = if k == SIFT_CELL_INT && cell.isnull {
            let mut pio = CSiftF2PgIo {
                cp0: (*src.gb).cast(),
                p3: cx.cast(),
                a: ph as u32,
                b: 3,
                c: u32::from(src.row),
                b0: true,
                ..Default::default()
            };
            d2_op(3, &mut pio)?;
            pio.u1 as usize
        } else if k == SIFT_CELL_INT {
            let sc = match map {
                Some(m) => sift_pg_base::guard::opt_slice(m.old_scale, lfu + 1)[lfu],
                None => sift_pg_base::guard::opt_slice(store.scales, lfu + 1)[lfu],
            };
            let mut dio = CSiftF2PgIo {
                p2: slot.cast(),
                a: a as u32,
                b: 0,
                c: u32::from(sc),
                i0: cell.i,
                ..Default::default()
            };
            d2_op(3, &mut dio)?;
            dio.u0 as usize
        } else if k == SIFT_CELL_F8 {
            let mut dio = CSiftF2PgIo {
                p2: slot.cast(),
                a: a as u32,
                b: 1,
                u0: cell.f.to_bits(),
                ..Default::default()
            };
            d2_op(3, &mut dio)?;
            dio.u0 as usize
        } else if cell.tag == SIFT_COLTAG_WIDE_BLOB {
            let mut pio = CSiftF2PgIo {
                cp0: (*src.gb).cast(),
                a: ph as u32,
                b: 3,
                c: u32::from(src.row),
                b0: false,
                ..Default::default()
            };
            d2_op(3, &mut pio)?;
            let mut out_d = 0usize;
            sift_rs_tbl_blob_read(rel, pio.cp1.cast(), pio.u0 as u32, cx, &mut out_d)?;
            out_d
        } else {
            let lazy_ptr = sift_pg_base::view::opt_ref(*src.gb).map_or(ptr::null_mut(), |g| g.lazy);
            let stable = !copy_all && lazy_ptr.is_null();
            let mut dio = CSiftF2PgIo {
                p2: slot.cast(),
                p3: cx.cast(),
                cp0: store_p.cast(),
                cp1: cell.s_p.cast(),
                a: a as u32,
                b: 2,
                c: cell.s_len,
                b0: stable,
                ..Default::default()
            };
            d2_op(3, &mut dio)?;
            dio.u0 as usize
        };
        vals[au] = datum;
        Ok(dec)
    }
}
unsafe fn sl_patch_datum_slot_try(
    st: *const c_void,
    slot: *mut sift_abi::HostSlot,
    attnum: c_int,
    k: c_int,
    sc: u8,
    p_raw: *const CSiftColDeltaPatch,
    cx: *mut HostMemCtx,
) -> Result<usize, sift_host::SiftError> {
    let p = unsafe { &*p_raw.cast::<sift_pg_base::abi::sift_types::CSiftColDeltaPatch>() };
    let mut io = if k == SIFT_CELL_INT as c_int {
        CSiftF2PgIo {
            p2: slot.cast(),
            a: attnum as u32,
            b: 0,
            c: u32::from(sc),
            i0: p.val_bits as i64,
            ..Default::default()
        }
    } else if k == SIFT_CELL_F8 as c_int {
        CSiftF2PgIo {
            p2: slot.cast(),
            a: attnum as u32,
            b: 1,
            u0: p.val_bits,
            ..Default::default()
        }
    } else {
        CSiftF2PgIo {
            p2: slot.cast(),
            p3: cx.cast(),
            cp0: st,
            cp1: core::ptr::with_exposed_provenance(p.val_bits as usize),
            a: attnum as u32,
            b: 2,
            c: u32::from(p.vlen),
            b0: false,
            ..Default::default()
        }
    };
    d2_op(3, &mut io)?;
    Ok(io.u0 as usize)
}
pub unsafe fn sl_patch_datum_try(
    st: *const c_void,
    att: *mut c_void,
    k: c_int,
    sc: u8,
    p_raw: *const CSiftColDeltaPatch,
    cx: *mut sift_abi::HostMemCtx,
    o: *mut usize,
) -> Result<(), sift_host::SiftError> {
    let p = unsafe { &*p_raw.cast::<sift_pg_base::abi::sift_types::CSiftColDeltaPatch>() };
    let mut io = if k == SIFT_CELL_INT as c_int {
        CSiftF2PgIo {
            p1: att,
            b: 0,
            c: u32::from(sc),
            i0: p.val_bits as i64,
            ..Default::default()
        }
    } else if k == SIFT_CELL_F8 as c_int {
        CSiftF2PgIo {
            p1: att,
            b: 1,
            u0: p.val_bits,
            ..Default::default()
        }
    } else {
        CSiftF2PgIo {
            p1: att,
            p3: cx.cast(),
            cp0: st,
            cp1: core::ptr::with_exposed_provenance(p.val_bits as usize),
            b: 2,
            c: u32::from(p.vlen),
            b0: false,
            ..Default::default()
        }
    };
    d2_op(3, &mut io)?;
    unsafe { *o = io.u0 as usize };
    Ok(())
}
fn fill_atts(
    slot: *mut sift_abi::HostSlot,
    ss: &mut SlotStateRs,
    from: c_int,
    to: c_int,
) -> Result<(), SiftError> {
    if from > to {
        return Ok(());
    }
    let si = slot_info(slot.cast())?;
    let natts = (si.a as usize).max(1);
    if ss.frames.len() < natts {
        ss.frames.resize(natts, ptr::null_mut());
    }
    let pin = if !ss.pin.is_null() {
        ss.pin
    } else {
        unsafe { (&*ss.gb).pin }
    };
    let mut ctx = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe { crate::host::sift_errctx_push(&mut ctx, crate::leaf::rel_id(ss.rel)) };
    let mut dec = false;
    let res = (|| -> Result<(), SiftError> {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ss.rowcx) };
        let frames_ptr = ss.frames.as_mut_ptr();
        let mut src = CellSource {
            gb: &mut ss.gb,
            held: true,
            pin,
            granule_id: ss.granule_id,
            row: ss.row,
            rp: ss.rp,
            frames: frames_ptr,
            frames_cx: si.p3.cast(),
        };
        let (vals, nulls) = unsafe {
            let vals_ptr = si.p4.cast::<usize>();
            let nulls_ptr = si.cp0.cast_mut().cast::<bool>();
            (
                sift_pg_base::guard::opt_slice_mut(vals_ptr, natts),
                sift_pg_base::guard::opt_slice_mut(nulls_ptr, natts),
            )
        };
        for a in from..=to {
            let au = (a - 1) as usize;
            if ss.has_want && (ss.want_mask[au / 64] & (1u64 << (au % 64))) == 0 {
                nulls[au] = true;
                vals[au] = 0;
                continue;
            }
            if (ss.decoded_ahead[au / 64] & (1u64 << (au % 64))) == 0 {
                dec |= fill_att(ss.rel, ss.store, &mut src, ss.gm, slot, a, ss.rowcx)?;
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
