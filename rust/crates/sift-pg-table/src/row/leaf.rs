use crate::cd::delta_events::sift_epq_ack_record;
use crate::cd::epq::{CSiftColDeltaLast, sift_epq_ack_drop};
use crate::cd::orch::{sift_col_delta_latest_of, sift_tbl_cd_modify_verdict_into};
#[cfg(feature = "testing")]
use crate::common::SEC_TID_HASH;
use crate::common::SIFT_PD_TID_SUCC;
use crate::common::{SIFT_PD_TID_MASK, TM_DELETED, TM_OK};
#[cfg(feature = "testing")]
use crate::common::{pg_strdup_in, tbl_pg_ptr};
use crate::f2::api_cache::{sift_tbl_f2_delta_visible, sift_tbl_f2_vis_begin};
use crate::f2::chain_cache::sift_rs_pend_del_log;
use crate::f2::leaf::{Q_ROW_TMFD_APPLY, TransactionIdDidAbort, tbl_q};
use crate::host::sift_plan_cache_get;
#[cfg(feature = "testing")]
use crate::host::sift_r3_part_open;
use crate::host::{
    sift_dv_find, sift_f2_gbuf_unref, sift_f2_locate_checked, sift_f2_manifest_meta,
    sift_horizon_read_unguard,
};
use crate::host::{sift_f2_gbuf_hold, sift_horizon_read_guard};
use crate::host::{sift_part_section, sift_r3_part_read_section_bytes};
use crate::host::{
    sift_r3_pin_dv_granule, sift_stage_find_delete, sift_vis_deleted, store_open_impl,
};
use crate::host::{sift_r3_stage_find_insert, sift_r3_stage_flush, sift_r3_stage_holds_in};
use crate::leaf::cache::{
    sift_pend_del_log_count, sift_pend_del_log_newest, sift_pend_del_log_prev,
    sift_pend_del_log_rec,
};
use crate::leaf::cd_exec::{
    CSiftColDeltaOps as CColDeltaOps, CSiftColDeltaWriters as CColDeltaWriters,
    sift_col_delta_ops_init, sift_col_delta_writers_of,
};
use crate::lock::api::sift_tbl_rowlock_peek;
use crate::row::orch::{CRowOp, sift_row_dead_to_all, sift_row_state_result};
use crate::row::state::SiftRowStateC;
use crate::types::{CGbufPtr, CSiftF2Loc, CSiftTblVis};
use crate::types::{CSiftF2PartPin, CSiftPart};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::fmt::Write as _;
use core::ptr;
use sift_abi::ffi::CRelFileLocator as RelFileLocator;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_base::abi::consts_shared::SEC_GRANULES;
use sift_pg_base::abi::consts_shared::SEC_ROW_PACK;
use sift_pg_base::abi::consts_shared::SIFT_PD_TID_UPDATED;
use sift_pg_base::pg::externs::sift_host_pg_mcxt_delete;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CRowVerEntry {
    xmin: u32,
    cmin: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CColDeltaVerdict {
    result: c_int,
    xmax: u32,
    cmax: u32,
    acked: bool,
    _pad: [u8; 3],
}
#[cfg(feature = "testing")]
const SIFT_F2_GATE_ROW_STATE: i32 = 35;
#[inline]
fn newer_deleter(xmax: u32) -> bool {
    xmax != 0 && !unsafe { TransactionIdDidAbort(xmax) }
}
#[inline]
fn err_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st.is_ok() {
        Ok(())
    } else {
        Err(SiftError::from_err_buf(st, eb))
    }
}
#[inline]
fn rel_locator(rel: *mut HostRel) -> Result<RelFileLocator, SiftError> {
    let a = crate::f2::leaf_fast::locator(rel.cast())?;
    Ok(RelFileLocator {
        spc_oid: a.tablespace as u32,
        db_oid: a.database as u32,
        rel_number: a.number as u32,
    })
}
fn read_state_inner(
    rel: *mut HostRel,
    tid: u64,
    loc_p: *const c_void,
    rs: &mut SiftRowStateC,
) -> Result<(), SiftError> {
    unsafe {
        *rs = crate::row::state::SiftRowStateC::default();
        let loc = &*loc_p.cast::<CSiftF2Loc>();
        let gb = CGbufPtr(loc.gb.cast());
        rs.found = true;
        rs.part_id = loc.entry.part_id;
        {
            let is_frozen = *gb.is_all_frozen_mut();
            let is_single = *gb.is_single_xact_mut();
            if is_frozen {
                rs.xmin = FROZEN_XID;
                rs.cmin = if is_single { *gb.single_cmin_mut() } else { 0 };
            } else if is_single {
                rs.xmin = *gb.single_xmin_mut();
                rs.cmin = *gb.single_cmin_mut();
            } else {
                let vers = *loc.gb.byte_add(248).cast::<*const CRowVerEntry>();
                let v = *vers.add(usize::from(loc.row));
                rs.xmin = v.xmin;
                rs.cmin = v.cmin;
            }
            let pin = gb.pin().0.cast::<CSiftF2PartPin>();
            if !pin.is_null() {
                let d = &(*pin).desc;
                if d.dv_blk != INVALID_BLOCK_NUMBER
                    && (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
                    && u64::from_ne_bytes(d._rest[0..8].try_into().unwrap_or([0; 8])) > 0
                {
                    (*pin).dv_current = false;
                }
                let mut dvg = ptr::null();
                let mut eb = SiftErrBuf::default();
                err_st(
                    crate::guard::run_ffi(&mut eb, || {
                        sift_r3_pin_dv_granule(rel, pin.cast(), gb.granule_id(), &mut dvg)
                    }),
                    &eb,
                )?;
                if !dvg.is_null() {
                    let mut dead = false;
                    let e = sift_dv_find(dvg, loc.row, &mut dead);
                    if dead {
                        let dv_xmax = (*e).xmax;
                        if dv_xmax == 0 {
                            rs.xmax = FROZEN_XID;
                        } else if newer_deleter(dv_xmax) {
                            rs.xmax = dv_xmax;
                            rs.cmax = (*e).cmax;
                        }
                    }
                }
            }
            let mut log = ptr::null();
            let mut eb = SiftErrBuf::default();
            err_st(
                crate::guard::run_ffi(&mut eb, || {
                    sift_rs_pend_del_log(
                        rel,
                        (&raw const loc.entry).cast(),
                        loc.captured_version,
                        0,
                        &mut log,
                    )
                }),
                &eb,
            )?;
            if !log.is_null() {
                let mut idx = sift_pend_del_log_newest(log, tid);
                let count = sift_pend_del_log_count(log);
                while idx >= 0 {
                    let r = &*sift_pend_del_log_rec(log, idx);
                    let prev = sift_pend_del_log_prev(log, idx);
                    if newer_deleter(r.xmax) {
                        let (mut paired, mut succ) = (false, 0u64);
                        if (r.tid & SIFT_PD_TID_UPDATED) != 0 && idx + 1 < count {
                            let nxt = &*sift_pend_del_log_rec(log, idx + 1);
                            if (nxt.tid & SIFT_PD_TID_SUCC) != 0 {
                                paired = true;
                                succ = nxt.tid & SIFT_PD_TID_MASK;
                            }
                        }
                        rs.xmax = r.xmax;
                        rs.cmax = r.cmax;
                        rs.has_succ = paired;
                        rs.succ = succ;
                        break;
                    }
                    idx = prev;
                }
            }
            let (mut sxm, mut scm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
            if sift_stage_find_delete(rel, tid, &mut sxm, &mut scm, &mut hs, &mut sc) {
                rs.xmax = sxm;
                rs.cmax = scm;
                rs.has_succ = hs;
                rs.succ = sc;
            }
        }
        Ok(())
    }
}
unsafe fn col_delta_writers_rs(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    loc: *const CSiftF2Loc,
    tid: u64,
    delta_xid: u32,
    delta_cid: u32,
) -> CColDeltaWriters {
    unsafe {
        let mut vis: CSiftTblVis = FromZeros::new_zeroed();
        let mut ops = core::mem::MaybeUninit::<CColDeltaOps>::uninit();
        sift_tbl_f2_vis_begin((&raw mut vis).cast(), rel, snap);
        sift_col_delta_ops_init(ops.as_mut_ptr(), ptr::from_mut(&mut vis).cast());
        let mut w = sift_col_delta_writers_of(rel, loc, tid, ops.as_ptr());
        if delta_xid != 0 {
            let pd = CSiftColDeltaLast {
                found: true,
                xid: delta_xid,
                cid: delta_cid,
            };
            w.newest = pd;
            if sift_tbl_f2_delta_visible((&raw mut vis).cast(), pd.xid, pd.cid) {
                w.seen = pd;
            }
        }
        w
    }
}
unsafe extern "C" fn row_cb_state(
    rel: *mut HostRel,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            read_state_inner(rel, tid, loc, &mut *arg.cast::<SiftRowStateC>())
        });
    }
}
#[repr(C)]
struct SysAttrCtxRs {
    snap: *mut sift_abi::HostSnap,
    locker: u32,
    state: SiftRowStateC,
    writers: CColDeltaWriters,
}
unsafe extern "C" fn row_cb_sysattr(
    rel: *mut HostRel,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            let ctx = &mut *arg.cast::<SysAttrCtxRs>();
            let peek = sift_tbl_rowlock_peek(rel, tid);
            ctx.locker = peek.locker;
            read_state_inner(rel, tid, loc, &mut ctx.state)?;
            ctx.writers = col_delta_writers_rs(
                rel,
                ctx.snap,
                loc.cast(),
                tid,
                peek.delta_xid,
                peek.delta_cid,
            );
            Ok(())
        });
    }
}
#[repr(C)]
struct LockedRowCtxRs {
    cid: u32,
    raised: bool,
    snap: *mut sift_abi::HostSnap,
    tmfd: *mut c_void,
    verdict: CColDeltaVerdict,
}
unsafe extern "C" fn row_cb_locked(
    rel: *mut HostRel,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            let r = &mut *arg.cast::<LockedRowCtxRs>();
            #[cfg(feature = "testing")]
            crate::leaf::sift_f2_pg_gate(SIFT_F2_GATE_ROW_STATE);
            r.verdict = CColDeltaVerdict {
                result: TM_OK,
                ..Default::default()
            };
            if r.raised {
                let mut rs = crate::row::state::SiftRowStateC::default();
                read_state_inner(rel, tid, loc, &mut rs)?;
                r.verdict.result = sift_row_state_result(&rs, r.cid, r.tmfd, tid);
            }
            if r.verdict.result == TM_OK && !r.snap.is_null() {
                sift_tbl_cd_modify_verdict_into(
                    rel.cast(),
                    loc,
                    tid,
                    r.cid,
                    r.snap.cast(),
                    (&raw mut r.verdict).cast(),
                );
                if r.verdict.result != TM_OK {
                    let _ = tbl_q(
                        Q_ROW_TMFD_APPLY,
                        r.tmfd,
                        (u64::from(r.verdict.xmax) | (u64::from(r.verdict.cmax) << 32)) as usize
                            as *const c_void,
                        (tid as i64) | (3i64 << 60),
                    );
                }
            }
            Ok(())
        });
    }
}
unsafe extern "C" fn row_cb_latest(
    rel: *mut HostRel,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        *arg.cast::<CSiftColDeltaLast>() = sift_col_delta_latest_of(rel.cast(), loc, tid);
    }
}
fn locate_checked_rs(
    rel: *mut HostRel,
    tid: u64,
    cb: unsafe extern "C" fn(*mut HostRel, u64, *const c_void, *mut c_void),
    arg: *mut c_void,
) -> Result<(bool, CSiftF2Loc), SiftError> {
    unsafe {
        let store = store_open_impl(rel)?;
        let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
        let ok = sift_f2_locate_checked(
            rel,
            store,
            tid,
            cb as *const c_void,
            arg,
            &mut loc,
            ptr::null_mut(),
        );
        Ok((ok, loc))
    }
}
pub fn row_op_impl(op: c_int, io: &mut CRowOp) -> Result<(), SiftError> {
    match op {
        1 => unsafe {
            let se = sift_part_section(io.p0.cast(), SEC_ROW_PACK);
            io.p1 = se.cast_mut().cast();
            io.u64_0 = if se.is_null() { 0 } else { (*se).len };
            io.i0 = i32::from((*io.p0.cast::<CSiftPart>()).hdr.ncols);
        },
        2 => {
            let mut eb = SiftErrBuf::default();
            let st = unsafe {
                sift_r3_part_read_section_bytes(
                    io.p0.cast(),
                    io.p1.cast(),
                    io.p2.cast(),
                    io.u64_0,
                    io.u64_1,
                    io.p3,
                    &mut eb,
                )
            };
            err_st(st, &eb)?;
        }
        3 => {
            let guarded = unsafe { sift_horizon_read_guard(io.p0.cast()) };
            let res = read_state_inner(io.p0.cast(), io.u64_0, io.p1, unsafe {
                &mut *io.p2.cast::<SiftRowStateC>()
            });
            unsafe { sift_horizon_read_unguard(io.p0.cast(), guarded) };
            res?;
        }
        4 => {
            let (ok, loc) = locate_checked_rs(io.p0.cast(), io.u64_0, row_cb_state, io.p1)?;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
            } else {
                unsafe {
                    *io.p1.cast::<SiftRowStateC>() = crate::row::state::SiftRowStateC::default()
                };
            }
        }
        5 => {
            let mut ctx = SysAttrCtxRs {
                snap: io.p1.cast(),
                locker: 0,
                state: crate::row::state::SiftRowStateC::default(),
                writers: crate::leaf::cd_exec::CSiftColDeltaWriters::default(),
            };
            let (ok, loc) = locate_checked_rs(
                io.p0.cast(),
                io.u64_0,
                row_cb_sysattr,
                (&raw mut ctx).cast(),
            )?;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
            } else {
                unsafe {
                    let peek = sift_tbl_rowlock_peek(io.p0.cast(), io.u64_0);
                    ctx.locker = peek.locker;
                    ctx.state = crate::row::state::SiftRowStateC::default();
                    ctx.writers = crate::leaf::cd_exec::CSiftColDeltaWriters::default();
                    let (mut xn, mut cn, mut found) = (0u32, 0u32, false);
                    let mut eb = SiftErrBuf::default();
                    err_st(
                        crate::guard::run_ffi(&mut eb, || {
                            sift_r3_stage_find_insert(
                                io.p0.cast(),
                                io.u64_0,
                                &mut xn,
                                &mut cn,
                                &mut found,
                            )
                        }),
                        &eb,
                    )?;
                    ctx.state.found = found;
                    ctx.state.xmin = xn;
                    ctx.state.cmin = cn;
                    let (mut sxm, mut scm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
                    if sift_stage_find_delete(
                        io.p0.cast(),
                        io.u64_0,
                        &mut sxm,
                        &mut scm,
                        &mut hs,
                        &mut sc,
                    ) {
                        ctx.state.xmax = sxm;
                        ctx.state.cmax = scm;
                        ctx.state.has_succ = hs;
                        ctx.state.succ = sc;
                    }
                }
            }
            unsafe { *io.p2.cast::<SiftRowStateC>() = ctx.state };
            io.u32_0 = ctx.locker;
            io.b0 = ctx.writers.seen.found;
            io.u32_1 = ctx.writers.seen.xid;
            io.i0 = ctx.writers.seen.cid as i32;
            io.b1 = ctx.writers.newest.found;
            io.u64_0 =
                u64::from(ctx.writers.newest.xid) | (u64::from(ctx.writers.newest.cid) << 32);
        }
        6 => {
            let w = unsafe {
                col_delta_writers_rs(io.p0.cast(), io.p1.cast(), io.p2.cast(), io.u64_0, 0, 0)
            };
            io.b0 = w.seen.found;
            io.u32_0 = w.seen.xid;
            io.u32_1 = w.seen.cid;
        }
        7 => {
            unsafe { sift_r3_stage_flush(io.p0.cast()) }?;
        }
        8 => {
            io.b0 = unsafe { sift_vis_deleted(io.u32_0, io.u32_1, io.p0.cast()) };
        }
        9 => {
            let mut r = LockedRowCtxRs {
                cid: io.u32_0,
                raised: io.b0,
                snap: io.p1.cast(),
                tmfd: io.p2,
                verdict: CColDeltaVerdict::default(),
            };
            let (ok, mut loc) =
                locate_checked_rs(io.p0.cast(), io.u64_0, row_cb_locked, (&raw mut r).cast())?;
            if !ok {
                if !io.b0 && io.p3.is_null() {
                    io.i0 = TM_OK;
                } else {
                    let _ = tbl_q(
                        Q_ROW_TMFD_APPLY,
                        io.p2,
                        ptr::null(),
                        (io.u64_0 as i64) | (2i64 << 60),
                    );
                    io.i0 = TM_DELETED;
                }
            } else {
                if r.verdict.result == TM_OK && !io.p3.is_null() {
                    unsafe {
                        loc.gb = sift_f2_gbuf_hold(loc.gb);
                        *io.p3.cast::<CSiftF2Loc>() = loc;
                    }
                    if r.verdict.acked {
                        let rloc = rel_locator(io.p0.cast())?;
                        sift_epq_ack_drop((&raw const rloc).cast(), io.u64_0, io.u32_0);
                    }
                } else {
                    unsafe { sift_f2_gbuf_unref(loc.gb) };
                }
                io.i0 = r.verdict.result;
            }
        }
        10 => {
            let mut last = crate::cd::epq::CSiftColDeltaLast::default();
            let (ok, loc) = locate_checked_rs(
                io.p0.cast(),
                io.u64_0,
                row_cb_latest,
                (&raw mut last).cast(),
            )?;
            io.b0 = false;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
                if last.found {
                    let rloc = rel_locator(io.p0.cast())?;
                    unsafe {
                        sift_epq_ack_record((&raw const rloc).cast(), io.u64_0, io.u32_0, &last)
                    };
                }
                io.b0 = last.found;
            }
        }
        11 => {
            io.u32_0 = unsafe { sift_f2_manifest_meta(io.p0.cast()).npartitions };
        }
        12 => {
            io.b0 = crate::f2::pg::removable(io.p0, io.u32_0)?;
        }
        _ => {}
    }
    Ok(())
}
pub(crate) unsafe fn index_delete_tuples_inner(
    rel: *mut HostRel,
    delstate: *mut c_void,
) -> Result<u32, SiftError> {
    let info = crate::f2::pg::index_delete_info(rel, delstate)?;
    let ds = crate::f2::tuple::delete_state(delstate)?;
    let ndeltids = info.count.max(0) as usize;
    if ndeltids == 0 {
        return Ok(0);
    }
    let vistest = info.visibility;
    let bottomup = ds.bottomup != 0;
    let space_goal = ds.space.max(0) as i32;

    let mut tids = Vec::with_capacity(ndeltids);
    let mut already = Vec::with_capacity(ndeltids);
    let mut fspace = Vec::with_capacity(ndeltids);
    let mut held_arr = Vec::with_capacity(ndeltids);
    let mut found_xmax = vec![0u32; ndeltids];
    let mut is_dead = vec![false; ndeltids];

    for i in 0..ndeltids {
        let item = crate::f2::leaf_fast::delete_item_meta(i as i64, delstate)?;
        let mut held = false;
        let mut eb = SiftErrBuf::default();
        err_st(
            unsafe {
                crate::guard::run_ffi(&mut eb, || {
                    sift_r3_stage_holds_in(rel, item.tid, item.tid, &mut held)
                })
            },
            &eb,
        )?;
        tids.push(item.tid);
        already.push(item.known);
        fspace.push(item.freespace);
        held_arr.push(held);
    }

    // Batch-probe partition pending-delete logs while holding the btree leaf
    // BUFFER_LOCK_EXCLUSIVE instead of doing per-TID L0 slab scans.
    let mut cx = ptr::null_mut();
    let mut ceb = SiftErrBuf::default();
    err_st(
        unsafe {
            crate::host::sift_f2s3_chk_mcxt_create_try(
                c"sift f2 idxdel".as_ptr(),
                &mut cx,
                &mut ceb,
            )
        },
        &ceb,
    )?;
    let guarded = unsafe { sift_horizon_read_guard(rel) };
    let scan_res = (|| -> Result<(), SiftError> {
        let v = unsafe { &*sift_plan_cache_get(rel, cx.cast()) };
        let nparts = v.npartitions.max(0) as usize;
        let mut freed: i32 = 0;
        for p in 0..nparts {
            if bottomup && freed >= space_goal {
                break;
            }
            let entry = unsafe { v.partitions.add(p) };
            let mut log = ptr::null();
            let mut eb = SiftErrBuf::default();
            err_st(
                unsafe {
                    crate::guard::run_ffi(&mut eb, || {
                        sift_rs_pend_del_log(rel, entry.cast(), v.manifest_version, 0, &mut log)
                    })
                },
                &eb,
            )?;
            if log.is_null() {
                continue;
            }
            for i in 0..ndeltids {
                if bottomup && freed >= space_goal {
                    break;
                }
                if held_arr[i] || is_dead[i] {
                    continue;
                }
                let mut idx = unsafe { sift_pend_del_log_newest(log, tids[i]) };
                while idx >= 0 {
                    let r = unsafe { &*sift_pend_del_log_rec(log, idx) };
                    let prev = unsafe { sift_pend_del_log_prev(log, idx) };
                    if newer_deleter(r.xmax) {
                        if crate::f2::pg::removable(vistest, r.xmax)? {
                            found_xmax[i] = r.xmax;
                            is_dead[i] = true;
                            freed = freed.saturating_add(fspace[i]);
                        }
                        break;
                    }
                    idx = prev;
                }
            }
        }
        Ok(())
    })();
    unsafe { sift_horizon_read_unguard(rel, guarded) };
    let mut deb = SiftErrBuf::default();
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), &mut deb) };
    scan_res?;

    let (mut horizon, mut final_n) = (0u32, 0i32);
    for i in 0..ndeltids {
        let mut del = is_dead[i];
        let mut xmax = found_xmax[i];
        if !del && !bottomup && already[i] && !held_arr[i] {
            del = unsafe { sift_row_dead_to_all(rel, vistest, tids[i], &mut xmax) };
        }
        let fin = crate::f2::leaf_fast::mark_deleted(
            i as i64,
            delstate,
            u64::from(del),
            u64::from(xmax),
            u64::from(horizon),
        )?;
        if del && sift_abi::xid::xid_is_normal(xmax) && fin.newer != 0 {
            horizon = xmax;
        }
        if fin.known != 0 {
            final_n = (i + 1) as i32;
        }
    }
    crate::f2::leaf_fast::set_delete_count(i64::from(final_n), delstate)?;
    Ok(horizon)
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_test_f2_row_pack_parts_rs(relid: u32) -> *mut c_char {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let id = u64::from(crate::f2::pg::require_relation(relid)?);
            let rel = crate::f2::pg::open_relation(id as u32, 1)?;
            let cx = crate::f2::pg::pack_context()?;
            let mut out = String::new();
            let res: Result<(), SiftError> = (|| {
                let v = &*sift_plan_cache_get(rel, cx);
                for p in 0..(v.npartitions.max(0) as usize) {
                    let pl = &*v.partlists.add(p);
                    let pid = (*v.partitions.add(p)).part_id as u32;
                    for k in 0..(pl.nparts.max(0) as usize) {
                        let d = &*pl.parts.add(k);
                        let mut part = ptr::null_mut();
                        let mut eb = SiftErrBuf::default();
                        err_st(
                            sift_r3_part_open(
                                rel,
                                d.header_blk,
                                d.part_gen,
                                pid,
                                &mut part,
                                &mut eb,
                            ),
                            &eb,
                        )?;
                        let sg = sift_part_section(part, SEC_GRANULES);
                        let st = sift_part_section(part, SEC_TID_HASH);
                        let sp = sift_part_section(part, SEC_ROW_PACK);
                        let _ = writeln!(
                            out,
                            "{} {} {} {} {} {}",
                            d.level,
                            d.ext_flags,
                            d.nrows,
                            if sg.is_null() { 0 } else { (*sg).len },
                            if st.is_null() { 0 } else { (*st).len },
                            if sp.is_null() { 0 } else { (*sp).len },
                        );
                    }
                }
                Ok(())
            })();
            let mut eb = SiftErrBuf::default();
            let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
            let _ = crate::f2::pg::close_relation(rel, 1);
            res?;
            pg_strdup_in(ptr::null_mut(), out.as_bytes())
        })
    }
}
