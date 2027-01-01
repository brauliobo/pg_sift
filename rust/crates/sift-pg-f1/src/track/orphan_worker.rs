use super::orphan_queue::scan_triggers;
use super::transaction_hooks::*;
use crate::col::pg_prim::{
    sift_cpg_arg_oid, sift_cpg_index_close, sift_cpg_rel_indrelid, sift_cpg_result_row, sift_cpg_table_close,
    sift_cpg_table_open,
};
use crate::col::track::swap::sift_rs_col_track_function;
use crate::common::host_out;
use crate::leaf::pg;
use crate::track::{TrackTriggerC, oid_is_valid, xid_is_normal};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF1Log, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;

pub(super) fn drop_worker_wait_xids(xids: &[u32]) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        for &x in xids {
            if xid_is_normal(x) {
                pg::run(|eb| pg::raw::xact_lock_table_wait(u64::from(x), eb))?;
            }
        }
        let res = pg::run(|eb| pg::raw::commit_transaction_command(eb));
        let wcx = pg::worker_cleanup().cast::<HostMemCtx>();
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(wcx));
        res
    }
}

pub(super) fn drop_worker_list_orphans_tx(funcoid: u32) -> Result<Vec<TrackTriggerC>, SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let wcx = pg::worker_cleanup().cast::<HostMemCtx>();
        let out = scan_triggers(funcoid, 0, true, wcx.as_ref())?;
        let res = pg::run(|eb| pg::raw::commit_transaction_command(eb));
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(wcx));
        res?;
        Ok(out)
    }
}

pub(super) fn drop_worker_drop_one(trig_oid: u32, relid: u32, funcoid: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg::drop_worker_drop_one_inner(u64::from(trig_oid), u64::from(relid), u64::from(funcoid))? } != 0)
}

pub(super) fn drop_worker_nap(nap_ms: c_int) -> Result<(), SiftError> {
    unsafe { pg::worker_nap(i64::from(nap_ms)) }
}

pub(super) fn drop_worker_leave() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::lock_release(eb)).map(|_| ()) }
}

pub(super) fn drop_convert_impl() -> Result<c_int, SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::require_writable(c"sift.col_track_convert()".as_ptr().cast(), eb))?;
        if pg::run(|eb| pg::raw::superuser(eb))? == 0 {
            ereport_b2(
                PG_ERROR,
                ERRCODE_INSUFFICIENT_PRIVILEGE,
                "must be superuser to convert the triggers of track_changes",
                None,
                None,
            )?;
            return Ok(0);
        }
        let funcoid = sift_rs_col_track_function(false)?;
        let triggers = scan_triggers(funcoid, 0, false, None)?;
        let mut n = 0;
        for t in triggers {
            pg::run(|eb| pg::raw::lock_relation_oid(u64::from(t.relid), i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK), eb))?;
            let idx = crate::col::track::hear::th_depend_index(t.oid, true)?;
            if oid_is_valid(idx) {
                pg::run(|eb| pg::raw::undepend(u64::from(t.oid), u64::from(idx), eb))?;
                n += 1;
            }
        }
        Ok(n)
    }
}

pub unsafe extern "C" fn sift_col_dead_begin(
    index: *mut HostRel,
    log: *mut HostF1Log,
    old_rel: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            let idx = index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?;
            let lg = log.as_ref().ok_or_else(|| SiftError::invalid("null log"))?;
            let old = old_rel.cast::<HostRel>().as_ref().ok_or_else(|| SiftError::invalid("null old_rel"))?;
            out = Box::into_raw(crate::track::dv::sift_rs_col_dead_begin(idx, lg, old)?);
            Ok(())
        });
    }
    out.cast()
}
pub unsafe extern "C" fn sift_col_dead_note_row(d: *mut c_void, old: *mut c_void, upto: i16) {
    unsafe {
        pg_global::result(|| {
            let (Some(st), Some(slot)) =
                (d.cast::<crate::track::dv::SiftColDeadRs>().as_mut(), old.cast::<sift_abi::HostSlot>().as_ref())
            else {
                return Ok(());
            };
            crate::track::dv::sift_rs_col_dead_note_row(st, slot, upto)
        });
    }
}
pub unsafe extern "C" fn sift_col_dead_add(d: *mut c_void, key: u64) {
    unsafe {
        pg_global::result(|| {
            let st = d
                .cast::<crate::track::dv::SiftColDeadRs>()
                .as_mut()
                .ok_or_else(|| SiftError::invalid("null SiftColDeadRs"))?;
            crate::track::dv::sift_rs_col_dead_add(st, key)
        });
    }
}
pub unsafe extern "C" fn sift_col_dead_end(d: *mut c_void) {
    unsafe {
        pg_global::result(|| {
            let Some(boxed) = sift_pg_base::guard::take_raw_box(d.cast()) else {
                return Ok(());
            };
            crate::track::dv::sift_rs_col_dead_end(boxed)
        });
    }
}
pub unsafe extern "C" fn sift_col_track_check(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_global::result(|| {
            crate::track::track::sift_rs_col_track_check(
                {
                    let _h: *const sift_abi::HostRel = heap;
                    _h.as_ref()
                },
                {
                    let _h: *const sift_abi::HostRel = index;
                    _h.as_ref()
                },
            )
        });
    }
}
pub unsafe extern "C" fn sift_col_track_rebaseline(index: *mut HostRel, heap: *mut HostRel) -> bool {
    unsafe {
        pg_global::result_out(false, |r| {
            let idx = index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?;
            let hp = heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?;
            *r = crate::track::track::sift_rs_col_track_rebaseline(idx, hp)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_track_delete_trigger(trigger: u32) {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_delete_trigger(trigger));
    }
}
pub unsafe fn sift_col_track_dropping(indexoid: u32, heapoid: u32, concurrent: bool) {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_dropping(indexoid, heapoid, concurrent));
    }
}
pub unsafe extern "C" fn sift_col_track_orphan_fired() {
    unsafe {
        pg_global::result(crate::track::drop::sift_rs_col_track_orphan_fired);
    }
}
pub unsafe fn sift_col_track_init() {
    unsafe {
        pg_global::result(crate::track::drop::sift_rs_col_track_init);
    }
}
pub unsafe extern "C" fn sift_col_track_orphans_main(main_arg: usize) {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_orphans_main(main_arg as u32));
    }
}
pub unsafe extern "C" fn sift_col_f1_track_reconcile(index: *mut HostRel) {
    unsafe {
        pg_global::result(|| {
            crate::track::track::sift_rs_col_f1_track_reconcile({
                let _h: *const sift_abi::HostRel = index;
                _h.as_ref()
            })
        });
    }
}
pub use crate::track::track::sift_rs_col_track_own as sift_col_track_own;

struct RelPairCloseGuard {
    index: *mut HostRel,
    heap: *mut HostRel,
}
impl Drop for RelPairCloseGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.heap.is_null() {
                sift_cpg_table_close(self.heap, 0);
            }
            if !self.index.is_null() {
                sift_cpg_index_close(self.index, 0);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_tracking(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_global::result_out(0usize, |out| {
            let relid = sift_cpg_arg_oid(fcinfo, 0);
            let oc = pg::run(|eb| pg::raw::inspect_expect(u64::from(relid), ptr::null_mut(), eb))?;
            let index = ptr::with_exposed_provenance_mut::<HostRel>(oc as usize);
            let mut guard = RelPairCloseGuard { index, heap: ptr::null_mut() };
            #[cfg(feature = "testing")]
            pg::run(|eb| pg::raw::open_gate(eb))?;
            let heapoid = sift_cpg_rel_indrelid(index);
            let heap = host_out(ptr::null_mut(), |h, eb| sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, h, eb))?;
            guard.heap = heap;
            let (idx_r, heap_r) = (
                index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
                heap.as_ref().ok_or_else(|| SiftError::invalid("null heap"))?,
            );
            let vals = crate::track::track::f1_tracking_ref(idx_r, heap_r)?;
            drop(guard);
            let [v0, v1, v2, v3] = vals;
            let d = [usize::from(v0), usize::from(v1), usize::from(v2), usize::from(v3)];
            let nl = [false; 4];
            *out = host_out(0usize, |o, eb| sift_cpg_result_row(fcinfo, d.as_ptr(), nl.as_ptr(), o, eb))?;
            Ok(())
        })
    }
}
