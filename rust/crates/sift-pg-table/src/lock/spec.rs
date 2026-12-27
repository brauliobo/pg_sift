use crate::common::CSiftRowLockPeek;
pub use crate::common::SIFT_SPEC_ACTIVE;
use crate::lock::touched::collect_staged_tids_for;
use core::ffi::c_int;
pub use sift_pg_base::abi::consts::SIFT_SPEC_NONE;
use sift_pg_base::guard::opt_slice_mut;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    RowLockEntry, SpecProbe, rowlock_dirty_probe_entry, rowlock_peek_entry, rowlock_range_bounds,
    rowlock_stage_range, spec_aborted, spec_end, spec_flushed, spec_probe, spec_stage,
    spec_succeeded,
};
pub const SIFT_SPEC_ENDED: c_int = 2;
pub unsafe fn sift_spec_stage(e: *mut RowLockEntry, inserter: u64, token: u32) {
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_stage(entry, inserter, token);
    }
}
pub unsafe fn sift_spec_succeeded(e: *mut RowLockEntry) -> bool {
    unsafe { e.as_mut() }.is_some_and(spec_succeeded)
}
pub unsafe fn sift_spec_flushed(e: *mut RowLockEntry) {
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_flushed(entry);
    }
}
pub unsafe fn sift_spec_aborted(e: *mut RowLockEntry) {
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_aborted(entry);
    }
}
pub unsafe fn sift_spec_probe(
    e: *mut RowLockEntry,
    inserter_running: bool,
    xmin: *mut u32,
    token: *mut u32,
) -> c_int {
    unsafe {
        let Some(entry) = e.as_mut() else {
            return SIFT_SPEC_NONE;
        };
        match spec_probe(entry, inserter_running) {
            SpecProbe::None => SIFT_SPEC_NONE,
            SpecProbe::Ended => SIFT_SPEC_ENDED,
            SpecProbe::Active {
                xmin: x,
                token: tok,
            } => {
                sift_pg_base::guard::write_opt(xmin, x);
                sift_pg_base::guard::write_opt(token, tok);
                SIFT_SPEC_ACTIVE
            }
        }
    }
}
pub unsafe fn sift_spec_end(e: *mut RowLockEntry, xid: u32) {
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_end(entry, xid);
    }
}
pub fn sift_rowlock_range_bounds(lo: u64, hi: u64) -> u64 {
    rowlock_range_bounds(lo, hi)
}
pub unsafe fn sift_rowlock_stage_range(e: *mut RowLockEntry, xid: u64, bounds: u64) -> bool {
    unsafe { e.as_mut() }.is_some_and(|entry| rowlock_stage_range(entry, xid, bounds))
}
pub unsafe fn sift_rs_rowlock_peek_entry(e: *const RowLockEntry) -> CSiftRowLockPeek {
    unsafe { e.as_ref() }.map_or_else(crate::common::CSiftRowLockPeek::default, |entry| {
        let p = rowlock_peek_entry(entry);
        CSiftRowLockPeek {
            locker: p.locker,
            delta_xid: p.delta_xid,
            delta_cid: p.delta_cid,
        }
    })
}
pub unsafe fn sift_rs_rowlock_dirty_probe_entry(
    e: *const RowLockEntry,
    spec_token_out: &mut u32,
    updater_out: &mut u32,
) {
    unsafe {
        let (tok, upd) = e.as_ref().map_or((0, 0), rowlock_dirty_probe_entry);
        *spec_token_out = tok;
        *updater_out = upd;
    }
}
pub unsafe fn sift_rs_rowlock_staged_collect(
    loc: *const RelFileLocator,
    out_tids: *mut u64,
    cap: u32,
) -> u32 {
    let (Some(&loc_ref), dst) = (unsafe { (loc.as_ref(), opt_slice_mut(out_tids, cap as usize)) })
    else {
        return 0;
    };
    if dst.is_empty() {
        return 0;
    }
    collect_staged_tids_for(loc_ref, dst)
}
