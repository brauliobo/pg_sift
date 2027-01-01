use super::pg;
use super::{sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts};
use crate::crt::errctx_extlock::{
    CCheck, CCheckStepFn, CErrorContextCallback, sift_rs_r3_check_relation, sift_rs_r3_check_step,
    sift_rs_r3_errctx_name, sift_rs_r3_extend_zeroed_locked_to, sift_rs_r3_extend_zeroed_to,
    sift_rs_r3_extend_zeroed_to_bas, sift_rs_r3_extension_lock, sift_rs_r3_extension_prepare,
};
use crate::crt::host::leaf::op_rt;
use crate::crt::memtrack::{
    CMemGrant, CMemTracker, SiftRsR3MemInitArgs, sift_rs_r3_mem_alloc, sift_rs_r3_mem_commit, sift_rs_r3_mem_init,
};
use crate::crt::pg_rs_call;
#[cfg(feature = "testing")]
use crate::crt::test::mem_leak;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgErrorData, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_sys::pg::{ProcDiePending, QueryCancelPending};
super::host_fns! {
    pub fn sift_r3_host_maint_is_autovacuum() -> bool => is_autovacuum_with_own_memory();
    pub(crate) fn sift_r3_host_guc_maint_work_mem() -> i32 => unsafe { super::pg_syms::maintenance_work_mem };
    pub(crate) fn sift_r3_host_guc_autovac_work_mem() -> i32 => unsafe { super::pg_syms::autovacuum_work_mem };
    pub(crate) fn sift_r3_host_guc_sift_maint_work_mem() -> i32 => unsafe { super::pg_syms::sift_maintenance_work_mem };
    pub(crate) fn sift_r3_host_guc_max_server_mem_kb() -> i32 => unsafe { super::pg_syms::sift_max_server_memory_usage };
    pub(crate) fn sift_r3_host_hash_mem_limit() -> usize => unsafe { (sift_pg_sys::pg::get_hash_memory_limit() as u64) as usize };
    pub(crate) fn sift_r3_host_heap_free_bytes() -> usize => heap_free_bytes();
    pub(crate) fn sift_r3_host_have_mallinfo2() -> bool => cfg!(all(target_os = "linux", target_env = "gnu"));
}
super::host_fns! { unsafe
    pub fn sift_r3_host_guc_work_mem() -> i32 => super::pg_syms::work_mem;
    pub(crate) fn sift_r3_host_mcxt_reset(cx: *mut HostMemCtx) => { super::pg_syms::MemoryContextReset(cx); };
    pub(crate) fn sift_r3_host_mcxt_alloc_nooom(cx: *mut HostMemCtx, bytes: usize) -> *mut u8 => super::pg_syms::MemoryContextAllocExtended(cx, bytes, 0x02).cast();
}
#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_begin(t: *mut CMemTracker) {
    #[cfg(feature = "testing")]
    unsafe {
        mem_leak::sift_memtrack_begin(t.cast())
    };
    #[cfg(not(feature = "testing"))]
    let _ = t;
}
#[inline]
pub(crate) unsafe fn sift_r3_host_memtrack_note(t: *mut CMemTracker, used: usize) {
    #[cfg(feature = "testing")]
    unsafe {
        mem_leak::sift_memtrack_note(t.cast(), used)
    };
    #[cfg(not(feature = "testing"))]
    let _ = (t, used);
}
fn is_autovacuum_with_own_memory() -> bool {
    // SAFETY: only this backend writes its type and settings.
    unsafe {
        sift_pg_sys::pg::MyBackendType == sift_pg_sys::pg::BackendType::B_AUTOVAC_WORKER
            && super::pg_syms::autovacuum_work_mem != -1
    }
}
fn heap_free_bytes() -> usize {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc `mallinfo2()` takes no arguments and returns by value.
    let free = unsafe { super::pg_syms::mallinfo2().fordblks };
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let free = 0;
    free as usize
}
pub(crate) fn sift_r3_host_malloc_trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc `malloc_trim(0)` is safe to call from any thread.
    unsafe {
        let _ = super::pg_syms::malloc_trim(0);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut sift_abi::HostMemCtx {
    unsafe { super::create_context(parent, name, |p, n| pg::sift_crt_pg_create_allocset(p, n)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut HostMemCtx {
    unsafe { pg_global::call_out(ptr::null_mut(), |out, eb| sift_r3_host_alloc_exact_cx(parent, name, out, eb)) }
}
pub unsafe extern "C" fn sift_mem_generation_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut HostMemCtx {
    unsafe { super::create_context(parent, name, |p, n| pg::sift_crt_pg_create_generation(p, n.cast_mut())) }
}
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
        pg_global::call(|eb| {
            sift_rs_r3_mem_init(SiftRsR3MemInitArgs {
                t,
                name,
                parent_cx,
                create_child,
                cls,
                nparticipants: np,
                noperators: no,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_mem_commit(grant: *mut CMemGrant, cx: *mut HostMemCtx, bytes: usize) {
    unsafe { pg_global::call(|eb| sift_rs_r3_mem_commit(grant, cx, bytes, eb)) };
}
pub unsafe extern "C" fn sift_mem_alloc(
    t: *mut CMemTracker,
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
) -> *mut c_void {
    let cx: *mut u8 = cx.cast();
    unsafe { pg_global::call_out(ptr::null_mut(), |out, eb| sift_rs_r3_mem_alloc(t, cx.cast(), bytes, out, eb)) }
}
#[inline]
pub(crate) fn sift_r3_host_errctx_stack_get() -> *mut CErrorContextCallback {
    unsafe { (super::pg_syms::error_context_stack).cast() }
}
pub(crate) unsafe fn sift_r3_host_errctx_stack_set(top: *mut CErrorContextCallback) {
    // SAFETY: the caller keeps the entry until it puts the one before back.
    unsafe { super::pg_syms::error_context_stack = top.cast() };
}
#[inline]
pub(crate) fn sift_r3_host_errctx_can_lookup() -> bool {
    unsafe { pg::sift_crt_pg_can_interrupt() != 0 }
}
/// Writes `schema.name` of `relid` into `buf`, and its kind; `false` when the catalog has neither.
pub(crate) unsafe fn sift_r3_host_errctx_lookup_name(relid: u32, out_kind: &mut c_char, buf: &mut [c_char]) -> bool {
    // SAFETY: the caller is in a state that may read the catalog, and the names are palloc'd copies.
    unsafe {
        let name = super::pg_syms::get_rel_name(relid);
        *out_kind = super::pg_syms::get_rel_relkind(relid);
        if name.is_null() {
            return false;
        }
        let schema = sift_pg_sys::pg::get_namespace_name(sift_pg_sys::pg::get_rel_namespace(relid));
        if schema.is_null() {
            super::pg_syms::pfree(name.cast());
            return false;
        }
        let full = format!("{}.{}", sift_pg_base::cstr::cstr_lossy(schema), sift_pg_base::cstr::cstr_lossy(name));
        crate::crt::copy_cstr(buf, &full);
        super::pg_syms::pfree(name.cast());
        super::pg_syms::pfree(schema.cast());
        true
    }
}
pub unsafe fn sift_r3_host_pstrdup_in_cur(s: *const c_char, err: *mut SiftErrBuf) -> *mut c_char {
    match unsafe { pg::sift_crt_pg_strdup(s) } {
        Ok(p) => p,
        Err(e) => {
            unsafe { sift_pg_base::guard::write_error(err, &e) };
            ptr::null_mut()
        }
    }
}
pub unsafe extern "C" fn sift_errctx_name(relid: u32) -> *mut c_char {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_r3_errctx_name(relid)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_ident(index: *mut HostRel) -> *const c_char {
    unsafe {
        pg_result_out(index, ptr::null(), |out| {
            *out = pg::sift_crt_pg_quote_ident(index.cast())?.cast_const();
            Ok(())
        })
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_test_check_disk_full(nblocks: u32) {
    unsafe {
        let limit = super::pg_syms::sift_test_disk_blocks;
        if limit > 0 && nblocks > limit as u32 {
            pg_global::result(|| pg::sift_crt_pg_disk_limit(u64::from(nblocks)));
        }
    }
}
pub(crate) unsafe fn sift_r3_host_test_disk_full(nblocks: u32) -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_disk_limit(u64::from(nblocks)) }
}
pub(crate) unsafe fn sift_r3_host_catalog_prime() -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_init_catalog() }
}
#[inline]
pub(crate) fn sift_r3_host_dir_test_unlocked() {
    unsafe { pg::sift_crt_pg_dir_unlocked() };
}
#[inline]
pub fn sift_r3_host_maint_ring() -> sift_pg_sys::pg::BufferAccessStrategy {
    // SAFETY: only this backend thread sets the ring.
    unsafe { super::pg_syms::sift_maint_ring.cast() }
}
pub unsafe extern "C" fn sift_extension_prepare(rel: *mut HostRel) {
    unsafe { pg_result(rel, || sift_rs_r3_extension_prepare(&*rel)) };
}
pub unsafe extern "C" fn sift_extension_lock(rel: *mut HostRel) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_extension_lock(rel, eb)) };
}
pub unsafe extern "C" fn sift_extend_zeroed_to_bas(rel: *mut HostRel, nblocks: u32, bas: *mut c_void) -> c_int {
    unsafe {
        pg_result_out(rel, 0, |out| {
            *out = sift_rs_r3_extend_zeroed_to_bas(&*rel, nblocks, bas.cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_extend_zeroed_to(rel: *mut HostRel, nblocks: u32) -> c_int {
    unsafe {
        pg_result_out(rel, 0, |out| {
            *out = sift_rs_r3_extend_zeroed_to(&*rel, nblocks)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_extend_zeroed_locked_to(rel: *mut HostRel, eof: u32, nblocks: u32) -> u32 {
    unsafe {
        pg_result_out(rel, eof, |out| {
            *out = sift_rs_r3_extend_zeroed_locked_to(&*rel, eof, nblocks)?;
            Ok(())
        })
    }
}
pub(crate) fn sift_r3_host_check_is_problem(sqlerrcode: i32) -> bool {
    [b"XX001", b"XX002"].into_iter().any(|state| sqlerrcode == crate::crt::host::pg_sqlstate(state) as c_int)
}
/// Whether an error must reach the top: a cancel or a shutdown that waits, or an error of one of these.
fn must_rethrow(edata: Option<&super::pg_syms::CErrorDataHead>) -> bool {
    // SAFETY: only this backend and its signal handlers write these flags.
    let pending = unsafe { QueryCancelPending != 0 || ProcDiePending != 0 };
    let state = |state: &[u8; 5]| crate::crt::host::pg_sqlstate(state) as c_int;
    pending || edata.is_some_and(|e| e.sqlerrcode & 0x0FFF == state(b"57000") || e.sqlerrcode == state(b"53200"))
}
pub unsafe extern "C" fn sift_subxact_must_rethrow(e: *const PgErrorData) -> bool {
    must_rethrow(unsafe { e.cast::<super::pg_syms::CErrorDataHead>().as_ref() })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_rethrow(e: *mut PgErrorData) {
    unsafe {
        pg_global::result(|| {
            if must_rethrow(None) {
                sift_pg_base::host_result!(sift_r3_host_check_interrupts())?;
            }
            sift_r3_host_check_rethrow_edata(e)
        });
    }
}
unsafe extern "C" fn closure_step<F: FnMut() -> Result<(), SiftError>>(step: *mut c_void) {
    // SAFETY: `sift_check_run_caught` passes its `&mut F`, alive for the whole call.
    unsafe { pg_global::result(|| (*step.cast::<F>())()) };
}
/// Runs `step` in a subtransaction. Damage that it finds comes back as the message and detail of its error; every
/// other error is raised again.
pub(crate) fn sift_check_run_caught<F: FnMut() -> Result<(), SiftError>>(
    cx: McxtRef<'_>,
    step: &mut F,
) -> Result<Option<(String, Option<String>)>, SiftError> {
    // SAFETY: `closure_step::<F>` gets the `&mut F` that it expects, and the error data is read before it is freed.
    unsafe {
        let arg = ptr::from_mut(step).cast();
        let (edata, sqlerrcode) = sift_r3_host_check_run_subxact(closure_step::<F>, arg, cx.as_ptr())?;
        if edata.is_null() {
            return Ok(None);
        }
        if !sift_r3_host_check_is_problem(sqlerrcode) {
            sift_r3_host_check_rethrow_edata(edata)?;
        }
        let ed = &*edata.cast::<super::pg_syms::CErrorDataHead>();
        let text = |s: *const c_char| (!s.is_null()).then(|| CStr::from_ptr(s).to_string_lossy().into_owned());
        let damage = (text(ed.message.cast()).unwrap_or_default(), text(ed.detail.cast()));
        super::pg_syms::FreeErrorData(edata);
        Ok(Some(damage))
    }
}
pub unsafe extern "C" fn sift_check_step(ck: *mut CCheck, segment: u64, step: CCheckStepFn, arg: *mut c_void) -> bool {
    unsafe { pg_global::call_out(false, |out, eb| sift_rs_r3_check_step(ck, segment, step, arg, out, eb)) }
}
pub unsafe extern "C" fn sift_check_relation(ck: *mut CCheck, relid: u32, heapallindexed: bool) {
    unsafe {
        pg_global::call(|eb| sift_rs_r3_check_relation(ck, relid, heapallindexed, eb));
    }
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_errctx_report(what: *const c_char, name: *const c_char, segmented: bool, seg: u64) => pg::sift_crt_pg_error_context(what, name, segmented, seg);
    pub(crate) fn sift_r3_host_check_run_direct(step: CCheckStepFn, arg: *mut u8) -> Result<(), SiftError> => pg::sift_crt_pg_check_direct(step, arg.cast());
    pub(crate) fn sift_r3_host_check_run_subxact(step: CCheckStepFn, arg: *mut u8, err_cx: *mut HostMemCtx) -> Result<(*mut PgErrorData, i32), SiftError> => {
        let (mut edata, mut sqlerrcode) = (ptr::null_mut(), 0i32);
        pg::sift_crt_pg_run_step(step, arg.cast(), err_cx.cast(), &mut edata, &mut sqlerrcode)?;
        Ok((edata, sqlerrcode))
    };
    pub(crate) fn sift_r3_host_check_put_problem_and_free(ck: *mut CCheck, segment: u64, edata: *mut PgErrorData) -> Result<(), SiftError> => {
        let ed = &*edata.cast::<super::pg_syms::CErrorDataHead>();
        op_rt::check_put_prob(&*ck, segment, ed.message.cast(), ed.detail.cast())?;
        super::pg_syms::FreeErrorData(edata);
        Ok(())
    };
    pub(crate) fn sift_r3_host_check_rethrow_edata(edata: *mut PgErrorData) -> Result<(), SiftError> => pg::sift_crt_pg_rethrow(edata);
    pub(crate) fn sift_r3_host_check_dispatch_rel(ck: *mut CCheck, relid: u32, heapallindexed: bool, err: &mut SiftErrBuf) -> SiftStatus => super::write_res(err, op_rt::check_dispatch_rel(ck.cast(), u64::from(relid), u64::from(heapallindexed)));
}
