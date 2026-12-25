//! Rust orchestration and leaf adapters for memtrack, errctx, extlock, subxact, and check.

use super::{
    OP_CAT_PRIME, OP_CHECK_DIRECT, OP_CHECK_DISPATCH_REL, OP_CHECK_ONE_EXEC, OP_CHECK_PUT_PROB,
    OP_CHECK_RETHROW, OP_CHECK_SUBXACT, OP_EXTEND_BY_BATCH, OP_EXTEND_ZEROED_BAS, OP_LOCK_REL_EXT,
    OP_MCXT_CREATE_ALLOCSET, OP_MCXT_CREATE_GEN, OP_PSTRDUP, OP_QUOTE_IDENT, OP_TEST_DISK_FULL,
    Q_CHECK_IS_PROB, Q_DIR_TEST_UNLK, Q_ERRCTX_CAN_LK, Q_ERRCTX_GET, Q_ERRCTX_LK_NAME,
    Q_ERRCTX_REPORT, Q_ERRCTX_SET, Q_EXT_HELD, Q_GUC_AUTOVAC_WM, Q_GUC_MAINT_WM, Q_GUC_MAX_SRV_MEM,
    Q_GUC_SIFT_MWM, Q_GUC_WORK_MEM, Q_HASH_MEM_LIM, Q_HAVE_MALLINFO2, Q_HEAP_FREE_BYTES,
    Q_MAINT_AUTOVAC, Q_MAINT_RING, Q_MALLOC_TRIM, Q_MCXT_ALLOC_NOOOM, Q_MCXT_RESET,
    Q_SUBXACT_MUST_RETHROW, Q_TEST_DISK_CHECK, Q_UNLOCK_REL_EXT, crt_call, crt_q, crt_q_bool,
    crt_q_ptr, crt_ret_i32, crt_ret_ptr, crt_ret_u32, crt_void, sift_r3_host_alloc_exact_cx,
    sift_r3_host_check_interrupts,
};
use crate::r3_core_ffi::errctx_extlock::{
    CCheck, CCheckStepFn, CErrorContextCallback, sift_rs_r3_check_relation, sift_rs_r3_check_step,
    sift_rs_r3_check_validate_max, sift_rs_r3_errctx_name, sift_rs_r3_extend_zeroed_locked_to,
    sift_rs_r3_extend_zeroed_to, sift_rs_r3_extend_zeroed_to_bas, sift_rs_r3_extension_lock,
    sift_rs_r3_extension_prepare,
};
use crate::r3_core_ffi::memtrack::{
    CMemGrant, CMemTracker, sift_rs_r3_mem_alloc, sift_rs_r3_mem_commit, sift_rs_r3_mem_init,
};
use crate::r3_core_ffi::{CLockRelId, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

// ---- Memtrack host adapters & direct C-ABI exports ----

#[inline]
pub(crate) unsafe fn sift_r3_host_maint_is_autovacuum() -> bool {
    unsafe { crt_q_bool(Q_MAINT_AUTOVAC, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_guc_work_mem() -> i32 {
    unsafe { crt_q(Q_GUC_WORK_MEM, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_guc_maint_work_mem() -> i32 {
    unsafe { crt_q(Q_GUC_MAINT_WM, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_guc_autovac_work_mem() -> i32 {
    unsafe { crt_q(Q_GUC_AUTOVAC_WM, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_guc_sift_maint_work_mem() -> i32 {
    unsafe { crt_q(Q_GUC_SIFT_MWM, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_guc_max_server_mem_kb() -> i32 {
    unsafe { crt_q(Q_GUC_MAX_SRV_MEM, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_hash_mem_limit() -> usize {
    unsafe { crt_q(Q_HASH_MEM_LIM, ptr::null(), ptr::null(), 0) as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_reset(cx: *mut c_void) {
    unsafe {
        crt_q(Q_MCXT_RESET, cx, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_alloc_nooom(cx: *mut c_void, bytes: usize) -> *mut c_void {
    unsafe { crt_q_ptr(Q_MCXT_ALLOC_NOOOM, cx, ptr::null(), bytes as i64) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_begin(t: *mut CMemTracker) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::r3_core_ffi::core_test::mem_leak::sift_memtrack_begin(t.cast());
    }
    #[cfg(not(feature = "testing"))]
    let _ = t;
}

#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_note(t: *mut CMemTracker, used: usize) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::r3_core_ffi::core_test::mem_leak::sift_memtrack_note(t.cast(), used);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (t, used);
}

#[inline]
pub(crate) unsafe fn sift_r3_host_malloc_trim() {
    unsafe {
        crt_q(Q_MALLOC_TRIM, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_heap_free_bytes() -> usize {
    unsafe { crt_q(Q_HEAP_FREE_BYTES, ptr::null(), ptr::null(), 0) as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_have_mallinfo2() -> bool {
    unsafe { crt_q_bool(Q_HAVE_MALLINFO2, ptr::null(), ptr::null(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_create(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    unsafe { super::crt_create_mcxt(OP_MCXT_CREATE_ALLOCSET, parent, name) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_exact_create(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_r3_host_alloc_exact_cx(parent, name, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_generation_create(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    unsafe { super::crt_create_mcxt(OP_MCXT_CREATE_GEN, parent, name) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_init(
    t: *mut CMemTracker,
    name: *const c_char,
    parent_cx: *mut c_void,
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
pub unsafe extern "C" fn sift_mem_commit(grant: *mut CMemGrant, cx: *mut c_void, bytes: usize) {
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
pub(crate) unsafe fn sift_r3_host_errctx_stack_get() -> *mut CErrorContextCallback {
    unsafe { crt_q_ptr(Q_ERRCTX_GET, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_errctx_stack_set(top: *mut CErrorContextCallback) {
    unsafe {
        crt_q(Q_ERRCTX_SET, top.cast(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_errctx_can_lookup() -> bool {
    unsafe { crt_q_bool(Q_ERRCTX_CAN_LK, ptr::null(), ptr::null(), 0) }
}

#[repr(C)]
struct CErrCtxLkArgs {
    relid: u32,
    out_kind: *mut c_char,
    buf: *mut c_char,
    cap: usize,
}

pub(crate) unsafe fn sift_r3_host_errctx_lookup_name(
    relid: u32,
    out_kind: *mut c_char,
    buf: *mut c_char,
    cap: usize,
) -> bool {
    let args = CErrCtxLkArgs {
        relid,
        out_kind,
        buf,
        cap,
    };
    unsafe { crt_q_bool(Q_ERRCTX_LK_NAME, (&raw const args).cast(), ptr::null(), 0) }
}

#[repr(C)]
struct CErrCtxReportArgs {
    what: *const c_char,
    name: *const c_char,
    seg: u64,
    segmented: bool,
}

pub(crate) unsafe fn sift_r3_host_errctx_report(
    what: *const c_char,
    name: *const c_char,
    segmented: bool,
    seg: u64,
) {
    let args = CErrCtxReportArgs {
        what,
        name,
        seg,
        segmented,
    };
    unsafe {
        crt_q(Q_ERRCTX_REPORT, (&raw const args).cast(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_pstrdup_in_cur(
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_char {
    let mut out: *mut c_void = ptr::null_mut();
    let st = unsafe { crt_ret_ptr(OP_PSTRDUP, &[s.cast_mut().cast()], &[], &[], &mut out, err) };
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
pub unsafe extern "C" fn sift_index_ident(index: *mut c_void) -> *const c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null(), |out, eb| {
            let mut p: *mut c_void = ptr::null_mut();
            let st = crt_ret_ptr(OP_QUOTE_IDENT, &[index], &[], &[], &mut p, eb);
            *out = p.cast();
            st
        })
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_check_disk_full(nblocks: u32) {
    unsafe {
        if crt_q_bool(
            Q_TEST_DISK_CHECK,
            ptr::null(),
            ptr::null(),
            i64::from(nblocks),
        ) {
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_TEST_DISK_FULL, &[], &[u64::from(nblocks)], &[], eb)
            });
        }
    }
}

pub(crate) unsafe fn sift_r3_host_test_disk_full(nblocks: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crt_void(OP_TEST_DISK_FULL, &[], &[u64::from(nblocks)], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_catalog_prime(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crt_void(OP_CAT_PRIME, &[], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_lock_rel_ext(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_LOCK_REL_EXT, &[rel], &[], &[], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_unlock_rel_ext(rel: *mut c_void) {
    unsafe {
        crt_q(Q_UNLOCK_REL_EXT, rel, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ext_held(id: CLockRelId) -> bool {
    unsafe { crt_q_bool(Q_EXT_HELD, (&raw const id).cast(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_dir_test_unlocked() {
    unsafe {
        crt_q(Q_DIR_TEST_UNLK, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_maint_ring() -> *mut c_void {
    unsafe { crt_q_ptr(Q_MAINT_RING, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_extend_zeroed_to_bas(
    rel: *mut c_void,
    nblocks: u32,
    bas: *mut c_void,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_i32(
            OP_EXTEND_ZEROED_BAS,
            &[rel, bas],
            &[u64::from(nblocks)],
            &[],
            out_buf,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_extend_by_batch(
    rel: *mut c_void,
    want: u32,
    out_got: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_u32(
            OP_EXTEND_BY_BATCH,
            &[rel],
            &[u64::from(want)],
            &[],
            out_got,
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_prepare(rel: *mut c_void) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_extension_prepare(rel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_lock(rel: *mut c_void) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_extension_lock(rel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_to_bas(
    rel: *mut c_void,
    nblocks: u32,
    bas: *mut c_void,
) -> c_int {
    unsafe {
        pg_rs_call_out(rel, 0 as c_int, |out, eb| {
            sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, bas, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_to(rel: *mut c_void, nblocks: u32) -> c_int {
    unsafe {
        pg_rs_call_out(rel, 0 as c_int, |out, eb| {
            sift_rs_r3_extend_zeroed_to(rel, nblocks, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extend_zeroed_locked_to(
    rel: *mut c_void,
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
pub(crate) unsafe fn sift_r3_host_check_is_problem(sqlerrcode: i32) -> bool {
    unsafe {
        crt_q_bool(
            Q_CHECK_IS_PROB,
            ptr::null(),
            ptr::null(),
            i64::from(sqlerrcode),
        )
    }
}

pub(crate) unsafe fn sift_r3_host_check_run_direct(
    step: CCheckStepFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_CHECK_DIRECT, &[step as *mut c_void, arg], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_check_run_subxact(
    step: CCheckStepFn,
    arg: *mut c_void,
    err_cx: *mut c_void,
    out_edata: *mut *mut c_void,
    out_sqlerrcode: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crt_call(
            OP_CHECK_SUBXACT,
            &[step as *mut c_void, arg, err_cx],
            &[],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *out_edata = a.p[3];
                *out_sqlerrcode = a.i[0] as i32;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_check_put_problem_and_free(
    ck: *mut CCheck,
    segment: u64,
    edata: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_CHECK_PUT_PROB, &[ck.cast(), edata], &[segment], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_check_rethrow_edata(
    edata: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_CHECK_RETHROW, &[edata], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_check_dispatch_rel(
    ck: *mut CCheck,
    relid: u32,
    heapallindexed: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_CHECK_DISPATCH_REL,
            &[ck.cast()],
            &[u64::from(relid), u64::from(heapallindexed)],
            &[],
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_must_rethrow(e: *const c_void) -> bool {
    unsafe { crt_q_bool(Q_SUBXACT_MUST_RETHROW, e, ptr::null(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_rethrow(e: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if crt_q_bool(Q_SUBXACT_MUST_RETHROW, ptr::null(), ptr::null(), 1) {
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

pub(crate) unsafe extern "C" fn sift_crt_check_one(
    fcinfo: *mut c_void,
    relid: u32,
    heapallindexed: bool,
    max_problems: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe { sift_rs_r3_check_validate_max(max_problems, err) });
    unsafe {
        crt_void(
            OP_CHECK_ONE_EXEC,
            &[fcinfo],
            &[u64::from(relid), u64::from(heapallindexed)],
            &[i64::from(max_problems)],
            err,
        )
    }
}
