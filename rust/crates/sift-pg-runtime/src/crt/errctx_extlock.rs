use super::{CLockRelId, INVALID_OID, copy_cstr, sift_r3_host_check_interrupts};
pub(crate) use crate::crt::host::memory_transactions::{
    sift_r3_host_catalog_prime, sift_r3_host_check_dispatch_rel, sift_r3_host_check_is_problem,
    sift_r3_host_check_put_problem_and_free, sift_r3_host_check_rethrow_edata,
    sift_r3_host_check_run_direct, sift_r3_host_check_run_subxact, sift_r3_host_dir_test_unlocked,
    sift_r3_host_errctx_can_lookup, sift_r3_host_errctx_lookup_name, sift_r3_host_errctx_report,
    sift_r3_host_errctx_stack_get, sift_r3_host_errctx_stack_set, sift_r3_host_ext_held,
    sift_r3_host_extend_by_batch, sift_r3_host_extend_zeroed_to_bas, sift_r3_host_lock_rel_ext,
    sift_r3_host_maint_ring, sift_r3_host_pstrdup_in_cur, sift_r3_host_test_disk_full,
    sift_r3_host_unlock_rel_ext,
};
pub(crate) use crate::crt::host::runtime::sift_r3_host_rel_lock_id;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
/* ---- errctx.c ---- */
pub use sift_pg_base::abi::engine::{CErrCtx, CErrorContextCallback, SIFT_ERRCTX_NAME_LEN};
static WHAT_INDEX: &[u8] = b"index\0";
static WHAT_TABLE: &[u8] = b"table\0";
fn describe_into(relid: u32, buf: &mut [c_char]) -> *const c_char {
    let mut kind: c_char = 0;
    let ok = unsafe {
        sift_r3_host_errctx_can_lookup()
            && sift_r3_host_errctx_lookup_name(relid, &mut kind, buf.as_mut_ptr(), buf.len())
    };
    if !ok {
        let fallback = format!("OID {relid}");
        copy_cstr(buf, &fallback);
    }
    if kind == b'i' as c_char || kind == 0 {
        WHAT_INDEX.as_ptr().cast::<c_char>()
    } else {
        WHAT_TABLE.as_ptr().cast::<c_char>()
    }
}
#[inline(never)]
unsafe fn run_errctx_cb(arg: *mut CErrCtx, _diag_marker: u8) {
    unsafe {
        let _ = core::hint::black_box(_diag_marker);
        let ctx = &*arg.cast::<CErrCtx>();
        let mut tmp: [c_char; SIFT_ERRCTX_NAME_LEN] = [0; SIFT_ERRCTX_NAME_LEN];
        let (what, name_ptr) = if ctx.name[0] != 0 {
            (ctx.what, ctx.name.as_ptr())
        } else {
            let w = describe_into(ctx.relid, &mut tmp);
            (w, tmp.as_ptr())
        };
        sift_r3_host_errctx_report(what, name_ptr, ctx.segmented, ctx.segment);
    }
}
#[inline(never)]
unsafe extern "C" fn errctx_callback(arg: *mut c_void) {
    unsafe { run_errctx_cb(arg.cast(), 0) };
}
#[inline(never)]
unsafe extern "C" fn errctx_diagnostic_callback(arg: *mut c_void) {
    unsafe { run_errctx_cb(arg.cast(), 1) };
}
#[inline]
fn is_our_cb(cb: &CErrorContextCallback) -> (bool, bool) {
    let Some(func) = cb.callback else {
        return (false, false);
    };
    let normal = core::ptr::fn_addr_eq(func, errctx_callback as unsafe extern "C" fn(*mut c_void));
    let diag = core::ptr::fn_addr_eq(
        func,
        errctx_diagnostic_callback as unsafe extern "C" fn(*mut c_void),
    );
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
        let prev = sift_r3_host_errctx_stack_get();
        let c = &mut *ctx;
        c.cb = CErrorContextCallback {
            previous: prev,
            callback: Some(errctx_callback),
            arg: ctx.cast(),
        };
        c.relid = relid;
        c.segmented = false;
        c.owner = core::ptr::null();
        c.name[0] = 0;
        sift_r3_host_errctx_stack_set(&raw mut c.cb);
    }
}
pub unsafe extern "C" fn sift_errctx_push_diagnostic(ctx: *mut CErrCtx, relid: u32) {
    unsafe {
        sift_errctx_push(ctx, relid);
        (&mut *ctx).cb.callback = Some(errctx_diagnostic_callback);
    }
}
pub unsafe fn sift_errctx_scope(relid: *mut u32, diagnostic: *mut bool) -> bool {
    unsafe {
        let (mut found, mut diag) = (false, false);
        let mut cb_ptr = sift_r3_host_errctx_stack_get();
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
        let mut cb_ptr = sift_r3_host_errctx_stack_get();
        while !cb_ptr.is_null() {
            let cb = &*cb_ptr;
            let (ours, _) = is_our_cb(cb);
            if ours {
                let ctx = &mut *cb.arg.cast::<CErrCtx>();
                if ctx.name[0] == 0 {
                    ctx.what = describe_into(ctx.relid, &mut ctx.name);
                    ctx.owner = owner;
                }
            }
            cb_ptr = cb.previous;
        }
    }
}
pub unsafe extern "C" fn sift_errctx_frozen_name(relid: u32) -> *const c_char {
    unsafe {
        let mut cb_ptr = sift_r3_host_errctx_stack_get();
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
        let mut cb_ptr = sift_r3_host_errctx_stack_get();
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
        sift_r3_host_errctx_stack_set((&*ctx).cb.previous);
    }
}
/* ---- extlock.c ---- */
sift_pg_base::pg_backend_local! {
    static LAST_EXTENSION: Cell<CLockRelId> = const {
        Cell::new(CLockRelId { rel_id: 0, db_id: 0 })
    };
}
static EXTEND_OWNER_MARKER: u8 = 0;
pub(crate) unsafe fn sift_rs_r3_extension_prepare(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        sift_errctx_freeze(rel.cast());
        sift_r3_host_catalog_prime()
    }
}
pub unsafe fn sift_rs_r3_extension_lock(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res: Result<(), SiftError> = (|| unsafe {
        sift_rs_r3_extension_prepare(rel)?;
        sift_r3_host_lock_rel_ext(rel)?;
        let lr = sift_r3_host_rel_lock_id(rel);
        LAST_EXTENSION.with(|c| c.set(lr));
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub(crate) unsafe fn sift_extension_held(rel: *mut HostRel) -> bool {
    unsafe { sift_r3_host_ext_held(sift_r3_host_rel_lock_id(rel)) }
}
pub extern "C" fn sift_extension_any_held() -> bool {
    let last = LAST_EXTENSION.with(Cell::get);
    last.rel_id != INVALID_OID && sift_r3_host_ext_held(last)
}
pub unsafe extern "C" fn sift_extension_unlock(rel: *mut HostRel) {
    unsafe {
        sift_r3_host_unlock_rel_ext(rel);
        sift_errctx_thaw(rel.cast());
        sift_r3_host_dir_test_unlocked();
    }
}
pub unsafe extern "C" fn sift_extension_release(rel: *mut HostRel) {
    unsafe {
        if sift_extension_held(rel) {
            sift_extension_unlock(rel);
        } else {
            sift_errctx_thaw(rel.cast());
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_extend_zeroed_to_bas(
    rel: *mut HostRel,
    nblocks: u32,
    bas: *mut u8,
) -> Result<i32, SiftError> {
    unsafe {
        sift_r3_host_test_disk_full(nblocks)?;
        let owner = (&raw const EXTEND_OWNER_MARKER).cast();
        sift_errctx_freeze(owner);
        let res = sift_r3_host_extend_zeroed_to_bas(rel, nblocks, bas);
        sift_errctx_thaw(owner);
        res
    }
}
pub(crate) unsafe fn sift_rs_r3_extend_zeroed_to(
    rel: *mut HostRel,
    nblocks: u32,
) -> Result<i32, SiftError> {
    unsafe {
        let bas = sift_r3_host_maint_ring();
        sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, bas)
    }
}
pub(crate) unsafe fn sift_rs_r3_extend_zeroed_locked_to(
    rel: *mut HostRel,
    mut eof: u32,
    nblocks: u32,
) -> Result<u32, SiftError> {
    unsafe {
        sift_r3_host_test_disk_full(nblocks)?;
        loop {
            let Some(rem) = nblocks.checked_sub(eof).filter(|&r| r > 0) else {
                break;
            };
            eof += sift_r3_host_extend_by_batch(rel, rem.min(64))?;
        }
        Ok(eof)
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
            sift_r3_host_check_run_direct(step, arg.cast())?;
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
            sift_r3_host_check_rethrow_edata(edata)?;
            return Ok(false);
        }
        sift_r3_host_check_put_problem_and_free(ck, segment, edata)?;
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
pub(crate) use self::sift_r3_host_check_dispatch_rel as sift_rs_r3_check_relation;
pub(crate) fn sift_rs_r3_check_validate_max(max_problems: i32) -> Result<(), SiftError> {
    if max_problems < 1 {
        return Err(SiftError::invalid_param("max_problems must be at least 1"));
    }
    Ok(())
}
