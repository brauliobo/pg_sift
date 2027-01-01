use crate::maint::maintenance_hooks::DvWalkState;
use crate::maint::sql_worker::{
    maint_sql_impl, promote_next_impl, track_step_impl, worker_main_impl, worker_step_impl,
};
use core::ffi::c_int;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::maint_pick::relocated_moves_from_recut;
use sift_host::SiftError;
static ADOPT_TRIED_INDEX: AtomicU32 = AtomicU32::new(0);
static ADOPT_TRIED_VER: AtomicU64 = AtomicU64::new(0);
pub(crate) use super::maintenance_hooks::{
    sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_pagg_rewrite_cb,
};
pub fn sift_rs_col_adopt_partitions(idx: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let cx = sift_pg_base::pg::PgMemCtx::small(
            sift_pg_base::pg::context(crate::col::pg_prim::sift_cpg_mcxt_current()),
            c"sift_col adopt partitions",
        )?;
        let _current = sift_pg_base::pg::PgMcxtGuard::switch(cx.mcxt().as_ptr());
        let Some(dir) = super::maintenance_dispatch::adopt_prep(
            idx,
            ADOPT_TRIED_INDEX.load(Ordering::Relaxed),
            ADOPT_TRIED_VER.load(Ordering::Relaxed),
        )?
        else {
            return Ok(false);
        };
        let parts =
            super::orch::adoptable_partitions(idx, &mut super::merge::dispatch::segment_context()?, dir.columns())?;
        ADOPT_TRIED_INDEX.store(sift_pg_base::pg::RelFields::oid(idx), Ordering::Relaxed);
        ADOPT_TRIED_VER.store(u64::from(dir.header().version), Ordering::Relaxed);
        if parts.len() < 2 {
            return Ok(false);
        }
        super::maintenance_dispatch::adopt_commit(idx, dir.columns(), &parts)?;
        Ok(true)
    }
}
pub fn sift_rs_col_f1_track_step(index: &HostRel) -> Result<c_int, SiftError> {
    track_step_impl(index)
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
            let d = maint_sql_impl(which, &*fcinfo)?;
            *out_d = d;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(eb, _f)
    }
}
pub fn sift_rs_col_dv_rekey(index: &HostRel, old: &[u64]) -> Result<(), SiftError> {
    DvWalkState::rekey(index, old, &[])
}
pub fn sift_rs_maint_relocated(index: &HostRel, seg_gen: u64, gen2: u64, recut: u64) -> Result<(), SiftError> {
    unsafe { DvWalkState::rekey(&*index.as_ptr(), &[seg_gen], &relocated_moves_from_recut(seg_gen, gen2, recut)) }
}
pub use super::maintenance_dispatch::{sift_rs_maint_net_refresh, sift_rs_maint_reap_overflow};
pub fn sift_rs_maint_promote_next(index: &HostRel) -> Result<c_int, SiftError> {
    promote_next_impl(index)
}
pub fn sift_rs_scope_stamp_concurrent(index: &HostRel, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::guard::run_ffi(eb, || crate::maint::worker_dispatch::scope_stamp_conc(&*index.as_ptr())) }
}
