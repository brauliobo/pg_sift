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
c_unsafe fn sift_col_meta_init(rel: *mut sift_abi::HostRel, am: i32, compat_flags: u64, schema_hash: u32, state_flags: u32);
c_unsafe fn sift_col_meta_init_fork(rel: *mut sift_abi::HostRel, am: i32, compat_flags: u64, schema_hash: u32, state_flags: u32);
rs_unsafe fn sift_col_meta_init_smgr(srel: *mut c_void, fork: c_int, use_wal: bool, am: i32, compat_flags: u64, schema_hash: u32, state_flags: u32);
rs_unsafe fn sift_col_meta_shm_vm(rel: *mut sift_abi::HostRel, m: *const c_void) -> (u64, u32, u32);
rs_unsafe fn sift_fsm_mark_clean_init(rel: *mut sift_abi::HostRel);
rs_unsafe fn sift_f2_gbuf_load(rel: *mut sift_abi::HostRel, store: *mut crate::types::CSiftF2Store, pin: *mut crate::types::CSiftF2PartPin, g: u32) -> *mut crate::types::CSiftF2GranuleBuf;
rs_unsafe fn sift_f2_gbuf_open_sliced(rel: *mut sift_abi::HostRel, store: *mut crate::types::CSiftF2Store, pin: *mut crate::types::CSiftF2PartPin, g: u32, parent: *mut sift_abi::HostMemCtx) -> *mut crate::types::CSiftF2GranuleBuf;
rs_unsafe fn sift_f2_gbuf_load_lazy(rel: *mut sift_abi::HostRel, store: *mut crate::types::CSiftF2Store, pin: *mut crate::types::CSiftF2PartPin, g: u32, parent: *mut sift_abi::HostMemCtx) -> *mut crate::types::CSiftF2GranuleBuf;
rs_unsafe fn sift_f2_gbuf_hold_ref(gb: *mut crate::types::CSiftF2GranuleBuf) -> *mut crate::types::CSiftF2GranuleBuf;
rs_unsafe fn sift_f2_pin_hold(pin: *mut crate::types::CSiftF2PartPin) -> *mut crate::types::CSiftF2PartPin;
rs_unsafe fn sift_f2_cell_of_datum(store: *const crate::types::CSiftF2Store, att: *const c_void, d: u64, row_cx: *mut sift_abi::HostMemCtx, spill: bool, c: *mut sift_pg_base::abi::sift_types::CSiftCell);
rs_unsafe fn sift_f2_kind_of_attribute(att: *const c_void) -> c_int;
rs_unsafe fn sift_pd_lock_page(rel: *mut sift_abi::HostRel, blk: u32, part_id: u32, lockmode: c_int) -> i32;
c_unsafe fn sift_vm_apply_set(rel: *mut sift_abi::HostRel, vmbuf: i32, flags: u8, horizon: u32, word_idx: *const u16, bit_or: *const u64, nwords: c_int) -> bool;
rs_unsafe fn sift_vm_apply_clear(rel: *mut sift_abi::HostRel, vmbuf: i32, vblock: u32) -> bool;
c_unsafe fn sift_vm_apply_clear_words(rel: *mut sift_abi::HostRel, vmbuf: i32, words: *const u64);
rs_safe fn sift_vm_rmgr_active() -> bool;
c_safe fn sift_derived_kind(am: u32) -> c_int;
rs_unsafe fn sift_f2s_scope_attrs_for(rel: *mut sift_abi::HostRel, store: *const crate::types::CSiftF2Store, idx: *mut sift_abi::HostRel, attrs: *mut sift_abi::PgBitmapset) -> *mut sift_abi::PgBitmapset;
c_unsafe fn sift_f2_attr_num64(att: *const c_void, scale: &mut u8) -> bool;
rs_unsafe fn sift_drop_object(obj: *const c_void);
rs_unsafe fn sift_meta_peek_format_u64(rel: *mut sift_abi::HostRel) -> u64;
rs_unsafe fn sift_meta_resolve_major(rel: *mut sift_abi::HostRel) -> u16;
c_safe fn sift_open_target(relid: u32, lock: c_int, any_of: u32) -> *mut c_void;
c_unsafe fn sift_require_writable(fn_name: *const core::ffi::c_char);
c_unsafe fn sift_tranche_shared(name: *const core::ffi::c_char) -> c_int;
rs_unsafe fn sift_col_shred_keep_payloads(a: *mut sift_abi::handles::SiftColShredAdapter);
rs_unsafe fn sift_lease_take_vblock(loc: *const CRelFileLocator, want: u64, min: u64, grow: unsafe extern "C" fn(*mut u8, u64, *mut u64) -> u64, arg: *mut u8, got: *mut u64) -> u64;
#[cfg(feature = "testing")]
c_safe fn sift_shm_manifest_test_postwal_fault();
#[cfg(feature = "testing")]
c_safe fn sift_crash_point(cp: i32);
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
