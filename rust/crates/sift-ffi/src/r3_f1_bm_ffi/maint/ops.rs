//! Format 1 maintenance driver (`maint/{adopt,dvfold,net,vacuum,scope}.c` cutover)
//! plus FFI entrypoints delegating SQL/worker/promote/roots to `sql_worker.rs`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::range::SiftBound;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_mcxt_switch, sift_host_pg_mcxt_delete};
use crate::r3_f1_bm_ffi::maint::dv_net_orch::{
    sift_rs_dv_rekey_plan, sift_rs_dv_settle_fold_rec, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live, sift_rs_maint_net_refresh_scan,
};
use crate::r3_f1_bm_ffi::maint::inspect_orch::sift_rs_maint_reap_overflow_scan;
use crate::r3_f1_bm_ffi::maint::orch::sift_rs_maint_adopt_scan;
use crate::r3_f1_bm_ffi::maint::pick::{SiftDvMoveC, sift_rs_maint_relocated_moves};
use crate::r3_f1_bm_ffi::maint::sql_worker::{
    build_merge_impl, col_stats_impl, maint_sql_impl, promote_next_impl, roots_verify_impl,
    track_step_impl, worker_main_impl, worker_step_impl,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;

static ADOPT_TRIED_INDEX: AtomicU32 = AtomicU32::new(0);
static ADOPT_TRIED_VER: AtomicU64 = AtomicU64::new(0);

const MNT_OP_ADOPT_PREP: c_int = 1;
const MNT_OP_ADOPT_COMMIT: c_int = 2;
const MNT_OP_DV_FOLD_BEGIN: c_int = 4;
const MNT_OP_DV_WALK_NEXT: c_int = 5;
const MNT_OP_DV_FOLD_END: c_int = 6;
const MNT_OP_DV_REKEY_BEGIN: c_int = 7;
const MNT_OP_DV_REKEY_EMIT: c_int = 8;
const MNT_OP_DV_REKEY_END: c_int = 9;
const MNT_OP_NET_BEGIN: c_int = 10;
const MNT_OP_REAP_BEGIN: c_int = 12;
const MNT_OP_REAP_END: c_int = 13;
pub(crate) const MNT_OP_ROOTS_CHECK_COMMIT: c_int = 14;
pub(crate) const MNT_OP_PROMOTE_PREP: c_int = 15;
pub(crate) const MNT_OP_PROMOTE_POST_WRITE: c_int = 16;
pub(crate) const MNT_OP_PROMOTE_COMMIT: c_int = 17;
pub(crate) const MNT_OP_BUILD_MERGE_RUN: c_int = 18;
pub(crate) const MNT_OP_TRACK_STEP: c_int = 19;
pub(crate) const MNT_OP_WORKER_RUN: c_int = 20;
pub(crate) const MNT_OP_OPEN_INSPECT: c_int = 21;
pub(crate) const MNT_OP_CLOSE_REL: c_int = 22;
pub(crate) const MNT_OP_DIR_READ: c_int = 23;
pub(crate) const MNT_OP_DIR_FREE: c_int = 24;
pub(crate) const MNT_OP_SQL_STATUS_AUX: c_int = 25;
pub(crate) const MNT_OP_SQL_MAINTAIN: c_int = 26;
pub(crate) const MNT_OP_SQL_REPAIR_LOCK: c_int = 27;
pub(crate) const MNT_OP_SQL_INFO_AUX: c_int = 28;
pub(crate) const MNT_OP_SQL_EXTENTS: c_int = 29;
pub(crate) const MNT_OP_SQL_SPACE: c_int = 30;
pub(crate) const MNT_OP_SQL_LEAVES_NAMES: c_int = 31;
const MNT_OP_SCOPE_STAMP_CONC: c_int = 32;
pub(crate) const MNT_OP_WORKER_STEP_TX: c_int = 33;
pub(crate) const MNT_OP_WORKER_FAIL_SWEEP: c_int = 34;

unsafe extern "C" {
    fn sift_cpg_mnt_op(op: c_int, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_mnt_seg_bound_cb(
        seg: *mut SiftColSegmentC,
        hi: bool,
        b: *mut SiftBound,
        ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_mnt_dv_or_bits_cb(rec: *const c_void, mask: *mut u64);
    fn sift_cpg_mnt_dv_rows_cb(rec: *const c_void, rows: *mut u32);
    fn sift_cpg_mnt_net_write_cb(
        idx: *mut c_void,
        e: *const SiftSegEntry,
        net: *mut StringInfoDataC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cpg_mnt_is_ov_cb(a: u64, b: u64) -> bool;
    pub(crate) fn sift_cpg_mnt_pagg_rewrite_cb(
        idx: *mut c_void,
        in_segs: *const SiftSegEntry,
        nin: c_int,
        rw: *mut SiftCPaggSpecC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cpg_mnt_repair_gate_cb(g: c_int);
    pub(crate) fn sift_cpg_mnt_leaves_unit_cb(
        rec: *const u8,
        len: u32,
        sc: *const SiftColSchema,
        ch: *mut i64,
        by: *mut i64,
        ok_out: *mut bool,
    );
}

#[inline]
pub(crate) fn mnt_op(op: c_int, c: &mut CpgCall) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_mnt_op(op, c, eb) })
}

fn dv_rekey_impl(
    index: *mut c_void,
    old: *const u64,
    nold: c_int,
    moves: *const SiftDvMoveC,
    nmoves: c_int,
) -> Result<(), SiftError> {
    let mut ng: Vec<u64> = if nold > 0 && !old.is_null() {
        unsafe { core::slice::from_raw_parts(old, nold as usize) }.to_vec()
    } else {
        Vec::new()
    };
    ng.sort_unstable();
    let mut bu: Vec<SiftDvMoveC> = if nmoves > 0 && !moves.is_null() {
        unsafe { core::slice::from_raw_parts(moves, nmoves as usize) }.to_vec()
    } else {
        Vec::new()
    };
    bu.sort_unstable_by_key(|m| (m.seg_gen, m.unit));

    let mut bc = CpgCall::default();
    bc.p[0] = index;
    mnt_op(MNT_OP_DV_REKEY_BEGIN, &mut bc)?;
    if !bc.b[0] {
        return Ok(());
    }
    let state = bc.p[1];
    let settle_rs = bc.p[2];
    let mut keys_buf: Vec<u64> = Vec::new();
    let loop_res = (|| -> Result<(), SiftError> {
        loop {
            let mut nc = CpgCall::default();
            nc.p[0] = state;
            nc.b[0] = false;
            mnt_op(MNT_OP_DV_WALK_NEXT, &mut nc)?;
            if !nc.b[0] {
                break;
            }
            let rec_ptr = nc.p[1];
            let seg_gen = nc.u[0];
            let part = nc.u[1] as u32;
            let row_lo = nc.u[2] as u32;
            let span = nc.u[3] as u32;
            let count = nc.u[4] as u32;
            let mut g2 = 0u64;
            let mut u2 = 0u32;
            let plan = unsafe {
                sift_rs_dv_rekey_plan(
                    ng.as_ptr(),
                    ng.len() as c_int,
                    bu.as_ptr(),
                    bu.len() as c_int,
                    seg_gen,
                    part,
                    &mut g2,
                    &mut u2,
                )
            };
            if plan == 0 || nc.b[1] {
                continue;
            }
            let mut live = false;
            host_try(|eb| unsafe {
                sift_rs_dv_settle_rec_live(
                    settle_rs,
                    seg_gen,
                    part,
                    row_lo,
                    span,
                    sift_cpg_mnt_dv_or_bits_cb,
                    rec_ptr,
                    ptr::null_mut(),
                    &mut live,
                    eb,
                )
            })?;
            if !live {
                continue;
            }
            if plan == 2 {
                let mut ec = CpgCall::default();
                ec.p[0] = state;
                ec.u[0] = g2;
                ec.u[1] = u64::from(u2);
                ec.b[0] = true;
                mnt_op(MNT_OP_DV_REKEY_EMIT, &mut ec)?;
            } else {
                let need = (count as usize).max(1);
                if keys_buf.len() < need {
                    keys_buf.resize(need, 0);
                }
                let mut nm = 0u32;
                host_try(|eb| unsafe {
                    sift_rs_dv_settle_rec_keys(
                        settle_rs,
                        seg_gen,
                        part,
                        row_lo,
                        span,
                        count,
                        true,
                        sift_cpg_mnt_dv_rows_cb,
                        rec_ptr,
                        keys_buf.as_mut_ptr(),
                        &mut nm,
                        eb,
                    )
                })?;
                let mut ec = CpgCall::default();
                ec.p[0] = state;
                ec.p[1] = keys_buf.as_ptr().cast_mut().cast();
                ec.u[0] = u64::from(nm);
                ec.b[0] = false;
                mnt_op(MNT_OP_DV_REKEY_EMIT, &mut ec)?;
            }
        }
        Ok(())
    })();
    let mut end_c = CpgCall::default();
    end_c.p[0] = state;
    let end_res = mnt_op(MNT_OP_DV_REKEY_END, &mut end_c);
    loop_res?;
    end_res
}

pub(crate) fn dv_fold_exec_impl(
    index: *mut c_void,
    log: *mut c_void,
    hz: u32,
    newest: u32,
) -> Result<u64, SiftError> {
    let mut bc = CpgCall::default();
    bc.p[0] = index;
    bc.p[1] = log;
    bc.u[0] = u64::from(hz);
    bc.u[1] = u64::from(newest);
    mnt_op(MNT_OP_DV_FOLD_BEGIN, &mut bc)?;
    let state = bc.p[2];
    let settle_rs = bc.p[3];
    let mut cl = 0u64;
    let loop_res = (|| -> Result<(), SiftError> {
        loop {
            let mut nc = CpgCall::default();
            nc.p[0] = state;
            nc.b[0] = true;
            mnt_op(MNT_OP_DV_WALK_NEXT, &mut nc)?;
            if !nc.b[0] {
                break;
            }
            let mut cl_one = 0u64;
            host_try(|eb| unsafe {
                sift_rs_dv_settle_fold_rec(
                    settle_rs,
                    nc.u[0],
                    nc.u[1] as u32,
                    nc.u[2] as u32,
                    nc.u[3] as u32,
                    nc.u[4] as u32,
                    sift_cpg_mnt_dv_rows_cb,
                    nc.p[1],
                    &mut cl_one,
                    eb,
                )
            })?;
            cl += cl_one;
        }
        Ok(())
    })();
    let mut ec = CpgCall::default();
    ec.p[0] = state;
    ec.u[0] = cl;
    let end_res = mnt_op(MNT_OP_DV_FOLD_END, &mut ec);
    loop_res?;
    end_res?;
    Ok(cl)
}

/// # Safety
/// `index`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_adopt_partitions(
    index: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = index;
        c.u[0] = u64::from(ADOPT_TRIED_INDEX.load(Ordering::Relaxed));
        c.u[1] = ADOPT_TRIED_VER.load(Ordering::Relaxed);
        mnt_op(MNT_OP_ADOPT_PREP, &mut c)?;
        let mut adopted = false;
        let cx = c.p[4].cast::<HostMemCtx>();
        let old_cx = c.p[5].cast::<HostMemCtx>();
        let scx = c.p[1].cast::<HostMemCtx>();
        let res = (|| -> Result<(), SiftError> {
            if c.b[0] {
                let nsegs = c.i[0] as c_int;
                let mut idx: Vec<c_int> = vec![0; (nsegs.max(1)) as usize];
                let mut los = vec![SiftBound::default(); (nsegs.max(1)) as usize];
                let mut np: c_int = 0;
                host_try(|heb| unsafe {
                    sift_rs_maint_adopt_scan(
                        index,
                        scx,
                        c.p[0].cast::<SiftSegEntry>(),
                        nsegs,
                        sift_cpg_mnt_seg_bound_cb,
                        idx.as_mut_ptr(),
                        los.as_mut_ptr(),
                        &mut np,
                        heb,
                    )
                })?;
                ADOPT_TRIED_INDEX.store(c.u[0] as u32, Ordering::Relaxed);
                ADOPT_TRIED_VER.store(c.u[1], Ordering::Relaxed);
                if np >= 2 {
                    let mut cc = CpgCall::default();
                    cc.p[0] = index;
                    cc.p[1] = c.p[2];
                    cc.p[2] = idx.as_mut_ptr().cast();
                    cc.p[3] = los.as_mut_ptr().cast();
                    cc.i[0] = i64::from(np);
                    mnt_op(MNT_OP_ADOPT_COMMIT, &mut cc)?;
                    adopted = true;
                }
            }
            Ok(())
        })();
        if !scx.is_null() {
            let _ = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(scx, heb) });
        }
        unsafe { sift_cpg_mcxt_switch(old_cx) };
        let _ = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(cx, heb) });
        res?;
        unsafe { *out_ok = adopted };
        Ok(())
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_build_merge(
    index: *mut c_void,
    gap: u32,
    gapn: u32,
    workers: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { build_merge_impl(index, gap, gapn, workers) })
}

/// # Safety
/// `index`, `out_step`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_track_step(
    index: *mut c_void,
    out_step: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let s = track_step_impl(index)?;
        unsafe { *out_step = s };
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_maint_worker(
    main_arg: usize,
    kind: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { worker_main_impl(main_arg, kind) })
}

/// # Safety
/// `out_res`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_worker_step(
    indexoid: u32,
    last: bool,
    out_res: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let r = worker_step_impl(indexoid, last)?;
        unsafe { *out_res = r };
        Ok(())
    })
}

/// # Safety
/// `fcinfo`, `out_d`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_maint_sql(
    which: c_int,
    fcinfo: *mut c_void,
    out_d: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let d = maint_sql_impl(which, fcinfo)?;
        unsafe { *out_d = d };
        Ok(())
    })
}

/// # Safety
/// `index`, `st`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stats(
    index: *mut c_void,
    st: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { col_stats_impl(index, st) })
}

/// # Safety
/// `index`, `old`, `moves`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dv_rekey(
    index: *mut c_void,
    old: *const u64,
    nold: c_int,
    moves: *const c_void,
    nmoves: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        dv_rekey_impl(index, old, nold, moves.cast::<SiftDvMoveC>(), nmoves)
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_relocated(
    index: *mut c_void,
    seg_gen: u64,
    gen2: u64,
    recut: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut moves = [SiftDvMoveC {
            seg_gen: 0,
            unit: 0,
            nunits: 0,
            gen2: 0,
            unit2: 0,
            _pad: 0,
        }; 65];
        let n = unsafe { sift_rs_maint_relocated_moves(seg_gen, gen2, recut, moves.as_mut_ptr()) };
        dv_rekey_impl(index, &seg_gen, 1, moves.as_ptr(), n)
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_net_refresh(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut bc = CpgCall::default();
        bc.p[0] = index;
        mnt_op(MNT_OP_NET_BEGIN, &mut bc)?;
        if !bc.b[0] {
            return Ok(());
        }
        let scx = bc.p[0].cast::<HostMemCtx>();
        let snap = bc.p[2];
        let res = host_try(|heb| unsafe {
            sift_rs_maint_net_refresh_scan(
                index,
                scx,
                bc.p[1].cast::<SiftSegEntry>(),
                bc.i[0] as c_int,
                sift_cpg_mnt_net_write_cb,
                sift_cpg_mnt_mcxt_switch_cb,
                heb,
            )
        });
        let _ = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(scx, heb) });
        let mut fc = CpgCall::default();
        fc.p[0] = snap;
        let _ = mnt_op(MNT_OP_DIR_FREE, &mut fc);
        res
    })
}

/// # Safety
/// `index`, `heap`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_reap_overflow(
    index: *mut c_void,
    heap: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut bc = CpgCall::default();
        bc.p[0] = index;
        bc.p[1] = heap;
        mnt_op(MNT_OP_REAP_BEGIN, &mut bc)?;
        if !bc.b[0] {
            return Ok(());
        }
        let state = bc.p[4];
        let res = host_try(|heb| unsafe {
            sift_rs_maint_reap_overflow_scan(
                index,
                bc.p[0].cast::<HostMemCtx>(),
                bc.p[1].cast::<SiftSegEntry>(),
                bc.p[2].cast::<c_int>(),
                bc.i[0] as c_int,
                bc.p[3],
                state,
                heb,
            )
        });
        let mut ec = CpgCall::default();
        ec.p[0] = state;
        let end_res = mnt_op(MNT_OP_REAP_END, &mut ec);
        res?;
        end_res
    })
}

/// # Safety
/// `index`, `heap`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_roots_verify(
    index: *mut c_void,
    heap: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { roots_verify_impl(index, heap) })
}

/// # Safety
/// `index`, `out_step`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_promote_next(
    index: *mut c_void,
    out_step: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let s = promote_next_impl(index)?;
        unsafe { *out_step = s };
        Ok(())
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_stamp_concurrent(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = index;
        mnt_op(MNT_OP_SCOPE_STAMP_CONC, &mut c)
    })
}

use crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_switch as sift_cpg_mnt_mcxt_switch_cb;
