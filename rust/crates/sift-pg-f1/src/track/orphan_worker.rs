use super::orphan_queue::*;
use super::transaction_hooks::*;
use crate::col::pg_prim::{
    sift_cpg_arg_oid, sift_cpg_index_close, sift_cpg_rel_indrelid, sift_cpg_result_row,
    sift_cpg_table_close, sift_cpg_table_open,
};
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index};
use crate::common::host_out;
use crate::leaf::pg;
use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_normal};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF1Log, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_drop_worker_take_work(
    slot_p: *mut c_void,
    first: bool,
    last_seq: &mut u64,
    seen_seq: &mut u64,
    out_xids: *mut u32,
    max_xids: c_int,
    out_nxids: &mut c_int,
    out_new_work: &mut bool,
) {
    unsafe {
        let shm = orphan_shm_ptr();
        let slot = slot_p.cast::<OrphanDbSlotC>();
        orphan_spin(shm, true);
        let sr = &mut *slot;
        let seq = sr.seq;
        let take = sr.nxids.min(max_xids).max(0) as usize;
        if take > 0 {
            sift_pg_base::guard::copy_opt(sr.xids.as_ptr(), out_xids, take);
            sr.nxids = 0;
        }
        *seen_seq = seq;
        *out_new_work = (!first && seq != *last_seq) || take > 0;
        *last_seq = seq;
        *out_nxids = take as i32;
        orphan_spin(shm, false);
    }
}
pub(crate) unsafe fn sift_r3_drop_worker_wait_xids(xids: &[u32]) -> Result<(), SiftError> {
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
pub(crate) unsafe fn sift_r3_drop_worker_list_orphans_tx(
    funcoid: u32,
) -> Result<(*mut TrackTriggerC, c_int), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let wcx = pg::worker_cleanup().cast::<HostMemCtx>();
        let c = pg::run(|eb| {
            pg::raw::host_oid_scan_begin(u64::from(funcoid), 0, true, wcx.cast(), eb)
        })?;
        let res = pg::run(|eb| pg::raw::commit_transaction_command(eb));
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(wcx));
        res?;
        Ok((c.1.cast(), c.0 as c_int))
    }
}
pub(crate) fn sift_r3_drop_worker_drop_one(
    trig_oid: u32,
    relid: u32,
    funcoid: u32,
) -> Result<bool, SiftError> {
    let c = unsafe {
        pg::drop_worker_drop_one_inner(u64::from(trig_oid), u64::from(relid), u64::from(funcoid))
    }?;
    Ok(c != 0)
}
pub(crate) unsafe fn sift_r3_drop_worker_check_done(
    slot_p: *mut c_void,
    seen_seq: u64,
    all: bool,
    expired: bool,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::reset_latch(eb))?;
        let shm = orphan_shm_ptr();
        let slot = slot_p.cast::<OrphanDbSlotC>();
        orphan_spin(shm, true);
        let sr = &mut *slot;
        let rerun = sr.seq != seen_seq;
        let mut done = false;
        if !rerun && (all || expired) {
            sr.worker_pid = 0;
            sr.procno = 0;
            sr.state = 0;
            pg::worker_slot(false, -1);
            done = true;
        }
        orphan_spin(shm, false);
        Ok((done, rerun))
    }
}
pub(crate) fn sift_r3_drop_worker_nap(nap_ms: c_int) -> Result<(), SiftError> {
    unsafe { pg::worker_nap(i64::from(nap_ms)) }
}
pub(crate) fn sift_r3_drop_worker_leave() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::lock_release(eb)).map(|_| ()) }
}
pub(crate) unsafe fn sift_r3_drop_convert_impl() -> Result<c_int, SiftError> {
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
        let funcoid = host_out(INVALID_OID, |o, eb| {
            sift_rs_col_track_function(false, o, eb)
        })?;
        let lc = pg::run(|eb| {
            pg::raw::host_oid_scan_begin(u64::from(funcoid), 0, false, ptr::null_mut(), eb)
        })?;
        let arr = lc.1.cast::<TrackTriggerC>();
        let mut n = 0;
        for &t in sift_pg_base::guard::opt_slice(arr, lc.0 as usize) {
            pg::run(|eb| {
                pg::raw::lock_relation_oid(
                    u64::from(t.relid),
                    i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK),
                    eb,
                )
            })?;
            let idx = host_out(INVALID_OID, |o, eb| {
                sift_rs_col_track_legacy_trigger_index(t.oid, o, eb)
            })?;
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
            crate::track::dv::sift_rs_col_dead_begin(index, log, old_rel, &mut out)
        });
    }
    out.cast()
}
pub unsafe extern "C" fn sift_col_dead_note_row(d: *mut c_void, old: *mut c_void, upto: i16) {
    unsafe {
        pg_global::result(|| crate::track::dv::sift_rs_col_dead_note_row(d.cast(), old, upto));
    }
}
pub unsafe extern "C" fn sift_col_dead_add(d: *mut c_void, key: u64) {
    unsafe {
        pg_global::result(|| crate::track::dv::sift_rs_col_dead_add(d.cast(), key));
    }
}
pub unsafe extern "C" fn sift_col_dead_end(d: *mut c_void) {
    unsafe {
        pg_global::result(|| crate::track::dv::sift_rs_col_dead_end(d.cast()));
    }
}
pub unsafe extern "C" fn sift_col_track_check(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_global::result(|| crate::track::track::sift_rs_col_track_check(heap, index));
    }
}
pub unsafe extern "C" fn sift_col_track_rebaseline(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> bool {
    unsafe {
        pg_global::result_out(false, |r| {
            crate::track::track::sift_rs_col_track_rebaseline(index, heap, r)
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
        pg_global::result(|| {
            crate::track::drop::sift_rs_col_track_dropping(indexoid, heapoid, concurrent)
        });
    }
}
pub unsafe extern "C" fn sift_col_track_orphan_fired() {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_orphan_fired());
    }
}
pub unsafe fn sift_col_track_init() {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_init());
    }
}
pub unsafe extern "C" fn sift_col_track_orphans_main(main_arg: usize) {
    unsafe {
        pg_global::result(|| crate::track::drop::sift_rs_col_track_orphans_main(main_arg as u32));
    }
}
pub unsafe extern "C" fn sift_col_f1_track_reconcile(index: *mut HostRel) {
    unsafe {
        pg_global::result(|| crate::track::track::sift_rs_col_f1_track_reconcile(index));
    }
}
pub use crate::track::track::sift_rs_col_track_own as sift_col_track_own;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_tracking(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_global::result_out(0usize, |out| {
            let relid = sift_cpg_arg_oid(fcinfo, 0);
            let oc =
                pg::run(|eb| pg::raw::inspect_expect(u64::from(relid), core::ptr::null_mut(), eb))?;
            let index = core::ptr::with_exposed_provenance_mut::<u8>(oc as usize);
            #[cfg(feature = "testing")]
            if let Err(e) = pg::run(|eb| pg::raw::open_gate(eb)) {
                sift_cpg_index_close(index.cast(), 0);
                return Err(e);
            }
            let heapoid = sift_cpg_rel_indrelid(index.cast());
            let heap = match crate::common::host_out(ptr::null_mut(), |h, eb| {
                sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, h, eb)
            }) {
                Ok(h) => h,
                Err(e) => {
                    sift_cpg_index_close(index.cast(), 0);
                    return Err(e);
                }
            };
            let mut vals = [false; 4];
            let res =
                crate::track::track::sift_rs_col_f1_tracking(index.cast(), heap, vals.as_mut_ptr());
            sift_cpg_table_close(heap, 0);
            sift_cpg_index_close(index.cast(), 0);
            res?;
            let [v0, v1, v2, v3] = vals;
            let d = [
                usize::from(v0),
                usize::from(v1),
                usize::from(v2),
                usize::from(v3),
            ];
            let nl = [false; 4];
            *out = crate::common::host_out(0usize, |o, eb| {
                sift_cpg_result_row(fcinfo, d.as_ptr(), nl.as_ptr(), o, eb)
            })?;
            Ok(())
        })
    }
}
