#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};

use sift_abi::HostMemCtx;

use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::compact::exec::CSiftCompactResult;

pub(crate) use super::f2cv_vac_op::*;

#[cfg(feature = "testing")]
thread_local! {
    pub(crate) static CLAIM_ROUTE_VISITS: Cell<u64> = const { Cell::new(u64::MAX) };
}

use sift_pg_agg_exec::abi::pg_sys::WaitForParallelWorkersToAttach;
unsafe extern "C" {
    pub(crate) fn sift_f2c_fanout() -> i64;
    pub(crate) fn sift_f2c_l0_fanout() -> i64;
    pub(crate) fn sift_f2c_l0_max() -> i64;
    pub(crate) fn sift_f2c_l1_max() -> i64;
    pub(crate) fn sift_f2c_holdoff_count() -> u32;
    pub(crate) fn sift_r3_temp_file_limit() -> c_int;
    pub(crate) fn sift_f2c_adopt_limit() -> c_int;
    pub(crate) fn sift_f2v_now_us() -> i64;
    pub(crate) fn sift_f2v_naptime_ms() -> c_int;
    pub(crate) fn sift_f2v_top_xid() -> u32;
    pub(crate) fn sift_f2v_is_autovac() -> bool;
    pub(crate) fn sift_f2c_err_is_space() -> bool;
    pub(crate) fn sift_f2c_rowbuf_caps(rows_out: *mut c_int, elems_out: *mut u32);
    pub(crate) fn sift_f2c_interrupts_hold(hold: bool);
    pub(crate) fn sift_f2c_gate_compact();
    pub(crate) fn sift_f2c_gate_release();
    pub(crate) fn sift_f2c_gate_rows();
    pub(crate) fn sift_f2c_gate_parallel();
    pub(crate) fn sift_f2c_gate_fold(folded: bool);
    pub(crate) fn sift_f2c_gate_vacuum();
    pub(crate) fn sift_f2c_bridge_slot_push(list: *mut c_void, slot: c_int) -> *mut c_void;
    pub(crate) fn sift_f2c_bridge_slots_finish(list: *mut c_void, committed: bool);
    pub(crate) fn sift_f2c_compact_note(res: *const CSiftCompactResult, is_join: bool, done: bool);
    pub(crate) fn sift_f2c_rel_is_table(rel: *mut sift_abi::HostRel) -> bool;
    pub(crate) fn sift_xform_pg_rel_id(rel: *mut sift_abi::HostRel) -> u32;
    pub(crate) fn sift_f2v_rel_indisvalid(rel: *mut sift_abi::HostRel) -> bool;
    pub(crate) fn sift_f2v_drop_vm_note_eligible(rel: *mut sift_abi::HostRel) -> bool;
    pub(crate) fn sift_f2v_keeps_dead(rel: *mut sift_abi::HostRel) -> bool;
    pub(crate) fn sift_f2v_tail_tier(rel: *mut sift_abi::HostRel) -> c_int;
    pub(crate) fn sift_f2c_mem_cx_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub(crate) fn sift_f2c_mem_budget(mem: *const c_void) -> usize;
    pub(crate) fn sift_f2v_my_db_rel(
        rel: *mut sift_abi::HostRel,
        db_out: *mut u32,
        rel_out: *mut u32,
    );
    pub(crate) fn sift_f2c_par_env(
        rel: *mut sift_abi::HostRel,
        w: *mut c_int,
        mm: *mut c_int,
        mp: *mut c_int,
        blk: *mut bool,
        rid: *mut u32,
    );
    pub(crate) fn sift_f2v_par_env(
        rel: *mut sift_abi::HostRel,
        mm: *mut c_int,
        mp: *mut c_int,
        blk: *mut bool,
        is_idx: *mut bool,
        rid: *mut u32,
    );
    pub(crate) fn sift_f2v_sweep_env(
        rel: *mut sift_abi::HostRel,
        pw: *mut bool,
        ip: *mut bool,
        lb: *mut bool,
        vw: *mut c_int,
        pwk: *mut c_int,
        mw: *mut c_int,
    );
    pub(crate) fn sift_f2c_par_fileset_init(fs: *mut c_void, pcxt: *mut c_void);
    pub(crate) fn sift_f2c_par_finish_workers(pcxt: *mut c_void, cx: *mut HostMemCtx) -> bool;
    pub(crate) fn sift_f2c_par_write_wide(
        fs: *mut c_void,
        share: u32,
        ext: *const CExtent,
        n: c_int,
    );
    pub(crate) fn sift_f2c_par_read_wide(fs: *mut c_void, share: u32, n: u32, dst: *mut CExtent);
    pub(crate) fn sift_f2c_par_dsm_fail(tag: *const c_char);
    pub(crate) fn sift_f2v_par_leader_ptrs(
        ldr: *mut c_void,
        sh: *mut *mut c_void,
        pt: *mut *mut c_void,
    );
    pub(crate) fn sift_f2v_par_queue_init(
        q: *mut c_void,
        is_index: bool,
        relid: u32,
        slice_kb: c_int,
    );
    pub(crate) fn sift_f2v_par_drain_begin(
        rel: *mut sift_abi::HostRel,
        mode: c_int,
        q: *mut c_void,
        prev: *mut *mut c_void,
    );
    pub(crate) fn sift_f2v_par_drain_end(
        rel: *mut sift_abi::HostRel,
        mode: c_int,
        prev: *mut c_void,
    );
    pub(crate) fn sift_f2c_derived_part_preagg_off(part: *const c_void) -> u64;
    pub(crate) fn sift_f2c_derived_view_nout(view: *const c_void) -> u16;
    pub(crate) fn sift_f2c_derived_cubes_fields(
        cubes: *const c_void,
        c: *mut *const c_void,
        sk: *mut *const c_void,
        nc: *mut c_int,
    );
    pub(crate) fn sift_f2c_hyb_derived_preagg(part: *const c_void) -> *mut c_void;
    pub(crate) fn sift_f2c_preagg_am() -> u32;
    pub(crate) fn sift_f2c_preagg_heap(rel: *mut sift_abi::HostRel) -> *mut c_void;
    pub(crate) fn sift_f2c_index_am(oid: u32) -> u32;
    pub(crate) fn sift_f2c_needs_dicts(idx: *mut c_void) -> bool;
    pub(crate) fn sift_f2v_report_vacuum(rel: *mut sift_abi::HostRel, live: u64, dead: u64);
    pub(crate) fn sift_f2v_policy_index(rel: *mut sift_abi::HostRel, l0: *mut c_int, sc: *mut f64);
    fn LockPage(rel: *mut sift_abi::HostRel, blkno: u32, lockmode: c_int);

}

#[allow(non_snake_case)]
#[inline]
unsafe fn ConditionalLockPage(rel: *mut sift_abi::HostRel, blkno: u32, lockmode: c_int) -> bool {
    unsafe { crate::pg::externs::ConditionalLockPage(rel, blkno, lockmode) }
}

#[allow(non_snake_case)]
#[inline]
unsafe fn UnlockPage(rel: *mut sift_abi::HostRel, blkno: u32, lockmode: c_int) {
    unsafe { crate::pg::externs::UnlockPage(rel, blkno, lockmode) };
}

pub(crate) unsafe fn sift_f2c_page_lock(
    rel: *mut sift_abi::HostRel,
    blkno: u32,
    nowait: bool,
) -> bool {
    use crate::f2::consts::EXCLUSIVE_LOCK;
    if nowait {
        unsafe { ConditionalLockPage(rel, blkno, EXCLUSIVE_LOCK) }
    } else {
        unsafe { LockPage(rel, blkno, EXCLUSIVE_LOCK) };
        true
    }
}

pub(crate) unsafe fn sift_f2c_page_unlock(rel: *mut sift_abi::HostRel, blkno: u32) {
    use crate::f2::consts::EXCLUSIVE_LOCK;
    unsafe { UnlockPage(rel, blkno, EXCLUSIVE_LOCK) };
}

pub(crate) unsafe fn sift_f2v_rel_id(rel: *mut sift_abi::HostRel) -> u32 {
    unsafe { sift_xform_pg_rel_id(rel) }
}

pub(crate) unsafe fn sift_f2v_rel_is_index(rel: *mut sift_abi::HostRel) -> bool {
    !unsafe { sift_f2c_rel_is_table(rel) }
}

pub(crate) unsafe fn sift_f2c_par_wait_attach(pcxt: *mut c_void) {
    unsafe { WaitForParallelWorkersToAttach(pcxt) };
}
