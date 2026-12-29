use crate::col::pg_prim::sift_cpg_mcxt_switch;
use crate::maint::dv_net_orch::{
    sift_rs_dv_rekey_plan, sift_rs_dv_settle_fold_rec, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live, sift_rs_maint_net_refresh_scan,
};
use crate::maint::inspect_orch::sift_rs_maint_reap_overflow_scan;
use crate::maint::orch::sift_rs_maint_adopt_scan;
use crate::maint::pick::{SiftDvMoveC, sift_rs_maint_relocated_moves};
use crate::maint::sql_worker::{
    maint_sql_impl, promote_next_impl, track_step_impl, worker_main_impl, worker_step_impl,
};
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::range::SiftBound;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
        sift_host::sort::sort_unstable_by_key(&mut bu[..], |m| (m.seg_gen, m.unit));
        let Some((state, settle_rs)) = crate::maint::maintenance_dispatch::dv_rekey_begin(index)?
        else {
            return Ok(());
        };
        let mut keys_buf: Vec<u64> = Vec::new();
        let loop_res = (|| -> Result<(), SiftError> {
            while let Some(r) = crate::maint::maintenance_dispatch::dv_walk_next(state, false)? {
                let (mut g2, mut u2) = (0u64, 0u32);
                let plan = sift_rs_dv_rekey_plan(
                    &ng,
                    bu.as_ptr(),
                    bu.len() as i32,
                    r.generation,
                    r.part,
                    &mut g2,
                    &mut u2,
                );
                if plan == 0 || r.aborted {
                    continue;
                }
                let mut live = false;
                sift_rs_dv_settle_rec_live(
                    settle_rs,
                    r.generation,
                    r.part,
                    r.row_lo,
                    r.span,
                    sift_cpg_mnt_dv_or_bits_cb,
                    r.rec,
                    ptr::null_mut(),
                    &mut live,
                )?;
                if !live {
                    continue;
                }
                if plan == 2 {
                    crate::maint::maintenance_dispatch::dv_rekey_emit_move(state, g2, u2)?;
                } else {
                    let need = (r.count as usize).max(1);
                    if keys_buf.len() < need {
                        keys_buf.resize(need, 0);
                    }
                    let nm = sift_pg_base::guard::result_out(0u32, |output| {
                        sift_rs_dv_settle_rec_keys(
                            settle_rs,
                            r.generation,
                            r.part,
                            r.row_lo,
                            r.span,
                            r.count,
                            true,
                            sift_cpg_mnt_dv_rows_cb,
                            r.rec,
                            keys_buf.as_mut_ptr(),
                            output,
                        )
                    })?;
                    crate::maint::maintenance_dispatch::dv_rekey_emit_keys(
                        state,
                        &keys_buf[..(nm as usize)],
                    )?;
                }
            }
            Ok(())
        })();
        let end_res = crate::maint::maintenance_dispatch::end_dv_walk(state, 0, false);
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
    let (state, settle_rs) =
        unsafe { crate::maint::maintenance_dispatch::dv_fold_begin(index, log, hz, newest)? };
    let mut cl = 0u64;
    let loop_res = (|| -> Result<(), SiftError> {
        while let Some(r) =
            unsafe { crate::maint::maintenance_dispatch::dv_walk_next(state, true)? }
        {
            let mut cl_one = 0u64;
            unsafe {
                sift_rs_dv_settle_fold_rec(
                    settle_rs,
                    r.generation,
                    r.part,
                    r.row_lo,
                    r.span,
                    r.count,
                    sift_cpg_mnt_dv_rows_cb,
                    r.rec,
                    &mut cl_one,
                )
            }?;
            cl += cl_one;
        }
        Ok(())
    })();
    let end_res = unsafe { crate::maint::maintenance_dispatch::end_dv_walk(state, cl, true) };
    loop_res?;
    end_res?;
    Ok(cl)
}
pub unsafe fn sift_rs_col_adopt_partitions(
    index: *mut HostRel,
    out_ok: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let c = crate::maint::maintenance_dispatch::adopt_prep(
            index,
            ADOPT_TRIED_INDEX.load(Ordering::Relaxed),
            ADOPT_TRIED_VER.load(Ordering::Relaxed),
        )?;
        let mut adopted = false;
        let res = (|| -> Result<(), SiftError> {
            if c.ready {
                let mut idx: Vec<c_int> = vec![0; c.nsegs.max(1) as usize];
                let mut los = vec![SiftBound::default(); c.nsegs.max(1) as usize];
                let mut np: c_int = 0;
                sift_rs_maint_adopt_scan(
                    index,
                    c.scx,
                    c.segs,
                    c.nsegs,
                    sift_cpg_mnt_seg_bound_cb,
                    idx.as_mut_ptr(),
                    los.as_mut_ptr(),
                    &mut np,
                )?;
                ADOPT_TRIED_INDEX.store(c.oid, Ordering::Relaxed);
                ADOPT_TRIED_VER.store(c.ver, Ordering::Relaxed);
                if np >= 2 {
                    crate::maint::maintenance_dispatch::adopt_commit(
                        index,
                        c.snap,
                        &idx,
                        &los,
                        np as usize,
                    )?;
                    adopted = true;
                }
            }
            Ok(())
        })();
        if !c.scx.is_null() {
            let _ = host_mcxt_delete(c.scx);
        }
        sift_cpg_mcxt_switch(c.old_cx);
        let _ = host_mcxt_delete(c.cx);
        res?;
        *out_ok = adopted;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_f1_track_step(
    index: *mut HostRel,
    out_step: *mut c_int,
) -> Result<(), SiftError> {
    let s = track_step_impl(index)?;
    unsafe { *out_step = s };
    Ok(())
}
pub fn sift_rs_col_maint_worker(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    worker_main_impl(main_arg, kind)
}
pub unsafe extern "C" fn sift_rs_maint_worker_step(
    indexoid: u32,
    last: bool,
    out_res: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let r = worker_step_impl(indexoid, last)?;
                *out_res = r;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(eb, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_col_maint_sql(
    which: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    out_d: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let d = maint_sql_impl(which, fcinfo)?;
                *out_d = d;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(eb, _f)
        }
    }
}
pub unsafe fn sift_rs_col_dv_rekey(
    index: *mut HostRel,
    old: *const u64,
    nold: c_int,
    moves: *const c_void,
    nmoves: c_int,
) -> Result<(), SiftError> {
    dv_rekey_impl(index, old, nold, moves.cast::<SiftDvMoveC>(), nmoves)
}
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
pub unsafe fn sift_rs_maint_net_refresh(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let Some((scx, segs, nsegs, snap)) =
            crate::maint::maintenance_dispatch::net_refresh_begin(index)?
        else {
            return Ok(());
        };
        let res = sift_rs_maint_net_refresh_scan(
            index,
            scx,
            opt_slice(segs, nsegs.max(0) as usize),
            nsegs,
            sift_cpg_mnt_net_write_cb,
        );
        let _ = host_mcxt_delete(scx);
        crate::col::pg_prim::sift_cpg_dir_free(snap);
        res
    }
}
pub unsafe fn sift_rs_maint_reap_overflow(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<(), SiftError> {
    let Some((scx, segs, ord, n, dead_cb, state)) =
        (unsafe { crate::maint::maintenance_dispatch::reap_overflow_begin(index, heap)? })
    else {
        return Ok(());
    };
    let res = unsafe { sift_rs_maint_reap_overflow_scan(index, scx, segs, ord, n, dead_cb, state) };
    unsafe { crate::maint::maintenance_dispatch::reap_overflow_end(state) };
    res
}
pub unsafe fn sift_rs_maint_promote_next(
    index: *mut HostRel,
    out_step: *mut c_int,
) -> Result<(), SiftError> {
    let s = promote_next_impl(index)?;
    unsafe { *out_step = s };
    Ok(())
}
pub unsafe fn sift_rs_scope_stamp_concurrent(
    index: *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::maint::worker_dispatch::scope_stamp_conc(index)
        })
    }
}
