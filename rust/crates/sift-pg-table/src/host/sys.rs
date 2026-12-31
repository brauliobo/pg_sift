use crate::types::{CCacheKind, CEscModes, CPartEscEntry, SiftDsmInitFn};
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::AtomicU64;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::SiftColShredAdapter;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
host_table! {
sys SysHost;
rs_unsafe fn dsm_host_code_id() -> *const c_char;
rs_unsafe fn sift_cache_charge(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_errctx_push(ctx: *mut sift_pg_base::abi::engine::CErrCtx, relid: u32);
c_unsafe fn sift_errctx_pop(ctx: *mut sift_pg_base::abi::engine::CErrCtx);
c_unsafe fn sift_cache_commit() -> bool;
c_unsafe fn sift_cache_create_context(name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_cache_discard_all();
c_unsafe fn sift_cache_free(ptr: *mut c_void);
c_safe fn sift_cache_limit_bytes() -> usize;
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
c_unsafe fn sift_cache_resync_context(cx: *mut sift_abi::HostMemCtx);
c_unsafe fn sift_cache_room(need: usize) -> bool;
c_safe fn sift_cache_scan_bytes() -> usize;
c_safe fn sift_cache_tick() -> u64;
c_safe fn sift_cache_used_in_xact(tick: u64) -> bool;
rs_unsafe fn sift_col_shred_leaf(
    a: *const c_void,
    attno: c_int,
    i: c_int,
    def: *mut sift_pg_base::abi::sift_types::SiftColDef,
);
rs_unsafe fn sift_col_shred_nleaves(a: *const c_void, attno: c_int) -> c_int;
rs_unsafe fn sift_col_shred_reset_keys(a: *mut SiftColShredAdapter);
c_safe fn sift_dsm_why() -> *const c_char;
rs_unsafe fn sift_esc_buckets(s: *const crate::leaf::lock::CSiftRowLockShmLayout) -> u32;
rs_unsafe fn sift_esc_coarse_enter(
    s: *mut crate::leaf::lock::CSiftRowLockShmLayout,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
);
rs_unsafe fn sift_esc_coarse_leave(
    s: *mut crate::leaf::lock::CSiftRowLockShmLayout,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
);
rs_unsafe fn sift_esc_dir_cap(s: *const crate::leaf::lock::CSiftRowLockShmLayout) -> u32;
rs_unsafe fn sift_esc_dir_drop(s: *mut crate::leaf::lock::CSiftRowLockShmLayout, loc: *const sift_shm::RelFileLocator, db: u32);
rs_unsafe fn sift_esc_dir_reap(s: *mut crate::leaf::lock::CSiftRowLockShmLayout, si: u32);
rs_unsafe fn sift_esc_entries(s: *mut crate::leaf::lock::CSiftRowLockShmLayout, si: u32) -> *mut CPartEscEntry;
rs_unsafe fn sift_esc_in_the_way(
    s: *mut crate::leaf::lock::CSiftRowLockShmLayout,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32;
c_safe fn sift_f2_pace_pages(npages: u64);
rs_safe fn sift_f2_pace_reset();
c_safe fn sift_f2_step_budget() -> u64;
rs_safe fn sift_fast_intent_bytes() -> usize;
rs_unsafe fn sift_fast_intent_conflict(
    s: *mut crate::leaf::lock::CSiftRowLockShmLayout,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32;
rs_unsafe fn sift_fast_intent_init(s: *mut crate::leaf::lock::CSiftRowLockShmLayout);
rs_unsafe fn sift_fast_intent_release_all(s: *mut crate::leaf::lock::CSiftRowLockShmLayout);
rs_unsafe fn sift_fast_intent_restore(s: *mut crate::leaf::lock::CSiftRowLockShmLayout, slot: i32, mode: i32);
rs_unsafe fn sift_fast_intent_set(
    s: *mut crate::leaf::lock::CSiftRowLockShmLayout,
    loc: *const sift_shm::RelFileLocator,
    part_id: u64,
    slot: i32,
    mode: i32,
    epoch: u32,
    xid: u32,
) -> i32;
c_unsafe fn sift_horizon(index: *mut HostRel) -> sift_pg_core::sys::common::CFullTransactionId;
c_unsafe fn sift_horizon_read_guard(index: *mut HostRel) -> bool;
c_unsafe fn sift_horizon_read_unguard(index: *mut HostRel, guarded: bool);
c_unsafe fn sift_horizon_vacuum_read_begin(index: *mut HostRel);
c_unsafe fn sift_horizon_vacuum_read_end(index: *mut HostRel);
rs_unsafe fn sift_index_retirement_begin();
rs_safe fn sift_lease_gen_cursor(loc: &sift_shm::RelFileLocator) -> Result<u64, sift_host::SiftError>;
rs_safe fn sift_lease_vblock_cursor(loc: &sift_shm::RelFileLocator) -> Result<u64, sift_host::SiftError>;
#[cfg(feature = "testing")]
rs_safe fn sift_lease_vblock_forget(loc: &sift_shm::RelFileLocator) -> Result<(), sift_host::SiftError>;
rs_safe fn sift_maint_busy(max_active: c_int) -> bool;
c_safe fn sift_maint_here_available() -> bool;
c_unsafe fn sift_maint_rel_vacuum_begin(relid: u32, capture_cutoff: bool) -> bool;
c_unsafe fn sift_maint_rel_vacuum_end(relid: u32, succeeded: bool, keep_hold: bool);
c_safe fn sift_maint_step_active() -> bool;
c_safe fn sift_maint_step_begin() -> bool;
c_safe fn sift_maint_step_bytes() -> u64;
c_safe fn sift_maint_step_can_write_est(budget: u64, bytes: u64, indivisible: bool) -> bool;
c_safe fn sift_maint_step_end();
c_safe fn sift_maint_step_spent(budget: u64) -> bool;
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
c_unsafe fn sift_mem_delete_release(cx: *mut sift_abi::HostMemCtx);
rs_unsafe fn sift_mem_end(t: *mut sift_abi::HostMemTracker);
c_safe fn sift_mem_maint_kb() -> i32;
c_safe fn sift_mem_release_os(freed_bytes: usize);
c_safe fn sift_mem_trim_if_free(min_free_bytes: usize);
c_safe fn sift_mem_trim_os();
rs_unsafe fn sift_mem_used(t: *mut sift_abi::HostMemTracker) -> usize;
rs_unsafe fn sift_names_option_names_column(
    option: *const c_char,
    text: *const c_char,
    host: u32,
    column: *const c_char,
) -> bool;
rs_safe fn sift_new_relation_format_major() -> u16;
rs_safe fn sift_pacer_note_lock_yield(rel: u32);
c_safe fn sift_pacer_record_foreground(usecs: i64);
c_unsafe fn sift_part_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut AtomicU64;
c_unsafe fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64;
c_unsafe fn sift_part_cd_append_counter(
    loc: *const CRelFileLocator,
    part_id: u32,
) -> *mut AtomicU64;
c_unsafe fn sift_part_lock_acquire(
    rel: *mut HostRel,
    part_id: u32,
    kind: c_int,
    mode: c_int,
    nowait: bool,
) -> bool;
c_unsafe fn sift_part_lock_mode_held(
    rel: *mut HostRel,
    part_id: u32,
    kind: i32,
    mode: i32,
) -> bool;
c_unsafe fn sift_part_lock_release(rel: *mut HostRel, part_id: u32, kind: i32, mode: i32);
rs_unsafe fn sift_r3_host_current_subxid() -> u32;
rs_unsafe fn sift_r3_host_guc_work_mem() -> i32;
rs_unsafe fn sift_r3_host_has_own_xid() -> bool;
rs_try fn sift_r3_host_horizon_removable(
    index: *mut HostRel,
    xid: u64,
    out_rem: *mut bool);
rs_unsafe fn sift_r3_host_in_parallel_mode() -> bool;
rs_unsafe fn sift_r3_host_maint_is_autovacuum() -> bool;
rs_unsafe fn sift_r3_host_pstrdup_in_cur(s: *const c_char, err: *mut SiftErrBuf) -> *mut c_char;
rs_unsafe fn sift_r3_host_rel_lock_id(rel: *mut HostRel) -> sift_pg_core::sys::common::CLockRelId;
rs_unsafe fn sift_r3_host_snap_is_mvcc(snap: *mut sift_abi::HostSnap) -> bool;
c_unsafe fn sift_rel_label(relid: u32) -> *const c_char;
rs_unsafe fn sift_rs_dsm_find_build(
    name: *const c_char,
    build: *const c_char,
    size_out: *mut usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_dsm_try(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    warm_mode: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_try fn sift_rs_r3_horizon_read_guard(
    index: *mut HostRel,
    out_guarded: *mut bool);
rs_try fn sift_rs_r3_mem_init(
    t: *mut c_void,
    name: *const c_char,
    parent_cx: *mut sift_abi::HostMemCtx,
    create_child: bool,
    cls: i32,
    nparticipants: i32,
    noperators: i32);
}
