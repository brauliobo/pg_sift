use crate::types::{
    CDHashLocal, CSubXactCb, CXactCb, CXidCache, CXidHorizonCache, InvalidateDbFn, InvalidateRelFn, PgOnExitCb,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
host_table! {
sys_b SysBHost;
rs_safe fn sift_rs_shm_tid_lease_floor(loc: &sift_shm::RelFileLocator, next_vblock: u64) -> Result<Option<u64>, SiftError>;
c_unsafe fn sift_shm_dhash_attach(loc: *mut sift_abi::handles::SiftShmDHashLocal, ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, create: bool, ctx_name: *const c_char) -> bool;
c_unsafe fn sift_shm_dhash_ctrl_init(ctrl: *mut sift_abi::handles::SiftShmDHashCtrl, tranche: c_int, key_size: u32, val_size: u32);
rs_safe fn sift_shm_dhash_delete(loc: &CDHashLocal, key: &[u8], hash: u64) -> bool;
rs_safe fn sift_shm_dhash_delete_if(loc: &CDHashLocal, matches: &mut dyn FnMut(&[u8]) -> bool) -> u64;
rs_safe fn sift_shm_dhash_insert_capped(
    loc: &CDHashLocal,
    key: &[u8],
    hash: u64,
    shard_cap: u32,
    mutate: &mut dyn FnMut(&[core::cell::Cell<u8>], bool),
) -> bool;
rs_safe fn sift_shm_dhash_lookup_copy(loc: &CDHashLocal, key: &[u8], hash: u64, out: &mut [u8]) -> bool;
rs_safe fn sift_shm_dhash_mutate(
    loc: &CDHashLocal,
    key: &[u8],
    hash: u64,
    insert_if_missing: bool,
    mutate: &mut dyn FnMut(&[core::cell::Cell<u8>], bool),
) -> bool;
rs_safe fn sift_shm_dhash_visit(
    loc: &CDHashLocal,
    key: &[u8],
    hash: u64,
    visit: &mut dyn FnMut(&[core::cell::Cell<u8>]),
) -> bool;
rs_unsafe fn sift_shm_host_lwlock_try(lock: *mut c_void) -> bool;
rs_unsafe fn sift_shm_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx);
rs_safe fn manifest_invalidate(locator: &sift_shm::RelFileLocator) -> Result<(), SiftError>;
rs_safe fn sift_shm_manifest_register_drop(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
);
rs_safe fn sift_shm_manifest_register_invalidator(
    on_rel: Option<InvalidateRelFn>,
    on_db: Option<InvalidateDbFn>,
);
c_safe fn sift_shm_register_before_exit(func: PgOnExitCb, arg: usize);
rs_safe fn sift_shm_tid_lease_acquire(loc: &sift_shm::RelFileLocator) -> Result<Option<(i32, u64)>, SiftError>;
rs_safe fn sift_shm_tid_lease_release(id: (i32, u64));
rs_safe fn sift_shm_tid_vm_changes(loc: &sift_shm::RelFileLocator, stripe: u32, record: bool) -> Result<u64, SiftError>;
c_safe fn sift_standby_safe_horizon(index: Option<&sift_abi::HostRel>, urgent_freeze: bool) -> u64;
c_unsafe fn sift_struct_epoch_hold(rel: *mut sift_abi::HostRel, owner: *mut sift_abi::HostMemCtx) -> bool;
c_safe fn sift_subxact_callback(fn_ptr: CSubXactCb, arg: *mut c_void);
c_safe fn sift_tbl_pop_new_format();
c_safe fn sift_tbl_push_new_format(major: u16);
rs_safe fn sift_tbl_vm_active(rel: &sift_abi::HostRel) -> bool;
rs_unsafe fn sift_tbl_vm_fractions(
    rel: &sift_abi::HostRel,
    nblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
);
rs_safe fn sift_tbl_vm_lease_evict_cb();
rs_safe fn sift_tbl_vm_lease_exit_cb();
c_safe fn sift_tbl_vm_lease_inval_cb(hashvalue: u32);
rs_safe fn sift_tbl_vm_lease_open(rel: &sift_abi::HostRel);
rs_safe fn sift_tbl_vm_lease_release(rel: &sift_abi::HostRel);
rs_safe fn sift_tbl_vm_lease_set(rel: &sift_abi::HostRel, lo: u64);
rs_unsafe fn sift_tbl_vm_lease_wake(rel: &sift_abi::HostRel, store: *mut crate::types::CSiftF2Store);
rs_safe fn sift_tbl_vm_lease_xact_cb(ev: c_int);
#[cfg(feature = "testing")]
rs_safe fn sift_tid_dyn_test_disable(disable: bool);
c_safe fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64;
c_safe fn sift_vacuum_rewrite_cap() -> u64;
c_safe fn sift_vacuum_say_deferred(message_level: c_int, written: u64);
c_safe fn sift_worker_nap(ms: i64);
c_safe fn sift_worker_paced() -> bool;
rs_unsafe fn sift_scans_note(index: *mut sift_abi::HostRel, meta: *mut c_void);
rs_unsafe fn sift_reads_flush_scans(index: *mut sift_abi::HostRel, scans: *mut c_void);
rs_unsafe fn sift_tomb_entries(rel: *mut sift_abi::HostRel, dir: *const c_void) -> u64;
rs_unsafe fn sift_dir_copy(snap: *const c_void) -> *mut c_void;
rs_unsafe fn sift_dir_update(index: *mut sift_abi::HostRel, chg: *const c_void);
rs_unsafe fn sift_maint_unlock(index: *mut sift_abi::HostRel);
c_safe fn sift_check_inspect(relid: u32);
rs_unsafe fn sift_cbatch_add_ver(
    b: *mut c_void,
    row: *const c_void,
    xmin: u32,
    cmin: u32,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus;
rs_unsafe fn sift_cbatch_create(mcxt: *mut sift_abi::HostMemCtx, schema: *const c_void) -> *mut c_void;
c_unsafe fn sift_page_init(page: *mut core::ffi::c_char, ptype: c_int, gen_id: u64);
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
