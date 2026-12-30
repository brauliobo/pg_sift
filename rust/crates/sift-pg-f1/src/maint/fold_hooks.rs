use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftMemTrackerC};
use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_seek, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_maint_lock,
    sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mem_budget,
    sift_cpg_rel_indrelid, sift_cpg_rel_nblocks, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_xid_state, sift_host_buffile_write, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::common::host_out;
use crate::dml::tomb_dv::{sift_dv_decode, sift_dv_head_rows};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::maint::dv_net_orch::{sift_rs_dv_settle_rec_keys, sift_rs_dv_settle_rec_live};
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
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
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
// `marks` must stay at offset 0: `sift_r3_marks_next` casts `*mut Fold` to `*mut FoldMarks`.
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
pub(crate) use crate::common::xid_precedes;
pub(crate) unsafe fn fold_dead_cb_rs(tid: &CItemPointerData, arg: *mut c_void) -> bool {
    unsafe {
        let (f, t) = (&*arg.cast::<Fold>(), *tid);
        let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
        let k = (u64::from(blk) << 16) | u64::from(t.ip_posid);
        let slice = crate::guard::opt_slice(f.keys, f.n as usize);
        slice.binary_search(&k).is_ok()
    }
}
pub(crate) unsafe fn sift_r3_fold_committed(xid: u32) -> bool {
    unsafe { sift_cpg_xid_state(xid) == SIFT_XID_COMMITTED as i32 }
}
pub(crate) unsafe fn sift_r3_marks_next(
    marks: *mut c_void,
    out: &mut [LogMark],
) -> Result<usize, SiftError> {
    unsafe {
        let m = &mut *marks.cast::<FoldMarks>();
        let mut n = 0usize;
        for slot in out.iter_mut() {
            let t: *const SiftTombC = if m.ordered {
                let p = core::ptr::with_exposed_provenance::<SiftTombC>(pg::run(|eb| {
                    pg::raw::tomb_walk_next((&raw mut m.walk).cast(), eb)
                })?
                    as usize);
                if p.is_null() {
                    break;
                }
                p
            } else {
                if m.i == m.n {
                    m.i = 0;
                    let c = pg::run(|eb| pg::raw::tomb_each_next((&raw mut m.each).cast(), eb))?;
                    m.a = c.0.cast();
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
            *slot = LogMark {
                key: tr.key,
                xid: tr.xid,
                rows,
                kind: tr.kind,
            };
            n += 1;
        }
        Ok(n)
    }
}
unsafe fn marks_each_new(log: *mut sift_abi::HostF1Log) -> Result<*mut c_void, SiftError> {
    unsafe {
        let m = Box::into_raw(Box::new(FoldMarks {
            ordered: false,
            walk: [0; 32],
            each: [0; 32],
            a: ptr::null(),
            n: 0,
            i: 0,
        }));
        let each_ptr = ptr::from_mut(&mut (&mut *m).each).cast();
        if let Err(e) = pg::run(|eb| pg::raw::tomb_each_begin(each_ptr, log, eb)) {
            sift_pg_base::guard::drop_raw_box(m);
            return Err(e);
        }
        Ok(m.cast())
    }
}
pub(crate) unsafe fn sift_r3_dv_fold_marks(
    log_p: *mut sift_abi::HostF1Log,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log_p, (&raw mut ch).cast());
        if q.0 == 0 || pg::recovery_in_progress() != 0 {
            return Ok(ptr::null_mut());
        }
        marks_each_new(log_p)
    }
}
pub(crate) unsafe fn sift_r3_marks_end(marks: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let Some(m) = sift_pg_base::guard::take_raw_box(marks.cast::<FoldMarks>()) else {
            return Ok(());
        };
        pg::run(|eb| pg::raw::tomb_each_end((&raw const m.each).cast(), eb))
    }
}
pub(crate) unsafe fn sift_r3_fold_begin(
    index: *mut HostRel,
) -> Result<Option<(*mut c_void, u32, u32, u32)>, SiftError> {
    unsafe {
        if pg::recovery_in_progress() != 0 {
            return Ok(None);
        }
        if !host_out(false, |o, eb| sift_cpg_maint_lock(index, false, o, eb)).unwrap_or(false) {
            return Ok(None);
        }
        let log = match pg::run(|eb| pg::raw::col_log_header(false, index.cast(), eb)) {
            Ok(lc) => core::ptr::with_exposed_provenance_mut::<sift_abi::HostF1Log>(lc as usize),
            Err(e) => {
                let _ = host_result!(sift_cpg_maint_unlock(index));
                return Err(e);
            }
        };
        if log.is_null() {
            host_result!(sift_cpg_maint_unlock(index))?;
            return Ok(None);
        }
        let cur = sift_cpg_mcxt_current();
        let cxt = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_mcxt_create(cur, c"sift fold keys".as_ptr(), false, o, eb)
        })?;
        pg::run(|eb| pg::raw::tomb_sync_all(index.cast(), log, eb))?;
        let hzc = pg::run(|eb| pg::raw::get_oldest_non_removable_transaction_id(eb))?;
        let budget = sift_cpg_mem_budget(2, 1, 1);
        let c_val = ((budget as u64 / 2 / 8).min(i32::MAX as u64)) as u32;
        let sp_val = c_val.min(1024);
        let mut eb = SiftErrBuf::default();
        let keys_raw =
            sift_pg_agg_exec::sift_host_alloc_huge(cxt, (sp_val as usize) * 8, 8, false, &mut eb);
        if keys_raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let heap = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_table_open(sift_cpg_rel_indrelid(index), ACCESS_SHARE_LOCK, o, eb)
        })?;
        let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(heap, o, eb))?;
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
        let fr = &mut *f;
        host_result!(sift_r3_mem_init_sub(
            &raw mut fr.mt,
            c"col_fold_keys".as_ptr(),
            cxt,
            budget,
        ))?;
        pg::run(|eb| pg::raw::tomb_walk_begin((&raw mut fr.marks.walk).cast(), log, eb))?;
        Ok(Some((f.cast(), hzc as u32, c_val, sp_val)))
    }
}
pub(crate) unsafe fn sift_r3_fold_keys(
    st_p: *mut c_void,
    space: u32,
) -> Result<*mut u64, SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if space > 0 {
            let mut eb = SiftErrBuf::default();
            let p = sift_pg_agg_exec::sift_host_realloc_huge(
                f.keys.cast(),
                (space as usize) * 8,
                &mut eb,
            );
            if p.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            f.keys = p.cast();
        }
        Ok(f.keys)
    }
}
pub(crate) unsafe fn sift_r3_fold_item_dead(
    st_p: *mut c_void,
    key: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        let blk = (key >> 16) as u32;
        let off = (key & 0xFFFF) as u16;
        if blk >= f.nblocks {
            return Ok(true);
        }
        let c = pg::run(|eb| {
            let (st, c) = pg::raw::buffer_get_block_number(
                f.buf,
                u64::from(blk),
                u64::from(off),
                f.heap.cast(),
                eb,
            );
            f.buf = c.1;
            (st, c)
        })?;
        Ok(c.0 != 0)
    }
}
pub(crate) unsafe fn sift_r3_fold_spill(st_p: *mut c_void, n: u32) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if f.spill.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(f.cxt);
            let res = host_result!(sift_cpg_buffile_create(false, (&raw mut f.spill).cast()));
            drop(_old_mcxt);
            res?;
        }
        host_result!(sift_host_buffile_write(
            f.spill.cast(),
            f.keys.cast(),
            (n as usize) * 8,
        ))
    }
}
pub(crate) unsafe fn sift_r3_fold_unspill(st_p: *mut c_void, n: u32) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        if n == 0 {
            let mut rc = 0;
            return host_result!(sift_cpg_buffile_seek(f.spill.cast(), 0, 0, 0, &mut rc));
        }
        host_result!(sift_cpg_buffile_read_exact(
            f.spill.cast(),
            f.keys.cast(),
            (n as usize) * 8,
        ))
    }
}
pub(crate) unsafe fn sift_r3_fold_walked(st_p: *mut c_void, newest: u32) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        pg::run(|eb| pg::raw::tomb_walk_end((&raw mut f.marks.walk).cast(), eb))?;
        if f.buf != 0 {
            let _ = pg::run(|eb| pg::raw::maint_release_buffer(f.buf, eb));
            f.buf = 0;
        }
        sift_cpg_table_close(f.heap, ACCESS_SHARE_LOCK);
        if newest != 0 {
            pg::run(|eb| pg::raw::wal_snapshot_conflict(f.index.cast(), u64::from(newest), eb))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_fold_clear(st_p: *mut c_void, n: u32) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *st_p.cast::<Fold>();
        f.n = n;
        host_result!(sift_r3_mem_assert_within(&mut f.mt))?;
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = cpg_dir_read(f.index)?;
        let mut ord = vec![0; nsegs.max(1) as usize];
        let nn =
            crate::table::col::live::sift_rs_dir_clear_order(segs.cast(), nsegs, ord.as_mut_ptr());
        let scx = match pg::run(|eb| pg::raw::maint_segment_cx(eb)) {
            Ok(cxc) => cxc as *mut HostMemCtx,
            Err(e) => {
                sift_cpg_dir_free(snap);
                return Err(e);
            }
        };
        let segs_sl = opt_slice(segs, nsegs.max(0) as usize);
        let res = (|| -> Result<(), SiftError> {
            for &ord_k in ord.iter().take(nn.max(0) as usize) {
                let e = &segs_sl[ord_k as usize];
                if e.kind == SIFT_SEG_IMMUTABLE {
                    let seg = host_out(ptr::null_mut(), |o, eb| {
                        sift_rs_cseg_open(f.index, e, scx, o, eb)
                    })?;
                    let mut rem = 0i64;
                    let r = sift_rs_cseg_clear_keys(seg, f.keys, f.n, &mut rem);
                    let _ = host_result!(sift_rs_cseg_close(seg));
                    r?;
                    f.removed += rem as u64;
                    let _ = host_result!(sift_host_pg_mcxt_reset(scx));
                } else if !pg::test_mutant() {
                    let mut rem = 0i64;
                    host_result!(sift_rs_cwbuf_bulkdelete(
                        f.index,
                        ptr::from_ref(e).cast(),
                        crate::leaf::maintenance_callbacks::sift_rs_b2_fold_dead_cb,
                        core::ptr::from_mut(f).cast(),
                        f.stats.as_mut_ptr().cast(),
                        &mut rem,
                    ))?;
                }
                let _ = pg::run(|eb| pg::raw::clear_point(eb));
            }
            for e in segs_sl {
                if e.kind == B2_SEG_TOMB {
                    pg::run(|eb| {
                        pg::raw::maint_bulkdelete_tomb(
                            f.index.cast(),
                            ptr::from_ref(e)
                                .cast::<sift_abi::handles::SiftSegEntry>()
                                .cast_mut(),
                            core::ptr::from_mut(f).cast(),
                            f.stats.as_mut_ptr().cast(),
                            eb,
                        )
                    })?;
                }
            }
            Ok(())
        })();
        let _ = host_result!(sift_host_pg_mcxt_delete(scx));
        sift_cpg_dir_free(snap);
        res
    }
}
pub(crate) unsafe fn sift_r3_fold_end(st_p: *mut c_void, dropped: bool) -> Result<u64, SiftError> {
    unsafe {
        let Some(mut f) = sift_pg_base::guard::take_raw_box(st_p.cast::<Fold>()) else {
            return Ok(0);
        };
        let index = f.index;
        let mut ch = crate::track::SiftTombChanC::default();
        if !dropped && pg::dvecs(f.log, (&raw mut ch).cast()).0 > 0 {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            if host_result!(sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta,
            ))
            .is_ok()
            {
                for e in opt_slice(segs, nsegs.max(0) as usize) {
                    if e.kind == B2_SEG_TOMB {
                        let _ = pg::run(|eb| {
                            pg::raw::maint_bulkdelete_tomb(
                                index.cast(),
                                ptr::from_ref(e)
                                    .cast::<sift_abi::handles::SiftSegEntry>()
                                    .cast_mut(),
                                ptr::null_mut(),
                                f.stats.as_mut_ptr().cast(),
                                eb,
                            )
                        });
                    }
                }
                sift_cpg_dir_free(snap);
            }
        }
        let total = f.removed + (f64::from_bits(f.stats[2]) as u64);
        if total > 0 {
            let _ = pg::run(|eb| {
                pg::raw::directory_change(
                    index.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    false,
                    eb,
                )
            });
        }
        if !f.spill.is_null() {
            let _ = host_result!(sift_cpg_buffile_close(f.spill.cast()));
        }
        let _ = host_result!(sift_host_pg_mcxt_delete(f.cxt));
        host_result!(sift_cpg_maint_unlock(index))?;
        Ok(total)
    }
}
pub(crate) unsafe fn sift_r3_fold_due_probe(
    index: *mut HostRel,
) -> Result<(*mut sift_abi::HostF1Log, c_int, u64, u64, u64, u64), SiftError> {
    unsafe {
        let log = pg::run(|eb| pg::raw::col_log_header(false, index.cast(), eb))?;
        if log.is_null() {
            return Ok((log, 0, 0, 0, 0, 0));
        }
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log, (&raw mut ch).cast());
        if q.5 {
            return Ok((log, 1, 0, 0, 0, 0));
        }
        let snap = host_out(ptr::null_mut(), |o, eb| {
            sift_rs_col_dir_read(index, 0, false, ptr::null(), o, eb)
        })?;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let rsum: u64 = sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize)
            .iter()
            .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
            .map(|e| e.ndocs)
            .sum();
        let pc = pg::run(|eb| pg::raw::col_marks_paid(index.cast(), snap.cast(), q.2, eb));
        sift_cpg_dir_free(snap.cast());
        Ok((log, 2, q.3, q.4, rsum, pc?))
    }
}
pub(crate) unsafe fn sift_r3_fold_due_marks(
    log_p: *mut sift_abi::HostF1Log,
) -> Result<(*mut c_void, u32), SiftError> {
    unsafe {
        let hzc = pg::run(|eb| pg::raw::get_oldest_non_removable_transaction_id(eb))?;
        Ok((marks_each_new(log_p)?, hzc as u32))
    }
}
pub(crate) unsafe fn sift_r3_fold_due_set(
    log_p: *mut sift_abi::HostF1Log,
    foldable: u64,
    foldable_dv: u64,
    due: bool,
) {
    unsafe { pg::fold_due(log_p, foldable, foldable_dv, due) };
}
pub unsafe extern "C" fn sift_col_dv_settle_begin(index: *mut HostRel) -> *mut DvSettleC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null_mut(), |out| {
            *out = dv_settle_begin_rs(index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_dv_settle_end(st: *mut DvSettleC) {
    unsafe {
        let idx = (&*st).index;
        pg_result(idx, || dv_settle_end_rs(st));
    }
}
pub unsafe extern "C" fn sift_col_dv_settled(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
) -> bool {
    unsafe {
        let sr = &*st;
        let (idx, rs, rec) = (sr.index, sr.rs, sr.rec);
        sift_dv_decode(slots.cast(), n, rec.cast());
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        let (gen_v, rxid, part, rlo, span) =
            (r.generation, r.xid, r.desc.part, r.desc.row_lo, r.desc.span);
        if rxid >= 3 && sift_cpg_xid_state(rxid) == SIFT_XID_ABORTED as i32 {
            return true;
        }
        let mut live = false;
        pg_result(idx, || {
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
            )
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
        let sr = &*st;
        let (idx, rs, rec) = (sr.index, sr.rs, sr.rec);
        sift_dv_decode(slots.cast(), n, rec.cast());
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        let (gen_v, part, rlo, span, cnt) = (
            r.generation,
            r.desc.part,
            r.desc.row_lo,
            r.desc.span,
            r.desc.count,
        );
        sift_pg_base::pg::frame::pg_result_out(idx, 0u32, |nk| {
            let raw = crate::common::pg_alloc_aligned(
                ptr::null_mut(),
                (cnt.max(1) as usize) * 8,
                8,
                false,
            )?;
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
                nk,
            )
        })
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
        pg_global::result_out(0u64, |out| {
            *out =
                crate::maint::maintenance_hooks::col_net_write_rs(wt, seg, entry, net, nextents)?;
            Ok(())
        })
    }
}
