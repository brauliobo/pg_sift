//! Rust orchestration for Format 1 write-buffer PG hooks (`r3_b_*`, replacing `f1_pg_wbuf.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_mcxt_create, sift_cpg_now_ts,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
};
use crate::r3_f1_bm_ffi::leaf_b1::{b1_op, sift_r3_dir_segs_raw_ptr};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_ct_ffi::core_f1_lane_write::sift_lane_read_header;
use crate::r3_f1_ct_ffi::core_lane::{
    sift_lane_npages, sift_rs_f1_lane_blocks, sift_rs_f1_lane_refresh, sift_rs_f1_lane_verify,
};
use crate::r3_f1_ct_ffi::core_tomb_journal::{
    sift_rs_f1_lane_bulkdelete, sift_rs_f1_lane_iter_init, sift_rs_f1_lane_iter_next,
};
use crate::r3_f1_ws_ffi::leaf_b3::{b3_op, b3_q, b3_spin};
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;
use crate::r3_f1_ws_ffi::wbuf::arena::{
    ARENA_PAGE, ARENA_SEG_PAGES, ARENA_SLOTS, ArenaC, sift_rs_wbuf_arena_full,
    sift_rs_wbuf_arena_put,
};
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{
    sift_rs_cwbuf_invalidate_plans, sift_rs_wbuf_encode_row,
};
use crate::r3_f1_ws_ffi::wbuf::lookup::{
    sift_rs_wbuf_collect_rows, sift_rs_wbuf_flag_row, sift_rs_wbuf_verify_page,
};
use crate::r3_f1_ws_ffi::wbuf::{
    ARENA_GONE, RefRowC, SIFT_COL_FORMAT_REFBUF, SIFT_COLR_CONT, SiftCWbufHintC, SiftCWbufReaderC,
    SiftLaneIterC, WbufKeyC, wbuf_hs, wbuf_room,
};

pub(super) use crate::abi::consts::ACCESS_SHARE_LOCK;
pub(super) use crate::r3_f1_ws_ffi::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
pub(super) use sift_abi::pg::BLCKSZ;
pub(super) const SIFT_COL_REC_HEAD_BYTES: usize = 12;
pub(super) const WBUF_SEG_ROOTS_NOW: u16 = 0x0004;

#[repr(C)]
pub(super) struct OvfArgC {
    pub(super) seg_gen: u64,
    pub(super) mask: u32,
    pub(super) jmask: u32,
}

#[repr(C)]
pub(super) struct PieceArgC {
    pub(super) tid: *const CItemPointerData,
    pub(super) flags: u16,
    pub(super) _pad: [u8; 6],
    pub(super) payload: *const u8,
    pub(super) len: usize,
    pub(super) key: *const WbufKeyC,
    pub(super) spans: bool,
    pub(super) _pad2: [u8; 7],
}

#[repr(C)]
pub(super) struct PageWalkC {
    pub(super) index: *mut c_void,
    pub(super) hs: usize,
    pub(super) schema: *const SiftColSchema,
}

#[repr(C)]
pub(super) struct B3RefFetchEnvC {
    pub(super) raw: [usize; 12],
}

pub(super) use crate::pg::externs::{
    ConditionVariableBroadcast, ConditionVariableCancelSleep, ConditionVariablePrepareToSleep,
    GetCurrentStatementStartTimestamp, MemoryContextMemAllocated, MemoryContextSetParent,
};
pub(super) use crate::r3_csys_ffi::dsmreg_entry::sift_dsm_unmap;

unsafe extern "C" {
    pub(super) fn HistoricSnapshotActive() -> bool;
    pub(super) fn TimestampDifferenceExceeds(start: i64, stop: i64, msec: i32) -> bool;
    pub(super) fn sift_col_maint_make_room(index: *mut c_void) -> bool;
}

pub(crate) unsafe fn wbuf_or_ovf_cb_rs(dir: *mut c_void, arg: *mut c_void) {
    let a = unsafe { &*arg.cast::<OvfArgC>() };
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &mut *segs.add(i) };
        if e.seg_gen == a.seg_gen {
            e.reserved |= a.mask;
            e.sum_dl |= u64::from(a.jmask);
        }
    }
}

pub(crate) unsafe fn wbuf_set_ref_cb_rs(dir: *mut c_void, arg: *mut c_void) {
    let target = unsafe { *arg.cast::<u64>() };
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &mut *segs.add(i) };
        if e.seg_gen == target && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
            e.format = SIFT_COL_FORMAT_REFBUF as u8;
        }
    }
}

pub(crate) unsafe fn wbuf_arena_init_cb_rs(ptr_in: *mut c_void, slots_max: c_int) {
    unsafe {
        ptr::write_bytes(ptr_in.cast::<u8>(), 0, size_of::<ArenaC>());
        let a = &mut *ptr_in.cast::<ArenaC>();
        a.slots_max = slots_max;
        a.freehead = -1;
        for s in &mut a.slot {
            s.rebuilder = -1;
        }
    }
}

#[inline]
pub(crate) unsafe fn r3_b_write_buffer_limit_kb(index: *mut c_void) -> u64 {
    let mut q = CpgCall::default();
    q.i[0] = 8;
    q.p[0] = index;
    unsafe { b3_q(18, &mut q) }
}

#[inline]
pub(crate) unsafe fn r3_b_wbuf_key_leaf_pg(index: *mut c_void) -> c_int {
    let mut q = CpgCall::default();
    q.i[0] = 9;
    q.p[0] = index;
    unsafe { b3_q(18, &mut q) as i64 as c_int }
}

#[inline]
pub(crate) unsafe fn r3_b_rel_locator(index: *const c_void, loc: *mut CRelFileLocator) {
    let mut q = CpgCall::default();
    q.i[0] = 10;
    q.p[0] = index.cast_mut();
    q.p[1] = loc.cast();
    unsafe { b3_q(18, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_b_rel_tablespace(index: *const c_void) -> u32 {
    let mut q = CpgCall::default();
    q.i[0] = 11;
    q.p[0] = index.cast_mut();
    unsafe { b3_q(18, &mut q) as u32 }
}

#[inline]
pub(crate) unsafe fn r3_b_rel_needs_wal(index: *const c_void) -> bool {
    let mut q = CpgCall::default();
    q.i[0] = 12;
    q.p[0] = index.cast_mut();
    unsafe { b3_q(18, &mut q) != 0 }
}

#[inline]
pub(crate) unsafe fn r3_b_rel_uses_local_bufs(index: *const c_void) -> bool {
    let mut q = CpgCall::default();
    q.i[0] = 13;
    q.p[0] = index.cast_mut();
    unsafe { b3_q(18, &mut q) != 0 }
}

pub(crate) unsafe fn r3_b_rel_schema_and_hint(
    index: *mut c_void,
    schema_out: *mut *const SiftColSchema,
    hint_out: *mut SiftCWbufHintC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[2] = hint_out.cast();
    let st = unsafe { b3_op(120, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *schema_out = c.p[1].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_b_rel_set_hint(index: *mut c_void, hint: *const SiftCWbufHintC) {
    let mut q = CpgCall::default();
    q.i[0] = 14;
    q.p[0] = index;
    q.p[1] = hint.cast_mut().cast();
    unsafe { b3_q(18, &mut q) };
}

pub(crate) unsafe fn r3_b_invalidate_plans_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(heapoid);
    unsafe { b3_op(121, &mut c, err) }
}

pub(crate) unsafe fn r3_b_flag_overflow_try(
    index: *mut c_void,
    seg_gen: u64,
    mask: u32,
    jmask: u32,
    ovf_known: *mut u32,
    jnull_known: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    let st = unsafe {
        sift_cpg_dir_read(
            index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut res = SiftStatus::Ok;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        if e.seg_gen == seg_gen {
            if (mask & !e.reserved) != 0 || (jmask & !(e.sum_dl as u32)) != 0 {
                let mut arg = OvfArgC {
                    seg_gen,
                    mask,
                    jmask,
                };
                let mut c = CpgCall::default();
                c.i[0] = 0;
                c.p[0] = index;
                c.p[1] = (&raw mut arg).cast();
                res = unsafe { b3_op(122, &mut c, err) };
                if res != SiftStatus::Ok {
                    break;
                }
                let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
                res = unsafe { sift_rs_cwbuf_invalidate_plans(heapoid, err) };
                if res != SiftStatus::Ok {
                    break;
                }
                #[cfg(feature = "testing")]
                {
                    let mut tc = CpgCall::default();
                    tc.p[0] = index;
                    tc.i[1] = 2;
                    let _ = unsafe { b2_op(116, &mut tc, err) };
                }
            }
            unsafe {
                *ovf_known = e.reserved | mask;
                *jnull_known = (e.sum_dl as u32) | jmask;
            }
        }
    }
    unsafe { sift_cpg_dir_free(snap) };
    res
}

pub(crate) unsafe fn r3_b_flag_ref_try(
    index: *mut c_void,
    seg_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    let st = unsafe {
        sift_cpg_dir_read(
            index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut res = SiftStatus::Ok;
    let mut g = seg_gen;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        if e.seg_gen == seg_gen && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
            let mut c = CpgCall::default();
            c.i[0] = 1;
            c.p[0] = index;
            c.p[1] = (&raw mut g).cast();
            res = unsafe { b3_op(122, &mut c, err) };
            if res != SiftStatus::Ok {
                break;
            }
        }
    }
    unsafe { sift_cpg_dir_free(snap) };
    res
}

pub(crate) unsafe fn r3_b_lane_refresh_try(
    index: *mut c_void,
    schema_hash: u32,
    hs: usize,
    format: u16,
    h: *mut SiftCWbufHintC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hr = unsafe { &mut *h };
    unsafe {
        sift_rs_f1_lane_refresh(
            index,
            schema_hash,
            c"column definitions".as_ptr(),
            hs,
            format,
            if crate::r3_f1_ws_ffi::b3_scan::r3_c_test_no_roots() {
                0
            } else {
                WBUF_SEG_ROOTS_NOW
            },
            (sift_col_maint_make_room as *const c_void),
            &mut hr.seg_gen,
            &mut hr.hdr,
            &mut hr.format,
            hr.tail.as_mut_ptr(),
            err,
        )
    }
}

pub(crate) unsafe fn r3_b_lane_lock_tail_try(
    index: *mut c_void,
    seg_gen: u64,
    tails: *const u32,
    lane_out: *mut c_int,
    buf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = index;
    c.u[0] = seg_gen;
    c.p[1] = tails.cast_mut().cast();
    let st = unsafe { b3_op(123, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *lane_out = c.i[1] as c_int;
            *buf_out = c.u[0] as i64 as c_int;
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_b_write_row_try(
    index: *mut c_void,
    h: *const SiftCWbufHintC,
    lane: c_int,
    mut cur_buf: c_int,
    tid: *const CItemPointerData,
    flags: u16,
    payload: *const u8,
    len: usize,
    key: *const WbufKeyC,
    limit: u32,
    tail_out: *mut u32,
    crossed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hr = unsafe { &*h };
    let hs = wbuf_hs(hr.format);
    let mut crossed = false;
    let mut first = true;
    let mut done = 0usize;
    let recsize = (SIFT_COL_REC_HEAD_BYTES + len + 3) & !3;
    loop {
        let rem = len - done;
        let room = unsafe { r3_b_pend_page_room(cur_buf) };
        let avail = room & !3;
        let n = if avail > SIFT_COL_REC_HEAD_BYTES {
            rem.min(avail - SIFT_COL_REC_HEAD_BYTES)
        } else {
            0
        };
        if n == rem {
            let mut pa = PieceArgC {
                tid,
                flags: if first { flags } else { SIFT_COLR_CONT },
                _pad: [0; 6],
                payload: unsafe { payload.add(done) },
                len: n,
                key: if first { key } else { ptr::null() },
                spans: false,
                _pad2: [0; 7],
            };
            let mut c = CpgCall::default();
            c.i[0] = 2;
            c.i[1] = i64::from(cur_buf);
            c.u[0] = hs as u64;
            c.p[0] = index;
            c.p[1] = (&raw mut pa).cast();
            c.b[0] = false;
            let st = unsafe { b3_op(123, &mut c, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                *tail_out = c.u[1] as u32;
                *crossed_out = crossed;
            }
            return SiftStatus::Ok;
        }
        let place = n > 0 && !(first && recsize <= wbuf_room(hs));
        let mut pa = PieceArgC {
            tid,
            flags: if first { flags } else { SIFT_COLR_CONT },
            _pad: [0; 6],
            payload: unsafe { payload.add(done) },
            len: n,
            key: if first { key } else { ptr::null() },
            spans: done + n < len,
            _pad2: [0; 7],
        };
        let mut c = CpgCall::default();
        c.i[0] = 3;
        c.i[1] = i64::from(lane);
        c.i[2] = i64::from(cur_buf);
        c.p[0] = index;
        c.p[1] = (&raw mut pa).cast();
        c.u[0] = hr.seg_gen;
        c.u[1] = u64::from(hr.hdr);
        c.u[2] = hs as u64;
        c.u[3] = u64::from(limit);
        c.b[0] = place;
        let st = unsafe { b3_op(123, &mut c, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        cur_buf = c.u[0] as i64 as c_int;
        crossed |= c.b[1];
        if place {
            first = false;
            done += n;
        }
    }
}

#[inline]
pub(crate) unsafe fn r3_b_pend_page_room(buf: c_int) -> usize {
    let mut q = CpgCall::default();
    q.i[0] = 15;
    q.i[1] = i64::from(buf);
    unsafe { b3_q(18, &mut q) as usize }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_b_pend_write_batch_try(
    index: *mut c_void,
    buf: c_int,
    hs: usize,
    tids: *const CItemPointerData,
    flags: *const u16,
    payloads: *const *const u8,
    lens: *const usize,
    keys: *const WbufKeyC,
    has_keys: bool,
    n: c_int,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.i[1] = i64::from(buf);
    c.i[2] = i64::from(n);
    c.u[0] = hs as u64;
    c.p[0] = index;
    c.p[1] = tids.cast_mut().cast();
    c.p[2] = flags.cast_mut().cast();
    c.p[3] = payloads.cast_mut().cast();
    c.p[4] = lens.cast_mut().cast();
    c.p[5] = keys.cast_mut().cast();
    c.b[0] = true;
    c.b[1] = has_keys;
    let st = unsafe { b3_op(123, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *tail_out = c.u[1] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_b_lane_iter_init_try(
    it: *mut SiftLaneIterC,
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_lane_iter_init(it.cast(), index, entry.cast(), err) }
}

pub(crate) unsafe fn r3_b_lane_iter_next_try(
    it: *mut SiftLaneIterC,
    page: *mut u8,
    hs: usize,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_lane_iter_next(it.cast(), page, hs, has_out, err) }
}

#[inline]
pub(crate) unsafe fn r3_b_def_has_kinds(def: *const SiftColDef) -> bool {
    let d = unsafe { &*def };
    d.store != 5
        && !d.path.is_null()
        && unsafe { *d.path != 0 }
        && d.lane == 0
        && (d.flags & 0x0060) == 0
}

#[inline]
pub(crate) unsafe fn r3_b_col_tag_valid(v: *const SiftColValueC) -> bool {
    let vr = unsafe { &*v };
    vr.tag == 8
        || vr.tag == 0
        || if vr.overflow {
            vr.tag <= 6
        } else if vr.isnull {
            vr.tag == 7
        } else {
            vr.tag <= 3
        }
}

pub(crate) unsafe fn r3_b_ref_fetch_try(
    r: *mut SiftCWbufReaderC,
    ord: *const *mut RefRowC,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rr = unsafe { &mut *r };
    let index = rr.cur.index;
    let mut env = B3RefFetchEnvC { raw: [0; 12] };
    let mut oc = CpgCall::default();
    oc.i[0] = 0;
    oc.p[0] = index;
    oc.p[1] = (&raw mut env).cast();
    let st = unsafe { b3_op(124, &mut oc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let schema = oc.u[0] as usize as *const SiftColSchema;
    let mut res = SiftStatus::Ok;
    for i in 0..(n.max(0) as usize) {
        let x = unsafe { &mut **ord.add(i) };
        let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
        let mut fc = CpgCall::default();
        fc.i[0] = 1;
        fc.p[0] = (&raw mut env).cast();
        fc.p[1] = (&raw const x.tid).cast_mut().cast();
        fc.p[2] = (&raw mut row).cast();
        fc.u[0] = u64::from(x.xmin);
        res = unsafe { b3_op(124, &mut fc, err) };
        if res != SiftStatus::Ok {
            break;
        }
        let what = fc.u[0] as i64 as c_int;
        if what != 0 {
            x.gone = what == 1;
            if x.gone {
                let mut put_out = 0 as c_int;
                let _ = unsafe {
                    sift_rs_wbuf_arena_put(
                        index,
                        rr.entry.seg_gen,
                        &x.tid,
                        x.xmin,
                        ptr::null(),
                        ARENA_GONE,
                        usize::MAX,
                        &mut put_out,
                        err,
                    )
                };
            }
            continue;
        }
        x.off = rr.refpay.len as usize;
        let mut jnull = 0u32;
        let mut enc_out = 0u32;
        res = unsafe {
            sift_rs_wbuf_encode_row(&mut rr.refpay, schema, &row, &mut jnull, &mut enc_out, err)
        };
        if res != SiftStatus::Ok {
            break;
        }
        x.len = (rr.refpay.len as usize) - x.off;
        x.live = true;
        let mut put_out = 0 as c_int;
        res = unsafe {
            sift_rs_wbuf_arena_put(
                index,
                rr.entry.seg_gen,
                &x.tid,
                x.xmin,
                rr.refpay.data.add(x.off).cast(),
                x.len,
                usize::MAX,
                &mut put_out,
                err,
            )
        };
        if res != SiftStatus::Ok {
            break;
        }
        let mut rc = CpgCall::default();
        rc.i[0] = 2;
        rc.p[0] = (&raw mut env).cast();
        res = unsafe { b3_op(124, &mut rc, err) };
        if res != SiftStatus::Ok {
            break;
        }
    }
    let mut cc = CpgCall::default();
    cc.i[0] = 3;
    cc.p[0] = (&raw mut env).cast();
    let cst = unsafe { b3_op(124, &mut cc, err) };
    if res != SiftStatus::Ok { res } else { cst }
}

pub(crate) unsafe fn r3_b_ref_rebuild_gate_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 8;
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) use super::b3_wbuf_arena::*;
