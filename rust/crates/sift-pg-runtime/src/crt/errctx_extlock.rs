use super::{copy_cstr, sift_r3_host_check_interrupts};
pub(crate) use crate::crt::host::memory_transactions::{
    sift_r3_host_catalog_prime, sift_r3_host_check_is_problem, sift_r3_host_check_rethrow_edata,
    sift_r3_host_check_run_subxact, sift_r3_host_dir_test_unlocked, sift_r3_host_errctx_can_lookup,
    sift_r3_host_errctx_lookup_name, sift_r3_host_maint_ring, sift_r3_host_pstrdup_in_cur, sift_r3_host_test_disk_full,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::{HeavyLock, LockMode, RelFields, guard};
use sift_pg_sys::pg::{
    BufferAccessStrategy, BufferManagerRelation, EB_SKIP_EXTENSION_LOCK, ExtendBufferedRelBy, ExtendBufferedRelTo,
    ForkNumber, ReadBufferMode, ReleaseBuffer,
};
/* ---- errctx.c ---- */
pub use sift_pg_base::abi::engine::{CErrCtx, CErrorContextCallback, SIFT_ERRCTX_NAME_LEN};
fn describe_into(relid: u32, buf: &mut [c_char]) -> &'static CStr {
    let mut kind: c_char = 0;
    let ok = unsafe { sift_r3_host_errctx_can_lookup() && sift_r3_host_errctx_lookup_name(relid, &mut kind, buf) };
    if !ok {
        let fallback = format!("OID {relid}");
        copy_cstr(buf, &fallback);
    }
    if kind == b'i' as c_char || kind == 0 { c"index" } else { c"table" }
}
#[inline(never)]
unsafe extern "C" fn errctx_callback<const DIAGNOSTIC: bool>(arg: *mut c_void) {
    unsafe {
        let _ = core::hint::black_box(DIAGNOSTIC);
        let ctx = &*arg.cast::<CErrCtx>();
        let mut tmp: [c_char; SIFT_ERRCTX_NAME_LEN] = [0; SIFT_ERRCTX_NAME_LEN];
        let (what, name_ptr) = if ctx.name[0] != 0 {
            (ctx.what, ctx.name.as_ptr())
        } else {
            let w = describe_into(ctx.relid, &mut tmp);
            (w.as_ptr(), tmp.as_ptr())
        };
        crate::crt::host::pg::sift_crt_pg_error_context(what, name_ptr, ctx.segmented, ctx.segment);
    }
}
#[inline]
fn is_our_cb(cb: &CErrorContextCallback) -> (bool, bool) {
    let Some(func) = cb.callback else {
        return (false, false);
    };
    let normal = core::ptr::fn_addr_eq(func, errctx_callback::<false> as unsafe extern "C" fn(*mut c_void));
    let diag = core::ptr::fn_addr_eq(func, errctx_callback::<true> as unsafe extern "C" fn(*mut c_void));
    (normal || diag, diag)
}
pub(crate) unsafe fn sift_rs_r3_errctx_name(relid: u32) -> Result<*mut c_char, SiftError> {
    unsafe {
        let mut tmp: [c_char; SIFT_ERRCTX_NAME_LEN] = [0; SIFT_ERRCTX_NAME_LEN];
        let _ = describe_into(relid, &mut tmp);
        let mut eb = SiftErrBuf::default();
        let p = sift_r3_host_pstrdup_in_cur(tmp.as_ptr(), &mut eb);
        if p.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
            return Err(sift_pg_base::guard::err_from_buf(eff, &eb));
        }
        Ok(p)
    }
}
pub unsafe extern "C" fn sift_errctx_push(ctx: *mut CErrCtx, relid: u32) {
    unsafe {
        let prev = crate::crt::host::pg_syms::error_context_stack.cast::<CErrorContextCallback>();
        let c = &mut *ctx;
        c.cb = CErrorContextCallback { previous: prev, callback: Some(errctx_callback::<false>), arg: ctx.cast() };
        c.relid = relid;
        c.segmented = false;
        c.owner = core::ptr::null();
        c.name[0] = 0;
        crate::crt::host::pg_syms::error_context_stack = (&raw mut c.cb).cast();
    }
}
pub unsafe extern "C" fn sift_errctx_push_diagnostic(ctx: *mut CErrCtx, relid: u32) {
    unsafe {
        sift_errctx_push(ctx, relid);
        (&mut *ctx).cb.callback = Some(errctx_callback::<true>);
    }
}
pub unsafe fn sift_errctx_scope(relid: *mut u32, diagnostic: *mut bool) -> bool {
    unsafe {
        let (mut found, mut diag) = (false, false);
        let mut cb_ptr = crate::crt::host::pg_syms::error_context_stack.cast::<CErrorContextCallback>();
        while !cb_ptr.is_null() {
            let cb = &*cb_ptr;
            let (ours, is_diag) = is_our_cb(cb);
            if ours {
                let ctx = &*cb.arg.cast::<CErrCtx>();
                if !found {
                    *relid = ctx.relid;
                }
                found = true;
                diag |= is_diag;
            }
            cb_ptr = cb.previous;
        }
        *diagnostic = diag;
        found
    }
}
pub unsafe extern "C" fn sift_errctx_freeze(owner: *const c_void) {
    unsafe {
        let mut cb_ptr = crate::crt::host::pg_syms::error_context_stack.cast::<CErrorContextCallback>();
        while !cb_ptr.is_null() {
            let cb = &*cb_ptr;
            let (ours, _) = is_our_cb(cb);
            if ours {
                let ctx = &mut *cb.arg.cast::<CErrCtx>();
                if ctx.name[0] == 0 {
                    ctx.what = describe_into(ctx.relid, &mut ctx.name).as_ptr();
                    ctx.owner = owner;
                }
            }
            cb_ptr = cb.previous;
        }
    }
}
pub unsafe extern "C" fn sift_errctx_frozen_name(relid: u32) -> *const c_char {
    unsafe {
        let mut cb_ptr = crate::crt::host::pg_syms::error_context_stack.cast::<CErrorContextCallback>();
        while !cb_ptr.is_null() {
            let cb = &*cb_ptr;
            let (ours, _) = is_our_cb(cb);
            if ours {
                let ctx = &*cb.arg.cast::<CErrCtx>();
                if ctx.name[0] != 0 && ctx.relid == relid {
                    return ctx.name.as_ptr();
                }
            }
            cb_ptr = cb.previous;
        }
        core::ptr::null()
    }
}
pub unsafe extern "C" fn sift_errctx_thaw(owner: *const c_void) {
    unsafe {
        let mut cb_ptr = crate::crt::host::pg_syms::error_context_stack.cast::<CErrorContextCallback>();
        while !cb_ptr.is_null() {
            let cb = &*cb_ptr;
            let (ours, _) = is_our_cb(cb);
            if ours {
                let ctx = &mut *cb.arg.cast::<CErrCtx>();
                if ctx.owner == owner {
                    ctx.name[0] = 0;
                    ctx.owner = core::ptr::null();
                }
            }
            cb_ptr = cb.previous;
        }
    }
}
pub unsafe extern "C" fn sift_errctx_pop(ctx: *mut CErrCtx) {
    unsafe {
        crate::crt::host::pg_syms::error_context_stack = (&*ctx).cb.previous.cast();
    }
}
/* ---- extlock.c ---- */
sift_pg_base::pg_backend_local! {
    static LAST_EXTENSION: Cell<Option<HeavyLock>> = const { Cell::new(None) };
}
static EXTEND_OWNER_MARKER: u8 = 0;
const EXTEND_BATCH: usize = 64;
const fn grown(rel: &HostRel) -> BufferManagerRelation {
    BufferManagerRelation { rel: rel.as_ptr().cast(), smgr: ptr::null_mut(), relpersistence: 0 }
}
fn extension_of(rel: &HostRel) -> HeavyLock {
    HeavyLock::extension(rel.lock_id())
}
pub(crate) fn sift_rs_r3_extension_prepare(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        sift_errctx_freeze(rel.as_ptr().cast_const().cast());
        sift_r3_host_catalog_prime()
    }
}
pub unsafe fn sift_rs_r3_extension_lock(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res: Result<(), SiftError> = (|| {
        // SAFETY: the caller passes an open relation.
        let rel = unsafe { &*rel };
        sift_rs_r3_extension_prepare(rel)?;
        let lock = extension_of(rel);
        lock.acquire(LockMode::EXCLUSIVE)?;
        LAST_EXTENSION.with(|last| last.set(Some(lock)));
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub(crate) fn sift_extension_held(rel: &HostRel) -> bool {
    extension_of(rel).held(LockMode::EXCLUSIVE)
}
pub extern "C" fn sift_extension_any_held() -> bool {
    LAST_EXTENSION.with(Cell::get).is_some_and(|last| last.held(LockMode::EXCLUSIVE))
}
pub unsafe extern "C" fn sift_extension_unlock(rel: *mut HostRel) {
    unsafe {
        extension_of(&*rel).release(LockMode::EXCLUSIVE);
        sift_errctx_thaw(rel.cast());
        sift_r3_host_dir_test_unlocked();
    }
}
pub unsafe extern "C" fn sift_extension_release(rel: *mut HostRel) {
    unsafe {
        if sift_extension_held(&*rel) {
            sift_extension_unlock(rel);
        } else {
            sift_errctx_thaw(rel.cast());
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_extend_zeroed_to_bas(
    rel: &HostRel,
    nblocks: u32,
    bas: BufferAccessStrategy,
) -> Result<i32, SiftError> {
    unsafe {
        sift_r3_host_test_disk_full(nblocks)?;
        let owner = (&raw const EXTEND_OWNER_MARKER).cast();
        sift_errctx_freeze(owner);
        let (fork, mode) = (ForkNumber::MAIN_FORKNUM, ReadBufferMode::RBM_ZERO_AND_LOCK);
        let buffer = guard(|| ExtendBufferedRelTo(grown(rel), fork, bas, 0, nblocks, mode));
        sift_errctx_thaw(owner);
        Ok(buffer?)
    }
}
pub(crate) fn sift_rs_r3_extend_zeroed_to(rel: &HostRel, nblocks: u32) -> Result<i32, SiftError> {
    unsafe { sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, sift_r3_host_maint_ring()) }
}
pub(crate) fn sift_rs_r3_extend_zeroed_locked_to(rel: &HostRel, mut eof: u32, nblocks: u32) -> Result<u32, SiftError> {
    unsafe {
        sift_r3_host_test_disk_full(nblocks)?;
        let (fork, ring) = (ForkNumber::MAIN_FORKNUM, sift_r3_host_maint_ring());
        let flags = EB_SKIP_EXTENSION_LOCK as u32;
        Ok(guard(|| {
            let mut buffers = [0; EXTEND_BATCH];
            while let Some(rest) = nblocks.checked_sub(eof).filter(|&rest| rest > 0) {
                let mut got = 0;
                let want = rest.min(EXTEND_BATCH as u32);
                ExtendBufferedRelBy(grown(rel), fork, ring, flags, want, buffers.as_mut_ptr(), &mut got);
                for &buffer in &buffers[..got as usize] {
                    ReleaseBuffer(buffer);
                }
                eof += got;
            }
            eof
        })?)
    }
}
/* ---- check.c & subxact.c ---- */
pub use sift_pg_base::abi::engine::CCheck;
pub type CCheckStepFn = unsafe extern "C" fn(*mut c_void);
pub unsafe fn sift_rs_r3_check_step(
    ck: *mut CCheck,
    segment: u64,
    step: CCheckStepFn,
    arg: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<bool, SiftError> = (|| unsafe {
        sift_pg_base::host_result!(sift_r3_host_check_interrupts())?;
        if ck.is_null() {
            crate::crt::host::pg_direct::sift_crt_pg_check_direct(step, arg.cast())?;
            return Ok(true);
        }
        let c = &mut *ck;
        if c.nproblems >= c.max_problems {
            return Ok(false);
        }
        let (edata, sqlerrcode) = sift_r3_host_check_run_subxact(step, arg.cast(), c.cx.cast())?;
        if edata.is_null() {
            return Ok(true);
        }
        if !sift_r3_host_check_is_problem(sqlerrcode) {
            sift_r3_host_check_rethrow_edata(&mut *edata)?;
            return Ok(false);
        }
        report_caught(c, segment, edata)?;
        c.nproblems += 1;
        Ok(false)
    })();
    match res {
        Ok(ok) => {
            unsafe { *out_ok = ok };
            SiftStatus::Ok
        }
        Err(e) => unsafe { write_error(err, &e) },
    }
}
/// Reports a caught error as a problem of `segment`, and frees it.
unsafe fn report_caught(ck: &CCheck, segment: u64, edata: *mut sift_abi::PgErrorData) -> Result<(), SiftError> {
    // SAFETY: the error data was copied for the caller, which gives it away.
    unsafe {
        let head = &*edata.cast::<crate::crt::host::pg_syms::CErrorDataHead>();
        let message = crate::csys::sql_api::opt_cstr(head.message).unwrap_or_default();
        crate::crt::host::leaf::op_rt::check_put_prob(
            ck,
            segment,
            message,
            crate::csys::sql_api::opt_cstr(head.detail),
        )?;
        crate::crt::host::pg_syms::FreeErrorData(edata.cast());
    }
    Ok(())
}
pub(crate) fn sift_rs_r3_check_validate_max(max_problems: i32) -> Result<(), SiftError> {
    if max_problems < 1 {
        return Err(SiftError::invalid("max_problems must be at least 1"));
    }
    Ok(())
}
