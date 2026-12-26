//! Rust orchestration for Format 1 tombstone fold & mark-walk host primitives
//! (`sift_r3_marks_*`, `sift_r3_fold_*`, `sift_r3_dv_fold_marks`) and `sift_col_dv_settle_*`
//! C-ABI exports moved out of `f1_pg_maint_fold.c`.

use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::LogMark;

use crate::f1_tbl_dml_ffi::f1_tomb_dv::{sift_dv_decode, sift_dv_head_rows};
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_seek, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_maint_lock,
    sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_mem_budget, sift_cpg_palloc, sift_cpg_rel_indrelid, sift_cpg_rel_nblocks,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_xid_state, sift_host_pg_buffile_write,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_IMMUTABLE, SiftMemTrackerC};
use crate::r3_f1_bm_ffi::leaf_b1::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_bm_ffi::maint::b2_mnt::{
    DvSettleC, dv_settle_begin_rs, dv_settle_end_rs, sift_cpg_mnt_dv_or_bits_cb,
    sift_cpg_mnt_dv_rows_cb,
};
use crate::r3_f1_bm_ffi::maint::dv_net_orch::{
    sift_rs_dv_settle_rec_keys, sift_rs_dv_settle_rec_live,
};
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_clear_keys;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_open,
};
use crate::r3_f1_bm_ffi::track::SiftTombC;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_bulkdelete;

use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::r3_f1_bm_ffi::track::{SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
const SIFT_TOMB_DVEC: u16 = 6;
const B2_SEG_TOMB: u8 = 4;

#[repr(C)]
struct R3Marks {
    ordered: bool,
    walk: [u64; 32],
    each: [u64; 32],
    a: *const SiftTombC,
    n: u32,
    i: u32,
}

#[repr(C)]
struct R3Fold {
    marks: R3Marks,
    cxt: *mut HostMemCtx,
    index: *mut c_void,
    heap: *mut c_void,
    log: *mut c_void,
    keys: *mut u64,
    n: u32,
    spill: *mut c_void,
    nblocks: u32,
    buf: i64,
    stats: [u64; 8], // IndexBulkDeleteResult
    removed: u64,
    mt: SiftMemTrackerC,
}

#[inline]
pub(crate) fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

pub(crate) unsafe fn fold_dead_cb_rs(tid: *const CItemPointerData, arg: *mut c_void) -> bool {
    let f = unsafe { &*arg.cast::<R3Fold>() };
    let t = unsafe { *tid };
    let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
    let k = (u64::from(blk) << 16) | u64::from(t.ip_posid);
    let slice = unsafe { crate::guard::opt_slice(f.keys, f.n as usize) };
    slice.binary_search(&k).is_ok()
}

pub(crate) unsafe fn sift_r3_fold_committed(
    xid: u32,
    out: *mut bool,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_cpg_xid_state(xid) == SIFT_XID_COMMITTED };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_marks_next(
    marks: *mut c_void,
    out: *mut LogMark,
    max: u32,
    out_n: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let m = unsafe { &mut *marks.cast::<R3Marks>() };
    let mut n = 0u32;
    while n < max {
        let t: *const SiftTombC = if m.ordered {
            let mut c = CpgCall::default();
            c.p[0] = (&raw mut m.walk).cast();
            let st = unsafe { b2_op(14, &mut c, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let p = c.u[0] as usize as *const SiftTombC;
            if p.is_null() {
                break;
            }
            p
        } else {
            if m.i == m.n {
                m.i = 0;
                let mut c = CpgCall::default();
                c.p[0] = (&raw mut m.each).cast();
                let st = unsafe { b2_op(18, &mut c, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                m.a = c.u[0] as usize as *const SiftTombC;
                m.n = c.u[1] as u32;
                if m.a.is_null() {
                    m.n = 0;
                    break;
                }
            }
            let p = unsafe { m.a.add(m.i as usize) };
            m.i += 1;
            p
        };
        let tr = unsafe { &*t };
        let rows = if !m.ordered && tr.kind == SIFT_TOMB_DVEC {
            unsafe { sift_dv_head_rows(t.cast()) }
        } else {
            0
        };
        unsafe {
            *out.add(n as usize) = LogMark {
                key: tr.key,
                xid: tr.xid,
                rows,
                kind: tr.kind,
            };
        }
        n += 1;
    }
    unsafe { *out_n = n };
    SiftStatus::Ok
}

unsafe fn marks_each_new(log: *mut c_void, eb: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    let m = Box::into_raw(Box::new(R3Marks {
        ordered: false,
        walk: [0; 32],
        each: [0; 32],
        a: ptr::null(),
        n: 0,
        i: 0,
    }));
    let mut c = CpgCall::default();
    c.p[0] = unsafe { (&raw mut (*m).each).cast() };
    c.p[1] = log;
    let st = unsafe { b2_op(17, &mut c, eb) };
    if st != SiftStatus::Ok {
        unsafe { drop(Box::from_raw(m)) };
        return Err(st);
    }
    Ok(m.cast())
}

pub(crate) unsafe fn sift_r3_dv_fold_marks(
    log_p: *mut c_void,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ch = crate::r3_f1_bm_ffi::track::SiftTombChanC::default();
    let mut q = CpgCall::default();
    q.i[0] = 0;
    q.p[0] = log_p;
    q.p[1] = (&raw mut ch).cast();
    let dvecs = unsafe { b2_q(23, &mut q) };
    let in_rec = unsafe { b2_q(1, &mut q) != 0 };
    if dvecs == 0 || in_rec {
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    match unsafe { marks_each_new(log_p, eb) } {
        Ok(p) => {
            unsafe { *out = p };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_marks_end(marks: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let m = unsafe { Box::from_raw(marks.cast::<R3Marks>()) };
    let mut c = CpgCall::default();
    c.p[0] = (&raw const m.each).cast_mut().cast();
    unsafe { b2_op(19, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_fold_begin(
    index: *mut c_void,
    out: *mut *mut c_void,
    hz: *mut u32,
    cap: *mut u32,
    space: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut q = CpgCall::default();
    if unsafe { b2_q(1, &mut q) != 0 } {
        return SiftStatus::Ok;
    }
    if unsafe { sift_cpg_maint_lock(index, false, eb) != SiftStatus::Ok } {
        return SiftStatus::Ok;
    }
    let mut lc = CpgCall::default();
    lc.p[0] = index;
    lc.b[0] = false;
    let st = unsafe { b2_op(10, &mut lc, eb) };
    if st != SiftStatus::Ok {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { sift_cpg_maint_unlock(index, &mut eb2) };
        return st;
    }
    let log = lc.u[0] as usize as *mut c_void;
    if log.is_null() {
        return unsafe { sift_cpg_maint_unlock(index, eb) };
    }
    let cur = unsafe { sift_cpg_mcxt_current() };
    let mut cxt = ptr::null_mut();
    let st = unsafe { sift_cpg_mcxt_create(cur, c"sift fold keys".as_ptr(), false, &mut cxt, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut sc = CpgCall::default();
    sc.p[0] = index;
    sc.p[1] = log;
    let st = unsafe { b2_op(12, &mut sc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut hzc = CpgCall::default();
    let st = unsafe { b2_op(30, &mut hzc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let budget = unsafe { sift_cpg_mem_budget(2, 1, 1) };
    let c_val = ((budget as u64 / 2 / 8).min(i32::MAX as u64)) as u32;
    let sp_val = c_val.min(1024);
    let keys_raw = unsafe {
        crate::flip5_agg_exec::sift_host_alloc_huge(cxt, (sp_val as usize) * 8, 8, false, eb)
    };
    if keys_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
    let mut heap = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut nblocks = 0u32;
    let st = unsafe { sift_cpg_rel_nblocks(heap, &mut nblocks, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let f = Box::into_raw(Box::new(R3Fold {
        marks: R3Marks {
            ordered: true,
            walk: [0; 32],
            each: [0; 32],
            a: ptr::null(),
            n: 0,
            i: 0,
        },
        cxt,
        index,
        heap,
        log,
        keys: keys_raw.cast(),
        n: 0,
        spill: ptr::null_mut(),
        nblocks,
        buf: 0,
        stats: [0; 8],
        removed: 0,
        mt: SiftMemTrackerC::default(),
    }));
    let st = unsafe {
        sift_r3_mem_init_sub(&raw mut (*f).mt, c"col_fold_keys".as_ptr(), cxt, budget, eb)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut wc = CpgCall::default();
    wc.p[0] = unsafe { (&raw mut (*f).marks.walk).cast() };
    wc.p[1] = log;
    let st = unsafe { b2_op(13, &mut wc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *hz = hzc.u[0] as u32;
        *cap = c_val;
        *space = sp_val;
        *out = f.cast();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_fold_keys(
    st_p: *mut c_void,
    space: u32,
    out: *mut *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    if space > 0 {
        let p = unsafe {
            crate::flip5_agg_exec::sift_host_realloc_huge(f.keys.cast(), (space as usize) * 8, eb)
        };
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        f.keys = p.cast();
    }
    unsafe { *out = f.keys };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_fold_item_dead(
    st_p: *mut c_void,
    key: u64,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u16;
    if blk >= f.nblocks {
        unsafe { *out = true };
        return SiftStatus::Ok;
    }
    let mut c = CpgCall::default();
    c.p[0] = f.heap;
    c.i[1] = f.buf;
    c.u[0] = u64::from(blk);
    c.u[1] = u64::from(off);
    let st = unsafe { b2_op(110, &mut c, eb) };
    f.buf = c.i[1];
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_fold_spill(
    st_p: *mut c_void,
    n: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    if f.spill.is_null() {
        let old = unsafe { sift_cpg_mcxt_switch(f.cxt) };
        let st = unsafe { sift_cpg_buffile_create(false, &mut f.spill, eb) };
        unsafe { sift_cpg_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    unsafe { sift_host_pg_buffile_write(f.spill, f.keys.cast(), (n as usize) * 8, eb) }
}

pub(crate) unsafe fn sift_r3_fold_unspill(
    st_p: *mut c_void,
    n: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    if n == 0 {
        let mut rc = 0 as c_int;
        return unsafe { sift_cpg_buffile_seek(f.spill, 0, 0, 0, &mut rc, eb) };
    }
    unsafe { sift_cpg_buffile_read_exact(f.spill, f.keys.cast(), (n as usize) * 8, eb) }
}

pub(crate) unsafe fn sift_r3_fold_walked(
    st_p: *mut c_void,
    newest: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    let mut wc = CpgCall::default();
    wc.p[0] = (&raw mut f.marks.walk).cast();
    let st = unsafe { b2_op(16, &mut wc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if f.buf != 0 {
        let mut rc = CpgCall::default();
        rc.i[1] = f.buf;
        let _ = unsafe { b2_op(111, &mut rc, eb) };
        f.buf = 0;
    }
    unsafe { sift_cpg_table_close(f.heap, ACCESS_SHARE_LOCK) };
    if newest != 0 {
        let mut cc = CpgCall::default();
        cc.p[0] = f.index;
        cc.u[0] = u64::from(newest);
        return unsafe { b2_op(29, &mut cc, eb) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_fold_clear(
    st_p: *mut c_void,
    n: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = unsafe { &mut *st_p.cast::<R3Fold>() };
    f.n = n;
    let st = unsafe { sift_r3_mem_assert_within(&mut f.mt, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    let st = unsafe {
        sift_cpg_dir_read(
            f.index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ord = vec![0 as c_int; nsegs.max(1) as usize];
    let nn = unsafe {
        crate::am_table_ffi::f1_live::sift_rs_dir_clear_order(segs.cast(), nsegs, ord.as_mut_ptr())
    };
    let mut cxc = CpgCall::default();
    let st = unsafe { b2_op(108, &mut cxc, eb) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_dir_free(snap) };
        return st;
    }
    let scx = cxc.u[0] as usize as *mut HostMemCtx;
    let mut out_st = SiftStatus::Ok;
    for k in 0..(nn.max(0) as usize) {
        let e = unsafe { segs.add(ord[k] as usize) };
        if unsafe { (*e).kind } == SIFT_SEG_IMMUTABLE {
            let mut seg = ptr::null_mut();
            let st = unsafe { sift_rs_cseg_open(f.index, e, scx, &mut seg, eb) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            let mut rem = 0i64;
            let st = unsafe { sift_rs_cseg_clear_keys(seg, f.keys, f.n, &mut rem, eb) };
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { sift_rs_cseg_close(seg, &mut eb2) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            f.removed += rem as u64;
            let _ = unsafe { sift_host_pg_mcxt_reset(scx, &mut eb2) };
        } else {
            let mut tc = CpgCall::default();
            tc.i[1] = 11;
            let _ = unsafe { b2_op(116, &mut tc, eb) };
            if tc.u[0] == 0 {
                let mut rem = 0i64;
                let st = unsafe {
                    sift_rs_cwbuf_bulkdelete(
                        f.index,
                        e.cast(),
                        crate::r3_f1_bm_ffi::leaf_b2::sift_rs_b2_fold_dead_cb,
                        (f as *mut R3Fold).cast(),
                        f.stats.as_mut_ptr().cast(),
                        &mut rem,
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                f.removed += rem.max(0) as u64;
            }
        }
        let mut ptc = CpgCall::default();
        ptc.i[1] = 6;
        let _ = unsafe { b2_op(116, &mut ptc, eb) };
    }
    if out_st == SiftStatus::Ok {
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { segs.add(i) };
            if unsafe { (*e).kind } == B2_SEG_TOMB {
                let mut tc = CpgCall::default();
                tc.p[0] = f.index;
                tc.p[1] = e.cast();
                tc.p[2] = (f as *mut R3Fold).cast();
                tc.p[3] = f.stats.as_mut_ptr().cast();
                let st = unsafe { b2_op(24, &mut tc, eb) };
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
        }
    }
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(scx, &mut eb2) };
    unsafe { sift_cpg_dir_free(snap) };
    out_st
}

pub(crate) unsafe fn sift_r3_fold_end(
    st_p: *mut c_void,
    dropped: bool,
    out_rem: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut f = unsafe { Box::from_raw(st_p.cast::<R3Fold>()) };
    let index = f.index;
    let mut ch = crate::r3_f1_bm_ffi::track::SiftTombChanC::default();
    let mut q = CpgCall::default();
    q.i[0] = 0;
    q.p[0] = f.log;
    q.p[1] = (&raw mut ch).cast();
    let dvecs = unsafe { b2_q(23, &mut q) };
    if !dropped && dvecs > 0 {
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
            ptr::null_mut(),
            ptr::null_mut(),
            0 as c_int,
            0u64,
            ptr::null_mut(),
        );
        if unsafe {
            sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
            ) == SiftStatus::Ok
        } {
            for i in 0..(nsegs.max(0) as usize) {
                let e = unsafe { segs.add(i) };
                if unsafe { (*e).kind } == B2_SEG_TOMB {
                    let mut tc = CpgCall::default();
                    tc.p[0] = index;
                    tc.p[1] = e.cast();
                    tc.p[3] = f.stats.as_mut_ptr().cast();
                    let _ = unsafe { b2_op(24, &mut tc, eb) };
                }
            }
            unsafe { sift_cpg_dir_free(snap) };
        }
    }
    let tuples_removed = f64::from_bits(f.stats[2]) as u64;
    let total = f.removed + tuples_removed;
    unsafe { *out_rem = total };
    if total > 0 {
        let mut uc = CpgCall::default();
        uc.p[0] = index;
        let _ = unsafe { b2_op(6, &mut uc, eb) };
    }
    if !f.spill.is_null() {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { sift_cpg_buffile_close(f.spill, &mut eb2) };
    }
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(f.cxt, &mut eb2) };
    unsafe { sift_cpg_maint_unlock(index, eb) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_fold_due_probe(
    index: *mut c_void,
    log_out: *mut *mut c_void,
    state: *mut c_int,
    foldable: *mut u64,
    foldable_dv: *mut u64,
    rows: *mut u64,
    paid: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut lc = CpgCall::default();
    lc.p[0] = index;
    lc.b[0] = false;
    let st = unsafe { b2_op(10, &mut lc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let log = lc.u[0] as usize as *mut c_void;
    unsafe {
        *log_out = log;
        *rows = 0;
        *paid = 0;
        *foldable = 0;
        *foldable_dv = 0;
    }
    if log.is_null() {
        unsafe { *state = 0 };
        return SiftStatus::Ok;
    }
    let mut ch = crate::r3_f1_bm_ffi::track::SiftTombChanC::default();
    let mut q = CpgCall::default();
    q.i[0] = 0;
    q.p[0] = log;
    q.p[1] = (&raw mut ch).cast();
    unsafe { b2_q(23, &mut q) };
    if q.b[0] {
        unsafe { *state = 1 };
        return SiftStatus::Ok;
    }
    unsafe { *state = 2 };
    let mut snap = ptr::null_mut();
    let st = unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    let mut rsum = 0u64;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE {
            rsum += e.ndocs;
        }
    }
    let mut pc = CpgCall::default();
    pc.p[0] = index;
    pc.p[1] = snap;
    pc.u[0] = q.u[1];
    let st = unsafe { b2_op(23, &mut pc, eb) };
    unsafe { sift_cpg_dir_free(snap) };
    if st == SiftStatus::Ok {
        unsafe {
            *rows = rsum;
            *paid = pc.u[0];
            *foldable = q.u[2];
            *foldable_dv = q.u[3];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_fold_due_marks(
    log_p: *mut c_void,
    out: *mut *mut c_void,
    hz: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hzc = CpgCall::default();
    let st = unsafe { b2_op(30, &mut hzc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    match unsafe { marks_each_new(log_p, eb) } {
        Ok(p) => {
            unsafe {
                *hz = hzc.u[0] as u32;
                *out = p;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_fold_due_set(
    log_p: *mut c_void,
    foldable: u64,
    foldable_dv: u64,
    due: bool,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut q = CpgCall::default();
    q.i[0] = 1;
    q.p[0] = log_p;
    q.u[0] = foldable;
    q.u[1] = foldable_dv;
    q.b[0] = due;
    unsafe { b2_q(23, &mut q) };
    SiftStatus::Ok
}

// ---- `sift_col_dv_settle_*` & `sift_col_net_write` C-ABI exports ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dv_settle_begin(index: *mut c_void) -> *mut DvSettleC {
    let mut out = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| dv_settle_begin_rs(index, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dv_settle_end(st: *mut DvSettleC) {
    let idx = unsafe { (*st).index };
    unsafe { pg_rs_call(idx, |eb| dv_settle_end_rs(st, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dv_settled(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
) -> bool {
    let (idx, rs, rec) = unsafe { ((*st).index, (*st).rs, (*st).rec) };
    unsafe { sift_dv_decode(slots.cast(), n, rec.cast()) };
    let r = unsafe { &*rec.cast::<crate::f1_tbl_dml_ffi::f1_tomb_dv::CSiftDvRec>() };
    let (gen_v, rxid, part, rlo, span) =
        (r.generation, r.xid, r.desc.part, r.desc.row_lo, r.desc.span);
    if rxid >= 3 && unsafe { sift_cpg_xid_state(rxid) } == SIFT_XID_ABORTED {
        return true;
    }
    let mut live = false;
    unsafe {
        pg_rs_call(idx, |eb| {
            sift_rs_dv_settle_rec_live(
                rs,
                gen_v,
                part,
                rlo,
                span,
                sift_cpg_mnt_dv_or_bits_cb,
                rec.cast(),
                ptr::null_mut(),
                &mut live,
                eb,
            )
        });
    }
    !live
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dv_record_keys(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
    keys: *mut *mut u64,
) -> u32 {
    let (idx, rs, rec) = unsafe { ((*st).index, (*st).rs, (*st).rec) };
    unsafe { sift_dv_decode(slots.cast(), n, rec.cast()) };
    let r = unsafe { &*rec.cast::<crate::f1_tbl_dml_ffi::f1_tomb_dv::CSiftDvRec>() };
    let (gen_v, part, rlo, span, cnt) = (
        r.generation,
        r.desc.part,
        r.desc.row_lo,
        r.desc.span,
        r.desc.count,
    );
    let mut nk = 0u32;
    unsafe {
        pg_rs_call(idx, |eb| {
            let mut raw = ptr::null_mut();
            let s = sift_cpg_palloc(
                ptr::null_mut(),
                (cnt.max(1) as usize) * 8,
                false,
                &mut raw,
                eb,
            );
            if s != SiftStatus::Ok {
                return s;
            }
            *keys = raw.cast();
            sift_rs_dv_settle_rec_keys(
                rs,
                gen_v,
                part,
                rlo,
                span,
                cnt,
                false,
                sift_cpg_mnt_dv_rows_cb,
                rec.cast(),
                raw.cast(),
                &mut nk,
                eb,
            )
        });
    }
    nk
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_net_write(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::maint::b2_mnt::col_net_write_rs(
                wt, seg, entry, net, nextents, &mut out, eb,
            )
        });
    }
    out
}
