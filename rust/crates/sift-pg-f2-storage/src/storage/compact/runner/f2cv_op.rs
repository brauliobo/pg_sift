use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::compact::exec::CSiftCompactResult;
pub use crate::storage::compact::runner::f2cv_vac_op::*;
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{
    LWLock, MaintQueue, ParallelContext, SiftDerivedListBuildView, SiftDerivedListPart,
    SiftPreaggCubeDesc, SiftPreaggPart,
};
use sift_abi::{HostMemCtx, HostRel};
#[cfg(feature = "testing")]
thread_local! {
    pub static CLAIM_ROUTE_VISITS: Cell<u64> = const { Cell::new(u64::MAX) };
}
use sift_pg_base::pg::server::WaitForParallelWorkersToAttach;
unsafe extern "C" {
    pub fn sift_f2c_fanout() -> i64;
    pub fn sift_f2c_l0_fanout() -> i64;
    pub fn sift_f2c_l0_max() -> i64;
    pub fn sift_f2c_l1_max() -> i64;
    #[link_name = "GetCurrentTimestamp"]
    pub fn sift_f2v_now_us() -> i64;
    pub fn sift_f2v_naptime_ms() -> c_int;
    #[link_name = "GetTopTransactionIdIfAny"]
    pub fn sift_f2v_top_xid() -> u32;
    pub fn sift_f2v_is_autovac() -> bool;
    pub fn sift_f2c_err_is_space() -> bool;
    pub fn sift_f2c_rowbuf_caps(rows_out: *mut c_int, elems_out: *mut u32);
    pub fn sift_f2c_gate_compact();
    pub fn sift_f2c_gate_release();
    pub fn sift_f2c_gate_rows();
    pub fn sift_f2c_gate_parallel();
    pub fn sift_f2c_gate_fold(folded: bool);
    pub fn sift_f2c_gate_vacuum();
    pub fn sift_f2c_bridge_slots_finish(list: *mut sift_abi::PgList, committed: bool);
    pub fn sift_f2c_compact_note(res: *const CSiftCompactResult, is_join: bool, done: bool);
    pub fn sift_f2v_tail_tier(rel: *mut HostRel) -> c_int;
    pub fn sift_f2c_mem_cx_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn sift_f2c_par_env(
        rel: *mut HostRel,
        w: *mut c_int,
        mm: *mut c_int,
        mp: *mut c_int,
        blk: *mut bool,
        rid: *mut u32,
    );
    pub fn sift_f2v_par_env(
        rel: *mut HostRel,
        mm: *mut c_int,
        mp: *mut c_int,
        blk: *mut bool,
        is_idx: *mut bool,
        rid: *mut u32,
    );
    pub fn sift_f2v_sweep_env(
        rel: *mut HostRel,
        pw: *mut bool,
        ip: *mut bool,
        lb: *mut bool,
        vw: *mut c_int,
        pwk: *mut c_int,
        mw: *mut c_int,
    );
    pub fn sift_f2c_par_fileset_init(
        fs: *mut sift_abi::PgSharedFileSet,
        pcxt: *mut ParallelContext,
    );
    pub fn sift_f2c_par_finish_workers(pcxt: *mut ParallelContext, cx: *mut HostMemCtx) -> bool;
    pub fn sift_f2c_par_write_wide(
        fs: *mut sift_abi::PgSharedFileSet,
        share: u32,
        ext: *const CExtent,
        n: c_int,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub fn sift_f2c_par_read_wide(
        fs: *mut sift_abi::PgSharedFileSet,
        share: u32,
        n: u32,
        dst: *mut CExtent,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub fn sift_f2c_par_dsm_fail(
        tag: *const c_char,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub fn sift_f2v_par_leader_ptrs(
        ldr: *mut sift_abi::HostParallelLeader,
        sh: *mut *mut c_void,
        pt: *mut *mut c_void,
    );
    pub fn sift_f2v_par_queue_init(q: *mut MaintQueue, is_index: bool, relid: u32, slice_kb: c_int);
    pub fn sift_f2v_par_drain_begin(
        rel: *mut HostRel,
        mode: c_int,
        q: *mut MaintQueue,
        prev: *mut *mut LWLock,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub fn sift_f2v_par_drain_end(rel: *mut HostRel, mode: c_int, prev: *mut LWLock);
    pub fn sift_f2c_derived_part_preagg_off(part: *const SiftDerivedListPart) -> u64;
    pub fn sift_f2c_derived_view_nout(view: *const SiftDerivedListBuildView) -> u16;
    pub fn sift_f2c_derived_cubes_fields(
        cubes: *const SiftPreaggPart,
        c: *mut *const SiftPreaggCubeDesc,
        sk: *mut *const c_void,
        nc: *mut c_int,
    );
    pub fn sift_f2c_hyb_derived_preagg(part: *const SiftDerivedListPart) -> *mut c_void;
    pub fn sift_f2c_preagg_am() -> u32;
    pub fn sift_f2c_preagg_heap(
        rel: *mut HostRel,
        out: *mut *mut sift_abi::HostRel,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub fn sift_f2c_index_am(oid: u32) -> u32;
    pub fn sift_f2c_needs_dicts(idx: *mut sift_abi::HostRel) -> bool;
    pub fn sift_f2v_report_vacuum(rel: *mut HostRel, live: u64, dead: u64);
    pub fn sift_f2v_policy_index(rel: *mut HostRel, l0: *mut c_int, sc: *mut f64);
    pub(crate) fn LockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int);
}
use crate::pg::externs::ConditionalLockPage;
use crate::pg::externs::UnlockPage;
pub unsafe fn sift_f2c_page_lock(rel: *mut HostRel, blkno: u32, nowait: bool) -> bool {
    unsafe {
        use crate::f2::consts::EXCLUSIVE_LOCK;
        if nowait {
            ConditionalLockPage(rel, blkno, EXCLUSIVE_LOCK)
        } else {
            LockPage(rel, blkno, EXCLUSIVE_LOCK);
            true
        }
    }
}
pub unsafe fn sift_f2c_page_unlock(rel: *mut HostRel, blkno: u32) {
    use crate::f2::consts::EXCLUSIVE_LOCK;
    unsafe { UnlockPage(rel, blkno, EXCLUSIVE_LOCK) };
}
pub use self::sift_xform_pg_rel_id as sift_f2v_rel_id;
#[inline]
pub unsafe fn sift_f2c_holdoff_count() -> u32 {
    unsafe { sift_pg_base::pg::externs::InterruptHoldoffCount }
}
#[inline]
pub unsafe fn sift_r3_temp_file_limit() -> c_int {
    unsafe { sift_pg_base::pg::externs::temp_file_limit }
}
#[inline]
pub unsafe fn sift_f2c_adopt_limit() -> c_int {
    unsafe {
        crate::c::sift_host_limit_get(
            c"compact_adopt_max".as_ptr(),
            crate::f2::storage::compact::runner::pg_try::SIFT_COMPACT_ADOPT_MAX,
        ) as c_int
    }
}
#[inline]
pub unsafe fn sift_f2c_interrupts_hold(hold: bool) {
    unsafe {
        if hold {
            sift_pg_base::pg::externs::InterruptHoldoffCount += 1;
        } else {
            sift_pg_base::pg::externs::InterruptHoldoffCount -= 1;
        }
    }
}
#[inline]
pub unsafe fn sift_f2c_mem_budget(mem: *const sift_abi::HostMemTracker) -> usize {
    unsafe { (*mem.cast::<crate::f2::storage::build::compact_hooks::CMemTrackerPrefix>()).budget }
}
pub use sift_pg_base::pg::server::lappend_int as sift_f2c_bridge_slot_push;
#[inline]
pub unsafe fn sift_f2c_rel_is_table(rel: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::sys::pg_pg_class_relkind(sift_pg_base::sys::pg_relation_class(rel.cast()))
            != b'i'
    }
}
#[inline]
pub unsafe fn sift_xform_pg_rel_id(rel: *mut HostRel) -> u32 {
    unsafe { sift_pg_base::sys::pg_relation_id(rel.cast()) }
}
#[inline]
pub unsafe fn sift_f2v_rel_indisvalid(rel: *mut HostRel) -> bool {
    let idx = unsafe { sift_pg_base::sys::pg_relation_index(rel.cast()) };
    !idx.is_null() && unsafe { sift_pg_base::sys::pg_pg_index_isvalid(idx) }
}
#[inline]
pub unsafe fn sift_f2v_drop_vm_note_eligible(rel: *mut HostRel) -> bool {
    let cls = unsafe { sift_pg_base::sys::pg_relation_class(rel.cast()) };
    unsafe {
        sift_pg_base::sys::pg_pg_class_hasindex(cls)
            && sift_pg_base::sys::pg_pg_class_persistence(cls) != b't'
    }
}
#[inline]
pub unsafe fn sift_f2v_keeps_dead(rel: *mut HostRel) -> bool {
    let cls = unsafe { sift_pg_base::sys::pg_relation_class(rel.cast()) };
    unsafe {
        sift_pg_base::sys::pg_pg_class_relkind(cls) != b'i'
            && sift_pg_base::sys::pg_pg_class_hasindex(cls)
    }
}
#[inline]
pub unsafe fn sift_f2v_my_db_rel(rel: *mut HostRel, db_out: *mut u32, rel_out: *mut u32) {
    unsafe {
        *db_out = sift_pg_base::pg::externs::MyDatabaseId;
        *rel_out = sift_pg_base::sys::pg_relation_id(rel.cast());
    }
}
pub unsafe fn sift_f2v_rel_is_index(rel: *mut HostRel) -> bool {
    !unsafe { sift_f2c_rel_is_table(rel) }
}
pub unsafe fn sift_f2c_par_wait_attach(pcxt: *mut c_void) {
    unsafe { WaitForParallelWorkersToAttach(pcxt.cast()) };
}
