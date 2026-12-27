//! Format 1 maintenance driver (`maint/{adopt,dvfold,net,vacuum,scope}.c` cutover)
//! plus FFI entrypoints delegating SQL/worker/promote/roots to `sql_worker.rs`.

use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::range::SiftBound;
use sift_host::SiftError;

use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_switch;

use crate::maint::dv_net_orch::{
    sift_rs_dv_rekey_plan, sift_rs_dv_settle_fold_rec, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live, sift_rs_maint_net_refresh_scan,
};
use crate::maint::inspect_orch::sift_rs_maint_reap_overflow_scan;
use crate::maint::orch::sift_rs_maint_adopt_scan;
use crate::maint::pick::{SiftDvMoveC, sift_rs_maint_relocated_moves};
use crate::maint::sql_worker::{
    build_merge_impl, col_stats_impl, maint_sql_impl, promote_next_impl, roots_verify_impl,
    track_step_impl, worker_main_impl, worker_step_impl,
};

static ADOPT_TRIED_INDEX: AtomicU32 = AtomicU32::new(0);
static ADOPT_TRIED_VER: AtomicU64 = AtomicU64::new(0);

pub(crate) use super::maintenance_hooks::{
    sift_cpg_mnt_dv_or_bits_cb, sift_cpg_mnt_dv_rows_cb, sift_cpg_mnt_is_ov_cb,
    sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_net_write_cb, sift_cpg_mnt_pagg_rewrite_cb,
    sift_cpg_mnt_repair_gate_cb, sift_cpg_mnt_seg_bound_cb,
};

fn dv_rekey_impl(
    index: *mut HostRel,
    old: *const u64,
    nold: c_int,
    moves: *const SiftDvMoveC,
    nmoves: c_int,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut ng: Vec<u64> = if nold > 0 && !old.is_null() {
            core::slice::from_raw_parts(old, nold as usize).to_vec()
        } else {
            Vec::new()
        };
        ng.sort_unstable();
        let mut bu: Vec<SiftDvMoveC> = if nmoves > 0 && !moves.is_null() {
            core::slice::from_raw_parts(moves, nmoves as usize).to_vec()
        } else {
            Vec::new()
        };
        bu.sort_unstable_by_key(|m| (m.seg_gen, m.unit));

        let mut bc = crate::maint::maintenance_dispatch::DvRekeyBegin {
            arg0: (index).cast(),
            ..Default::default()
        };
        bc.execute()?;
        if !bc.flag0 {
            return Ok(());
        }
        let state = bc.arg1;
        let settle_rs = bc.arg2;
        let mut keys_buf: Vec<u64> = Vec::new();
        let loop_res = (|| -> Result<(), SiftError> {
            loop {
                let mut nc = crate::maint::maintenance_dispatch::DvWalkNext {
                    arg0: (state),
                    flag0: false,
                    ..Default::default()
                };
                nc.execute()?;
                if !nc.flag0 {
                    break;
                }
                let rec_ptr = nc.arg1;
                let seg_gen = nc.value0;
                let part = nc.value1 as u32;
                let row_lo = nc.value2 as u32;
                let span = nc.value3 as u32;
                let count = nc.value4 as u32;
                let mut g2 = 0u64;
                let mut u2 = 0u32;
                let plan = sift_rs_dv_rekey_plan(
                    ng.as_ptr(),
                    ng.len() as c_int,
                    bu.as_ptr(),
                    bu.len() as c_int,
                    seg_gen,
                    part,
                    &mut g2,
                    &mut u2,
                );
                if plan == 0 || nc.flag1 {
                    continue;
                }
                let mut live = false;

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
                )?;
                if !live {
                    continue;
                }
                if plan == 2 {
                    let mut ec = crate::maint::maintenance_dispatch::DvRekeyEmit {
                        arg0: (state),
                        value0: g2,
                        value1: u64::from(u2),
                        flag0: true,
                        ..Default::default()
                    };
                    ec.execute()?;
                } else {
                    let need = (count as usize).max(1);
                    if keys_buf.len() < need {
                        keys_buf.resize(need, 0);
                    }
                    let nm = sift_pg_base::guard::result_out(0u32, |output| {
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
                            output,
                        )
                    })?;
                    let mut ec = crate::maint::maintenance_dispatch::DvRekeyEmit {
                        arg0: (state),
                        arg1: (keys_buf.as_ptr().cast_mut()).cast(),
                        value0: u64::from(nm),
                        flag0: false,
                        ..Default::default()
                    };
                    ec.execute()?;
                }
            }
            Ok(())
        })();
        let mut end_c = crate::maint::maintenance_dispatch::EndWalk {
            arg0: (state),
            fold: false,
            ..Default::default()
        };
        let end_res = end_c.execute();
        loop_res?;
        end_res
    }
}

pub(crate) fn dv_fold_exec_impl(
    index: *mut HostRel,
    log: *mut sift_abi::HostF1Log,
    hz: u32,
    newest: u32,
) -> Result<u64, SiftError> {
    let mut bc = crate::maint::maintenance_dispatch::DvFoldBegin {
        arg0: (index).cast(),
        arg1: (log),
        value0: u64::from(hz),
        value1: u64::from(newest),
        ..Default::default()
    };
    bc.execute()?;
    let state = bc.arg2;
    let settle_rs = bc.arg3;
    let mut cl = 0u64;
    let loop_res = (|| -> Result<(), SiftError> {
        loop {
            let mut nc = crate::maint::maintenance_dispatch::DvWalkNext {
                arg0: (state),
                flag0: true,
                ..Default::default()
            };
            nc.execute()?;
            if !nc.flag0 {
                break;
            }
            let mut cl_one = 0u64;
            unsafe {
                sift_rs_dv_settle_fold_rec(
                    settle_rs,
                    nc.value0,
                    nc.value1 as u32,
                    nc.value2 as u32,
                    nc.value3 as u32,
                    nc.value4 as u32,
                    sift_cpg_mnt_dv_rows_cb,
                    nc.arg1,
                    &mut cl_one,
                )
            }?;
            cl += cl_one;
        }
        Ok(())
    })();
    let mut ec = crate::maint::maintenance_dispatch::EndWalk {
        arg0: (state),
        value0: cl,
        fold: true,
        ..Default::default()
    };
    let end_res = ec.execute();
    loop_res?;
    end_res?;
    Ok(cl)
}

/// # Safety
/// `index`, `out_ok` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_adopt_partitions(
    index: *mut HostRel,
    out_ok: *mut bool,
) -> Result<(), SiftError> {
    let mut c = crate::maint::maintenance_dispatch::AdoptPrep {
        arg0: (index).cast(),
        value0: u64::from(ADOPT_TRIED_INDEX.load(Ordering::Relaxed)),
        value1: ADOPT_TRIED_VER.load(Ordering::Relaxed),
        ..Default::default()
    };
    c.execute()?;
    let mut adopted = false;
    let cx = c.arg4.cast::<HostMemCtx>();
    let old_cx = c.arg5.cast::<HostMemCtx>();
    let scx = c.arg1.cast::<HostMemCtx>();
    let res = (|| -> Result<(), SiftError> {
        if c.flag0 {
            let nsegs = c.number0 as c_int;
            let mut idx: Vec<c_int> = vec![0; (nsegs.max(1)) as usize];
            let mut los = vec![SiftBound::default(); (nsegs.max(1)) as usize];
            let mut np: c_int = 0;
            unsafe {
                sift_rs_maint_adopt_scan(
                    index,
                    scx,
                    c.arg0.cast::<SiftSegEntry>(),
                    nsegs,
                    sift_cpg_mnt_seg_bound_cb,
                    idx.as_mut_ptr(),
                    los.as_mut_ptr(),
                    &mut np,
                )
            }?;
            ADOPT_TRIED_INDEX.store(c.value0 as u32, Ordering::Relaxed);
            ADOPT_TRIED_VER.store(c.value1, Ordering::Relaxed);
            if np >= 2 {
                let mut cc = crate::maint::maintenance_dispatch::AdoptCommit {
                    arg0: (index).cast(),
                    arg1: (c.arg2),
                    arg2: (idx.as_mut_ptr()).cast(),
                    arg3: (los.as_mut_ptr()).cast(),
                    number0: i64::from(np),
                    ..Default::default()
                };
                cc.execute()?;
                adopted = true;
            }
        }
        Ok(())
    })();
    if !scx.is_null() {
        let _ = unsafe { host_mcxt_delete(scx) };
    }
    unsafe { sift_cpg_mcxt_switch(old_cx) };
    let _ = unsafe { host_mcxt_delete(cx) };
    res?;
    unsafe { *out_ok = adopted };
    Ok(())
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_build_merge(
    index: *mut HostRel,
    gap: u32,
    gapn: u32,
    workers: c_int,
) -> Result<(), SiftError> {
    build_merge_impl(index, gap, gapn, workers)
}

/// # Safety
/// `index`, `out_step` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_f1_track_step(
    index: *mut HostRel,
    out_step: *mut c_int,
) -> Result<(), SiftError> {
    let s = track_step_impl(index)?;
    unsafe { *out_step = s };
    Ok(())
}

/// # Safety
/// must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_maint_worker(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    worker_main_impl(main_arg, kind)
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
    {
        let _f = || {
            let r = worker_step_impl(indexoid, last)?;
            unsafe { *out_res = r };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(eb, _f) }
    }
}

/// # Safety
/// `fcinfo`, `out_d`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_maint_sql(
    which: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    out_d: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let d = maint_sql_impl(which, fcinfo)?;
            unsafe { *out_d = d };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(eb, _f) }
    }
}

/// # Safety
/// `index`, `st` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_stats(index: *mut HostRel, st: *mut c_void) -> Result<(), SiftError> {
    col_stats_impl(index, st)
}

/// # Safety
/// `index`, `old`, `moves` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_dv_rekey(
    index: *mut HostRel,
    old: *const u64,
    nold: c_int,
    moves: *const c_void,
    nmoves: c_int,
) -> Result<(), SiftError> {
    dv_rekey_impl(index, old, nold, moves.cast::<SiftDvMoveC>(), nmoves)
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_maint_relocated(
    index: *mut HostRel,
    seg_gen: u64,
    gen2: u64,
    recut: u64,
) -> Result<(), SiftError> {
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
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_maint_net_refresh(index: *mut HostRel) -> Result<(), SiftError> {
    let mut bc = crate::maint::maintenance_dispatch::NetBegin {
        arg0: (index).cast(),
        ..Default::default()
    };
    bc.execute()?;
    if !bc.flag0 {
        return Ok(());
    }
    let scx = bc.arg0.cast::<HostMemCtx>();
    let snap = bc.arg2;
    let res = unsafe {
        sift_rs_maint_net_refresh_scan(
            index,
            scx,
            bc.arg1.cast::<SiftSegEntry>(),
            bc.number0 as c_int,
            sift_cpg_mnt_net_write_cb,
            sift_cpg_mnt_mcxt_switch_cb,
        )
    };
    let _ = unsafe { host_mcxt_delete(scx) };
    unsafe { crate::col::pg_prim::sift_cpg_dir_free(snap) };
    res
}

/// # Safety
/// `index`, `heap` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_maint_reap_overflow(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<(), SiftError> {
    let mut bc = crate::maint::maintenance_dispatch::ReapBegin {
        arg0: (index).cast(),
        arg1: (heap).cast(),
        ..Default::default()
    };
    bc.execute()?;
    if !bc.flag0 {
        return Ok(());
    }
    let state = bc.arg4;
    let res = unsafe {
        sift_rs_maint_reap_overflow_scan(
            index,
            bc.arg0.cast::<HostMemCtx>(),
            bc.arg1.cast::<SiftSegEntry>(),
            bc.arg2.cast::<c_int>(),
            bc.number0 as c_int,
            bc.arg3,
            state,
        )
    };
    let mut ec = crate::maint::maintenance_dispatch::ReapEnd {
        arg0: (state),
        ..Default::default()
    };
    let end_res = ec.execute();
    res?;
    end_res
}

/// # Safety
/// `index`, `heap` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_maint_roots_verify(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<(), SiftError> {
    roots_verify_impl(index, heap)
}

/// # Safety
/// `index`, `out_step` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_maint_promote_next(
    index: *mut HostRel,
    out_step: *mut c_int,
) -> Result<(), SiftError> {
    let s = promote_next_impl(index)?;
    unsafe { *out_step = s };
    Ok(())
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_scope_stamp_concurrent(
    index: *mut HostRel,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let mut c = crate::maint::worker_dispatch::ScopeStampConc {
                arg0: (index).cast(),
                ..Default::default()
            };
            c.execute()
        };
        unsafe { sift_pg_base::guard::run_ffi(eb, _f) }
    }
}

use crate::col::pg_prim::sift_cpg_mcxt_switch as sift_cpg_mnt_mcxt_switch_cb;
