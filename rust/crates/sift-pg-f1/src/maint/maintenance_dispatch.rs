use super::maintenance_hooks::*;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_lock_page, sift_cpg_log_maint,
    sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_xid_state, sift_host_pg_mcxt_delete,
};
use crate::dml::tomb_dv::{sift_dv_decode, sift_dv_rekey_slots};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::sift_r3_dir_segs;
use crate::maint::MAINT_PART_KB;
use crate::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::maint::merge::driver::{
    sift_rs_maint_wbuf_read_due_idx, sift_rs_maint_wbuf_share_due_idx,
};
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::track::SiftTombC;
use crate::wbuf::pending::sift_rs_cwbuf_seal;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF1Log, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
use std::ffi::{c_char, c_int, c_void};
#[repr(C)]
struct HeapDeadRs {
    scan: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    nblocks: u32,
    _pad: u32,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    ord: *mut c_int,
    scx: *mut HostMemCtx,
}
unsafe fn open_dv_walk_state(
    index: *mut HostRel,
    log: *mut HostF1Log,
    hz: u32,
    eb: *mut SiftErrBuf,
) -> Result<(*mut DvWalkState, *mut c_void), SiftStatus> {
    unsafe {
        let mut dv_st = ptr::null_mut();
        let st = dv_settle_begin_rs(index, &mut dv_st, &mut *eb);
        st.into_result()?;
        let ws = Box::into_raw(Box::new(DvWalkState {
            index,
            log,
            st: dv_st,
            walk: [0; SIFT_TOMB_WALK_BYTES / 8],
            buf: [SiftTombC::default(); B2_TOMB_CAP],
            cur: ptr::null_mut(),
            cur_n: 0,
            hz,
        }));
        let (st, _) = pg::raw::tomb_walk_begin((&raw mut (*ws).walk).cast(), log, eb);
        if st != SiftStatus::Ok {
            let mut eb2 = SiftErrBuf::default();
            let _ = dv_settle_end_rs(dv_st, &mut eb2);
            drop(Box::from_raw(ws));
            return Err(st);
        }
        Ok((ws, (*dv_st).rs))
    }
}
crate::col::maintenance_request!(AdoptPrep { flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, value0: u64, value1: u64 } |cr, eb| {
    let index = cr.arg0;
    let cur = unsafe { sift_cpg_mcxt_current() };
    let cx = match unsafe {
        crate::leaf::helpers::cpg_mcxt_create_child(
            cur,
            c"sift_col adopt partitions",
            true,
            eb,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    cr.arg4 = cx.cast();
    cr.arg5 = old.cast();
    cr.arg1 = ptr::null_mut();
    cr.flag0 = false;
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(index.cast()) };
    let q2 = unsafe { pg::rows_test_no_track() };
    if q.8 && q.9 && q2.3 {
        let mut snap = ptr::null_mut();
        let st =
            unsafe { sift_rs_col_dir_read(index.cast(), 0, false, ptr::null(), &mut snap, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        crate::try_status!(unsafe { maint_use_partitions_rs(snap.cast(), eb) });
        let ver = unsafe { (*snap.cast::<crate::store::ops::CSiftDirSnapshot>()).version };
        let myoid = unsafe { sift_cpg_rel_oid(index.cast()) };
        if MAINT_PART_KB.load(core::sync::atomic::Ordering::Relaxed) != 0
            && !(cr.value0 as u32 == myoid && cr.value1 == u64::from(ver))
        {
            let pc = crate::pg_value!(unsafe { pg::raw::dir_parts_read(index, snap.cast(), eb) });
            if pc.0 == 0 {
                let cxc = crate::pg_value!(unsafe { pg::raw::maint_segment_cx(eb) });
                let mut nsegs = 0;
                let segs = unsafe { sift_r3_dir_segs(snap.cast(), &mut nsegs) };
                cr.arg0 = segs.cast();
                cr.arg1 = core::ptr::with_exposed_provenance_mut(cxc as usize);
                cr.arg2 = snap;
                cr.number0 = i64::from(nsegs);
                cr.value0 = u64::from(myoid);
                cr.value1 = u64::from(ver);
                cr.flag0 = true;
            }
        }
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(AdoptCommit { number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void } |cr, eb| {
    let index = cr.arg0;
    let snap = cr.arg1;
    let idx = cr.arg2.cast::<c_int>();
    let los = cr.arg3.cast::<SiftBound>();
    let np = cr.number0 as usize;
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(snap.cast(), &mut nsegs) };
    let mut gens = vec![0u64; np.max(1)];
    let mut neu = vec![SiftSegEntry::default(); np.max(1)];
    let mut lo_buf = vec![[0u8; 40]; np.max(1)];
    for k in 0..np {
        let mut em = SiftBound::default();
        unsafe { sift_bound_clear(&mut em) };
        neu[k] = unsafe { *segs.add(*idx.add(k) as usize) };
        gens[k] = neu[k].seg_gen;
        let src_b = if k == 0 {
            &raw const em
        } else {
            unsafe { los.add(k) }
        };
        unsafe { sift_bound_pack(src_b, lo_buf[k].as_mut_ptr()) };
    }
    let mut a = Adopt {
        n: np as i32,
        gens: gens.as_mut_ptr(),
        neu: neu.as_mut_ptr(),
        lo: lo_buf.as_mut_ptr(),
    };
    let mut ma = DirMutArg {
        kind: 0,
        data: (&raw mut a).cast(),
    };
    unsafe { ma.apply(index.cast(), eb) }
});
crate::col::maintenance_request!(DvFoldBegin { arg0: *mut c_void, arg1: *mut HostF1Log, arg2: *mut c_void, arg3: *mut c_void, value0: u64, value1: u64 } |cr, eb| {
    let index = cr.arg0;
    let log = cr.arg1;
    let _wc = crate::pg_value!(unsafe { pg::raw::wal_snapshot_conflict(index.cast(), cr.value1, eb) });
    let (ws, rs) = match unsafe { open_dv_walk_state(index.cast(), log, cr.value0 as u32, eb) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    cr.arg2 = ws.cast();
    cr.arg3 = rs;
    SiftStatus::Ok
});
crate::col::maintenance_request!(DvWalkNext { flag0: bool, flag1: bool, arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64, value2: u64, value3: u64, value4: u64 } |cr, eb| {
    let ws = unsafe { &mut *cr.arg0.cast::<DvWalkState>() };
    let foldable_only = cr.flag0;
    cr.flag0 = false;
    loop {
        let nc = crate::pg_value!(unsafe {
            pg::raw::tomb_walk_next_rec((&raw mut ws.walk).cast(), ws.buf.as_mut_ptr().cast(), eb)
        });
        let e = nc.0 as usize as *mut SiftTombC;
        let n = nc.1 as u32;
        if e.is_null() {
            break;
        }
        let exid = unsafe { (*e).xid };
        if n == 1
            || (foldable_only
                && !(exid >= 3
                    && crate::maint::fold_hooks::xid_precedes(exid, ws.hz)
                    && unsafe { sift_cpg_xid_state(exid) } == SIFT_XID_COMMITTED as i32))
        {
            continue;
        }
        let rec = unsafe { (*ws.st).rec };
        ws.cur = e;
        ws.cur_n = n;
        unsafe { sift_dv_decode(e.cast(), n, rec.cast()) };
        let r = unsafe { &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>() };
        cr.arg1 = rec.cast();
        cr.value0 = r.generation;
        cr.value1 = u64::from(r.desc.part);
        cr.value2 = u64::from(r.desc.row_lo);
        cr.value3 = u64::from(r.desc.span);
        cr.value4 = u64::from(r.desc.count);
        cr.flag0 = true;
        cr.flag1 = r.xid >= 3 && unsafe { sift_cpg_xid_state(r.xid) } == SIFT_XID_ABORTED as i32;
        break;
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(EndWalk { arg0: *mut c_void, value0: u64, fold:bool } |cr, eb| {
    let ws = unsafe { Box::from_raw(cr.arg0.cast::<DvWalkState>()) };
    let (st, _) = unsafe { pg::raw::tomb_walk_end((&raw const ws.walk).cast_mut().cast(), eb) };
    let mut eb2 = SiftErrBuf::default();
    let _ = unsafe { dv_settle_end_rs(ws.st, &mut eb2) };
    sift_pg_base::try_status!(st);
    if cr.fold && cr.value0 > 0 {
        return unsafe {
            pg::raw::directory_change(
                ws.index.cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
                0,
                false,
                eb,
            )
            .0
        };
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(DvRekeyBegin { flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |cr, eb| {
    let index = cr.arg0;
    let st = unsafe { sift_cpg_lock_page(index.cast(), SIFT_TOMB_LOCK_BLKNO, EXCLUSIVE_LOCK, eb) };
    sift_pg_base::try_status!(st);
    let lc = crate::pg_value!(unsafe { pg::raw::col_log_header(false, index.cast(), eb) });
    let log = lc;
    let has_dv = if log.is_null() {
        false
    } else {
        let mut ch = crate::track::SiftTombChanC::default();
        unsafe { pg::dvecs(log, (&raw mut ch).cast()).0 > 0 }
    };
    cr.flag0 = has_dv;
    if has_dv {
        let (ws, rs) = match unsafe { open_dv_walk_state(index.cast(), log, 0, eb) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        cr.arg1 = ws.cast();
        cr.arg2 = rs;
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(DvRekeyEmit { flag0: bool, arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64 } |cr, eb| {
    let ws = unsafe { &mut *cr.arg0.cast::<DvWalkState>() };
    if cr.flag0 {
        let mut cp = vec![SiftTombC::default(); ws.cur_n as usize];
        unsafe {
            ptr::copy_nonoverlapping(ws.cur, cp.as_mut_ptr(), ws.cur_n as usize);
            sift_dv_rekey_slots(
                cp.as_mut_ptr().cast(),
                ws.cur_n,
                cr.value0,
                cr.value1 as u32,
            );
        }
        unsafe {
            pg::raw::tomb_append_many(
                ws.index.cast(),
                ws.log,
                cp.as_mut_ptr().cast(),
                i64::from(ws.cur_n),
                eb,
            )
        }
        .0
    } else {
        let at = cr.arg1.cast::<u64>();
        let rec = unsafe { (*ws.st).rec };
        let (rxid, rcid) = unsafe {
            (
                ptr::read_unaligned(rec.add(8).cast::<u32>()),
                ptr::read_unaligned(rec.add(12).cast::<u32>()),
            )
        };
        let nm = cr.value0 as usize;
        let mut mk = vec![SiftTombC::default(); nm.max(1)];
        for i in 0..nm {
            mk[i] = SiftTombC {
                key: unsafe { *at.add(i) },
                xid: rxid,
                cid: rcid,
                succ: 0,
                kind: SIFT_TOMB_DELETE as u16,
                flags: 0,
                seq: 0,
            };
        }
        unsafe {
            pg::raw::tomb_append_many(
                ws.index.cast(),
                ws.log,
                mk.as_mut_ptr().cast(),
                nm as i64,
                eb,
            )
        }
        .0
    }
});
crate::col::maintenance_request!(NetBegin { flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |cr, eb| {
    let index = cr.arg0;
    let in_rec = unsafe { pg::recovery_in_progress() != 0 };
    let is_temp = unsafe { pg::relpersistence(index.cast()) != 0 };
    let q2 = unsafe { pg::rows_test_no_track() };
    cr.flag0 = !(in_rec || is_temp || !q2.4);
    if cr.flag0 {
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = match unsafe { cpg_dir_read(index.cast(), eb) } {
            Ok(d) => d,
            Err(st) => return st,
        };
        let cxc = crate::pg_value!(unsafe { pg::raw::maint_segment_cx(eb) });
        cr.arg0 = cxc.cast();
        cr.arg1 = segs.cast();
        cr.arg2 = snap.cast();
        cr.number0 = i64::from(nsegs);
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(ReapBegin { flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void } |cr, eb| {
    let (index, heap) = (cr.arg0, cr.arg1);
    let oc = crate::pg_value!(unsafe { pg::raw::col_leaf_stats(index.cast(), eb) });
    cr.flag0 = oc != 0;
    if cr.flag0 {
        let fc = crate::pg_value!(unsafe { pg::raw::table_index_fetch_begin(heap.cast(), eb) });
        let scan = core::ptr::with_exposed_provenance_mut(fc.0 as usize);
        let dead_cb = fc.1;
        let mut slot = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::col::pg_prim::sift_cpg_slot_create(heap.cast(), &mut slot, eb)
        });
        let mut nblocks = 0u32;
        let st = unsafe { sift_cpg_rel_nblocks(heap.cast(), &mut nblocks, eb) };
        sift_pg_base::try_status!(st);
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = match unsafe { cpg_dir_read(index.cast(), eb) } {
            Ok(d) => d,
            Err(st) => return st,
        };
        let mut ord_p = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_palloc(
                ptr::null_mut(),
                (nsegs.max(1) as usize) * size_of::<c_int>(),
                false,
                &mut ord_p,
                eb,
            )
        });
        let cxc = crate::pg_value!(unsafe { pg::raw::maint_segment_cx(eb) });
        let scx = cxc as *mut HostMemCtx;
        let h = Box::into_raw(Box::new(HeapDeadRs {
            scan,
            slot: slot.cast(),
            nblocks,
            _pad: 0,
            snap: snap.cast(),
            ord: ord_p.cast(),
            scx,
        }));
        let n = unsafe {
            crate::table::col::live::sift_rs_dir_clear_order(segs.cast(), nsegs, ord_p.cast())
        };
        cr.arg0 = scx.cast();
        cr.arg1 = segs.cast();
        cr.arg2 = ord_p;
        cr.arg3 = dead_cb;
        cr.arg4 = h.cast();
        cr.number0 = i64::from(n);
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(ReapEnd { arg0: *mut c_void } |cr, _err| {
    let h = unsafe { Box::from_raw(cr.arg0.cast::<HeapDeadRs>()) };
    let mut eb2 = SiftErrBuf::default();
    let _ = unsafe { sift_host_pg_mcxt_delete(h.scx, &mut eb2) };
    unsafe { crate::col::pg_prim::sift_cpg_slot_drop(h.slot) };
    unsafe { pg::raw::table_index_fetch_end(h.scan.cast(), &mut eb2) };
    unsafe {
        sift_cpg_pfree(h.ord.cast());
        sift_cpg_dir_free(h.snap.cast());
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(RootsCheckCommit { number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |cr, eb| {
    let (index, heap, gens, ngens, nd) = (
        cr.arg0,
        cr.arg1,
        cr.arg2.cast::<u64>(),
        cr.number0 as i32,
        cr.value0,
    );
    let st_ts = unsafe { sift_cpg_now_ts() };
    let has_j = unsafe { pg::maint_atttypid(index.cast()) != 0 };
    let mut found = false;
    if has_j {
        let rc = crate::pg_value!(unsafe { pg::raw::run_in_subxact(index.cast(), heap.cast(), eb) });
        found = rc != 0;
    }
    if !found {
        let mut rg = RootsG { gens, n: ngens };
        let mut ma = DirMutArg {
            kind: 3,
            data: (&raw mut rg).cast(),
        };
        crate::try_status!(unsafe { ma.apply(index.cast(), eb) });
        return unsafe {
            sift_cpg_log_maint(
                index.cast(),
                c"flagged the string roots of".as_ptr(),
                st_ts,
                nd as i64,
                0,
                eb,
            )
        };
    }
    SiftStatus::Ok
});
pub(crate) unsafe fn run_worker_body_rs(
    arg: *mut WorkerStepArg,
    cx: *mut sift_abi::HostMemCtx,
    name_slot: *mut c_void,
    indexoid: u32,
    mode: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = cx.cast::<HostMemCtx>();
    let name = name_slot.cast::<*const c_char>();
    if mode == 2 || mode == 0 || mode == 1 {
        let mut r = false;
        crate::try_status!(unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, &mut *eb) });
        if r {
            crate::try_status!(unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, &mut *eb) });
        }
        if mode == 2 {
            return SiftStatus::Ok;
        }
        let start_pass = if mode == 1 { 0 } else { 1 };
        for pass in start_pass..2 {
            let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
            if !idx.is_null() {
                let qc = unsafe { pg::index_state(idx.cast()) };
                let (_, dup) = unsafe { pg::raw::memory_context_strdup(cx.cast(), qc.3, eb) };
                unsafe { *name = dup as *const c_char };
                if qc.1 {
                    if pass == 0 {
                        let (mut rd, mut sd) = (false, false);
                        let _ = unsafe {
                            crate::guard::run_ffi(eb, || {
                                sift_rs_maint_wbuf_read_due_idx(idx.cast(), &mut rd)
                            })
                        };
                        if !rd {
                            let _ = unsafe {
                                crate::guard::run_ffi(eb, || {
                                    sift_rs_maint_wbuf_share_due_idx(idx.cast(), &mut sd)
                                })
                            };
                        }
                        if rd || sd {
                            let mut sg = 0u64;
                            let _ = unsafe {
                                crate::guard::run_ffi(eb, || {
                                    sift_rs_cwbuf_seal(idx.cast(), true, &mut sg)
                                })
                            };
                        }
                    } else {
                        let mut fd = false;
                        let _ = unsafe {
                            crate::guard::run_ffi(eb, || sift_rs_col_fold_due(idx.cast(), &mut fd))
                        };
                        if fd {
                            let fs = unsafe { sift_cpg_now_ts() };
                            let mut rem = 0u64;
                            let st = unsafe {
                                crate::guard::run_ffi(eb, || {
                                    sift_rs_col_fold_marks(idx.cast(), &mut rem)
                                })
                            };
                            if st != SiftStatus::Ok {
                                unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
                                return st;
                            }
                            if rem > 0 {
                                let _ = unsafe {
                                    sift_cpg_log_maint(
                                        idx.cast(),
                                        c"folded the marks of the log into".as_ptr(),
                                        fs,
                                        rem as i64,
                                        -1,
                                        eb,
                                    )
                                };
                                unsafe { pg::raw::worker_ok(idx.cast(), 3, fs, eb) };
                            }
                        }
                    }
                }
                unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
            }
            crate::pg_value!(unsafe { pg::raw::commit_transaction_command(eb) });
        }
        return SiftStatus::Ok;
    }
    let ws = unsafe { &mut *arg };
    let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
    if !idx.is_null() {
        let qc = unsafe { pg::index_state(idx.cast()) };
        if qc.1 {
            let began = unsafe { sift_cpg_now_ts() };
            let (_, dup) = unsafe { pg::raw::memory_context_strdup(cx.cast(), qc.3, eb) };
            unsafe { *name = dup as *const c_char };
            let (st, pc) = unsafe { pg::raw::mops_promote(idx.cast(), eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
                return st;
            }
            if (pc as i64) > 0 {
                ws.res = 1;
                unsafe {
                    pg::raw::worker_ok(
                        idx.cast(),
                        crate::bm25::pg_b::maint::SIFT_JOB_PROMOTE.into(),
                        began,
                        eb,
                    )
                };
            } else {
                let (st, mc) = unsafe { pg::raw::mops_merge_step(idx.cast(), eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
                    return st;
                }
                if mc != 0 {
                    ws.res = 1;
                    unsafe {
                        pg::raw::worker_ok(
                            idx.cast(),
                            sift_abi::engine::JOB_MERGE.into(),
                            began,
                            eb,
                        )
                    };
                } else {
                    let mut got = false;
                    let st_lk = unsafe { sift_cpg_maint_lock(idx.cast(), false, &mut got, eb) };
                    if st_lk != SiftStatus::Ok || !got {
                        ws.res = 3;
                    } else {
                        let _ = unsafe { sift_cpg_maint_unlock(idx.cast(), eb) };
                        if ws.last && ws.worked {
                            unsafe { pg::raw::mops_cut_free_end(idx.cast(), eb) };
                        }
                    }
                }
            }
        }
        unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
    }
    unsafe { pg::raw::commit_transaction_command(eb).0 }
}
