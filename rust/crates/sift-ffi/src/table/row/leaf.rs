//! Rust orchestration for `SEC_ROW_PACK` inspection and F2 row state / MVCC /
//! index-delete callbacks (replacing `src/host_pg/table_row_bridge.c`).

use crate::f2d_storage_ffi::stor_pg::gbuf_pg::sift_f2_gbuf_hold;
use crate::sys::crt::host::runtime::sift_horizon_read_guard;
use crate::table::pg_leaf::cache::sift_pend_del_log_count;
use crate::table::pg_leaf::cache::sift_pend_del_log_newest;
use crate::table::pg_leaf::cache::sift_pend_del_log_prev;
use crate::table::pg_leaf::cache::sift_pend_del_log_rec;
use crate::table::pg_leaf::cd_exec::{
    CSiftColDeltaOps as CColDeltaOps, CSiftColDeltaWriters as CColDeltaWriters,
    sift_col_delta_ops_init, sift_col_delta_writers_of,
};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::fmt::Write as _;
use core::mem::zeroed;
use core::ptr;

use crate::f2d_storage_ffi::abi::CRelFileLocator as RelFileLocator;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

#[cfg(feature = "testing")]
use crate::f1_tbl_dml_ffi::f1_c_prims::sift_host_pg_mcxt_delete;
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types_scan::CSiftTblVis;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPart};
use crate::f2d_storage_ffi::f2_cache_ffi::sift_f2_manifest_meta;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::{CSiftF2Loc, sift_f2_locate_checked};
use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_deleted;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_find;
#[cfg(feature = "testing")]
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{sift_part_section, sift_r3_part_read_section_bytes};
use crate::r3_f2_gp_ffi::gbuf_ffi::CGbufPtr;
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref;
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::sift_stage_find_delete;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::{
    sift_r3_stage_find_insert, sift_r3_stage_flush, sift_r3_stage_holds_in,
};
use crate::table::cd::api_ext::sift_epq_ack_record;
use crate::table::cd::epq::{CSiftColDeltaLast, sift_epq_ack_drop};
use crate::table::cd::orch::{sift_col_delta_latest_of, sift_tbl_cd_modify_verdict_into};
use crate::table::common::{SIFT_PD_TID_MASK, TM_DELETED, TM_OK};
#[cfg(feature = "testing")]
use crate::table::common::{pg_strdup_in, tbl_pg_ptr};
use crate::table::f2::api_cache::{sift_tbl_f2_delta_visible, sift_tbl_f2_vis_begin};
use crate::table::f2::chain_cache::sift_rs_pend_del_log;
use crate::table::f2::leaf::{
    OP_ROW_INDEX_DEL, OP_ROW_MISC, Q_ROW_TMFD_APPLY, TransactionIdDidAbort, tbl_call, tbl_q,
};
#[cfg(feature = "testing")]
use crate::table::f2::leaf::{syscat, syscat_ptr};
use crate::table::lock::api::sift_tbl_rowlock_peek;
use crate::table::row::orch::{CRowOp, sift_row_dead_to_all, sift_row_state_result};
use crate::table::row::state::SiftRowStateC;

#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::abi::consts::SEC_GRANULES;
#[allow(unused_imports)]
use crate::abi::consts::SEC_ROW_PACK;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PD_TID_UPDATED;
#[cfg(feature = "testing")]
use crate::table::common::SEC_TID_HASH;
use crate::table::common::SIFT_PD_TID_SUCC;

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
#[allow(unused_imports)]
use crate::pg::externs::sift_test_phase_wait;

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
fn rel_locator(rel: *mut c_void) -> Result<RelFileLocator, SiftError> {
    let a = tbl_call(OP_ROW_MISC, &[rel], &[], &[2])?;
    Ok(RelFileLocator {
        spc_oid: a.u[0] as u32,
        db_oid: a.u[1] as u32,
        rel_number: a.u[2] as u32,
    })
}

fn read_state_inner(
    rel: *mut c_void,
    tid: u64,
    loc_p: *const c_void,
    rs: &mut SiftRowStateC,
) -> Result<(), SiftError> {
    *rs = SiftRowStateC::default();
    // SAFETY: `loc_p` is a valid `SiftF2Loc *` with live `gb`.
    let loc = unsafe { &*loc_p.cast::<CSiftF2Loc>() };
    let gb = CGbufPtr(loc.gb.cast());
    rs.found = true;
    rs.part_id = loc.entry.part_id;
    // SAFETY: offsets match verified `SiftF2GranuleBuf` C-ABI (`vers` at 248).
    unsafe {
        let is_frozen = *gb.is_all_frozen_mut();
        let is_single = *gb.is_single_xact_mut();
        if is_frozen {
            rs.xmin = FROZEN_XID;
            rs.cmin = if is_single { *gb.single_cmin_mut() } else { 0 };
        } else if is_single {
            rs.xmin = *gb.single_xmin_mut();
            rs.cmin = *gb.single_cmin_mut();
        } else {
            let vers = *loc.gb.cast::<u8>().add(248).cast::<*const CRowVerEntry>();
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
            let mut eb = SiftErrBuf::zeroed();
            err_st(
                sift_r3_pin_dv_granule(rel, pin.cast(), gb.granule_id(), &mut dvg, &mut eb),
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
        let mut eb = SiftErrBuf::zeroed();
        err_st(
            sift_rs_pend_del_log(
                rel,
                (&raw const loc.entry).cast(),
                loc.captured_version,
                0,
                &mut log,
                &mut eb,
            ),
            &eb,
        )?;
        if !log.is_null() {
            let mut idx = sift_pend_del_log_newest(log, tid);
            let count = sift_pend_del_log_count(log);
            while idx >= 0 {
                let r = &*sift_pend_del_log_rec(log, idx);
                let prev = sift_pend_del_log_prev(log, idx);
                if newer_deleter(r.xmax) {
                    let mut paired = false;
                    let mut succ = 0u64;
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

unsafe fn col_delta_writers_rs(
    rel: *mut c_void,
    snap: *mut c_void,
    loc: *const CSiftF2Loc,
    tid: u64,
    delta_xid: u32,
    delta_cid: u32,
) -> CColDeltaWriters {
    // SAFETY: initializes `SiftTblVis` and `SiftColDeltaOps` via C/Rust F2 helpers.
    unsafe {
        let mut vis: CSiftTblVis = zeroed();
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
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to caller's `SiftRowStateC`.
    unsafe {
        crate::table::common::tbl_pg_void(rel, || {
            read_state_inner(rel, tid, loc, &mut *arg.cast::<SiftRowStateC>())
        });
    }
}

#[repr(C)]
struct SysAttrCtxRs {
    snap: *mut c_void,
    locker: u32,
    state: SiftRowStateC,
    writers: CColDeltaWriters,
}

unsafe extern "C" fn row_cb_sysattr(
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to caller's `SysAttrCtxRs`.
    unsafe {
        crate::table::common::tbl_pg_void(rel, || {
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
    snap: *mut c_void,
    tmfd: *mut c_void,
    verdict: CColDeltaVerdict,
}

unsafe extern "C" fn row_cb_locked(
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to caller's `LockedRowCtxRs`.
    unsafe {
        crate::table::common::tbl_pg_void(rel, || {
            let r = &mut *arg.cast::<LockedRowCtxRs>();
            #[cfg(feature = "testing")]
            sift_test_phase_wait(18);
            r.verdict = CColDeltaVerdict {
                result: TM_OK,
                ..Default::default()
            };
            if r.raised {
                let mut rs = SiftRowStateC::default();
                read_state_inner(rel, tid, loc, &mut rs)?;
                r.verdict.result = sift_row_state_result(&rs, r.cid, r.tmfd, tid);
            }
            if r.verdict.result == TM_OK && !r.snap.is_null() {
                sift_tbl_cd_modify_verdict_into(
                    rel,
                    loc,
                    tid,
                    r.cid,
                    r.snap,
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
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to caller's `CSiftColDeltaLast`.
    unsafe {
        *arg.cast::<CSiftColDeltaLast>() = sift_col_delta_latest_of(rel, loc, tid);
    }
}

fn locate_checked_rs(
    rel: *mut c_void,
    tid: u64,
    cb: unsafe extern "C" fn(*mut c_void, u64, *const c_void, *mut c_void),
    arg: *mut c_void,
) -> Result<(bool, CSiftF2Loc), SiftError> {
    let store = store_open_impl(rel)?;
    // SAFETY: `sift_f2_locate_checked` initializes `loc` when returning `true`.
    let mut loc: CSiftF2Loc = unsafe { zeroed() };
    let ok = unsafe {
        sift_f2_locate_checked(
            rel,
            store.cast(),
            tid,
            cb as *const c_void,
            arg,
            &mut loc,
            ptr::null_mut(),
        )
    };
    Ok((ok, loc))
}

/// Direct Rust implementation replacing `sift_pg_row_op` (`table_row_bridge.c`).
pub(crate) fn row_op_impl(op: c_int, io: &mut CRowOp) -> Result<(), SiftError> {
    match op {
        1 => {
            // SAFETY: `io.p0` is `const SiftPart *`.
            unsafe {
                let se = sift_part_section(io.p0, SEC_ROW_PACK);
                io.p1 = se.cast_mut().cast();
                io.u64_0 = if se.is_null() { 0 } else { (*se).len };
                io.i0 = (*io.p0.cast::<CSiftPart>()).hdr.ncols as c_int;
            }
        }
        2 => {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: delegates section read to Rust F2 part reader.
            let st = unsafe {
                sift_r3_part_read_section_bytes(
                    io.p0,
                    io.p1,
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
            // SAFETY: guards structural reads around `read_state_inner`.
            let guarded = unsafe { sift_horizon_read_guard(io.p0) };
            let res = read_state_inner(io.p0, io.u64_0, io.p1, unsafe {
                &mut *io.p2.cast::<SiftRowStateC>()
            });
            unsafe { sift_horizon_read_unguard(io.p0, guarded) };
            res?;
        }
        4 => {
            let (ok, loc) = locate_checked_rs(io.p0, io.u64_0, row_cb_state, io.p1)?;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
            } else {
                unsafe { *io.p1.cast::<SiftRowStateC>() = SiftRowStateC::default() };
            }
        }
        5 => {
            let mut ctx = SysAttrCtxRs {
                snap: io.p1,
                locker: 0,
                state: SiftRowStateC::default(),
                writers: CColDeltaWriters::default(),
            };
            let (ok, loc) =
                locate_checked_rs(io.p0, io.u64_0, row_cb_sysattr, (&raw mut ctx).cast())?;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
            } else {
                unsafe {
                    let peek = sift_tbl_rowlock_peek(io.p0, io.u64_0);
                    ctx.locker = peek.locker;
                    ctx.state = SiftRowStateC::default();
                    ctx.writers = CColDeltaWriters::default();
                    let (mut xn, mut cn, mut found) = (0u32, 0u32, false);
                    let mut eb = SiftErrBuf::zeroed();
                    err_st(
                        sift_r3_stage_find_insert(
                            io.p0, io.u64_0, &mut xn, &mut cn, &mut found, &mut eb,
                        ),
                        &eb,
                    )?;
                    ctx.state.found = found;
                    ctx.state.xmin = xn;
                    ctx.state.cmin = cn;
                    let (mut sxm, mut scm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
                    if sift_stage_find_delete(io.p0, io.u64_0, &mut sxm, &mut scm, &mut hs, &mut sc)
                    {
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
            io.i0 = ctx.writers.seen.cid as c_int;
            io.b1 = ctx.writers.newest.found;
            io.u64_0 =
                u64::from(ctx.writers.newest.xid) | (u64::from(ctx.writers.newest.cid) << 32);
        }
        6 => {
            let w = unsafe { col_delta_writers_rs(io.p0, io.p1, io.p2.cast(), io.u64_0, 0, 0) };
            io.b0 = w.seen.found;
            io.u32_0 = w.seen.xid;
            io.u32_1 = w.seen.cid;
        }
        7 => {
            let mut eb = SiftErrBuf::zeroed();
            err_st(unsafe { sift_r3_stage_flush(io.p0, &mut eb) }, &eb)?;
        }
        8 => {
            io.b0 = unsafe { sift_vis_deleted(io.u32_0, io.u32_1, io.p0) };
        }
        9 => {
            let mut r = LockedRowCtxRs {
                cid: io.u32_0,
                raised: io.b0,
                snap: io.p1,
                tmfd: io.p2,
                verdict: CColDeltaVerdict::default(),
            };
            let (ok, mut loc) =
                locate_checked_rs(io.p0, io.u64_0, row_cb_locked, (&raw mut r).cast())?;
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
                        let rloc = rel_locator(io.p0)?;
                        unsafe { sift_epq_ack_drop((&raw const rloc).cast(), io.u64_0, io.u32_0) };
                    }
                } else {
                    unsafe { sift_f2_gbuf_unref(loc.gb) };
                }
                io.i0 = r.verdict.result;
            }
        }
        10 => {
            let mut last = CSiftColDeltaLast::default();
            let (ok, loc) =
                locate_checked_rs(io.p0, io.u64_0, row_cb_latest, (&raw mut last).cast())?;
            io.b0 = false;
            if ok {
                unsafe { sift_f2_gbuf_unref(loc.gb) };
                if last.found {
                    let rloc = rel_locator(io.p0)?;
                    unsafe {
                        sift_epq_ack_record((&raw const rloc).cast(), io.u64_0, io.u32_0, &last)
                    };
                }
                io.b0 = last.found;
            }
        }
        11 => {
            io.u32_0 = unsafe { sift_f2_manifest_meta(io.p0).npartitions };
        }
        12 => {
            io.b0 = tbl_call(OP_ROW_MISC, &[io.p0], &[u64::from(io.u32_0)], &[0])?.u[0] != 0;
        }
        13 => {
            let a = tbl_call(OP_ROW_INDEX_DEL, &[io.p0, io.p1], &[], &[0])?;
            io.p2 = a.p[2];
            io.i0 = a.i[0] as c_int;
        }
        14 => {
            let step = tbl_call(OP_ROW_INDEX_DEL, &[io.p1], &[], &[1, i64::from(io.i0)])?;
            let tid = step.u[0];
            let mut held = false;
            let mut eb = SiftErrBuf::zeroed();
            err_st(
                unsafe { sift_r3_stage_holds_in(io.p0, tid, tid, &mut held, &mut eb) },
                &eb,
            )?;
            let mut xmax = 0u32;
            let del = !held && unsafe { sift_row_dead_to_all(io.p0, io.p2, tid, &mut xmax) };
            let fin = tbl_call(
                OP_ROW_INDEX_DEL,
                &[io.p1],
                &[u64::from(del), u64::from(xmax), u64::from(io.u32_0)],
                &[2, i64::from(io.i0)],
            )?;
            io.b0 = del;
            io.u32_1 = xmax;
            io.b1 = fin.u[0] != 0;
            io.b2 = fin.u[1] != 0;
        }
        15 => {
            let _ = tbl_call(OP_ROW_INDEX_DEL, &[io.p0], &[], &[3, i64::from(io.i0)])?;
        }
        _ => {}
    }
    Ok(())
}

/// Testing SQL helper backing `PG_FUNCTION_INFO_V1(sift_test_f2_row_pack_parts)`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_f2_row_pack_parts_rs(relid: u32) -> *mut c_char {
    // SAFETY: inspects `SiftPlanSnapshot` directly in Rust without F2 C hooks.
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let id = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
            let rel = syscat_ptr(35, &[], &[id], 1)?;
            let cx = tbl_call(OP_ROW_MISC, &[], &[], &[1])?.u[0] as usize as *mut c_void;
            let mut out = String::new();
            let res: Result<(), SiftError> = (|| {
                let v = &*sift_plan_cache_get(rel, cx);
                for p in 0..(v.npartitions.max(0) as usize) {
                    let pl = &*v.partlists.add(p);
                    let pid = (*v.partitions.add(p)).part_id as u32;
                    for k in 0..(pl.nparts.max(0) as usize) {
                        let d = &*pl.parts.add(k);
                        let mut part = ptr::null_mut();
                        let mut eb = SiftErrBuf::zeroed();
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
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb);
            let _ = syscat(40, &[rel], &[], 1, 0);
            res?;
            pg_strdup_in(ptr::null_mut(), out.as_bytes())
        })
    }
}
