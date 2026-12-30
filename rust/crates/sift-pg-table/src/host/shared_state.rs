use crate::types::{
    CDHashLocal, CSubXactCb, CXactCb, CXidCache, CXidHorizonCache, InvalidateDbFn, InvalidateRelFn, MatchFn, MutateFn,
    PgOnExitCb, VisitFn,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CRelFileLocator;
host_table! {
sys_b SysBHost;
rs_unsafe fn sift_rs_shm_tid_lease_floor(
    locator: *const sift_shm::RelFileLocator,
    next_vblock: u64,
    floor: *mut u64,
    interrupted_out: *mut bool,
) -> bool;
c_unsafe fn sift_shm_dhash_attach(loc: *mut sift_abi::handles::SiftShmDHashLocal, ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, create: bool, ctx_name: *const c_char) -> bool;
c_unsafe fn sift_shm_dhash_ctrl_init(ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, tranche: c_int, key_size: u32, val_size: u32);
rs_unsafe fn sift_shm_dhash_delete(loc: *mut CDHashLocal, key: *const c_void, hash: u64) -> bool;
rs_unsafe fn sift_shm_dhash_delete_if(
    loc: *mut CDHashLocal,
    match_fn: MatchFn,
    arg: *mut c_void,
) -> u64;
rs_unsafe fn sift_shm_dhash_insert_capped(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool;
rs_unsafe fn sift_shm_dhash_lookup_copy(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    out_val: *mut c_void,
) -> bool;
rs_unsafe fn sift_shm_dhash_mutate(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    insert_if_missing: bool,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool;
rs_unsafe fn sift_shm_dhash_visit(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    visit_fn: VisitFn,
    arg: *mut c_void,
) -> bool;
rs_unsafe fn sift_shm_host_lwlock_try(lock: *mut c_void) -> bool;
rs_unsafe fn sift_shm_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_shm_manifest_invalidate(locator: *const sift_shm::RelFileLocator);
rs_safe fn sift_shm_manifest_register_drop(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
);
rs_safe fn sift_shm_manifest_register_invalidator(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
);
c_unsafe fn sift_shm_register_before_exit(func: PgOnExitCb, arg: usize);
rs_unsafe fn sift_shm_tid_lease_acquire(
    locator: *const sift_shm::RelFileLocator,
    seq: *mut u64,
) -> i32;
rs_safe fn sift_shm_tid_lease_release(slot: i32, seq: u64);
rs_unsafe fn sift_shm_tid_vm_changes(
    locator: *const sift_shm::RelFileLocator,
    stripe: u32,
    record: bool,
) -> u64;
c_unsafe fn sift_standby_safe_horizon(index: *mut sift_abi::HostRel, urgent_freeze: bool) -> u64;
c_unsafe fn sift_struct_epoch_hold(rel: *mut sift_abi::HostRel, owner: *mut sift_abi::HostMemCtx) -> bool;
c_safe fn sift_subxact_callback(fn_ptr: CSubXactCb, arg: *mut c_void);
c_safe fn sift_tbl_pop_new_format();
c_safe fn sift_tbl_push_new_format(major: u16);
rs_unsafe fn sift_tbl_vm_active(rel: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_tbl_vm_fractions(
    rel: *mut sift_abi::HostRel,
    nblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
);
rs_safe fn sift_tbl_vm_lease_evict_cb();
rs_safe fn sift_tbl_vm_lease_exit_cb();
c_safe fn sift_tbl_vm_lease_inval_cb(hashvalue: u32);
rs_unsafe fn sift_tbl_vm_lease_open(rel: *mut sift_abi::HostRel);
rs_unsafe fn sift_tbl_vm_lease_release(rel: *mut sift_abi::HostRel);
rs_unsafe fn sift_tbl_vm_lease_set(rel: *mut sift_abi::HostRel, lo: u64);
rs_unsafe fn sift_tbl_vm_lease_wake(rel: *mut sift_abi::HostRel, store: *mut crate::types::CSiftF2Store);
rs_safe fn sift_tbl_vm_lease_xact_cb(ev: c_int);
#[cfg(feature = "testing")]
rs_safe fn sift_tid_dyn_test_disable(disable: bool);
c_safe fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64;
c_safe fn sift_vacuum_rewrite_cap() -> u64;
c_safe fn sift_vacuum_say_deferred(message_level: c_int, written: u64);
c_safe fn sift_worker_paced() -> bool;
c_safe fn sift_xact_callback(fn_ptr: CXactCb, arg: *mut c_void) -> i32;
c_safe fn sift_xact_touch();
rs_unsafe fn sift_xact_track_file(loc: *const CRelFileLocator);
c_unsafe fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut sift_abi::HostSnap);
c_unsafe fn sift_xid_cache_status(c: *mut CXidCache, xid: u32) -> i32;
c_unsafe fn sift_xid_horizon_init(
    c: *mut CXidHorizonCache,
    horizon: sift_pg_core::sys::common::CFullTransactionId,
);
c_unsafe fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32;
}
