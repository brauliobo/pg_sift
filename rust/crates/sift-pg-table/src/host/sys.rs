//! Calls from the table code into the sys layer.

#[cfg(feature = "host-pg")]
use crate::types::{CCacheKind, CEscModes, CPartEscEntry, SiftDsmInitFn};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use core::sync::atomic::AtomicU64;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CRelFileLocator;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

use super::host;

host_table! {
sys SysHost;
#[cfg(feature = "host-pg")]
rs_unsafe fn dsm_host_code_id() -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_charge(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_commit() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context(name: *const c_char) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_delete_context(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_discard_all();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_free(ptr: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_limit_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_resync_context(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_room(need: usize) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_scan_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_tick() -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_used_in_xact(tick: u64) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_shred_leaf(
    a: *const c_void,
    attno: c_int,
    i: c_int,
    def: *mut sift_pg_base::abi::sift_types::SiftColDef,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_shred_nleaves(
    a: *const c_void,
    attno: c_int,
) -> c_int;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_shred_reset_keys(a: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_dsm_why() -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_buckets(s: *const c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_coarse_enter(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_coarse_leave(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_dir_cap(s: *const c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_dir_drop(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    db: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_dir_reap(s: *mut c_void, si: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_entries(
    s: *mut c_void,
    si: u32,
) -> *mut CPartEscEntry;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_esc_in_the_way(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32;
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_pace_pages(npages: u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_pace_reset();
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_step_budget() -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_fast_intent_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fast_intent_conflict(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fast_intent_init(s: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fast_intent_release_all(s: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fast_intent_restore(s: *mut c_void, slot: i32, mode: i32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fast_intent_set(
    s: *mut c_void,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    slot: i32,
    mode: i32,
    epoch: u32,
) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_horizon(
    index: *mut c_void,
) -> sift_pg_core::sys::common::CFullTransactionId;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_horizon_read_guard(index: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_horizon_read_unguard(index: *mut c_void, guarded: bool);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_horizon_vacuum_read_end(index: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_retirement_begin();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lease_gen_cursor(loc: *const sift_shm::RelFileLocator) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lease_vblock_cursor(loc: *const sift_shm::RelFileLocator) -> u64;
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
c_unsafe fn sift_lease_vblock_forget(loc: *const sift_shm::RelFileLocator);
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_busy(max_active: c_int) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_here_available() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_rel_vacuum_begin(relid: u32, capture_cutoff: bool) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_rel_vacuum_end(relid: u32, succeeded: bool, keep_hold: bool);
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_active() -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_begin() -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_bytes() -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_can_write_est(budget: u64, bytes: u64, indivisible: bool) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_end();
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_step_spent(budget: u64) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_delete_release(cx: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_end(t: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_maint_kb() -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_release_os(freed_bytes: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_if_free(min_free_bytes: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_os();
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_used(t: *mut c_void) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_names_option_names_column(
    option: *const c_char,
    text: *const c_char,
    host: u32,
    column: *const c_char,
) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_new_relation_format_major() -> u16;
#[cfg(feature = "host-pg")]
c_safe fn sift_pacer_note_lock_yield(rel: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_pacer_record_foreground(usecs: i64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_append_counter(
    loc: *const CRelFileLocator,
    part_id: u32,
) -> *mut AtomicU64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_cd_append_counter(
    loc: *const CRelFileLocator,
    part_id: u32,
) -> *mut AtomicU64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_lock_acquire(
    rel: *mut c_void,
    part_id: u32,
    kind: c_int,
    mode: c_int,
    nowait: bool,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_lock_mode_held(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_lock_release(rel: *mut c_void, part_id: u32, kind: i32, mode: i32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_current_subxid() -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_guc_work_mem() -> i32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_has_own_xid() -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_horizon_removable(
    index: *mut c_void,
    xid: u64,
    out_rem: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_in_parallel_mode() -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_maint_is_autovacuum() -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_pstrdup_in_cur(
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_char;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_rel_lock_id(
    rel: *mut c_void,
) -> sift_pg_core::sys::common::CLockRelId;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_host_snap_is_mvcc(snap: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rel_label(relid: u32) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_dsm_find_build(
    name: *const c_char,
    build: *const c_char,
    size_out: *mut usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_dsm_try(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    warm_mode: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_r3_horizon_read_guard(
    index: *mut c_void,
    out_guarded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_mem_init(
    t: *mut c_void,
    name: *const c_char,
    parent_cx: *mut c_void,
    create_child: bool,
    cls: i32,
    nparticipants: i32,
    noperators: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
}
