use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftMemTrackerC};
use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_seek, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_maint_lock,
    sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_mem_budget, sift_cpg_palloc, sift_cpg_rel_indrelid, sift_cpg_rel_nblocks,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_xid_state, sift_host_buffile_write,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::dml::tomb_dv::{sift_dv_decode, sift_dv_head_rows};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::maint::dv_net_orch::{
    SiftRsDvSettleRecKeysArgs, SiftRsDvSettleRecLiveArgs, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live,
};
use crate::maint::maintenance_hooks::{
    DvSettleC, dv_settle_begin_rs, dv_settle_end_rs, sift_cpg_mnt_dv_or_bits_cb,
    sift_cpg_mnt_dv_rows_cb,
};
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::{sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_open};
use crate::seg::maint_exports::sift_rs_cseg_clear_keys;
use crate::table::col::gorder::StringInfoDataC;
use crate::track::SiftTombC;
use crate::track::{SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
use crate::wbuf::lookup::sift_rs_cwbuf_bulkdelete;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::LogMark;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{pg_result, pg_rs_call_out};
const SIFT_TOMB_DVEC: u16 = 6;
const B2_SEG_TOMB: u8 = 4;
#[repr(C)]
struct FoldMarks {
    ordered: bool,
    walk: [u64; 32],
    each: [u64; 32],
    a: *const SiftTombC,
    n: u32,
    i: u32,
}
#[repr(C)]
struct Fold {
    marks: FoldMarks,
    cxt: *mut HostMemCtx,
    index: *mut HostRel,
    heap: *mut HostRel,
    log: *mut sift_abi::HostF1Log,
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
pub(crate) unsafe fn fold_dead_cb_rs(tid: &CItemPointerData, arg: *mut c_void) -> bool {
    unsafe {
        let (f, t) = (&*arg.cast::<Fold>(), *tid);
        let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
        let k = (u64::from(blk) << 16) | u64::from(t.ip_posid);
        let slice = crate::guard::opt_slice(f.keys, f.n as usize);
        slice.binary_search(&k).is_ok()
    }
}
pub(crate) unsafe fn sift_r3_fold_committed(
    xid: u32,
    out: &mut bool,
    _eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_cpg_xid_state(xid) == SIFT_XID_COMMITTED as i32 };
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_marks_next(
    marks: *mut c_void,
    out: *mut LogMark,
    max: u32,
    out_n: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = &mut *marks.cast::<FoldMarks>();
        let mut n = 0u32;
        while n < max {
            let t: *const SiftTombC = if m.ordered {
                let c = crate::pg_value!(pg::raw::tomb_walk_next((&raw mut m.walk).cast(), eb));
                let p = c as usize as *const SiftTombC;
                if p.is_null() {
                    break;
                }
                p
            } else {
                if m.i == m.n {
                    m.i = 0;
                    let c = crate::pg_value!(pg::raw::tomb_each_next((&raw mut m.each).cast(), eb));
                    m.a = c.0 as usize as *const SiftTombC;
                    m.n = c.1 as u32;
                    if m.a.is_null() {
                        m.n = 0;
                        break;
                    }
                }
                let p = m.a.add(m.i as usize);
                m.i += 1;
                p
            };
            let tr = &*t;
            let rows = if !m.ordered && tr.kind == SIFT_TOMB_DVEC {
                sift_dv_head_rows(t.cast())
            } else {
                0
            };
            *out.add(n as usize) = LogMark {
                key: tr.key,
                xid: tr.xid,
                rows,
                kind: tr.kind,
            };
            n += 1;
        }
        *out_n = n;
        SiftStatus::Ok
    }
}
unsafe fn marks_each_new(
    log: *mut sift_abi::HostF1Log,
    eb: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let m = Box::into_raw(Box::new(FoldMarks {
            ordered: false,
            walk: [0; 32],
            each: [0; 32],
            a: ptr::null(),
            n: 0,
            i: 0,
        }));
        let st = pg::raw::tomb_each_begin((&raw mut (*m).each).cast(), log, eb).0;
        if st != SiftStatus::Ok {
            drop(Box::from_raw(m));
            return Err(st);
        }
        Ok(m.cast())
    }
}
pub(crate) unsafe fn sift_r3_dv_fold_marks(
    log_p: *mut sift_abi::HostF1Log,
    out: &mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log_p, (&raw mut ch).cast());
        let dvecs = q.0;
        let in_rec = pg::recovery_in_progress() != 0;
        if dvecs == 0 || in_rec {
            *out = ptr::null_mut();
            return SiftStatus::Ok;
        }
        match marks_each_new(log_p, eb) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn sift_r3_marks_end(marks: *mut c_void, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let m = Box::from_raw(marks.cast::<FoldMarks>());
        pg::raw::tomb_each_end((&raw const m.each).cast_mut().cast(), eb).0
    }
}
pub(crate) unsafe fn sift_r3_fold_begin(
    index: *mut HostRel,
    out: &mut *mut c_void,
    hz: &mut u32,
    cap: &mut u32,
    space: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        if pg::recovery_in_progress() != 0 {
            return SiftStatus::Ok;
        }
        let mut got = false;
        if sift_cpg_maint_lock(index, false, &mut got, eb) != SiftStatus::Ok || !got {
            return SiftStatus::Ok;
        }
        let (st, lc) = pg::raw::col_log_header(false, index.cast(), eb);
        if st != SiftStatus::Ok {
            let mut eb2 = SiftErrBuf::default();
            let _ = sift_cpg_maint_unlock(index, &mut eb2);
            return st;
        }
        let log = lc as usize as *mut sift_abi::HostF1Log;
        if log.is_null() {
            return sift_cpg_maint_unlock(index, eb);
        }
        let cur = sift_cpg_mcxt_current();
        let mut cxt = ptr::null_mut();
        crate::try_status!(sift_cpg_mcxt_create(
            cur,
            c"sift fold keys".as_ptr(),
            false,
            &mut cxt,
            eb
        ));
        crate::pg_value!(pg::raw::tomb_sync_all(index.cast(), log, eb));
        let hzc = crate::pg_value!(pg::raw::get_oldest_non_removable_transaction_id(eb));
        let budget = sift_cpg_mem_budget(2, 1, 1);
        let c_val = ((budget as u64 / 2 / 8).min(i32::MAX as u64)) as u32;
        let sp_val = c_val.min(1024);
        let keys_raw =
            sift_pg_agg_exec::sift_host_alloc_huge(cxt, (sp_val as usize) * 8, 8, false, eb);
        if keys_raw.is_null() {
            return SiftStatus::ErrOom;
        }
        let heapoid = sift_cpg_rel_indrelid(index);
        let mut heap = ptr::null_mut();
        crate::try_status!(sift_cpg_table_open(
            heapoid,
            ACCESS_SHARE_LOCK,
            &mut heap,
            eb
        ));
        let mut nblocks = 0u32;
        crate::try_status!(sift_cpg_rel_nblocks(heap, &mut nblocks, eb));
        let f = Box::into_raw(Box::new(Fold {
            marks: FoldMarks {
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
        crate::try_status!(sift_r3_mem_init_sub(
            &raw mut (*f).mt,
            c"col_fold_keys".as_ptr(),
            cxt,
            budget,
            eb
        ));
        crate::pg_value!(pg::raw::tomb_walk_begin(
            (&raw mut (*f).marks.walk).cast(),
            log,
            eb
        ));
        *hz = hzc as u32;
        *cap = c_val;
        *space = sp_val;
        *out = f.cast();
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_fold_keys(
    st_p: *mut c_void,
    space: u32,
    out: &mut *mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if space > 0 {
            let p =
                sift_pg_agg_exec::sift_host_realloc_huge(f.keys.cast(), (space as usize) * 8, eb);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            f.keys = p.cast();
        }
        *out = f.keys;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_fold_item_dead(
    st_p: *mut c_void,
    key: u64,
    out: &mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        let blk = (key >> 16) as u32;
        let off = (key & 0xFFFF) as u16;
        if blk >= f.nblocks {
            *out = true;
            return SiftStatus::Ok;
        }
        let (st, c) = pg::raw::buffer_get_block_number(
            f.buf,
            u64::from(blk),
            u64::from(off),
            f.heap.cast(),
            eb,
        );
        f.buf = c.1;
        if st == SiftStatus::Ok {
            *out = c.0 != 0;
        }
        st
    }
}
pub(crate) unsafe fn sift_r3_fold_spill(
    st_p: *mut c_void,
    n: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if f.spill.is_null() {
            let old = sift_cpg_mcxt_switch(f.cxt);
            let st = sift_cpg_buffile_create(false, (&raw mut f.spill).cast(), eb);
            sift_cpg_mcxt_switch(old);
            sift_pg_base::try_status!(st);
        }
        sift_host_buffile_write(f.spill.cast(), f.keys.cast(), (n as usize) * 8, eb)
    }
}
pub(crate) unsafe fn sift_r3_fold_unspill(
    st_p: *mut c_void,
    n: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if n == 0 {
            let mut rc = 0;
            return sift_cpg_buffile_seek(f.spill.cast(), 0, 0, 0, &mut rc, eb);
        }
        sift_cpg_buffile_read_exact(f.spill.cast(), f.keys.cast(), (n as usize) * 8, eb)
    }
}
pub(crate) unsafe fn sift_r3_fold_walked(
    st_p: *mut c_void,
    newest: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        crate::pg_value!(pg::raw::tomb_walk_end((&raw mut f.marks.walk).cast(), eb));
        if f.buf != 0 {
            let _ = pg::raw::maint_release_buffer(f.buf, eb).0;
            f.buf = 0;
        }
        sift_cpg_table_close(f.heap, ACCESS_SHARE_LOCK);
        if newest != 0 {
            return pg::raw::wal_snapshot_conflict(f.index.cast(), u64::from(newest), eb).0;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_fold_clear(
    st_p: *mut c_void,
    n: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        f.n = n;
        let st = sift_r3_mem_assert_within(&mut f.mt, eb);
        sift_pg_base::try_status!(st);
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = match cpg_dir_read(f.index, eb) {
            Ok(d) => d,
            Err(st) => return st,
        };
        let mut ord = vec![0; nsegs.max(1) as usize];
        let nn =
            crate::table::col::live::sift_rs_dir_clear_order(segs.cast(), nsegs, ord.as_mut_ptr());
        let (st, cxc) = pg::raw::maint_segment_cx(eb);
        if st != SiftStatus::Ok {
            sift_cpg_dir_free(snap);
            return st;
        }
        let scx = cxc as *mut HostMemCtx;
        let mut out_st = SiftStatus::Ok;
        for k in 0..(nn.max(0) as usize) {
            let e = segs.add(ord[k] as usize);
            if (*e).kind == SIFT_SEG_IMMUTABLE {
                let mut seg = ptr::null_mut();
                let st = sift_rs_cseg_open(f.index, e, scx, &mut seg, eb);
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                let mut rem = 0i64;
                let st = crate::guard::run_ffi(eb, || {
                    sift_rs_cseg_clear_keys(seg, f.keys, f.n, &mut rem)
                });
                let mut eb2 = SiftErrBuf::default();
                let _ = sift_rs_cseg_close(seg, &mut eb2);
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                f.removed += rem as u64;
                let _ = sift_host_pg_mcxt_reset(scx, &mut eb2);
            } else {
                if !pg::test_mutant() {
                    let mut rem = 0i64;
                    let st = sift_rs_cwbuf_bulkdelete(
                        f.index,
                        e.cast(),
                        crate::leaf::maintenance_callbacks::sift_rs_b2_fold_dead_cb,
                        core::ptr::from_mut(f).cast(),
                        f.stats.as_mut_ptr().cast(),
                        &mut rem,
                        eb,
                    );
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                }
            }
            let _ = pg::raw::clear_point(eb).0;
        }
        if out_st == SiftStatus::Ok {
            for i in 0..(nsegs.max(0) as usize) {
                let e = segs.add(i);
                if (*e).kind == B2_SEG_TOMB {
                    let (st, _) = pg::raw::maint_bulkdelete_tomb(
                        f.index.cast(),
                        e.cast(),
                        core::ptr::from_mut(f).cast(),
                        f.stats.as_mut_ptr().cast(),
                        eb,
                    );
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                }
            }
        }
        let mut eb2 = SiftErrBuf::default();
        let _ = sift_host_pg_mcxt_delete(scx, &mut eb2);
        sift_cpg_dir_free(snap);
        out_st
    }
}
pub(crate) unsafe fn sift_r3_fold_end(
    st_p: *mut c_void,
    dropped: bool,
    out_rem: &mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut f = Box::from_raw(st_p.cast::<Fold>());
        let index = f.index;
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(f.log, (&raw mut ch).cast());
        let dvecs = q.0;
        if !dropped && dvecs > 0 {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            if sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
            ) == SiftStatus::Ok
            {
                for i in 0..(nsegs.max(0) as usize) {
                    let e = segs.add(i);
                    if (*e).kind == B2_SEG_TOMB {
                        let (_, _) = pg::raw::maint_bulkdelete_tomb(
                            index.cast(),
                            e.cast(),
                            core::ptr::null_mut(),
                            f.stats.as_mut_ptr().cast(),
                            eb,
                        );
                    }
                }
                sift_cpg_dir_free(snap);
            }
        }
        let tuples_removed = f64::from_bits(f.stats[2]) as u64;
        let total = f.removed + tuples_removed;
        *out_rem = total;
        if total > 0 {
            let (_, _) = pg::raw::directory_change(
                index.cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
                0,
                false,
                eb,
            );
        }
        if !f.spill.is_null() {
            let mut eb2 = SiftErrBuf::default();
            let _ = sift_cpg_buffile_close(f.spill.cast(), &mut eb2);
        }
        let mut eb2 = SiftErrBuf::default();
        let _ = sift_host_pg_mcxt_delete(f.cxt, &mut eb2);
        sift_cpg_maint_unlock(index, eb)
    }
}
pub(crate) struct SiftR3FoldDueProbeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) index: *mut HostRel,
    pub(crate) log_out: &'a0 mut *mut sift_abi::HostF1Log,
    pub(crate) state: &'a1 mut c_int,
    pub(crate) foldable: &'a2 mut u64,
    pub(crate) foldable_dv: &'a3 mut u64,
    pub(crate) rows: &'a4 mut u64,
    pub(crate) paid: &'a5 mut u64,
    pub(crate) eb: &'a6 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_fold_due_probe(
    SiftR3FoldDueProbeArgs {
        index,
        log_out,
        state,
        foldable,
        foldable_dv,
        rows,
        paid,
        eb,
    }: SiftR3FoldDueProbeArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let lc = crate::pg_value!(pg::raw::col_log_header(false, index.cast(), eb));
        let log = lc;
        *log_out = log;
        *rows = 0;
        *paid = 0;
        *foldable = 0;
        *foldable_dv = 0;
        if log.is_null() {
            *state = 0;
            return SiftStatus::Ok;
        }
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log, (&raw mut ch).cast());
        if q.5 {
            *state = 1;
            return SiftStatus::Ok;
        }
        *state = 2;
        let mut snap = ptr::null_mut();
        crate::try_status!(sift_rs_col_dir_read(
            index,
            0,
            false,
            ptr::null(),
            &mut snap,
            eb
        ));
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let mut rsum = 0u64;
        for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
            if e.kind == SIFT_SEG_IMMUTABLE {
                rsum += e.ndocs;
            }
        }
        let (st, pc) = pg::raw::col_marks_paid(index.cast(), snap.cast(), q.2, eb);
        sift_cpg_dir_free(snap.cast());
        if st == SiftStatus::Ok {
            *rows = rsum;
            *paid = pc;
            *foldable = q.3;
            *foldable_dv = q.4;
        }
        st
    }
}
pub(crate) unsafe fn sift_r3_fold_due_marks(
    log_p: *mut sift_abi::HostF1Log,
    out: &mut *mut c_void,
    hz: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let hzc = crate::pg_value!(pg::raw::get_oldest_non_removable_transaction_id(eb));
        match marks_each_new(log_p, eb) {
            Ok(p) => {
                *hz = hzc as u32;
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn sift_r3_fold_due_set(
    log_p: *mut sift_abi::HostF1Log,
    foldable: u64,
    foldable_dv: u64,
    due: bool,
    _eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::fold_due(log_p, foldable, foldable_dv, due) };
    SiftStatus::Ok
}
pub unsafe extern "C" fn sift_col_dv_settle_begin(index: *mut HostRel) -> *mut DvSettleC {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            dv_settle_begin_rs(index, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_dv_settle_end(st: *mut DvSettleC) {
    unsafe {
        let idx = (*st).index;
        pg_rs_call(idx, |eb| dv_settle_end_rs(st, eb));
    }
}
pub unsafe extern "C" fn sift_col_dv_settled(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
) -> bool {
    unsafe {
        let (idx, rs, rec) = ((*st).index, (*st).rs, (*st).rec);
        sift_dv_decode(slots.cast(), n, rec.cast());
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        let (gen_v, rxid, part, rlo, span) =
            (r.generation, r.xid, r.desc.part, r.desc.row_lo, r.desc.span);
        if rxid >= 3 && sift_cpg_xid_state(rxid) == SIFT_XID_ABORTED as i32 {
            return true;
        }
        let mut live = false;
        pg_result(idx, || {
            sift_rs_dv_settle_rec_live(SiftRsDvSettleRecLiveArgs {
                st_p: rs,
                seg_gen: gen_v,
                part,
                row_lo: rlo,
                span,
                or_bits_cb: sift_cpg_mnt_dv_or_bits_cb,
                rec: rec.cast(),
                seg_out: ptr::null_mut(),
                live_out: &mut live,
            })
        });
        !live
    }
}
pub unsafe extern "C" fn sift_col_dv_record_keys(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
    keys: *mut *mut u64,
) -> u32 {
    unsafe {
        let (idx, rs, rec) = ((*st).index, (*st).rs, (*st).rec);
        sift_dv_decode(slots.cast(), n, rec.cast());
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        let (gen_v, part, rlo, span, cnt) = (
            r.generation,
            r.desc.part,
            r.desc.row_lo,
            r.desc.span,
            r.desc.count,
        );
        let mut nk = 0u32;
        pg_rs_call(idx, |eb| {
            let mut raw = ptr::null_mut();
            crate::try_status!(sift_cpg_palloc(
                ptr::null_mut(),
                (cnt.max(1) as usize) * 8,
                false,
                &mut raw,
                eb,
            ));
            *keys = raw.cast();
            crate::guard::run_ffi(eb, || {
                sift_rs_dv_settle_rec_keys(SiftRsDvSettleRecKeysArgs {
                    st_p: rs,
                    seg_gen: gen_v,
                    part,
                    row_lo: rlo,
                    span,
                    count: cnt,
                    only_live: false,
                    rows_cb: sift_cpg_mnt_dv_rows_cb,
                    rec: rec.cast(),
                    keys_out: raw.cast(),
                    nkeys_out: &mut nk,
                })
            })
        });
        nk
    }
}
pub unsafe extern "C" fn sift_col_net_write(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
) -> u64 {
    unsafe {
        pg_global::call_out(0u64, |out, eb| {
            crate::maint::maintenance_hooks::col_net_write_rs(
                wt, seg, entry, net, nextents, out, eb,
            )
        })
    }
}
