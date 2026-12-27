//! Rust orchestration for Format 1 maintenance ops (`sift_cpg_mnt_op`,
//! `sift_cpg_mnt_*` callbacks, `sift_col_dv_settle_*`, `sift_col_net_write`,
//! `r3_rebaseline_step`, `sift_rs_maint_worker_step`) moved out of `f1_pg_maint.c`
//! and `f1_pg_maint_fold.c`.

use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use core::mem::size_of;
use core::ptr;
use std::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_lock_page, sift_cpg_log_maint,
    sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_xid_state, sift_host_pg_mcxt_delete,
};
use crate::dml::tomb_dv::{sift_dv_decode, sift_dv_rekey_slots};

use crate::leaf::segment_callbacks::sift_r3_dir_segs;
use crate::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::maint::maint_part_kb;
use crate::maint::merge_driver::{
    sift_rs_maint_wbuf_read_due_idx, sift_rs_maint_wbuf_share_due_idx,
};
use crate::seg::seg_core_exports::sift_rs_col_dir_read;
use crate::track::SiftTombC;
use crate::wbuf::pending::sift_rs_cwbuf_seal;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_clear, sift_bound_pack};

use super::maintenance_hooks::*;

#[repr(C)]
struct R3HeapDeadRs {
    scan: *mut c_void,
    slot: *mut c_void,
    nblocks: u32,
    _pad: u32,
    snap: *mut c_void,
    ord: *mut c_int,
    scx: *mut HostMemCtx,
}
use super::worker_dispatch::{
    mnt_op_build_merge, mnt_op_promote_commit, mnt_op_promote_post, mnt_op_promote_prep,
    mnt_op_track_step,
};

unsafe fn open_dv_walk_state(
    index: *mut c_void,
    log: *mut c_void,
    hz: u32,
    eb: *mut SiftErrBuf,
) -> Result<(*mut R3DvWalkState, *mut c_void), SiftStatus> {
    let mut dv_st = ptr::null_mut();
    let st = unsafe { dv_settle_begin_rs(index, &mut dv_st, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let ws = Box::into_raw(Box::new(R3DvWalkState {
        index,
        log,
        st: dv_st,
        walk: [0; SIFT_TOMB_WALK_BYTES / 8],
        buf: [SiftTombC::default(); B2_TOMB_CAP],
        cur: ptr::null_mut(),
        cur_n: 0,
        hz,
    }));
    let (st, _) = unsafe { pg::raw::tomb_walk_begin((&raw mut (*ws).walk).cast(), log, eb) };
    if st != SiftStatus::Ok {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { dv_settle_end_rs(dv_st, &mut eb2) };
        unsafe { drop(Box::from_raw(ws)) };
        return Err(st);
    }
    Ok((ws, unsafe { (*dv_st).rs }))
}

pub(crate) unsafe fn sift_cpg_mnt_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        1 => {
            let index = cr.p[0];
            let cur = unsafe { sift_cpg_mcxt_current() };
            let cx = match unsafe {
                crate::leaf::helpers::cpg_mcxt_create_child(
                    cur.cast(),
                    c"sift_col adopt partitions",
                    true,
                    eb,
                )
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            cr.p[4] = cx.cast();
            cr.p[5] = old.cast();
            cr.p[1] = ptr::null_mut();
            cr.b[0] = false;
            let q = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
            let q2 = unsafe { pg::rows_test_no_track() };
            if q.8 && q.9 && q2.3 {
                let mut snap = ptr::null_mut();
                let st =
                    unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                crate::try_status!(unsafe { maint_use_partitions_rs(snap, eb) });
                let ver =
                    unsafe { (*snap.cast::<crate::store::store_ops::CSiftDirSnapshot>()).version };
                let myoid = unsafe { sift_cpg_rel_oid(index) };
                if maint_part_kb.load(core::sync::atomic::Ordering::Relaxed) != 0
                    && !(cr.u[0] as u32 == myoid && cr.u[1] == u64::from(ver))
                {
                    let pc = crate::pg_value!(unsafe { pg::raw::dir_parts_read(index, snap, eb) });
                    if pc.0 == 0 {
                        let cxc = crate::pg_value!(unsafe { pg::raw::maint_segment_cx(eb) });
                        let mut nsegs = 0;
                        let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
                        cr.p[0] = segs.cast();
                        cr.p[1] = cxc as usize as *mut c_void;
                        cr.p[2] = snap;
                        cr.i[0] = i64::from(nsegs);
                        cr.u[0] = u64::from(myoid);
                        cr.u[1] = u64::from(ver);
                        cr.b[0] = true;
                    }
                }
            }
            SiftStatus::Ok
        }
        2 => {
            let index = cr.p[0];
            let snap = cr.p[1];
            let idx = cr.p[2].cast::<c_int>();
            let los = cr.p[3].cast::<SiftBound>();
            let np = cr.i[0] as usize;
            let mut nsegs = 0;
            let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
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
            let mut a = R3Adopt {
                n: np as c_int,
                gens: gens.as_mut_ptr(),
                neu: neu.as_mut_ptr(),
                lo: lo_buf.as_mut_ptr(),
            };
            let mut ma = R3DirMutArg {
                kind: 0,
                data: (&raw mut a).cast(),
            };
            unsafe { ma.apply(index, eb) }
        }
        4 => {
            let index = cr.p[0];
            let log = cr.p[1];
            let _wc =
                crate::pg_value!(unsafe { pg::raw::wal_snapshot_conflict(index, cr.u[1], eb) });
            let (ws, rs) = match unsafe { open_dv_walk_state(index, log, cr.u[0] as u32, eb) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            cr.p[2] = ws.cast();
            cr.p[3] = rs;
            SiftStatus::Ok
        }
        5 => {
            let ws = unsafe { &mut *cr.p[0].cast::<R3DvWalkState>() };
            let foldable_only = cr.b[0];
            cr.b[0] = false;
            loop {
                let nc = crate::pg_value!(unsafe {
                    pg::raw::tomb_walk_next_rec(
                        (&raw mut ws.walk).cast(),
                        ws.buf.as_mut_ptr().cast(),
                        eb,
                    )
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
                cr.p[1] = rec.cast();
                cr.u[0] = r.generation;
                cr.u[1] = u64::from(r.desc.part);
                cr.u[2] = u64::from(r.desc.row_lo);
                cr.u[3] = u64::from(r.desc.span);
                cr.u[4] = u64::from(r.desc.count);
                cr.b[0] = true;
                cr.b[1] =
                    r.xid >= 3 && unsafe { sift_cpg_xid_state(r.xid) } == SIFT_XID_ABORTED as i32;
                break;
            }
            SiftStatus::Ok
        }
        6 | 9 => {
            let ws = unsafe { Box::from_raw(cr.p[0].cast::<R3DvWalkState>()) };
            let (st, _) =
                unsafe { pg::raw::tomb_walk_end((&raw const ws.walk).cast_mut().cast(), eb) };
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { dv_settle_end_rs(ws.st, &mut eb2) };
            if st != SiftStatus::Ok {
                return st;
            }
            if op == 6 && cr.u[0] > 0 {
                return unsafe {
                    pg::raw::directory_change(
                        ws.index,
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
        }
        7 => {
            let index = cr.p[0];
            let st = unsafe { sift_cpg_lock_page(index, SIFT_TOMB_LOCK_BLKNO, EXCLUSIVE_LOCK, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let lc = crate::pg_value!(unsafe { pg::raw::col_log_header(false, index, eb) });
            let log = lc;
            let has_dv = if log.is_null() {
                false
            } else {
                let mut ch = crate::track::SiftTombChanC::default();

                unsafe { pg::dvecs(log, (&raw mut ch).cast()).0 > 0 }
            };
            cr.b[0] = has_dv;
            if has_dv {
                let (ws, rs) = match unsafe { open_dv_walk_state(index, log, 0, eb) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                cr.p[1] = ws.cast();
                cr.p[2] = rs;
            }
            SiftStatus::Ok
        }
        8 => {
            let ws = unsafe { &mut *cr.p[0].cast::<R3DvWalkState>() };
            if cr.b[0] {
                let mut cp = vec![SiftTombC::default(); ws.cur_n as usize];
                unsafe {
                    ptr::copy_nonoverlapping(ws.cur, cp.as_mut_ptr(), ws.cur_n as usize);
                    sift_dv_rekey_slots(cp.as_mut_ptr().cast(), ws.cur_n, cr.u[0], cr.u[1] as u32);
                }
                unsafe {
                    pg::raw::tomb_append_many(
                        ws.index,
                        ws.log,
                        cp.as_mut_ptr().cast(),
                        i64::from(ws.cur_n),
                        eb,
                    )
                }
                .0
            } else {
                let at = cr.p[1].cast::<u64>();
                let rec = unsafe { (*ws.st).rec };
                let (rxid, rcid) = unsafe {
                    (
                        ptr::read_unaligned(rec.add(8).cast::<u32>()),
                        ptr::read_unaligned(rec.add(12).cast::<u32>()),
                    )
                };
                let nm = cr.u[0] as usize;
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
                        ws.index,
                        ws.log,
                        mk.as_mut_ptr().cast(),
                        nm as i64,
                        eb,
                    )
                }
                .0
            }
        }
        10 => {
            let index = cr.p[0];

            let in_rec = unsafe { pg::recovery_in_progress() != 0 };
            let is_temp = unsafe { pg::relpersistence(index) != 0 };
            let q2 = unsafe { pg::rows_test_no_track() };
            cr.b[0] = !(in_rec || is_temp || !q2.4);
            if cr.b[0] {
                let CpgDirRead {
                    snap, segs, nsegs, ..
                } = match unsafe { cpg_dir_read(index, eb) } {
                    Ok(d) => d,
                    Err(st) => return st,
                };
                let cxc = crate::pg_value!(unsafe { pg::raw::maint_segment_cx(eb) });
                cr.p[0] = cxc;
                cr.p[1] = segs.cast();
                cr.p[2] = snap;
                cr.i[0] = i64::from(nsegs);
            }
            SiftStatus::Ok
        }
        12 => {
            let (index, heap) = (cr.p[0], cr.p[1]);
            let oc = crate::pg_value!(unsafe { pg::raw::col_leaf_stats(index, eb) });
            cr.b[0] = oc != 0;
            if cr.b[0] {
                let fc = crate::pg_value!(unsafe { pg::raw::table_index_fetch_begin(heap, eb) });
                let scan = fc.0 as usize as *mut c_void;
                let dead_cb = fc.1;
                let mut slot = ptr::null_mut();
                crate::try_status!(unsafe {
                    crate::col::pg_prim::sift_cpg_slot_create(heap, &mut slot, eb)
                });
                let mut nblocks = 0u32;
                let st = unsafe { sift_cpg_rel_nblocks(heap, &mut nblocks, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let CpgDirRead {
                    snap, segs, nsegs, ..
                } = match unsafe { cpg_dir_read(index, eb) } {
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
                let h = Box::into_raw(Box::new(R3HeapDeadRs {
                    scan,
                    slot,
                    nblocks,
                    _pad: 0,
                    snap,
                    ord: ord_p.cast(),
                    scx,
                }));
                let n = unsafe {
                    crate::table::col::live::sift_rs_dir_clear_order(
                        segs.cast(),
                        nsegs,
                        ord_p.cast(),
                    )
                };
                cr.p[0] = scx.cast();
                cr.p[1] = segs.cast();
                cr.p[2] = ord_p;
                cr.p[3] = dead_cb;
                cr.p[4] = h.cast();
                cr.i[0] = i64::from(n);
            }
            SiftStatus::Ok
        }
        13 => {
            let h = unsafe { Box::from_raw(cr.p[0].cast::<R3HeapDeadRs>()) };
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { sift_host_pg_mcxt_delete(h.scx, &mut eb2) };
            unsafe { crate::col::pg_prim::sift_cpg_slot_drop(h.slot) };
            unsafe { pg::raw::table_index_fetch_end(h.scan, &mut eb2) };
            unsafe {
                sift_cpg_pfree(h.ord.cast());
                sift_cpg_dir_free(h.snap);
            }
            SiftStatus::Ok
        }
        14 => {
            let (index, heap, gens, ngens, nd) = (
                cr.p[0],
                cr.p[1],
                cr.p[2].cast::<u64>(),
                cr.i[0] as c_int,
                cr.u[0],
            );
            let st_ts = unsafe { sift_cpg_now_ts() };

            let has_j = unsafe { pg::maint_atttypid(index) != 0 };
            let mut found = false;
            if has_j {
                let rc = crate::pg_value!(unsafe { pg::raw::run_in_subxact(index, heap, eb) });
                found = rc != 0;
            }
            if !found {
                let mut rg = R3RootsG { gens, n: ngens };
                let mut ma = R3DirMutArg {
                    kind: 3,
                    data: (&raw mut rg).cast(),
                };

                crate::try_status!(unsafe { ma.apply(index, eb) });
                return unsafe {
                    sift_cpg_log_maint(
                        index,
                        c"flagged the string roots of".as_ptr(),
                        st_ts,
                        nd as i64,
                        0,
                        eb,
                    )
                };
            }
            SiftStatus::Ok
        }
        15 => unsafe { mnt_op_promote_prep(cr, eb) },
        16 => unsafe { mnt_op_promote_post(cr, eb) },
        17 => unsafe { mnt_op_promote_commit(cr, eb) },
        18 => unsafe { mnt_op_build_merge(cr, eb) },
        19 => unsafe { mnt_op_track_step(cr, eb) },
        _ => unsafe { super::worker_dispatch::sift_cpg_mnt_op_hi(op, c, eb) },
    }
}

pub(crate) unsafe fn run_worker_body_rs(
    arg: *mut c_void,
    cx: *mut c_void,
    name_slot: *mut c_void,
    indexoid: u32,
    mode: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = cx.cast::<HostMemCtx>();
    let name = name_slot.cast::<*const c_char>();
    if mode == 2 || mode == 0 || mode == 1 {
        let mut r = false;
        crate::try_status!(unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, eb) });
        if r {
            crate::try_status!(unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, eb) });
        }
        if mode == 2 {
            return SiftStatus::Ok;
        }
        let start_pass = if mode == 1 { 0 } else { 1 };
        for pass in start_pass..2 {
            let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
            if !idx.is_null() {
                let qc = unsafe { pg::index_state(idx) };
                let (_, dup) = unsafe { pg::raw::memory_context_strdup(cx.cast(), qc.3, eb) };
                unsafe { *name = dup as *const c_char };
                if qc.1 {
                    if pass == 0 {
                        let (mut rd, mut sd) = (false, false);
                        let _ = unsafe { sift_rs_maint_wbuf_read_due_idx(idx, &mut rd, eb) };
                        if !rd {
                            let _ = unsafe { sift_rs_maint_wbuf_share_due_idx(idx, &mut sd, eb) };
                        }
                        if rd || sd {
                            let mut sg = 0u64;
                            let _ = unsafe { sift_rs_cwbuf_seal(idx, true, &mut sg, eb) };
                        }
                    } else {
                        let mut fd = false;
                        let _ = unsafe { sift_rs_col_fold_due(idx, &mut fd, eb) };
                        if fd {
                            let fs = unsafe { sift_cpg_now_ts() };
                            let mut rem = 0u64;
                            let st = unsafe { sift_rs_col_fold_marks(idx, &mut rem, eb) };
                            if st != SiftStatus::Ok {
                                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                                return st;
                            }
                            if rem > 0 {
                                let _ = unsafe {
                                    sift_cpg_log_maint(
                                        idx,
                                        c"folded the marks of the log into".as_ptr(),
                                        fs,
                                        rem as i64,
                                        -1,
                                        eb,
                                    )
                                };
                                unsafe { pg::raw::worker_ok(idx, 3, fs, eb) };
                            }
                        }
                    }
                }
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            }
            crate::pg_value!(unsafe { pg::raw::commit_transaction_command(eb) });
        }
        return SiftStatus::Ok;
    }
    let ws = unsafe { &mut *arg.cast::<WorkerStepArg>() };
    let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
    if !idx.is_null() {
        let qc = unsafe { pg::index_state(idx) };
        if qc.1 {
            let began = unsafe { sift_cpg_now_ts() };
            let (_, dup) = unsafe { pg::raw::memory_context_strdup(cx.cast(), qc.3, eb) };
            unsafe { *name = dup as *const c_char };
            let (st, pc) = unsafe { pg::raw::mops_promote(idx, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                return st;
            }
            if (pc as i64) > 0 {
                ws.res = 1;
                unsafe { pg::raw::worker_ok(idx, 0, began, eb) };
            } else {
                let (st, mc) = unsafe { pg::raw::mops_merge_step(idx, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                    return st;
                }
                if mc != 0 {
                    ws.res = 1;

                    unsafe { pg::raw::worker_ok(idx, 1, began, eb) };
                } else {
                    let st_lk = unsafe { sift_cpg_maint_lock(idx, false, eb) };
                    if st_lk != SiftStatus::Ok {
                        ws.res = 3;
                    } else {
                        let _ = unsafe { sift_cpg_maint_unlock(idx, eb) };
                        if ws.last && ws.worked {
                            unsafe { pg::raw::mops_cut_free_end(idx, eb) };
                        }
                    }
                }
            }
        }
        unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
    }

    unsafe { pg::raw::commit_transaction_command(eb).0 }
}
