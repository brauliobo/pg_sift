use super::pg;
use super::{sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts};
use crate::crt::errctx_extlock::{
    CCheck, CCheckStepFn, sift_rs_r3_check_step, sift_rs_r3_errctx_name, sift_rs_r3_extend_zeroed_locked_to,
    sift_rs_r3_extend_zeroed_to, sift_rs_r3_extend_zeroed_to_bas, sift_rs_r3_extension_lock,
    sift_rs_r3_extension_prepare,
};
use crate::crt::host::leaf::op_rt;
use crate::crt::memtrack::{
    CMemGrant, CMemTracker, SiftRsR3MemInitArgs, sift_rs_r3_mem_alloc, sift_rs_r3_mem_commit, sift_rs_r3_mem_init,
};
use crate::crt::pg_rs_call;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgErrorData, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_sys::pg::{ProcDiePending, QueryCancelPending};
super::host_fns! { safe
    pub fn sift_r3_host_maint_is_autovacuum() -> bool => is_autovacuum_with_own_memory();
    pub fn sift_r3_host_guc_work_mem() -> i32 => super::pg_syms::work_mem;
    pub(crate) fn sift_r3_host_guc_maint_work_mem() -> i32 => super::pg_syms::maintenance_work_mem;
    pub(crate) fn sift_r3_host_guc_autovac_work_mem() -> i32 => super::pg_syms::autovacuum_work_mem;
    pub(crate) fn sift_r3_host_guc_sift_maint_work_mem() -> i32 => super::pg_syms::sift_maintenance_work_mem;
    pub(crate) fn sift_r3_host_guc_max_server_mem_kb() -> i32 => super::pg_syms::sift_max_server_memory_usage;
    pub(crate) fn sift_r3_host_hash_mem_limit() -> usize => sift_pg_sys::pg::get_hash_memory_limit() as usize;
    pub(crate) fn sift_r3_host_heap_free_bytes() -> usize => heap_free_bytes();
    pub(crate) fn sift_r3_host_have_mallinfo2() -> bool => cfg!(all(target_os = "linux", target_env = "gnu"));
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
    super::create_context(unsafe { parent.as_ref() }, unsafe { crate::csys::sql_api::opt_cstr(name) }, |p, n| unsafe {
        pg::sift_crt_pg_create_allocset(p, n)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut HostMemCtx {
    unsafe { pg_global::call_out(ptr::null_mut(), |out, eb| sift_r3_host_alloc_exact_cx(parent, name, out, eb)) }
}
pub unsafe extern "C" fn sift_mem_generation_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut HostMemCtx {
    unsafe {
        use sift_pg_f2_storage::consts::{SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK};
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_pg_base::pg::guard(|| {
                sift_pg_sys::pg::GenerationContextCreate(
                    parent.cast(),
                    name,
                    SIFT_MEM_INIT_BLOCK,
                    65536,
                    SIFT_MEM_MAX_BLOCK as usize,
                )
                .cast()
            })?;
            Ok(())
        })
    }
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
    unsafe { pg_global::call(|eb| sift_rs_r3_mem_commit(&mut *grant, cx.as_ref(), bytes, eb)) };
}
pub unsafe extern "C" fn sift_mem_alloc(
    t: *mut CMemTracker,
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
) -> *mut c_void {
    let Some(tr) = (unsafe { t.as_mut() }) else {
        return ptr::null_mut();
    };
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| sift_rs_r3_mem_alloc(tr, cx.as_ref(), bytes, &mut *out, eb))
    }
}
#[inline]
pub(crate) fn sift_r3_host_errctx_can_lookup() -> bool {
    // SAFETY: reads backend-local critical section, transaction, and AIO state.
    unsafe {
        let b = sift_pg_sys::pg::pgaio_my_backend;
        sift_pg_sys::pg::CritSectionCount == 0
            && sift_pg_sys::pg::IsTransactionState()
            && (b.is_null()
                || b.cast::<u8>()
                    .byte_add(sift_pg_base::sys::pg_layout().sift_aio_handed_out_io)
                    .cast::<*mut u8>()
                    .read()
                    .is_null())
    }
}
/// Writes `schema.name` of `relid` into `buf`, and its kind; `false` when the catalog has neither.
pub(crate) fn sift_r3_host_errctx_lookup_name(relid: u32, out_kind: &mut c_char, buf: &mut [c_char]) -> bool {
    // SAFETY: the caller is in a state that may read the catalog, and the names are palloc'd copies.
    unsafe {
        let name = sift_pg_sys::pg::get_rel_name(relid);
        *out_kind = sift_pg_sys::pg::get_rel_relkind(relid);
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
    unsafe {
        match pg::sift_crt_pg_strdup(s) {
            Ok(p) => p,
            Err(e) => {
                sift_pg_base::guard::write_error(err, &e);
                ptr::null_mut()
            }
        }
    }
}
pub extern "C" fn sift_errctx_name(relid: u32) -> *mut c_char {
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
        let Some(idx) = index.as_ref() else {
            return ptr::null();
        };
        pg_result_out(index, ptr::null(), |out| {
            *out = pg::sift_crt_pg_quote_ident(idx)?.as_ptr().cast_const();
            Ok(())
        })
    }
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_test_check_disk_full(nblocks: u32) {
    unsafe { pg_global::result(|| sift_r3_host_test_disk_full(nblocks)) };
}
pub(crate) fn sift_r3_host_test_disk_full(nblocks: u32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        // SAFETY: reads backend-local GUC integer.
        let limit = unsafe { super::pg_syms::sift_test_disk_blocks };
        if limit > 0 && nblocks > limit as u32 {
            return Err(super::pg_err(
                sift_pg_sys::pg::ERRCODE_DISK_FULL as u32,
                "sift test: no space left on device",
                None,
                None,
            ));
        }
    }
    let _ = nblocks;
    Ok(())
}
pub(crate) fn sift_r3_host_catalog_prime() -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_init_catalog() }
}
#[inline]
pub(crate) fn sift_r3_host_dir_test_unlocked() {
    #[cfg(feature = "testing")]
    sift_pg_f1::store::upd::sift_store_dir_test_unlocked();
}
#[inline]
pub fn sift_r3_host_maint_ring() -> sift_pg_sys::pg::BufferAccessStrategy {
    // SAFETY: only this backend thread sets the ring.
    unsafe { super::pg_syms::sift_maint_ring.cast() }
}
pub extern "C" fn sift_extension_prepare(rel: Option<&HostRel>) {
    let Some(rel) = rel else { return };
    unsafe { pg_result(rel.as_ptr(), || sift_rs_r3_extension_prepare(rel)) };
}
pub extern "C" fn sift_extension_lock(rel: Option<&HostRel>) {
    let Some(rel) = rel else { return };
    unsafe { pg_rs_call(rel.as_ptr(), |eb| sift_rs_r3_extension_lock(rel.as_ptr(), eb)) };
}
pub extern "C" fn sift_extend_zeroed_to_bas(
    rel: Option<&HostRel>,
    nblocks: u32,
    bas: Option<&mut sift_pg_sys::pg::BufferAccessStrategyData>,
) -> c_int {
    let Some(rel) = rel else { return 0 };
    let bas = bas.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |out| {
            *out = sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, bas)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_extend_zeroed_to(rel: Option<&HostRel>, nblocks: u32) -> c_int {
    let Some(rel) = rel else { return 0 };
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |out| {
            *out = sift_rs_r3_extend_zeroed_to(rel, nblocks)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_extend_zeroed_locked_to(rel: Option<&HostRel>, eof: u32, nblocks: u32) -> u32 {
    let Some(rel) = rel else { return eof };
    unsafe {
        pg_result_out(rel.as_ptr(), eof, |out| {
            *out = sift_rs_r3_extend_zeroed_locked_to(rel, eof, nblocks)?;
            Ok(())
        })
    }
}
pub(crate) fn sift_r3_host_check_is_problem(sqlerrcode: i32) -> bool {
    [b"XX001", b"XX002"].into_iter().any(|state| sqlerrcode == crate::crt::host::pg_sqlstate(state) as c_int)
}
/// Whether an error must reach the top: a cancel or a shutdown that waits, or an error of one of these.
fn must_rethrow(edata: Option<&sift_pg_sys::pg::ErrorData>) -> bool {
    // SAFETY: only this backend and its signal handlers write these flags.
    let pending = unsafe { QueryCancelPending != 0 || ProcDiePending != 0 };
    let state = |state: &[u8; 5]| crate::crt::host::pg_sqlstate(state) as c_int;
    pending || edata.is_some_and(|e| e.sqlerrcode & 0x0FFF == state(b"57000") || e.sqlerrcode == state(b"53200"))
}
pub unsafe extern "C" fn sift_subxact_must_rethrow(e: *const PgErrorData) -> bool {
    must_rethrow(unsafe { e.cast::<sift_pg_sys::pg::ErrorData>().as_ref() })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_subxact_rethrow(e: *mut PgErrorData) {
    unsafe {
        pg_global::result(|| {
            if must_rethrow(None) {
                sift_pg_base::host_result!(sift_r3_host_check_interrupts())?;
            }
            sift_r3_host_check_rethrow_edata(&mut *e)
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
            sift_r3_host_check_rethrow_edata(&mut *edata)?;
        }
        let ed = &*edata.cast::<sift_pg_sys::pg::ErrorData>();
        let text = |s: *const c_char| (!s.is_null()).then(|| CStr::from_ptr(s).to_string_lossy().into_owned());
        let damage = (text(ed.message.cast()).unwrap_or_default(), text(ed.detail.cast()));
        super::pg_syms::FreeErrorData(edata);
        Ok(Some(damage))
    }
}
pub unsafe extern "C" fn sift_check_step(ck: *mut CCheck, segment: u64, step: CCheckStepFn, arg: *mut c_void) -> bool {
    unsafe { pg_global::call_out(false, |out, eb| sift_rs_r3_check_step(ck, segment, step, arg, out, eb)) }
}
pub extern "C" fn sift_check_relation(ck: Option<&mut CCheck>, relid: u32, heapallindexed: bool) {
    unsafe {
        pg_global::result(|| op_rt::check_dispatch_rel(ck, relid, heapallindexed));
    }
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_check_run_subxact(step: CCheckStepFn, arg: *mut u8, err_cx: *mut HostMemCtx) -> Result<(*mut PgErrorData, i32), SiftError> => {
        let (mut edata, mut sqlerrcode) = (ptr::null_mut(), 0i32);
        pg::sift_crt_pg_run_step(step, arg.cast(), err_cx.cast(), &mut edata, &mut sqlerrcode)?;
        Ok((edata, sqlerrcode))
    };
}
super::host_fns! { safe
    pub(crate) fn sift_r3_host_check_rethrow_edata(edata: &mut PgErrorData) -> Result<(), SiftError> => pg::sift_crt_pg_rethrow(edata);
}
