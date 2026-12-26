//! Flat `SIFT_HOST_TRY` PG leaf bridge and direct non-throwing PG/sift C externs
//! for Format 2 Core (`core_f2_pg_leaf.c` + `core_f2_pg_rt.c`).

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::mf_io::CSiftManifestPublish;
use super::pg_io::CSiftXlog;
use crate::r3_core_ffi::CRelFileLocator;
pub(crate) use crate::r3_core_ffi::crt::runtime_ext::sift_r3_host_maint_ring;

/// Flat argument block shared with `src/host_pg/core_f2_pg_leaf.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCoreF2PgArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 4],
    pub i: [i64; 4],
    pub n: [u32; 6],
    pub b: [bool; 4],
}

impl Default for SiftCoreF2PgArgs {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 4],
            i: [0; 4],
            n: [0; 6],
            b: [false; 4],
        }
    }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub fn sift_core_f2_pg_op(
        op: u32,
        a: *mut SiftCoreF2PgArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_core_f2_pg_query(op: u32, a: *mut SiftCoreF2PgArgs);

    /* `core_f2_pg_rt.c` runtime leaves */
    pub fn sift_cf2_rt_swept_cache_register();
    pub fn sift_cf2_rt_register_alloc_cbs(
        xact_cb: unsafe extern "C" fn(c_int),
        subxact_cb: unsafe extern "C" fn(bool, u32, u32),
        exit_cb: unsafe extern "C" fn(bool),
    );
    pub fn sift_cf2_rt_blk_holdoff(buf: i32) -> u32;
    pub fn sift_cf2_rt_wide_lru_op(
        op: u32,
        key: *const c_void,
        entry: *mut c_void,
        bytes_io: *mut u32,
        data_io: *mut *mut c_void,
    ) -> *mut c_void;
    pub fn sift_cf2_rt_proc_info(max_slots: *mut c_int, my_slot: *mut c_int);
    pub fn sift_cf2_rt_spin_op(op: u32, lock_ptr: *mut c_void);
    pub fn sift_cf2_rt_tranche_op(reg: bool, id: c_int, name: *const c_char) -> c_int;
    pub fn sift_cf2_rt_xlog_crit(
        op: u32,
        rel: *mut c_void,
        buf: i32,
        d0: *const c_void,
        l0: u32,
        d1: *const c_void,
        l1: u32,
        rmid: u8,
        info: u8,
        flags: u32,
    );
    pub fn sift_cf2_rt_xlog_redo_op(
        op: u32,
        r: *mut c_void,
        mode: u32,
        out_buf: *mut i32,
        out_data: *mut *const c_void,
        out_len: *mut u32,
        out_lsn: *mut u64,
    ) -> bool;
    pub fn sift_cf2_rt_xlog_desc_append(buf: *mut c_void, s: *const c_char);
    pub fn sift_manifest_publish_unlock(publish: CSiftManifestPublish);
    pub fn sift_blk_share_now(buf: i32) -> bool;
    pub fn sift_fsm_scanned_here(rel: *mut c_void) -> bool;
    pub fn sift_f2_maintenance_busy(rel: *mut c_void) -> bool;
    pub fn sift_vm_rmgr_active() -> bool;

    /* Direct non-throwing PostgreSQL server symbols & globals */
    pub static mut CurrentMemoryContext: *mut HostMemCtx;
    pub static mut TopTransactionContext: *mut HostMemCtx;
    pub static NBuffers: i32;
    pub static max_standby_streaming_delay: c_int;
    pub static mut InterruptHoldoffCount: u32;
    pub fn pfree(ptr: *mut c_void);
    pub fn MemoryContextReset(cx: *mut HostMemCtx);
    pub fn MemoryContextDelete(cx: *mut HostMemCtx);
    pub fn MemoryContextMemAllocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn UnlockReleaseBuffer(buf: i32);
    pub fn ReleaseBuffer(buf: i32);
    pub fn LockBuffer(buf: i32, mode: c_int);
    pub fn BufferGetBlockNumber(buf: i32) -> u32;
    pub fn UnlockPage(rel: *mut c_void, blkno: u32, lockmode: c_int);
    pub fn UnlockRelation(rel: *mut c_void, lockmode: c_int);
    pub fn UnlockRelationOid(relid: u32, lockmode: c_int);
    pub fn CheckRelationLockedByMe(rel: *mut c_void, lockmode: c_int, orstronger: bool) -> bool;
    pub fn RecoveryInProgress() -> bool;
    pub fn GetCurrentTimestamp() -> i64;
    pub fn ReadNextFullTransactionId() -> u64;
    pub fn GetTopFullTransactionIdIfAny() -> u64;
    pub fn IsTransactionState() -> bool;
    pub fn GetCurrentSubTransactionId() -> u32;
    pub fn IsInParallelMode() -> bool;
    pub fn hash_bytes_extended(k: *const u8, keylen: c_int, seed: u64) -> u64;
    pub fn GenericXLogAbort(state: *mut c_void);
    pub fn BufFileClose(file: *mut c_void);
    pub fn read_stream_end(stream: *mut c_void);
    pub fn FreeAccessStrategy(bas: *mut c_void);
    pub fn index_close(rel: *mut c_void, lockmode: c_int);
    pub fn relation_close(rel: *mut c_void, lockmode: c_int);
    pub fn pgstat_progress_start_command(cmdtype: c_int, relid: u32);
    pub fn pgstat_progress_update_param(index: c_int, val: i64);
    pub fn pgstat_progress_parallel_incr_param(index: c_int, incr: i64);
    pub fn pgstat_progress_update_multi_param(
        num_param: c_int,
        index: *const c_int,
        val: *const i64,
    );
    pub fn pgstat_progress_end_command();

    /* Direct non-throwing sift C helpers in other shards */
    pub fn sift_rs_owned_drop(slot: *mut c_void);
    pub fn sift_xid_unassignable() -> bool;

}

#[inline]
pub unsafe fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_adopt_in(cx.cast(), parent.cast()) }
}

#[inline]
pub unsafe fn sift_cache_room(bytes: usize) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_room(bytes) }
}

#[inline]
pub unsafe fn sift_cache_commit() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_commit() }
}

#[inline]
pub unsafe fn sift_struct_epoch_floor(rel: *mut c_void) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_struct_epoch_floor(rel) }
}

#[inline]
pub unsafe fn sift_struct_epoch_advance(prev: u64) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_struct_epoch_advance(prev) }
}

#[inline]
pub unsafe fn sift_struct_epoch_attach() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_struct_epoch_attach() }
}

#[inline]
pub unsafe fn sift_struct_epoch_enter(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_struct_epoch_enter(rel) }
}

#[inline]
pub unsafe fn sift_struct_epoch_leave(rel: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_struct_epoch_leave(rel) }
}

#[inline]
pub unsafe fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_part_appends(loc, part_id) }
}

#[inline]
pub unsafe fn sift_col_meta_set_inline(
    page: *mut u8,
    ents: *const sift_f2_manifest::wire::SiftPartitionEntry,
    n: c_int,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::sift_col_meta_set_inline(
            page,
            ents.cast(),
            n,
        )
    }
}

#[inline]
pub unsafe fn sift_index_ident(rel: *mut c_void) -> *const c_char {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_index_ident(rel) }
}

#[inline]
pub unsafe fn sift_shm_is_exiting() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::r3_core_ffi::crt::shm_budget_host::sift_shm_is_exiting()
}

#[inline]
pub unsafe fn sift_spool_len(s: *const c_void) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_len(s) }
}

#[inline]
pub unsafe extern "C" fn sift_spool_close(s: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_close(s) }
}

#[inline]
pub unsafe fn sift_part_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_part_append_counter(loc, part_id) }.cast()
}

#[inline]
pub unsafe fn sift_part_cd_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_part_cd_append_counter(loc, part_id) }.cast()
}

#[inline]
pub unsafe fn sift_comb_queue_init(q: *mut c_void, tranche: c_int) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_comb_queue_init(q, tranche) }
}

#[inline]
pub unsafe fn sift_shm_dhash_ctrl_init(
    ctrl: *mut c_void,
    tranche: c_int,
    key_sz: u32,
    val_sz: u32,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::r3_core_ffi::crt::shm_host::sift_shm_dhash_ctrl_init(ctrl, tranche, key_sz, val_sz)
    }
}

#[inline]
pub unsafe fn sift_shm_dhash_attach(
    loc: *mut c_void,
    ctrl: *mut c_void,
    create: bool,
    name: *const c_char,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::shm_host::sift_shm_dhash_attach(loc, ctrl, create, name) }
}

#[inline]
pub unsafe fn sift_mc_init(mc: *mut c_void, tranche: c_int) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_mc_init(mc, tranche) }
}

#[inline]
pub(crate) unsafe fn sift_xlog_abort(x: *mut CSiftXlog) {
    unsafe {
        if !(*x).state.is_null() {
            GenericXLogAbort((*x).state);
            (*x).state = ptr::null_mut();
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_xlog_release(x: *mut CSiftXlog) {
    unsafe {
        for i in 0..(*x).n.max(0) as usize {
            UnlockReleaseBuffer((*x).buf[i]);
        }
        (*x).n = 0;
    }
}

#[inline]
pub(crate) unsafe fn sift_xlog_abort_release(x: *mut CSiftXlog) {
    unsafe {
        sift_xlog_abort(x);
        sift_xlog_release(x);
    }
}

#[inline]
pub(crate) unsafe fn sift_lru_hold(owner: *mut c_void) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 6;
    a.p[0] = owner;
    unsafe { cf2_q(5, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_lru_release(owner: *mut c_void) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 7;
    a.p[0] = owner;
    unsafe { cf2_q(5, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_f24_ext_write_allowed() -> bool {
    (unsafe { cf2_env_flags().n[0] } & 128) != 0
}

#[inline]
pub(crate) unsafe fn is_parallel_worker() -> bool {
    (unsafe { cf2_env_flags().n[0] } & 64) != 0
}

#[inline]
pub(crate) unsafe fn sift_f2_maint_lock_release(rel: *mut c_void) {
    unsafe { UnlockPage(rel, 0xFFFF_F800, 7) };
}

#[inline]
pub(crate) unsafe fn sift_build_heap_total(heap: *mut c_void) -> bool {
    let tuples = unsafe { cf2_rel_flags(heap).i[0] };
    if tuples <= 0 {
        return false;
    }
    unsafe { pgstat_progress_update_param(11, tuples) };
    true
}

#[inline]
pub(crate) unsafe fn sift_part_tid_excludes(
    d: *const sift_f2_manifest::wire::SiftPartDesc,
    lo: u64,
    hi: u64,
) -> bool {
    let dr = unsafe { &*d };
    dr.tid_max != 0 && (dr.tid_max < lo || dr.tid_min > hi)
}

#[inline]
pub(crate) unsafe fn sift_pdel_idx_may_hit_granule(px: *const c_void, ix: *const c_void) -> bool {
    unsafe {
        let p = px.cast::<u64>();
        let i = ix.cast::<u64>();
        let (p_min, p_max, p_bloom) = (*p, *p.add(1), *p.add(2));
        let (i_min, i_max, i_bloom) = (*i, *i.add(1), *i.add(2));
        i_max >= p_min && i_min <= p_max && (i_bloom & p_bloom) != 0
    }
}

#[inline]
pub(crate) unsafe fn cf2_op(op: u32, a: &mut SiftCoreF2PgArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_core_f2_pg_op(op, a, err) }
}

#[inline]
pub(crate) unsafe fn cf2_q(op: u32, a: &mut SiftCoreF2PgArgs) {
    unsafe { sift_core_f2_pg_query(op, a) }
}

#[inline]
pub(crate) unsafe fn cf2_rel_flags(rel: *mut c_void) -> SiftCoreF2PgArgs {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    unsafe { cf2_q(3, &mut a) };
    a
}

#[inline]
pub(crate) unsafe fn cf2_env_flags() -> SiftCoreF2PgArgs {
    let mut a = SiftCoreF2PgArgs::default();
    unsafe { cf2_q(4, &mut a) };
    a
}

#[inline]
pub(crate) unsafe fn cf2_op_bool(
    op: u32,
    mut a: SiftCoreF2PgArgs,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { cf2_op(op, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.b[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn cf2_op_ext_list(
    op: u32,
    mut a: SiftCoreF2PgArgs,
    p_idx: usize,
    out_ext: *mut *mut super::CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ext = ptr::null_mut();
        *out_n = 0;
        let st = cf2_op(op, &mut a, err);
        if st == SiftStatus::Ok {
            *out_ext = a.p[p_idx].cast();
            *out_n = a.i[0] as c_int;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn cf2_op_two_ptrs(
    op: u32,
    mut a: SiftCoreF2PgArgs,
    out0: *mut *mut c_void,
    out1: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { cf2_op(op, &mut a, err) };
    unsafe {
        let ok = st == SiftStatus::Ok;
        *out0 = if ok { a.p[2] } else { ptr::null_mut() };
        *out1 = if ok { a.p[3] } else { ptr::null_mut() };
    }
    st
}
