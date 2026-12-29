pub mod op_dispatch;
pub mod sql;
use crate::c::sift_host_free;
use crate::f2::storage::col_delta::{McxtRestoreGuard, run_pg, run_pg_out};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_reset};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NO_CRED,
    SIFT_TIER_E_NO_CURL, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_E_URI,
    SiftTierErrC,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierOpen};
use crate::f2::storage::tier::misc::refs_cache_forget;
use crate::f2::storage::tier::remote_api::sift_tier_close;
use crate::host::{sift_cache_delete_context, sift_cache_tick, sift_cache_used_in_xact};
use core::cell::{Cell, RefCell};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use op_dispatch::dispatch_tier_op as tier_op;
use sift_abi::HostRel;
use sift_f2_tier::curl_state::{PolicySignature, TierPolicySession};
use sift_host::SiftError;
pub use sift_pg_f2_storage::storage::tier::policy::*;
use std::ffi::CString;
#[repr(C)]
struct Opened {
    policy_id: u32,
    loaded: bool,
    policy: CSiftTierPolicy,
    backend: *mut CTierBackend,
    cache: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
}
sift_pg_base::pg_backend_local! {
    static POLICY_SESSION: RefCell<TierPolicySession> = RefCell::new(TierPolicySession::new());
    static POLICY_CX: Cell<usize> = const { Cell::new(0) };
}
fn sig_from_pol(p: &CSiftTierPolicy) -> PolicySignature {
    unsafe {
        let uri = if p.uri.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p.uri).to_string_lossy().into_owned()
        };
        let endpoint = if p.endpoint.is_null() {
            None
        } else {
            Some(CStr::from_ptr(p.endpoint).to_string_lossy().into_owned())
        };
        PolicySignature {
            uri,
            endpoint,
            move_after_us: p.move_after_us,
            cache_mb: p.cache_mb,
            scope_id: p.scope_id,
            db_oid: p.db_oid,
        }
    }
}
fn opened_close(o: *mut Opened) {
    unsafe {
        if o.is_null() {
            return;
        }
        let or = &mut *o;
        if !or.cache.is_null() {
            let mut op = CTierPgOp {
                p0: or.cache,
                ..Default::default()
            };
            let _ = tier_op(30, &mut op);
            or.cache = ptr::null_mut();
        }
        if !or.backend.is_null() {
            sift_tier_close(or.backend);
            or.backend = ptr::null_mut();
        }
        if !or.cx.is_null() {
            sift_cache_delete_context(or.cx);
            or.cx = ptr::null_mut();
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_oldest_cb(_ctx: *mut c_void) -> u64 {
    POLICY_SESSION.with(|s| {
        s.borrow()
            .oldest_evictable(|u| sift_cache_used_in_xact(u))
            .map_or(u64::MAX, |(t, _)| t)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_evict_one_cb(_ctx: *mut c_void) -> bool {
    let victim = POLICY_SESSION.with(|s| s.borrow_mut().evict_one(|u| sift_cache_used_in_xact(u)));
    if let Some(h) = victim {
        let ptr = h as *mut Opened;
        opened_close(ptr);
        unsafe { sift_host_free(ptr) };
        true
    } else {
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_evict_all_cb(_ctx: *mut c_void) {
    let handles = POLICY_SESSION.with(|s| s.borrow_mut().evict_all());
    for h in handles {
        opened_close(h as *mut Opened);
    }
    refs_cache_forget(0, 0, 0, true);
    let cx = POLICY_CX.with(Cell::get);
    if cx != 0 {
        unsafe { pg_mcxt_reset(cx as *mut sift_abi::HostMemCtx) };
    }
}
pub unsafe extern "C" fn sift_rs_tier_policies_inval_cb(_hashvalue: u32) {
    POLICY_SESSION.with(|s| s.borrow_mut().note_invalidation());
}
pub(crate) fn pg_info(kind: c_int) -> CTierPgOp {
    let mut gi = CTierPgOp::default();
    unsafe { sift_tier_pg_info(kind, &mut gi) };
    gi
}
pub(crate) fn pg_info_rel(kind: c_int, rel: *mut sift_abi::HostRel) -> CTierPgOp {
    let mut gi = CTierPgOp {
        rel,
        ..Default::default()
    };
    unsafe { sift_tier_pg_info(kind, &mut gi) };
    gi
}
fn ensure_policy_cx() -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    let cur = POLICY_CX.with(Cell::get);
    if cur != 0 {
        return Ok(cur as *mut sift_abi::HostMemCtx);
    }
    let mut op = CTierPgOp::default();
    tier_op(5, &mut op)?;
    POLICY_CX.with(|c| c.set(op.p0 as usize));
    Ok(op.p0.cast())
}
pub(crate) fn revalidate_policies() -> Result<(), SiftError> {
    let (need, seen, pairs) = POLICY_SESSION.with(|s| {
        let b = s.borrow();
        if b.needs_revalidate() {
            (true, b.policies_changes, b.loaded_ids())
        } else {
            (false, b.policies_changes, Vec::new())
        }
    });
    if !need {
        return Ok(());
    }
    for (slot_id, policy_id) in pairs {
        let mut now = CSiftTierPolicy::default();
        let found = policy_row_by_id(policy_id, &mut now)?;
        let sig = if found {
            Some(sig_from_pol(&now))
        } else {
            None
        };
        POLICY_SESSION.with(|s| s.borrow_mut().apply_revalidation(slot_id, sig.as_ref()));
        if found {
            unsafe {
                if !now.uri.is_null() {
                    sift_host_free(now.uri);
                }
                if !now.endpoint.is_null() {
                    sift_host_free(now.endpoint);
                }
            }
        }
    }
    POLICY_SESSION.with(|s| s.borrow_mut().mark_revalidated(seen));
    Ok(())
}
fn dup_opt_cstr(
    cx: *mut sift_abi::HostMemCtx,
    src: *const c_char,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        if src.is_null() {
            return Ok(ptr::null_mut());
        }
        let bytes = CStr::from_ptr(src).to_bytes();
        let dst = pg_alloc_in(cx, bytes.len() + 1, true)?;
        sift_pg_base::guard::write_slice(dst, bytes.as_ref());
        Ok(dst.cast())
    }
}
fn opened_for(policy_id: u32) -> Result<*mut Opened, SiftError> {
    unsafe {
        sift_tier_phase_visit(9);
        revalidate_policies()?;
        let tick = sift_cache_tick();
        let (found, retired) = POLICY_SESSION.with(|s| {
            s.borrow_mut()
                .lookup_and_gc(policy_id, tick, |u| sift_cache_used_in_xact(u))
        });
        for h in retired {
            let ptr = h as *mut Opened;
            opened_close(ptr);
            sift_host_free(ptr);
        }
        if let Some(h) = found {
            return Ok(h as *mut Opened);
        }
        let root_cx = ensure_policy_cx()?;
        let o = pg_alloc_in(root_cx, size_of::<Opened>(), true)?.cast::<Opened>();
        let mut cop = CTierPgOp {
            p1: root_cx.cast(),
            ..Default::default()
        };
        tier_op(6, &mut cop)?;
        (*o).policy_id = policy_id;
        (*o).cx = cop.p0.cast();
        POLICY_SESSION.with(|s| {
            let _ = s.borrow_mut().insert(policy_id, o as usize, tick);
        });
        Ok(o)
    }
}
unsafe fn keep_policy(o: *mut Opened, p: &CSiftTierPolicy) -> Result<(), SiftError> {
    let or = unsafe { &mut *o };
    or.policy = CSiftTierPolicy {
        policy_id: p.policy_id,
        uri: dup_opt_cstr(or.cx, p.uri)?,
        endpoint: dup_opt_cstr(or.cx, p.endpoint)?,
        move_after_us: p.move_after_us,
        cache_mb: p.cache_mb,
        scope_id: p.scope_id,
        db_oid: p.db_oid,
        ..Default::default()
    };
    or.loaded = true;
    let sig = sig_from_pol(&or.policy);
    POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(o as usize, sig));
    Ok(())
}
pub(crate) unsafe fn tier_policy_by_id_impl(
    rel: *mut HostRel,
    policy_id: u32,
    out: *mut CSiftTierPolicy,
) -> Result<(), SiftError> {
    unsafe {
        let o = opened_for(policy_id)?;
        let or = &mut *o;
        if !or.loaded {
            let found = {
                let _mg = McxtRestoreGuard::switch_to(or.cx);
                policy_row_by_id(policy_id, &mut or.policy)?
            };
            if !found {
                return Err(SiftError::corrupt_data(format!(
                    "The tier directory names policy {policy_id}, which sift.tier_policies does not have."
                )));
            }
            or.loaded = true;
            let sig = sig_from_pol(&or.policy);
            POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(o as usize, sig));
        }
        let _ = rel;
        *out = or.policy;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_tier_policy_by_id(
    rel: *mut HostRel,
    policy_id: u32,
    out: *mut CSiftTierPolicy,
) {
    run_pg(rel, || unsafe {
        tier_policy_by_id_impl(rel, policy_id, out)
    });
}
pub(crate) unsafe fn tier_backend_try_impl(
    pr: &CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> Result<*mut CTierBackend, SiftError> {
    unsafe {
        let o = opened_for(pr.policy_id)?;
        let or = &mut *o;
        if !or.loaded {
            keep_policy(o, pr)?;
        }
        if or.backend.is_null() {
            let _mg = McxtRestoreGuard::switch_to(or.cx);
            let open = CTierOpen {
                uri: pr.uri,
                endpoint: pr.endpoint,
                curl_soname: ptr::null(),
                getenv_fn: None,
            };
            let mut be = ptr::null_mut();
            (crate::f2::storage::tier::io::sift_rs_tier_open(&open, err, &mut be))?;
            or.backend = be;
        }
        Ok(or.backend)
    }
}
pub(crate) fn tier_raise_err(st: c_int, err: &SiftTierErrC, what: &str) -> Result<(), SiftError> {
    let code = if st == SIFT_TIER_E_NO_CURL {
        POLICY_UNSUPPORTED
    } else if st == SIFT_TIER_E_NO_CRED {
        ERRCODE_INVALID_AUTH
    } else if st == SIFT_TIER_E_ARG || st == SIFT_TIER_E_URI || st == SIFT_TIER_E_TOO_LARGE {
        POLICY_INVALID_PARAMETER
    } else if st == SIFT_TIER_E_CORRUPT || st == SIFT_TIER_E_MISMATCH {
        ERRCODE_DATA_CORRUPTED
    } else if st == SIFT_TIER_E_NOT_FOUND {
        ERRCODE_UNDEFINED_OBJECT
    } else {
        ERRCODE_IO_ERROR
    };
    let emsg = unsafe { CStr::from_ptr(err.msg.as_ptr()) }.to_string_lossy();
    pg_ereport(PG_ERROR, code, &format!("sift: {what}: {emsg}"), None)
}
pub unsafe extern "C" fn sift_tier_raise(st: c_int, err: *const SiftTierErrC, what: *const c_char) {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let w = CStr::from_ptr(what).to_string_lossy();
            tier_raise_err(st, &*err, &w)
        });
    }
}
fn open_or_raise<T>(
    f: impl FnOnce(&mut SiftTierErrC) -> Result<*mut T, SiftError>,
    what: &str,
) -> Result<*mut T, SiftError> {
    let mut err = SiftTierErrC::default();
    let ptr_out = f(&mut err)?;
    if ptr_out.is_null() {
        tier_raise_err(err.code, &err, what)?;
    }
    Ok(ptr_out)
}
pub unsafe extern "C" fn sift_tier_backend(p: *const CSiftTierPolicy) -> *mut CTierBackend {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        open_or_raise(
            |err| unsafe { tier_backend_try_impl(&*p, err) },
            "cannot open the object store of the tier policy",
        )
    })
}
pub(crate) unsafe fn tier_cache_try_impl(
    p: *const CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let pr = &*p;
        let o = opened_for(pr.policy_id)?;
        let or = &mut *o;
        if !or.loaded {
            keep_policy(o, pr)?;
        }
        if or.cache.is_null() {
            let mut gi = CTierPgOp::default();
            sift_tier_pg_info(0, &mut gi);
            let cfg_dir = if gi.s0.is_null() {
                ""
            } else {
                CStr::from_ptr(gi.s0).to_str().unwrap_or("")
            };
            let data_dir = if gi.s1.is_null() {
                ""
            } else {
                CStr::from_ptr(gi.s1).to_str().unwrap_or("")
            };
            let db_id = gi.u0 as u32;
            let persistent = !cfg_dir.is_empty();
            let dir = if persistent {
                format!("{cfg_dir}/db{db_id}-p{}", pr.policy_id)
            } else {
                let root = format!("{data_dir}/base/pgsql_tmp");
                let d = format!("{root}/pgsql_tmp_sift_tier.{db_id}-{}", pr.policy_id);
                let root_c = CString::new(root).unwrap_or_default();
                let dir_c = CString::new(d.as_str()).unwrap_or_default();
                let mut mop = CTierPgOp {
                    s0: root_c.as_ptr(),
                    ..Default::default()
                };
                tier_op(7, &mut mop)?;
                mop.s0 = dir_c.as_ptr();
                tier_op(7, &mut mop)?;
                d
            };
            let dir_c = CString::new(dir).unwrap_or_default();
            let _mg = McxtRestoreGuard::switch_to(or.cx);
            let mut oop = CTierPgOp {
                s0: dir_c.as_ptr(),
                u0: u64::from(pr.cache_mb) << 20,
                b0: persistent,
                p1: err.cast(),
                ..Default::default()
            };
            tier_op(29, &mut oop)?;
            or.cache = oop.p0;
        }
        Ok(or.cache)
    }
}
pub unsafe extern "C" fn sift_tier_cache(p: *const CSiftTierPolicy) -> *mut c_void {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        open_or_raise(
            |err| unsafe { tier_cache_try_impl(p, err) },
            "cannot open the local cache of the tier policy",
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_test_revalidate_cycle(setup: bool) -> bool {
    run_pg_out(ptr::null_mut(), false, || {
        let dummy = 1usize;
        if setup {
            POLICY_SESSION.with(|s| {
                let mut b = s.borrow_mut();
                let _ = b.insert(1, dummy, 0);
                b.mark_loaded(
                    dummy,
                    PolicySignature {
                        uri: "s3://bucket".to_owned(),
                        endpoint: None,
                        move_after_us: 0,
                        cache_mb: 0,
                        scope_id: 0,
                        db_oid: 0,
                    },
                );
                b.note_invalidation();
            });
        }
        revalidate_policies()?;
        let (found, retired) = POLICY_SESSION.with(|s| {
            s.borrow_mut()
                .lookup_and_gc(1, 2, |u| sift_cache_used_in_xact(u))
        });
        Ok(found.is_none() && retired == vec![dummy])
    })
}
