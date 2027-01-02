use crate::store::host::{InspectRuntime, StoreCallback, StoreColumn, StoreLock};
use crate::store::space_relocation::prelude::*;
use crate::store::space_relocation::{
    SIFT_CHAIN_BELOW_DEFER, SIFT_CHAIN_BELOW_FALLBACK, SiftMaintSwitch, SpaceChainArg, sift_maint_switch_segments,
};
use sift_abi::{HostRel, HostWriteTarget};
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::GetCurrentTimestamp;

pub(super) enum Step<'a> {
    Move {
        entry: &'a CSiftSegEntry,
        release: &'a [CSiftExtent],
        limit: u32,
        budget: u64,
        recut: u64,
        result: &'a mut (u64, u32),
    },
    Shift {
        entry: &'a CSiftSegEntry,
        budget: u64,
        written: &'a mut u64,
    },
    Shrink {
        entry: &'a CSiftSegEntry,
        keep: u32,
        budget: u64,
        written: &'a mut u64,
    },
    Chain(&'a mut SpaceChainArg),
}
impl Step<'_> {
    fn run(mut self, rel: &HostRel) -> Result<bool, SiftError> {
        let id = match self {
            Self::Move { .. } => 0,
            Self::Shift { .. } => 1,
            Self::Shrink { .. } => 2,
            Self::Chain(_) => 3,
        };
        let r = crate::store::host::store_callback(
            pg_leaf!(StoreCallback; p1: ptr::from_mut(&mut self).cast::<c_void>(), p0: rel.as_ptr(), n1: id, n0: 13),
        )?;
        Ok(r.b0)
    }
    fn execute(&mut self, rel: &HostRel, wt: &HostWriteTarget) -> Result<(), SiftError> {
        unsafe {
            match self {
                Self::Move { entry, release, limit, budget, recut, result } => {
                    let Some((fresh, written)) = sift_rs_f1_store_relocate(rel, wt, entry, release, *limit, *budget)?
                    else {
                        return Ok(());
                    };
                    **result = (written, fresh.header_blk);
                    let ops = sift_mops_of(rel).map_or(ptr::null_mut::<core::ffi::c_void>(), |ops| ops.as_ptr().cast());
                    if !ops.is_null() {
                        let mut ra = pg_leaf!(StoreColumn; n0: 18, n1: 0, p0: ops, p1: rel.as_ptr());
                        ra.u0 = entry.generation;
                        ra.u1 = fresh.generation;
                        ra.u2 = *recut;
                        ra.try_call()?;
                    }
                    publish(wt, entry, &fresh, release, 0, 0, 0)?;
                    if !ops.is_null() {
                        pg_leaf!(StoreColumn; n0: 18, n1: 1, p0: ops, p1: rel.as_ptr()).try_run()?;
                    }
                    log_space_step(rel, c"relocated", GetCurrentTimestamp(), entry, &fresh);
                }
                Self::Shift { entry, budget, written } => {
                    let start = GetCurrentTimestamp();
                    let Some(shift) = sift_rs_f1_store_shift(rel, wt, entry, *budget)? else { return Ok(()) };
                    **written = shift.written;
                    publish(wt, entry, &shift.fresh, &shift.release, 1, 0, 0)?;
                    log_space_step(rel, c"shifted", start, entry, &shift.fresh);
                }
                Self::Shrink { entry, keep, budget, written } => {
                    let start = GetCurrentTimestamp();
                    let Some(shift) = sift_rs_f1_store_shrink(rel, wt, entry, *keep, *budget)? else { return Ok(()) };
                    **written = shift.written;
                    let mut tp = pg_leaf!(InspectRuntime; n0: 6, i0: 5);
                    tp.read();
                    publish(wt, entry, &shift.fresh, &shift.release, 1, *keep, SIFT_CHAIN_BELOW_FALLBACK)?;
                    tp.i0 = 6;
                    tp.read();
                    log_space_step(rel, c"shrunk", start, entry, &shift.fresh);
                }
                Self::Chain(sc) => {
                    let chg = CSiftDirChange {
                        chain_below: sc.keep,
                        chain_below_mode: SIFT_CHAIN_BELOW_DEFER,
                        chain_deferred: Some(core::ptr::NonNull::from(&mut sc.deferred)),
                        extra: INVALID_BUFFER,
                        ..CSiftDirChange::default()
                    };
                    publish_change(wt, &chg)?;
                }
            }
        }
        Ok(())
    }
}
pub(super) fn space_step_cb_dispatch(rel: &HostRel, wt: &HostWriteTarget, arg: &mut Step<'_>) {
    crate::common::rel_result(Some(rel), || arg.execute(rel, wt));
}
fn publish_change(wt: &HostWriteTarget, chg: &CSiftDirChange) -> Result<(), SiftError> {
    let mut pa = pg_leaf!(StoreLock; n0: 10, p0: wt.as_ptr(), p1: ptr::from_ref(chg).cast_mut());
    unsafe { pa.try_call() }
}
fn publish(
    wt: &HostWriteTarget,
    entry: &CSiftSegEntry,
    fresh: &CSiftSegEntry,
    release: &[CSiftExtent],
    nadd: i32,
    chain_below: u32,
    chain_below_mode: u32,
) -> Result<(), SiftError> {
    let mut sw = SiftMaintSwitch::one(&entry.generation, Some(fresh));
    let chg = CSiftDirChange {
        fn_cb: Some(sift_maint_switch_segments),
        arg: core::ptr::NonNull::new(ptr::from_mut(&mut sw).cast()),
        nadd,
        release: release.first().map(core::ptr::NonNull::from),
        nrelease: release.len() as i32,
        chain_below,
        chain_below_mode,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    publish_change(wt, &chg)
}
fn log_space_step(rel: &HostRel, what: &CStr, start: i64, entry: &CSiftSegEntry, fresh: &CSiftSegEntry) {
    unsafe {
        sift_log_maint(rel, what, start, entry.ndocs as i64, fresh.bytes as i64);
    }
}

pub(crate) fn f1s_run_move_step_rs(
    rel: &HostRel,
    entry: &CSiftSegEntry,
    release: &[CSiftExtent],
    limit: u32,
    budget: u64,
    recut: u64,
) -> Result<(bool, u64, u32), SiftError> {
    let mut result = (0, 0);
    let done = Step::Move { entry, release, limit, budget, recut, result: &mut result }.run(rel)?;
    Ok((done, result.0, result.1))
}
pub(crate) fn f1s_run_shift_step_rs(
    rel: &HostRel,
    entry: &CSiftSegEntry,
    budget: u64,
) -> Result<(bool, u64), SiftError> {
    let mut written = 0;
    let done = Step::Shift { entry, budget, written: &mut written }.run(rel)?;
    Ok((done, written))
}
pub(crate) fn f1s_run_shrink_step_rs(
    rel: &HostRel,
    entry: &CSiftSegEntry,
    keep: u32,
    budget: u64,
) -> Result<(bool, u64), SiftError> {
    let mut written = 0;
    let done = Step::Shrink { entry, keep, budget, written: &mut written }.run(rel)?;
    Ok((done, written))
}
pub(crate) fn f1s_run_chain_step_rs(rel: &HostRel, keep: u32) -> Result<(bool, bool), SiftError> {
    let mut sc = SpaceChainArg { keep, deferred: false };
    let done = Step::Chain(&mut sc).run(rel)?;
    Ok((done, sc.deferred))
}
pub fn f1s_test_space_error_rs(old_hdr: u32, new_hdr: u32) -> Result<(), SiftError> {
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if qa.b1 {
        let msg = format!("sift test: error after open buffer relocation publication (header {old_hdr} to {new_hdr})");
        return try_raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None);
    }
    Ok(())
}
