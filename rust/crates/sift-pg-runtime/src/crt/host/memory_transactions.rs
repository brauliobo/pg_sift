//! Rust orchestration and leaf adapters for memtrack, errctx, extlock, subxact, and check.

use super::pg;
use super::{sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts};
use crate::crt::errctx_extlock::{
    CCheck, CCheckStepFn, CErrorContextCallback, sift_rs_r3_check_relation, sift_rs_r3_check_step,
    sift_rs_r3_check_validate_max, sift_rs_r3_errctx_name, sift_rs_r3_extend_zeroed_locked_to,
    sift_rs_r3_extend_zeroed_to, sift_rs_r3_extend_zeroed_to_bas, sift_rs_r3_extension_lock,
    sift_rs_r3_extension_prepare,
};
use crate::crt::memtrack::{
    CMemGrant, CMemTracker, sift_rs_r3_mem_alloc, sift_rs_r3_mem_commit, sift_rs_r3_mem_init,
};
use crate::crt::{CLockRelId, pg_rs_call};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgErrorData, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- Memtrack host adapters & direct C-ABI exports ----

#[inline]
pub unsafe fn sift_r3_host_maint_is_autovacuum() -> bool {
    crate::crt::host::leaf::q_rt::maint_autovac() != 0
}

#[inline]
pub unsafe fn sift_r3_host_guc_work_mem() -> i32 {
    unsafe { super::pg_syms::work_mem }
}

#[inline]
pub(crate) fn sift_r3_host_guc_maint_work_mem() -> i32 {
    unsafe { super::pg_syms::maintenance_work_mem }
}

#[inline]
pub(crate) fn sift_r3_host_guc_autovac_work_mem() -> i32 {
    unsafe { super::pg_syms::autovacuum_work_mem }
}

#[inline]
pub(crate) fn sift_r3_host_guc_sift_maint_work_mem() -> i32 {
    unsafe { super::pg_syms::sift_maintenance_work_mem }
}

#[inline]
pub(crate) fn sift_r3_host_guc_max_server_mem_kb() -> i32 {
    unsafe { super::pg_syms::sift_max_server_memory_usage }
}

#[inline]
pub(crate) fn sift_r3_host_hash_mem_limit() -> usize {
    unsafe { (super::pg_syms::get_hash_memory_limit() as u64) as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_reset(cx: *mut HostMemCtx) {
    unsafe { crate::crt::host::leaf::q::mcxt_reset(cx) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_alloc_nooom(
    cx: *mut HostMemCtx,
    bytes: usize,
) -> *mut c_void {
    unsafe {
        crate::crt::host::leaf::q::mcxt_alloc_nooom(cx.cast(), bytes as i64) as usize as *mut c_void
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_begin(t: *mut CMemTracker) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::crt::test::mem_leak::sift_memtrack_begin(t.cast())
    };
    #[cfg(not(feature = "testing"))]
    let _ = t;
}

#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_note(t: *mut CMemTracker, used: usize) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::crt::test::mem_leak::sift_memtrack_note(t.cast(), used)
    };
    #[cfg(not(feature = "testing"))]
    let _ = (t, used);
}

#[inline]
pub(crate) fn sift_r3_host_malloc_trim() {
    crate::crt::host::leaf::q_rt::malloc_trim();
}

#[inline]
pub(crate) fn sift_r3_host_heap_free_bytes() -> usize {
    crate::crt::host::leaf::q_rt::heap_free_bytes() as usize
}

#[inline]
pub(crate) fn sift_r3_host_have_mallinfo2() -> bool {
    crate::crt::host::leaf::q_rt::have_mallinfo2() != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut c_void {
    unsafe { super::create_context(parent, name, pg::sift_crt_pg_create_allocset).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut HostMemCtx {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_r3_host_alloc_exact_cx(parent, name, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_generation_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut HostMemCtx {
    unsafe { super::create_context(parent, name, pg::sift_crt_pg_create_generation) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_init(
    t: *mut CMemTracker,
    name: *const c_char,
    parent_cx: *mut HostMemCtx,
    create_child: bool,
    cls: c_int,
    np: c_int,
    no: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_mem_init(t, name, parent_cx, create_child, cls, np, no, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_commit(grant: *mut CMemGrant, cx: *mut HostMemCtx, bytes: usize) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_mem_commit(grant, cx, bytes, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_alloc(
    t: *mut CMemTracker,
    cx: *mut c_void,
    bytes: usize,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_mem_alloc(t, cx, bytes, out, eb)
        })
    }
}

// ---- ErrCtx / ExtLock / Subxact / Check host adapters & direct C-ABI exports ----

#[inline]
pub(crate) fn sift_r3_host_errctx_stack_get() -> *mut CErrorContextCallback {
    unsafe { (super::pg_syms::error_context_stack).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_errctx_stack_set(top: *mut CErrorContextCallback) {
    unsafe { crate::crt::host::leaf::q_rt::errctx_set(top.cast()) };
}

#[inline]
pub(crate) fn sift_r3_host_errctx_can_lookup() -> bool {
    unsafe { pg::sift_crt_pg_can_interrupt() != 0 }
}

pub(crate) use crate::crt::host::leaf::q_rt::sift_r3_host_errctx_lookup_name;

pub(crate) unsafe fn sift_r3_host_errctx_report(
    what: *const c_char,
    name: *const c_char,
    segmented: bool,
    seg: u64,
) {
    unsafe { pg::sift_crt_pg_error_context(what, name, segmented, seg) }
}

pub unsafe fn sift_r3_host_pstrdup_in_cur(s: *const c_char, err: *mut SiftErrBuf) -> *mut c_char {
    let mut out: *mut c_void = ptr::null_mut();
    let st = unsafe {
        super::return_value(&mut out, |result| {
            pg::sift_crt_pg_strdup(s.cast_mut().cast(), result, err)
        })
    };
    if st == SiftStatus::Ok {
        out.cast()
    } else {
        ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_name(relid: u32) -> *mut c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_errctx_name(relid, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_ident(index: *mut HostRel) -> *const c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null(), |out, eb| {
            let mut p: *mut c_void = ptr::null_mut();
            let st = super::return_value(&mut p, |result| {
                pg::sift_crt_pg_quote_ident(index.cast(), result, eb)
            });
            *out = p.cast();
            st
        })
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_check_disk_full(nblocks: u32) {
    unsafe {
        if crate::crt::host::leaf::q_rt::test_disk_check(i64::from(nblocks)) != 0 {
            pg_rs_call(ptr::null_mut(), |eb| {
                pg::sift_crt_pg_disk_limit(u64::from(nblocks), eb)
            });
        }
    }
}

pub(crate) unsafe fn sift_r3_host_test_disk_full(nblocks: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_disk_limit(u64::from(nblocks), err) }
}

pub(crate) unsafe fn sift_r3_host_catalog_prime(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_init_catalog(err) }
}

pub(crate) unsafe fn sift_r3_host_lock_rel_ext(
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_lock_extension(rel.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_unlock_rel_ext(rel: *mut HostRel) {
    unsafe { crate::crt::host::leaf::q_rt::unlock_rel_ext(rel.cast()) };
}

#[inline]
pub(crate) fn sift_r3_host_ext_held(id: CLockRelId) -> bool {
    unsafe { crate::crt::host::leaf::q_rt::ext_held((&raw const id).cast()) != 0 }
}

#[inline]
pub(crate) fn sift_r3_host_dir_test_unlocked() {
    unsafe { pg::sift_crt_pg_dir_unlocked() };
}

#[inline]
pub unsafe fn sift_r3_host_maint_ring() -> *mut c_void {
    unsafe { super::pg_syms::sift_maint_ring }
}

pub(crate) unsafe fn sift_r3_host_extend_zeroed_to_bas(
    rel: *mut HostRel,
    nblocks: u32,
    bas: *mut c_void,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_buf, |result| {
            pg::sift_crt_pg_extend_zeroed(rel.cast(), bas, u64::from(nblocks), result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_extend_by_batch(
    rel: *mut HostRel,
    want: u32,
    out_got: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_got, |result| {
            pg::sift_crt_pg_extend_batch(rel.cast(), u64::from(want), result, err)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_prepare(rel: *mut HostRel) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_extension_prepare(rel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_lock(rel: *mut HostRel) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_extension_lock(rel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_to_bas(
    rel: *mut HostRel,
    nblocks: u32,
    bas: *mut c_void,
) -> c_int {
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
            sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, bas, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_to(rel: *mut HostRel, nblocks: u32) -> c_int {
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
            sift_rs_r3_extend_zeroed_to(rel, nblocks, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_locked_to(
    rel: *mut HostRel,
    eof: u32,
    nblocks: u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(rel, eof, |out, eb| {
            sift_rs_r3_extend_zeroed_locked_to(rel, eof, nblocks, out, eb)
        })
    }
}

#[inline]
pub(crate) fn sift_r3_host_check_is_problem(sqlerrcode: i32) -> bool {
    crate::crt::host::leaf::q_rt::check_is_prob(i64::from(sqlerrcode)) != 0
}

pub(crate) unsafe fn sift_r3_host_check_run_direct(
    step: CCheckStepFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_check_direct(step, arg, err) }
}

pub(crate) unsafe fn sift_r3_host_check_run_subxact(
    step: CCheckStepFn,
    arg: *mut c_void,
    err_cx: *mut HostMemCtx,
    out_edata: *mut *mut PgErrorData,
    out_sqlerrcode: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_run_step(step, arg, err_cx.cast(), out_edata, out_sqlerrcode, err) }
}

pub(crate) unsafe fn sift_r3_host_check_put_problem_and_free(
    ck: *mut CCheck,
    segment: u64,
    edata: *mut PgErrorData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::crt::host::leaf::op_rt::check_put_prob(ck.cast(), edata, segment, err) }
}

pub(crate) unsafe fn sift_r3_host_check_rethrow_edata(
    edata: *mut PgErrorData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_rethrow(edata, err) }
}

pub(crate) unsafe fn sift_r3_host_check_dispatch_rel(
    ck: *mut CCheck,
    relid: u32,
    heapallindexed: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_rt::check_dispatch_rel(
            ck.cast(),
            u64::from(relid),
            u64::from(heapallindexed),
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_must_rethrow(e: *const PgErrorData) -> bool {
    unsafe { crate::crt::host::leaf::q_rt::subxact_must_rethrow(e) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_rethrow(e: *mut PgErrorData) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if crate::crt::host::leaf::q_rt::subxact_must_rethrow(ptr::null()) != 0 {
                st_try!(sift_r3_host_check_interrupts(eb));
            }
            sift_r3_host_check_rethrow_edata(e, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_step(
    ck: *mut CCheck,
    segment: u64,
    step: CCheckStepFn,
    arg: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_check_step(ck, segment, step, arg, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_relation(ck: *mut CCheck, relid: u32, heapallindexed: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_check_relation(ck, relid, heapallindexed, eb)
        });
    }
}

pub(crate) unsafe fn sift_crt_check_one(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    heapallindexed: bool,
    max_problems: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe { sift_rs_r3_check_validate_max(max_problems, err) });
    unsafe {
        crate::crt::host::leaf::op_rt::check_one_exec(
            fcinfo.cast(),
            u64::from(relid),
            u64::from(heapallindexed),
            i64::from(max_problems),
            err,
        )
    }
}
