//! Rust orchestration for Format 1 change-tracking, DV batching, trigger rows,
//! orphan worker/SHM, and direct C-ABI exports (replacing `f1_pg_track.c` and
//! `f1_pg_track_drop.c`).

use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::col::pg_prim::{
    sift_cpg_arg_oid, sift_cpg_index_close, sift_cpg_rel_indrelid, sift_cpg_result_row,
    sift_cpg_table_close, sift_cpg_table_open,
};
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index};

use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_normal};
use sift_pg_base::pg::frame::pg_rs_call;

use super::orphan_queue::*;
use super::transaction_hooks::*;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_drop_worker_take_work(
    slot_p: *mut c_void,
    first: bool,
    last_seq: *mut u64,
    seen_seq: *mut u64,
    out_xids: *mut u32,
    max_xids: c_int,
    out_nxids: *mut c_int,
    out_new_work: *mut bool,
) {
    let shm = unsafe { orphan_shm_ptr() };
    let slot = slot_p.cast::<OrphanDbSlotC>();
    unsafe { orphan_spin(shm, true) };
    let sr = unsafe { &mut *slot };
    let seq = sr.seq;
    let take = sr.nxids.min(max_xids).max(0) as usize;
    if take > 0 {
        unsafe { ptr::copy_nonoverlapping(sr.xids.as_ptr(), out_xids, take) };
        sr.nxids = 0;
    }
    unsafe {
        *seen_seq = seq;
        *out_new_work = (!first && seq != *last_seq) || take > 0;
        *last_seq = seq;
        *out_nxids = take as c_int;
    }
    unsafe { orphan_spin(shm, false) };
}

pub(crate) unsafe fn sift_r3_drop_worker_wait_xids(
    xids: *const u32,
    nxids: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { pg::raw::set_current_statement_start_timestamp(eb).0 });
    for &x in unsafe { sift_pg_base::guard::opt_slice(xids, nxids.max(0) as usize) } {
        if xid_is_normal(x) {
            crate::try_status!(unsafe { pg::raw::xact_lock_table_wait(u64::from(x), eb).0 });
        }
    }

    let st = unsafe { pg::raw::commit_transaction_command(eb).0 };

    let wcx = unsafe { pg::worker_cleanup() }.cast::<HostMemCtx>();
    unsafe { crate::col::pg_prim::sift_cpg_mcxt_switch(wcx) };
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_list_orphans_tx(
    funcoid: u32,
    out_arr: *mut *mut TrackTriggerC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { pg::raw::set_current_statement_start_timestamp(eb).0 });

    let wcx = unsafe { pg::worker_cleanup() }.cast::<HostMemCtx>();
    let c = crate::pg_value!(unsafe {
        pg::raw::host_oid_scan_begin(u64::from(funcoid), 0, true, wcx.cast(), eb)
    });

    let st = unsafe { pg::raw::commit_transaction_command(eb).0 };
    unsafe { crate::col::pg_prim::sift_cpg_mcxt_switch(wcx) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_arr = c.1.cast();
            *out_n = c.0 as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_drop_one(
    trig_oid: u32,
    relid: u32,
    funcoid: u32,
) -> Result<bool, sift_host::SiftError> {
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
    out_done: *mut bool,
    out_rerun: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { pg::raw::reset_latch(eb).0 });
    let shm = unsafe { orphan_shm_ptr() };
    let slot = slot_p.cast::<OrphanDbSlotC>();
    unsafe { orphan_spin(shm, true) };
    let sr = unsafe { &mut *slot };
    let rerun = sr.seq != seen_seq;
    let mut done = false;
    if !rerun && (all || expired) {
        sr.worker_pid = 0;
        sr.procno = 0;
        sr.state = 0;

        unsafe { pg::worker_slot(false, -1) };
        done = true;
    }
    unsafe { orphan_spin(shm, false) };
    unsafe {
        *out_rerun = rerun;
        *out_done = done;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_drop_worker_nap(nap_ms: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { pg::worker_nap(i64::from(nap_ms)) }
}

pub(crate) unsafe fn sift_r3_drop_worker_leave(eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::lock_release(eb).0 }
}

pub(crate) unsafe fn sift_r3_drop_convert_impl(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe {
        pg::raw::require_writable(c"sift.col_track_convert()".as_ptr().cast_mut().cast(), eb).0
    });
    let su = crate::pg_value!(unsafe { pg::raw::superuser(eb) });
    if su == 0 {
        return unsafe {
            ereport_b2(
                PG_ERROR,
                ERRCODE_INSUFFICIENT_PRIVILEGE,
                "must be superuser to convert the triggers of track_changes",
                None,
                None,
                eb,
            )
        };
    }
    let mut funcoid = INVALID_OID;
    crate::try_status!(unsafe { sift_rs_col_track_function(false, &mut funcoid, eb) });
    let lc = crate::pg_value!(unsafe {
        pg::raw::host_oid_scan_begin(u64::from(funcoid), 0, false, core::ptr::null_mut(), eb)
    });
    let arr = lc.1.cast::<TrackTriggerC>();
    let cnt = lc.0 as usize;
    let mut n = 0;
<<<<<<< HEAD
    for i in 0..cnt {
        let t = unsafe { *arr.add(i) };

        crate::try_status!(unsafe {
            pg::raw::lock_relation_oid(
                u64::from(t.relid),
                i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK),
                eb,
            )
            .0
        });
=======
    for &t in unsafe { sift_pg_base::guard::opt_slice(arr, cnt) } {
        let mut lkc = CpgCall::default()
            .u(0, u64::from(t.relid))
            .i(1, i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK));
        crate::try_status!(unsafe { b2_op(26, &mut lkc, eb) });
>>>>>>> f702c2d3ab (rust: refactor: replace raw pointer arithmetic and unsafe loops with safe slices across sift-pg crates)
        let mut idx = INVALID_OID;
        crate::try_status!(unsafe { sift_rs_col_track_legacy_trigger_index(t.oid, &mut idx, eb) });
        if oid_is_valid(idx) {
            crate::try_status!(unsafe {
                pg::raw::undepend(u64::from(t.oid), u64::from(idx), eb).0
            });
            n += 1;
        }
    }
    unsafe { *out_n = n };
    SiftStatus::Ok
}

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_track*.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_begin(
    index: *mut c_void,
    log: *mut c_void,
    old_rel: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_begin(index, log, old_rel, &mut out, eb)
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_note_row(d: *mut c_void, old: *mut c_void, upto: i16) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_note_row(d.cast(), old, upto, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_add(d: *mut c_void, key: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_add(d.cast(), key, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_end(d: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_end(d.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_check(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_track_check(heap, index, eb)
        });
    }
}

pub unsafe fn sift_col_track_install(heap: *mut c_void, index: *mut c_void, concurrent: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_track_install(heap, index, concurrent, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_rebaseline(index: *mut c_void, heap: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |r, eb| {
            crate::track::track::sift_rs_col_track_rebaseline(index, heap, r, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_delete_trigger(trigger: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_delete_trigger(trigger, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_dropping(indexoid: u32, heapoid: u32, concurrent: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_dropping(indexoid, heapoid, concurrent, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_orphan_fired() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_orphan_fired(eb)
        });
    }
}

pub unsafe fn sift_col_track_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_init(eb)
        });
    }
}

pub unsafe extern "C" fn sift_col_track_orphans_main(main_arg: usize) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_orphans_main(main_arg as u32, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_track_reconcile(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_f1_track_reconcile(index, eb)
        });
    }
}

pub unsafe fn sift_col_track_own(log: *const c_void) -> bool {
    unsafe { crate::track::track::sift_rs_col_track_own(log) }
}

pub unsafe fn sift_col_track_ok_log(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    log: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            crate::track::track::sift_rs_col_track_ok_log(index, heap, snap, log, o, eb)
        })
    }
}

pub unsafe fn sift_col_track_incomplete(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            crate::track::track::sift_rs_col_track_incomplete(index, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_tracking(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let relid = sift_cpg_arg_oid(fcinfo, 0);
            let oc;
            crate::try_status!({
                let (status, value) =
                    pg::raw::inspect_expect(u64::from(relid), core::ptr::null_mut(), eb);
                oc = value;
                status
            });
            let index = oc as usize as *mut c_void;
            let heapoid = sift_cpg_rel_indrelid(index);
            let mut heap = ptr::null_mut();
            let st = sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb);
            if st != SiftStatus::Ok {
                sift_cpg_index_close(index, 0);
                return st;
            }
            let mut vals = [false; 4];
            let st =
                crate::track::track::sift_rs_col_f1_tracking(index, heap, vals.as_mut_ptr(), eb);
            sift_cpg_table_close(heap, 0);
            sift_cpg_index_close(index, 0);
            if st != SiftStatus::Ok {
                return st;
            }
            let d = [
                usize::from(vals[0]),
                usize::from(vals[1]),
                usize::from(vals[2]),
                usize::from(vals[3]),
            ];
            let nl = [false; 4];
            sift_cpg_result_row(fcinfo, d.as_ptr(), nl.as_ptr(), &mut out, eb)
        });
    }
    out
}
