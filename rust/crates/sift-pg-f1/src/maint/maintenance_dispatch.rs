use super::maintenance_hooks::*;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_lock_page, sift_cpg_log_maint,
    sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_xid_state, sift_host_pg_mcxt_delete,
};
use crate::common::host_out;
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
use sift_host::SiftError;
use sift_pg_base::host_result;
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
) -> Result<(*mut DvWalkState, *mut c_void), SiftError> {
    unsafe {
        let dv_st = host_out(ptr::null_mut(), |o, eb| dv_settle_begin_rs(index, o, eb))?;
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
        if let Err(e) =
            pg::run(|eb| pg::raw::tomb_walk_begin((&raw mut (*ws).walk).cast(), log, eb))
        {
            let _ = host_result!(dv_settle_end_rs(dv_st));
            drop(Box::from_raw(ws));
            return Err(e);
        }
        Ok((ws, (*dv_st).rs))
    }
}
pub(crate) struct AdoptPrepOut {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) old_cx: *mut HostMemCtx,
    pub(crate) scx: *mut HostMemCtx,
    pub(crate) ready: bool,
    pub(crate) segs: *mut SiftSegEntry,
    pub(crate) nsegs: c_int,
    pub(crate) snap: *mut c_void,
    pub(crate) oid: u32,
    pub(crate) ver: u64,
}
pub(crate) unsafe fn adopt_prep(
    index: *mut HostRel,
    tried_idx: u32,
    tried_ver: u64,
) -> Result<AdoptPrepOut, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let mut eb = SiftErrBuf::default();
        let cx = crate::leaf::helpers::cpg_mcxt_create_child(
            cur,
            c"sift_col adopt partitions",
            true,
            &mut eb,
        )
        .map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        let old = sift_cpg_mcxt_switch(cx);
        let mut out = AdoptPrepOut {
            cx,
            old_cx: old,
            scx: ptr::null_mut(),
            ready: false,
            segs: ptr::null_mut(),
            nsegs: 0,
            snap: ptr::null_mut(),
            oid: 0,
            ver: 0,
        };
        let q = crate::leaf::helpers::maintenance_index_info(index);
        if q.8 && q.9 && pg::rows_test_no_track().3 {
            let snap = host_out(ptr::null_mut(), |o, eb| {
                sift_rs_col_dir_read(index, 0, false, ptr::null(), o, eb)
            })?;
            host_result!(maint_use_partitions_rs(snap.cast()))?;
            let ver = (*snap.cast::<crate::store::ops::CSiftDirSnapshot>()).version;
            let myoid = sift_cpg_rel_oid(index);
            if MAINT_PART_KB.load(core::sync::atomic::Ordering::Relaxed) != 0
                && !(tried_idx == myoid && tried_ver == u64::from(ver))
                && pg::run(|eb| pg::raw::dir_parts_read(index.cast(), snap.cast(), eb))?.0 == 0
            {
                let cxc = pg::run(|eb| pg::raw::maint_segment_cx(eb))?;
                let mut nsegs = 0;
                out.segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
                out.scx = ptr::with_exposed_provenance_mut(cxc as usize);
                out.snap = snap.cast();
                out.nsegs = nsegs;
                out.oid = myoid;
                out.ver = u64::from(ver);
                out.ready = true;
            }
        }
        Ok(out)
    }
}
pub(crate) unsafe fn adopt_commit(
    index: *mut HostRel,
    snap: *mut c_void,
    idx: &[c_int],
    los: &[SiftBound],
    np: usize,
) -> Result<(), SiftError> {
    unsafe {
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let mut gens = vec![0u64; np.max(1)];
        let mut neu = vec![SiftSegEntry::default(); np.max(1)];
        let mut lo_buf = vec![[0u8; 40]; np.max(1)];
        for k in 0..np {
            let mut em = SiftBound::default();
            sift_bound_clear(&mut em);
            neu[k] = *segs.add(idx[k] as usize);
            gens[k] = neu[k].seg_gen;
            let src_b = if k == 0 {
                &raw const em
            } else {
                &raw const los[k]
            };
            sift_bound_pack(src_b, lo_buf[k].as_mut_ptr());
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
        host_result!(ma.apply(index))
    }
}
pub(crate) unsafe fn dv_fold_begin(
    index: *mut HostRel,
    log: *mut HostF1Log,
    hz: u32,
    newest: u32,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::wal_snapshot_conflict(index.cast(), u64::from(newest), eb))?;
        let (ws, rs) = open_dv_walk_state(index, log, hz)?;
        Ok((ws.cast(), rs))
    }
}
pub(crate) struct DvWalkRec {
    pub(crate) rec: *mut c_void,
    pub(crate) generation: u64,
    pub(crate) part: u32,
    pub(crate) row_lo: u32,
    pub(crate) span: u32,
    pub(crate) count: u32,
    pub(crate) aborted: bool,
}
pub(crate) unsafe fn dv_walk_next(
    state: *mut c_void,
    foldable_only: bool,
) -> Result<Option<DvWalkRec>, SiftError> {
    unsafe {
        let ws = &mut *state.cast::<DvWalkState>();
        loop {
            let nc = pg::run(|eb| {
                pg::raw::tomb_walk_next_rec(
                    (&raw mut ws.walk).cast(),
                    ws.buf.as_mut_ptr().cast(),
                    eb,
                )
            })?;
            let e = nc.0 as usize as *mut SiftTombC;
            let n = nc.1 as u32;
            if e.is_null() {
                return Ok(None);
            }
            let exid = (*e).xid;
            if n == 1
                || (foldable_only
                    && !(exid >= 3
                        && crate::maint::fold_hooks::xid_precedes(exid, ws.hz)
                        && sift_cpg_xid_state(exid) == SIFT_XID_COMMITTED as i32))
            {
                continue;
            }
            let rec = (*ws.st).rec;
            ws.cur = e;
            ws.cur_n = n;
            sift_dv_decode(e.cast(), n, rec.cast());
            let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
            return Ok(Some(DvWalkRec {
                rec: rec.cast(),
                generation: r.generation,
                part: r.desc.part,
                row_lo: r.desc.row_lo,
                span: r.desc.span,
                count: r.desc.count,
                aborted: r.xid >= 3 && sift_cpg_xid_state(r.xid) == SIFT_XID_ABORTED as i32,
            }));
        }
    }
}
pub(crate) unsafe fn end_dv_walk(
    state: *mut c_void,
    cleared: u64,
    fold: bool,
) -> Result<(), SiftError> {
    unsafe {
        let ws = Box::from_raw(state.cast::<DvWalkState>());
        let end_r =
            pg::run(|eb| pg::raw::tomb_walk_end((&raw const ws.walk).cast_mut().cast(), eb));
        let _ = host_result!(dv_settle_end_rs(ws.st));
        end_r?;
        if fold && cleared > 0 {
            pg::run(|eb| {
                pg::raw::directory_change(
                    ws.index.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    false,
                    eb,
                )
            })?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn dv_rekey_begin(
    index: *mut HostRel,
) -> Result<Option<(*mut c_void, *mut c_void)>, SiftError> {
    unsafe {
        host_result!(sift_cpg_lock_page(
            index,
            SIFT_TOMB_LOCK_BLKNO,
            EXCLUSIVE_LOCK
        ))?;
        let log = pg::run(|eb| pg::raw::col_log_header(false, index.cast(), eb))?;
        if log.is_null() {
            return Ok(None);
        }
        let mut ch = crate::track::SiftTombChanC::default();
        if pg::dvecs(log, (&raw mut ch).cast()).0 == 0 {
            return Ok(None);
        }
        let (ws, rs) = open_dv_walk_state(index, log, 0)?;
        Ok(Some((ws.cast(), rs)))
    }
}
pub(crate) unsafe fn dv_rekey_emit_move(
    state: *mut c_void,
    gen2: u64,
    unit2: u32,
) -> Result<(), SiftError> {
    unsafe {
        let ws = &mut *state.cast::<DvWalkState>();
        let mut cp = vec![SiftTombC::default(); ws.cur_n as usize];
        ptr::copy_nonoverlapping(ws.cur, cp.as_mut_ptr(), ws.cur_n as usize);
        sift_dv_rekey_slots(cp.as_mut_ptr().cast(), ws.cur_n, gen2, unit2);
        pg::tomb_append_many(
            ws.index.cast(),
            ws.log,
            cp.as_mut_ptr().cast(),
            i64::from(ws.cur_n),
        )
    }
}
pub(crate) unsafe fn dv_rekey_emit_keys(state: *mut c_void, keys: &[u64]) -> Result<(), SiftError> {
    unsafe {
        let ws = &mut *state.cast::<DvWalkState>();
        let rec = (*ws.st).rec;
        let rxid = ptr::read_unaligned(rec.add(8).cast::<u32>());
        let rcid = ptr::read_unaligned(rec.add(12).cast::<u32>());
        let mut mk: Vec<SiftTombC> = keys
            .iter()
            .map(|&key| SiftTombC {
                key,
                xid: rxid,
                cid: rcid,
                succ: 0,
                kind: SIFT_TOMB_DELETE as u16,
                flags: 0,
                seq: 0,
            })
            .collect();
        pg::tomb_append_many(
            ws.index.cast(),
            ws.log,
            mk.as_mut_ptr().cast(),
            keys.len() as i64,
        )
    }
}
pub(crate) unsafe fn net_refresh_begin(
    index: *mut HostRel,
) -> Result<
    Option<(
        *mut HostMemCtx,
        *mut SiftSegEntry,
        c_int,
        *mut sift_abi::handles::SiftDirSnapshot,
    )>,
    SiftError,
> {
    unsafe {
        if pg::recovery_in_progress() != 0
            || pg::relpersistence(index.cast()) != 0
            || !pg::rows_test_no_track().4
        {
            return Ok(None);
        }
        let mut eb = SiftErrBuf::default();
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = cpg_dir_read(index, &mut eb).map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        let cxc = pg::run(|eb| pg::raw::maint_segment_cx(eb))?;
        Ok(Some((cxc.cast(), segs, nsegs, snap)))
    }
}
pub(crate) unsafe fn reap_overflow_begin(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<
    Option<(
        *mut HostMemCtx,
        *mut SiftSegEntry,
        *mut c_int,
        c_int,
        *mut c_void,
        *mut c_void,
    )>,
    SiftError,
> {
    unsafe {
        if pg::run(|eb| pg::raw::col_leaf_stats(index.cast(), eb))? == 0 {
            return Ok(None);
        }
        let fc = pg::run(|eb| pg::raw::table_index_fetch_begin(heap.cast(), eb))?;
        let scan = ptr::with_exposed_provenance_mut(fc.0 as usize);
        let slot = host_out(ptr::null_mut(), |o, eb| {
            crate::col::pg_prim::sift_cpg_slot_create(heap, o, eb)
        })?;
        let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(heap, o, eb))?;
        let mut eb = SiftErrBuf::default();
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = cpg_dir_read(index, &mut eb).map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        let ord_p = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(
                ptr::null_mut(),
                (nsegs.max(1) as usize) * size_of::<c_int>(),
                false,
                o,
                eb,
            )
        })?;
        let scx = pg::run(|eb| pg::raw::maint_segment_cx(eb))? as *mut HostMemCtx;
        let h = Box::into_raw(Box::new(HeapDeadRs {
            scan,
            slot: slot.cast(),
            nblocks,
            _pad: 0,
            snap: snap.cast(),
            ord: ord_p.cast(),
            scx,
        }));
        let n = crate::table::col::live::sift_rs_dir_clear_order(segs.cast(), nsegs, ord_p.cast());
        Ok(Some((scx, segs, ord_p.cast(), n, fc.1, h.cast())))
    }
}
pub(crate) unsafe fn reap_overflow_end(state: *mut c_void) {
    unsafe {
        let h = Box::from_raw(state.cast::<HeapDeadRs>());
        let _ = host_result!(sift_host_pg_mcxt_delete(h.scx));
        crate::col::pg_prim::sift_cpg_slot_drop(h.slot);
        let _ = pg::run(|eb| pg::raw::table_index_fetch_end(h.scan.cast(), eb));
        sift_cpg_pfree(h.ord.cast());
        sift_cpg_dir_free(h.snap.cast());
    }
}
pub(crate) unsafe fn roots_check_commit(
    index: *mut HostRel,
    heap: *mut HostRel,
    gens: &mut [u64],
    nd: u64,
) -> Result<(), SiftError> {
    unsafe {
        let st_ts = sift_cpg_now_ts();
        let found = pg::maint_atttypid(index.cast()) != 0
            && pg::run(|eb| pg::raw::run_in_subxact(index.cast(), heap.cast(), eb))? != 0;
        if !found {
            let mut rg = RootsG {
                gens: gens.as_mut_ptr(),
                n: gens.len() as c_int,
            };
            let mut ma = DirMutArg {
                kind: 3,
                data: (&raw mut rg).cast(),
            };
            host_result!(ma.apply(index))?;
            host_result!(sift_cpg_log_maint(
                index,
                c"flagged the string roots of".as_ptr(),
                st_ts,
                nd as i64,
                0,
            ))?;
        }
        Ok(())
    }
}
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
