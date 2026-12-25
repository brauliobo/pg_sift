//! Direct Rust replacement for `src/host_pg/table_f2_slot_fetch_pg.c`.

#[path = "slot_fetch_fetch.rs"]
mod fetch;
#[path = "slot_fetch_ops.rs"]
mod ops;
pub(crate) use fetch::*;
pub(crate) use ops::*;

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLTAG_UNSURE, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::am_table_ffi::table_row_pack_read::sift_row_pack_cell;
use crate::f2_fsm_manifest_ffi::mf_rt_read::entry_current_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftF2Store, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::sift_f2_locate_order;
use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_part_inserts_settled;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::flip4_table_f2::cd_epq::sift_epq_ack_drop_unscoped;
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::r3_core_ffi::xid_cache::sift_xid_cache_status;
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_find_row;
use crate::r3_f2_fm_ffi::fm_entry_ffi::sift_vis_f2_manifest_now;
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{
    sift_f2_gbuf_row_of, sift_f2_gbuf_unref, sift_r3_gbuf_cell, sift_r3_gbuf_tids,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_flush, sift_r3_stage_flush_host_pending, sift_r3_stage_holds_in, sift_stage_peek,
};
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::cd_api_ext::sift_epq_ack_on_mvcc_fetch;
use crate::r3_tbl2_ffi::cd_mapcache::sift_col_delta_part_map_unref;
use crate::r3_tbl2_ffi::cd_scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_point,
};
use crate::r3_tbl2_ffi::pg_leaf::mvcc::{locate_visible_res, pending_dead_try, vis_row_try};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PackedTry, CSiftF2PgIo, FIRST_NORMAL_XID, SIFT_TBL_OFFMASK_WORDS, SIFT_XSTAT_COMMITTED,
    SIFT_XSTAT_SELF, c_op, d_op, d2_op, hold_gbuf_try, sift_f2_pg_gc_op_try,
    sift_f2_pg_hold_res_try, sift_f2_pg_point, sift_f2_pg_rel_info, sift_f2_pg_ser_op_try,
    sift_f2_pg_snap_info, sift_f2_pg_top_xact_cx, sift_f2_pg_xid_flags,
    sift_f2_pg_xid_nonmvcc_sees,
};
use crate::r3_tbl2_ffi::tbl_blob::sift_rs_tbl_blob_read;
use crate::r3_tbl2_ffi::tbl_f2_api_cache::{
    sift_f2_gcache_cell_f8, sift_f2_gcache_cell_str, sift_f2_gcache_frame_free,
    sift_f2_gcache_frame_new, sift_f2_gcache_get, sift_f2_gcache_row_pack_block,
};
use crate::r3_tbl2_ffi::tbl_f2_engines::{sift_rs_f2_snap_key_check, sift_rs_f2_snap_key_drop};
use crate::r3_tbl2_ffi::tbl_gcache_fb::sift_rs_f2_locate_cached_read;
use crate::r3_tbl2_ffi::tbl_mvcc::{sift_rs_tbl_f2_filter_page, sift_rs_tbl_f2_vis_begin};
use crate::r3_tbl2_ffi::tbl_row_orch::{
    sift_row_dead_to_all, sift_row_pack_holds, sift_row_pack_row, sift_row_sysattr_read,
};
use crate::r3_tbl2_ffi::tbl_slot_fetch::{
    sift_rs_f2_slot_patch_datum, sift_rs_f2_slot_store, sift_rs_f2_slot_store_packed,
    sift_rs_tbl_f2_flush_host_pending,
};
use crate::r3_tbl2_ffi::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_MVCC, SUBXACT_EVENT_ABORT_SUB,
    XACT_EVENT_PRE_COMMIT,
};

const SIFT_CDCOL_IS_NULL: u8 = 1;
const SIFT_RPACK_EXTERNAL: c_int = 2;
const SIFT_ROW_PACK_ROWS: u32 = 64;
const SIFT_GDESC_ALL_FROZEN: u16 = 1 << 0;
const SIFT_GDESC_SINGLE_XACT: u16 = 16;
const MAX_TUPLE_ATTS: usize = 1664;
const WANT_WORDS: usize = (MAX_TUPLE_ATTS + 63) / 64;
const MIN_XID_ATT: c_int = -2;
const MIN_CID_ATT: c_int = -3;
const MAX_XID_ATT: c_int = -4;
const MAX_CID_ATT: c_int = -5;
const XACT_EVENT_PARALLEL_PRE_COMMIT: c_int = 6;
const XACT_EVENT_PRE_PREPARE: c_int = 7;

use crate::r3_tbl2_ffi::pg_leaf::lock::staged_stub as sift_tbl_f2_staged_stub;

unsafe extern "C" {
    fn sift_f2_gbuf_unhold(gb: *mut c_void);
    fn sift_f2_pin_unhold(pin: *mut c_void);
    fn sift_f2_pin_hold_ref(pin: *mut c_void) -> *mut c_void;
    fn sift_cache_commit() -> bool;
}

#[repr(C)]
struct CSiftF2Cell {
    isnull: bool,
    tag: u8,
    _pad: [u8; 6],
    i: i64,
    f: f64,
    s_p: *const i8,
    s_len: u32,
    _pad2: [u8; 4],
}

#[repr(C)]
struct CSiftF2ColMapPrefix {
    cur_ncols: u16,
    has_missing: bool,
    _pad: u8,
    phys_ncols: c_int,
    leaf_of_phys: *mut i16,
    phys_col: *mut i16,
    mode: *mut c_int,
    old_scale: *mut u8,
    phys_kind: *mut u8,
    missing_val: *mut usize,
    missing_null: *mut bool,
}

#[repr(C)]
struct CSiftTidHashHit {
    row_idx: u32,
    granule_id: u32,
}

struct SlotStateRs {
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    gb: *mut CSiftF2GranuleBuf,
    row: u16,
    gm: *const c_void,
    part_map: *mut c_void,
    rowcx: *mut c_void,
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
            unsafe { sift_epq_ack_drop_unscoped(&self.epq_loc, self.epq_tid, self.epq_cid) };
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
    frames_cx: *mut c_void,
}

fn slot_info(s: *mut c_void) -> Result<CSiftF2PgIo, SiftError> {
    let mut io = CSiftF2PgIo {
        p1: s,
        ..Default::default()
    };
    d2_op(1, &mut io)?;
    Ok(io)
}

pub(crate) unsafe fn fetch_rel(d: *mut c_void) -> *mut c_void {
    unsafe { *d.cast::<*mut c_void>() }
}

fn fill_att(
    rel: *mut c_void,
    store_p: *mut c_void,
    src: &mut CellSource<'_>,
    mut gm: *const c_void,
    slot: *mut c_void,
    a: c_int,
    cx: *mut c_void,
) -> Result<bool, SiftError> {
    let si = slot_info(slot)?;
    let copy_all = !si.b0;
    let vals = si.p4.cast::<usize>();
    let nulls = si.cp0.cast_mut().cast::<bool>();
    let au = (a - 1) as usize;
    unsafe {
        *nulls.add(au) = true;
        *vals.add(au) = 0;
    }
    let store = unsafe { &*store_p.cast::<CSiftF2Store>() };
    if a > store.natts {
        return Ok(false);
    }
    let lf = unsafe { *store.att_first.add(a as usize) };
    if lf < 0 {
        return Ok(false);
    }
    let lfu = lf as usize;
    let map = unsafe { (*src.pin).col_map.cast::<CSiftF2ColMapPrefix>() };
    let ph = if !map.is_null() {
        c_int::from(unsafe { *(*map).phys_col.add(lfu) })
    } else {
        lf
    };
    if gm.is_null()
        && !(*src.gb).is_null()
        && !(ph >= 0
            && (map.is_null()
                || i32::from(unsafe { *(*map).phys_kind.add(lfu) })
                    == unsafe { *store.kinds.add(lfu) }))
    {
        gm = unsafe { (**src.gb).patch_arg };
    }
    if !gm.is_null() {
        let p = unsafe { sift_col_delta_find_row(gm.cast(), a as i16, src.row) };
        if !p.is_null() {
            let pr = unsafe { &*p };
            let isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
            unsafe { *nulls.add(au) = isnull };
            if !isnull {
                let sc = if !map.is_null() {
                    unsafe { *(*map).old_scale.add(lfu) }
                } else {
                    unsafe { *store.scales.add(lfu) }
                };
                let mut dv = 0usize;
                let mut at_io = CSiftF2PgIo {
                    p2: slot,
                    a: a as u32,
                    ..Default::default()
                };
                // Pass slot + attnum via patch_datum helper.
                let mut _unused = &mut at_io;
                let k = c_int::from((pr.flags & 0x06) >> 1);
                host_try(|eb| unsafe {
                    sl_patch_datum_slot_try(store_p, slot, a, k, sc, p.cast(), cx, &mut dv, eb)
                })?;
                unsafe { *vals.add(au) = dv };
            }
            return Ok(false);
        }
    }
    if ph < 0 {
        let m = unsafe { &*map };
        let mnull = unsafe { *m.missing_null.add(lfu) };
        let mval = unsafe { *m.missing_val.add(lfu) };
        unsafe { *nulls.add(au) = mnull };
        if copy_all && !mnull {
            let mut cio = CSiftF2PgIo {
                p2: slot,
                a: a as u32,
                b: 4,
                u0: mval as u64,
                ..Default::default()
            };
            d2_op(3, &mut cio)?;
            unsafe { *vals.add(au) = cio.u0 as usize };
        } else {
            unsafe { *vals.add(au) = mval };
        }
        return Ok(false);
    }
    let k = if !map.is_null() {
        u32::from(unsafe { *(*map).phys_kind.add(lfu) })
    } else {
        (unsafe { *store.kinds.add(lfu) }) as u32
    };
    let mut cell: CSiftF2Cell = unsafe { zeroed() };
    let dec;
    if !src.rp.is_null()
        && (unsafe { sift_row_pack_cell(src.rp.cast(), ph, ptr::from_mut(&mut cell).cast()) }
            as c_int)
            != SIFT_RPACK_EXTERNAL
    {
        dec = false;
    } else {
        if (*src.gb).is_null() {
            let got = unsafe { sift_f2_gcache_get(rel, store_p, src.pin.cast(), src.granule_id) };
            *src.gb = if src.held {
                hold_gbuf_try(got)?.cast()
            } else {
                got.cast()
            };
        }
        let g = unsafe { &**src.gb };
        let lazy_ptr = unsafe { *(*src.gb).cast::<u8>().add(336).cast::<*mut c_void>() };
        let mut framed = false;
        if k != SIFT_CELL_INT && !lazy_ptr.is_null() && !unsafe { *g.col_decoded.add(ph as usize) }
        {
            d2_op(
                4,
                &mut CSiftF2PgIo {
                    p0: rel,
                    p1: (*src.gb).cast(),
                    a: (ph + 1) as u32,
                    ..Default::default()
                },
            )?;
            let kp = if !src.frames.is_null() {
                let fslot = unsafe { src.frames.add(au) };
                if unsafe { (*fslot).is_null() } {
                    unsafe { *fslot = sift_f2_gcache_frame_new(src.frames_cx) };
                }
                unsafe { *fslot }
            } else {
                ptr::null_mut()
            };
            framed = if k == SIFT_CELL_F8 {
                unsafe {
                    sift_f2_gcache_cell_f8(rel, (*src.gb).cast(), ph, src.row, kp, &mut cell.f)
                }
            } else {
                let mut sc = crate::r3_tbl2_ffi::tbl_gcache::CStrCell::default();
                let ok = unsafe {
                    sift_f2_gcache_cell_str(rel, (*src.gb).cast(), ph, src.row, kp, &mut sc)
                };
                cell.s_p = sc.p;
                cell.s_len = sc.len;
                ok
            };
        }
        dec = if framed {
            false
        } else {
            let mut dec_out = false;
            host_try(|eb| unsafe {
                sift_r3_gbuf_cell(
                    rel,
                    (*src.gb).cast(),
                    ph,
                    k as c_int,
                    src.row,
                    ptr::from_mut(&mut cell).cast(),
                    &mut dec_out,
                    eb,
                )
            })?;
            dec_out
        };
    }
    if cell.isnull
        && cell.tag != SIFT_COLTAG_WIDE_BLOB
        && !(k == SIFT_CELL_INT && cell.tag == SIFT_COLTAG_UNSURE)
    {
        return Ok(dec);
    }
    unsafe { *nulls.add(au) = false };
    let datum = if k == SIFT_CELL_INT && cell.isnull {
        let mut pio = CSiftF2PgIo {
            cp0: (*src.gb).cast(),
            p3: cx,
            a: ph as u32,
            b: 3,
            c: u32::from(src.row),
            b0: true,
            ..Default::default()
        };
        d2_op(3, &mut pio)?;
        pio.u1 as usize
    } else if k == SIFT_CELL_INT {
        let sc = if !map.is_null() {
            unsafe { *(*map).old_scale.add(lfu) }
        } else {
            unsafe { *store.scales.add(lfu) }
        };
        let mut dio = CSiftF2PgIo {
            p2: slot,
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
            p2: slot,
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
        host_try(|eb| unsafe {
            sift_rs_tbl_blob_read(rel, pio.cp1.cast(), pio.u0 as u32, cx, &mut out_d, eb)
        })?;
        out_d
    } else {
        let lazy_ptr = if (*src.gb).is_null() {
            ptr::null_mut()
        } else {
            unsafe { *(*src.gb).cast::<u8>().add(336).cast::<*mut c_void>() }
        };
        let stable = !copy_all && ((*src.gb).is_null() || lazy_ptr.is_null());
        let mut dio = CSiftF2PgIo {
            p2: slot,
            p3: cx,
            cp0: store_p,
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
    unsafe { *vals.add(au) = datum };
    Ok(dec)
}

#[allow(clippy::too_many_arguments)]
unsafe fn sl_patch_datum_slot_try(
    st: *const c_void,
    slot: *mut c_void,
    attnum: c_int,
    k: c_int,
    sc: u8,
    p_raw: *const c_void,
    cx: *mut c_void,
    o: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p =
            unsafe { &*p_raw.cast::<crate::f2_storage::store::types_scan::CSiftColDeltaPatch>() };
        let mut io = if k == SIFT_CELL_INT as c_int {
            CSiftF2PgIo {
                p2: slot,
                a: attnum as u32,
                b: 0,
                c: u32::from(sc),
                i0: p.val_bits as i64,
                ..Default::default()
            }
        } else if k == SIFT_CELL_F8 as c_int {
            CSiftF2PgIo {
                p2: slot,
                a: attnum as u32,
                b: 1,
                u0: p.val_bits,
                ..Default::default()
            }
        } else {
            CSiftF2PgIo {
                p2: slot,
                p3: cx,
                cp0: st,
                cp1: p.val_bits as usize as *const c_void,
                a: attnum as u32,
                b: 2,
                c: u32::from(p.vlen),
                b0: false,
                ..Default::default()
            }
        };
        d2_op(3, &mut io)?;
        unsafe { *o = io.u0 as usize };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sl_patch_datum_try(
    st: *const c_void,
    att: *mut c_void,
    k: c_int,
    sc: u8,
    p_raw: *const c_void,
    cx: *mut c_void,
    o: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p =
            unsafe { &*p_raw.cast::<crate::f2_storage::store::types_scan::CSiftColDeltaPatch>() };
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
                p3: cx,
                cp0: st,
                cp1: p.val_bits as usize as *const c_void,
                b: 2,
                c: u32::from(p.vlen),
                b0: false,
                ..Default::default()
            }
        };
        d2_op(3, &mut io)?;
        unsafe { *o = io.u0 as usize };
        Ok(())
    })
}

fn fill_atts(
    slot: *mut c_void,
    ss: &mut SlotStateRs,
    from: c_int,
    to: c_int,
) -> Result<(), SiftError> {
    if from > to {
        return Ok(());
    }
    let si = slot_info(slot)?;
    let natts = (si.a as usize).max(1);
    if ss.frames.len() < natts {
        ss.frames.resize(natts, ptr::null_mut());
    }
    let pin = if !ss.pin.is_null() {
        ss.pin
    } else {
        unsafe { (*ss.gb).pin }
    };
    let old = unsafe { sift_r3_mcxt_switch(ss.rowcx) };
    let mut dec = false;
    let res = (|| -> Result<(), SiftError> {
        let frames_ptr = ss.frames.as_mut_ptr();
        let mut src = CellSource {
            gb: &mut ss.gb,
            held: true,
            pin,
            granule_id: ss.granule_id,
            row: ss.row,
            rp: ss.rp,
            frames: frames_ptr,
            frames_cx: si.p3,
        };
        let vals = si.p4.cast::<usize>();
        let nulls = si.cp0.cast_mut().cast::<bool>();
        for a in from..=to {
            let au = (a - 1) as usize;
            if ss.has_want && (ss.want_mask[au / 64] & (1u64 << (au % 64))) == 0 {
                unsafe {
                    *nulls.add(au) = true;
                    *vals.add(au) = 0;
                }
                continue;
            }
            if (ss.decoded_ahead[au / 64] & (1u64 << (au % 64))) == 0 {
                dec |= fill_att(ss.rel, ss.store.cast(), &mut src, ss.gm, slot, a, ss.rowcx)?;
            }
        }
        Ok(())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    if dec && !ss.gb.is_null() && unsafe { *ss.gb.cast::<u8>().add(376).cast::<bool>() } {
        let _ = unsafe { sift_cache_commit() };
    }
    Ok(())
}

/* ---- TupleTableSlotOps callbacks ---- */
