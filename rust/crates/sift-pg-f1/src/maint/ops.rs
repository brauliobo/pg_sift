use crate::maint::dv_net_orch::sift_rs_maint_net_refresh_scan;
use crate::maint::inspect_orch::sift_rs_maint_reap_overflow_scan;
use crate::maint::maintenance_hooks::DvWalkState;
use crate::maint::orch::adoptable_partitions;
use crate::maint::sql_worker::{
    maint_sql_impl, promote_next_impl, track_step_impl, worker_main_impl, worker_step_impl,
};
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::c_int;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::maint_pick::relocated_moves_from_recut;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
static ADOPT_TRIED_INDEX: AtomicU32 = AtomicU32::new(0);
static ADOPT_TRIED_VER: AtomicU64 = AtomicU64::new(0);
pub(crate) use super::maintenance_hooks::{
    sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_pagg_rewrite_cb,
};
pub unsafe fn sift_rs_col_adopt_partitions(index: *mut HostRel, out_ok: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let idx = &*index;
        let c = crate::maint::maintenance_dispatch::adopt_prep(
            idx,
            ADOPT_TRIED_INDEX.load(Ordering::Relaxed),
            ADOPT_TRIED_VER.load(Ordering::Relaxed),
        )?;
        let mut adopted = false;
        let res = (|| -> Result<(), SiftError> {
            if c.ready {
                let parts = adoptable_partitions(
                    idx,
                    sift_pg_base::pg::context(c.scx),
                    opt_slice(c.segs, c.nsegs.max(0) as usize),
                )?;
                ADOPT_TRIED_INDEX.store(c.oid, Ordering::Relaxed);
                ADOPT_TRIED_VER.store(c.ver, Ordering::Relaxed);
                if parts.len() >= 2 {
                    crate::maint::maintenance_dispatch::adopt_commit(idx, c.snap, &parts)?;
                    adopted = true;
                }
            }
            Ok(())
        })();
        if !c.scx.is_null() {
            let _ = host_mcxt_delete(c.scx);
        }
        drop(c.guard);
        let _ = host_mcxt_delete(c.cx);
        res?;
        *out_ok = adopted;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_f1_track_step(index: &HostRel, out_step: *mut c_int) -> Result<(), SiftError> {
    let s = track_step_impl(unsafe { &*index.as_ptr() })?;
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
        let _f = || {
            let r = worker_step_impl(indexoid, last)?;
            *out_res = r;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(eb, _f)
    }
}
pub unsafe extern "C" fn sift_rs_col_maint_sql(
    which: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    out_d: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let d = maint_sql_impl(which, fcinfo)?;
            *out_d = d;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(eb, _f)
    }
}
pub unsafe fn sift_rs_col_dv_rekey(index: &HostRel, old: *const u64, nold: c_int) -> Result<(), SiftError> {
    unsafe { DvWalkState::rekey(&*index.as_ptr(), opt_slice(old, nold.max(0) as usize), &[]) }
}
pub unsafe fn sift_rs_maint_relocated(index: &HostRel, seg_gen: u64, gen2: u64, recut: u64) -> Result<(), SiftError> {
    unsafe { DvWalkState::rekey(&*index.as_ptr(), &[seg_gen], &relocated_moves_from_recut(seg_gen, gen2, recut)) }
}
pub unsafe fn sift_rs_maint_net_refresh(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let Some((scx, segs, nsegs, snap)) = crate::maint::maintenance_dispatch::net_refresh_begin(&*index.as_ptr())?
        else {
            return Ok(());
        };
        let res = sift_rs_maint_net_refresh_scan(
            &*index.as_ptr(),
            sift_pg_base::pg::context(scx),
            opt_slice(segs, nsegs.max(0) as usize),
        );
        let _ = host_mcxt_delete(scx);
        crate::col::pg_prim::sift_cpg_dir_free(snap);
        res
    }
}
pub unsafe fn sift_rs_maint_reap_overflow(index: *mut HostRel, heap: *mut HostRel) -> Result<(), SiftError> {
    let Some((scx, segs, ord, n, dead_cb, state)) =
        (unsafe { crate::maint::maintenance_dispatch::reap_overflow_begin(&*index, &*heap)? })
    else {
        return Ok(());
    };
    let res = unsafe {
        sift_rs_maint_reap_overflow_scan(&*index, sift_pg_base::pg::context(scx), segs, ord, n, dead_cb, state)
    };
    unsafe { crate::maint::maintenance_dispatch::reap_overflow_end(state) };
    res
}
pub unsafe fn sift_rs_maint_promote_next(index: &HostRel, out_step: *mut c_int) -> Result<(), SiftError> {
    let s = promote_next_impl(unsafe { &*index.as_ptr() })?;
    unsafe { *out_step = s };
    Ok(())
}
pub unsafe fn sift_rs_scope_stamp_concurrent(index: &HostRel, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::guard::run_ffi(eb, || crate::maint::worker_dispatch::scope_stamp_conc(&*index.as_ptr())) }
}
