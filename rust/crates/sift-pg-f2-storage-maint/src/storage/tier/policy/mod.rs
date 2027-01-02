pub mod op_dispatch;
pub mod sql;
use crate::c::sift_host_free;
use crate::f2::storage::col_delta::{run_pg, run_pg_out};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_reset};
use crate::f2::storage::tier::cache::{TierCache, open_cache, settle};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NO_CRED, SIFT_TIER_E_NO_CURL,
    SIFT_TIER_E_NOT_FOUND, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_E_URI, SiftTierErrC,
};
use crate::f2::storage::tier::io::Backend;
use crate::f2::storage::tier::io::{CTierBackend, CTierOpen};
use crate::f2::storage::tier::misc::refs_cache_forget;
use core::cell::{Cell, RefCell};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
pub(crate) use op_dispatch::dispatch_tier_op as tier_op;
use sift_abi::HostRel;
use sift_abi::handles::SiftRsOwned;
use sift_f2_tier::curl_state::{PolicySignature, TierPolicySession};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::sift_rs_owned_drop;
use sift_pg_base::pg::mcxt::pg_own_box;
pub use sift_pg_f2_storage::storage::tier::policy::*;
use std::ffi::CString;
const SIFT_TIER_CACHE_CHUNK: u32 = 65536;
#[derive(Default)]
struct Opened {
    loaded: bool,
    policy: CSiftTierPolicy,
    backend: Option<Backend>,
    cache: *mut TierCache,
    cache_slot: *mut SiftRsOwned,
    cx: *mut sift_abi::HostMemCtx,
}
sift_pg_base::pg_backend_local! {
    static POLICY_SESSION: RefCell<TierPolicySession> = RefCell::new(TierPolicySession::new());
    static POLICY_CX: Cell<usize> = const { Cell::new(0) };
}
fn sig_from_pol(p: &CSiftTierPolicy) -> PolicySignature {
    unsafe {
        let uri = if p.uri.is_null() { String::new() } else { CStr::from_ptr(p.uri).to_string_lossy().into_owned() };
        let endpoint =
            if p.endpoint.is_null() { None } else { Some(CStr::from_ptr(p.endpoint).to_string_lossy().into_owned()) };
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
fn opened_close(or: &mut Opened) {
    unsafe {
        if !or.cache.is_null() {
            sift_rs_owned_drop(or.cache_slot);
            (or.cache, or.cache_slot) = (ptr::null_mut(), ptr::null_mut());
        }
        or.backend = None;
        if !or.cx.is_null() {
            (crate::host::bindings().crt.sift_cache_delete_context)(or.cx);
            or.cx = ptr::null_mut();
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tier_policies_oldest_cb(_ctx: usize) -> u64 {
    POLICY_SESSION.with(|s| {
        s.borrow()
            .oldest_evictable(|u| (crate::host::bindings().crt.sift_cache_used_in_xact)(u))
            .map_or(u64::MAX, |(t, _)| t)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tier_policies_evict_one_cb(_ctx: usize) -> bool {
    let victim =
        POLICY_SESSION.with(|s| s.borrow_mut().evict_one(|u| (crate::host::bindings().crt.sift_cache_used_in_xact)(u)));
    if let Some(h) = victim {
        let ptr = h as *mut Opened;
        unsafe {
            opened_close(&mut *ptr);
            sift_host_free(ptr)
        };
        true
    } else {
        false
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tier_policies_evict_all_cb(_ctx: usize) {
    let handles = POLICY_SESSION.with(|s| s.borrow_mut().evict_all());
    let cx = POLICY_CX.with(Cell::get);
    unsafe {
        for h in handles {
            opened_close(&mut *(h as *mut Opened));
        }
        refs_cache_forget(0, 0, 0, true);
        if cx != 0 {
            pg_mcxt_reset(cx as *mut sift_abi::HostMemCtx);
        }
    }
}
pub extern "C" fn sift_rs_tier_policies_inval_cb(_hashvalue: u32) {
    POLICY_SESSION.with(|s| s.borrow_mut().note_invalidation());
}
pub(crate) fn pg_info_op(kind: c_int, op: &mut CTierPgOp) {
    unsafe { sift_tier_pg_info(kind, op) };
}
pub(crate) fn pg_info(kind: c_int) -> CTierPgOp {
    let mut gi = CTierPgOp::default();
    pg_info_op(kind, &mut gi);
    gi
}
pub(crate) fn pg_info_rel(kind: c_int, rel: &sift_abi::HostRel) -> CTierPgOp {
    let mut gi = CTierPgOp { rel: rel.as_ptr(), ..Default::default() };
    pg_info_op(kind, &mut gi);
    gi
}
pub(crate) fn tier_err_msg(err: &SiftTierErrC) -> std::borrow::Cow<'_, str> {
    sift_pg_base::cstr::from_chars(&err.msg).to_string_lossy()
}
fn ensure_policy_cx() -> Result<&'static sift_abi::HostMemCtx, SiftError> {
    let cur = POLICY_CX.with(Cell::get);
    let ptr = if cur != 0 {
        cur as *mut sift_abi::HostMemCtx
    } else {
        let mut op = CTierPgOp::default();
        tier_op(5, &mut op)?;
        POLICY_CX.with(|c| c.set(op.p0 as usize));
        op.p0.cast()
    };
    Ok(unsafe { &*ptr })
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
        let sig = if found { Some(sig_from_pol(&now)) } else { None };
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
fn copy_policy_text<'a>(cx: &'a sift_abi::HostMemCtx, text: &CStr) -> Result<&'a CStr, SiftError> {
    let bytes = text.to_bytes_with_nul();
    let dst = pg_alloc_in(cx.as_ptr(), bytes.len(), false)?;
    unsafe {
        sift_pg_base::guard::write_slice(dst, bytes);
        Ok(CStr::from_ptr(dst.cast()))
    }
}
fn with_opened<T>(policy_id: u32, use_entry: impl FnOnce(&mut Opened) -> Result<T, SiftError>) -> Result<T, SiftError> {
    unsafe {
        sift_tier_phase_visit(9);
        revalidate_policies()?;
        let tick = (crate::host::bindings().crt.sift_cache_tick)();
        let (found, retired) = POLICY_SESSION.with(|s| {
            s.borrow_mut().lookup_and_gc(policy_id, tick, |u| (crate::host::bindings().crt.sift_cache_used_in_xact)(u))
        });
        for h in retired {
            let ptr = h as *mut Opened;
            opened_close(&mut *ptr);
            sift_host_free(ptr);
        }
        if let Some(h) = found {
            return use_entry(&mut *(h as *mut Opened));
        }
        let root_cx = ensure_policy_cx()?;
        let o = pg_alloc_in(root_cx.as_ptr(), size_of::<Opened>(), false)?.cast::<Opened>();
        let mut cop = CTierPgOp { p1: root_cx.as_ptr().cast(), ..Default::default() };
        tier_op(6, &mut cop)?;
        o.write(Opened { cx: cop.p0.cast(), ..Default::default() });
        POLICY_SESSION.with(|s| {
            let _ = s.borrow_mut().insert(policy_id, o as usize, tick);
        });
        use_entry(&mut *o)
    }
}
fn keep_policy(or: &mut Opened, p: &CSiftTierPolicy) -> Result<(), SiftError> {
    unsafe {
        let cx = &*or.cx;
        let copy = |s: *const c_char| -> Result<*mut c_char, SiftError> {
            if s.is_null() {
                Ok(ptr::null_mut())
            } else {
                copy_policy_text(cx, CStr::from_ptr(s)).map(|c| c.as_ptr().cast_mut())
            }
        };
        or.policy = CSiftTierPolicy { uri: copy(p.uri)?, endpoint: copy(p.endpoint)?, ..*p };
    }
    or.loaded = true;
    let sig = sig_from_pol(&or.policy);
    POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(ptr::from_mut(or) as usize, sig));
    Ok(())
}
pub(crate) fn tier_policy_by_id_impl(policy_id: u32, out: &mut CSiftTierPolicy) -> Result<(), SiftError> {
    unsafe {
        with_opened(policy_id, |or| {
            if !or.loaded {
                let found = {
                    let _mg = sift_pg_base::pg::PgMcxtGuard::switch(or.cx);
                    policy_row_by_id(policy_id, &mut or.policy)?
                };
                if !found {
                    return Err(SiftError::corrupt_data(format!(
                        "The tier directory names policy {policy_id}, which sift.tier_policies does not have."
                    )));
                }
                or.loaded = true;
                let sig = sig_from_pol(&or.policy);
                POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(ptr::from_mut(or) as usize, sig));
            }
            *out = or.policy;
            Ok(())
        })
    }
}
pub extern "C" fn sift_tier_policy_by_id(rel: Option<&HostRel>, policy_id: u32, out: Option<&mut CSiftTierPolicy>) {
    let Some(out) = out else { return };
    run_pg(rel, || tier_policy_by_id_impl(policy_id, out));
}
pub(crate) fn tier_backend_try_impl<'a>(
    pr: &'a CSiftTierPolicy,
    err: &mut SiftTierErrC,
) -> Result<Option<PgRef<'a, CTierBackend>>, SiftError> {
    unsafe {
        with_opened(pr.policy_id, |or| {
            if !or.loaded {
                keep_policy(or, pr)?;
            }
            if or.backend.is_none() {
                let _mg = sift_pg_base::pg::PgMcxtGuard::switch(or.cx);
                let open = CTierOpen { uri: pr.uri, endpoint: pr.endpoint, curl_soname: ptr::null(), getenv_fn: None };
                or.backend = crate::f2::storage::tier::io::sift_rs_tier_open(&open, err)?;
            }
            Ok(or.backend.as_mut().map(|b| PgRef::from_non_null(ptr::NonNull::from(b.base()))))
        })
    }
}
pub(crate) fn tier_error(st: c_int, err: &SiftTierErrC, what: &str) -> SiftError {
    let code = match st {
        SIFT_TIER_E_NO_CURL => POLICY_UNSUPPORTED,
        SIFT_TIER_E_NO_CRED => ERRCODE_INVALID_AUTH,
        SIFT_TIER_E_ARG | SIFT_TIER_E_URI | SIFT_TIER_E_TOO_LARGE => POLICY_INVALID_PARAMETER,
        SIFT_TIER_E_CORRUPT | SIFT_TIER_E_MISMATCH => ERRCODE_DATA_CORRUPTED,
        SIFT_TIER_E_NOT_FOUND => ERRCODE_UNDEFINED_OBJECT,
        _ => ERRCODE_IO_ERROR,
    };
    SiftError::host_sqlstate(code as u32, format!("sift: {what}: {}", tier_err_msg(err)))
}
pub extern "C" fn sift_tier_raise(st: c_int, err: Option<&SiftTierErrC>, what: Option<PgRef<'_, c_char>>) {
    use sift_pg_base::pg::borrow::PgRefOpt;
    let Some(err) = err else { return };
    unsafe {
        run_pg(None, || {
            let w = sift_pg_base::cstr::cstr_lossy(what.as_ptr());
            Err(tier_error(st, err, &w))
        });
    }
}
fn open_or_raise<'a, T>(
    f: impl FnOnce(&mut SiftTierErrC) -> Result<Option<PgRef<'a, T>>, SiftError>,
    what: &str,
) -> Result<PgRef<'a, T>, SiftError> {
    let mut err = SiftTierErrC::default();
    f(&mut err)?.ok_or_else(|| tier_error(err.code, &err, what))
}
pub extern "C" fn sift_tier_backend(p: Option<&CSiftTierPolicy>) -> *mut CTierBackend {
    let Some(p) = p else { return ptr::null_mut() };
    run_pg_out(None, ptr::null_mut(), || {
        open_or_raise(|err| tier_backend_try_impl(p, err), "cannot open the object store of the tier policy")
            .map(PgRef::as_ptr)
    })
}
pub(crate) fn tier_cache_try_impl<'a>(
    pr: &'a CSiftTierPolicy,
    err: &mut SiftTierErrC,
) -> Result<Option<PgRef<'a, TierCache>>, SiftError> {
    unsafe {
        with_opened(pr.policy_id, |or| {
            if !or.loaded {
                keep_policy(or, pr)?;
            }
            if or.cache.is_null() {
                let mut gi = CTierPgOp::default();
                sift_tier_pg_info(0, &mut gi);
                let cfg_dir = if gi.s0.is_null() { "" } else { CStr::from_ptr(gi.s0).to_str().unwrap_or("") };
                let data_dir = if gi.s1.is_null() { "" } else { CStr::from_ptr(gi.s1).to_str().unwrap_or("") };
                let db_id = gi.u0 as u32;
                let persistent = !cfg_dir.is_empty();
                let dir = if persistent {
                    format!("{cfg_dir}/db{db_id}-p{}", pr.policy_id)
                } else {
                    let root = format!("{data_dir}/base/pgsql_tmp");
                    let d = format!("{root}/pgsql_tmp_sift_tier.{db_id}-{}", pr.policy_id);
                    let root_c = CString::new(root).unwrap_or_default();
                    let dir_c = CString::new(d.as_str()).unwrap_or_default();
                    let mut mop = CTierPgOp { s0: root_c.as_ptr(), ..Default::default() };
                    tier_op(7, &mut mop)?;
                    mop.s0 = dir_c.as_ptr();
                    tier_op(7, &mut mop)?;
                    d
                };
                let mut opened = None;
                let budget = u64::from(pr.cache_mb) << 20;
                let done = open_cache(&dir, budget, SIFT_TIER_CACHE_CHUNK, persistent).map(|c| opened = Some(c));
                settle(done, err)?;
                if let Some(cache) = opened {
                    (or.cache, or.cache_slot) = pg_own_box(or.cx, cache)?;
                }
            }
            Ok(PgRef::from_raw(or.cache))
        })
    }
}
pub extern "C" fn sift_tier_cache(p: Option<&CSiftTierPolicy>) -> *mut TierCache {
    let Some(p) = p else { return ptr::null_mut() };
    run_pg_out(None, ptr::null_mut(), || {
        open_or_raise(|err| tier_cache_try_impl(p, err), "cannot open the local cache of the tier policy")
            .map(PgRef::as_ptr)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_tier_test_revalidate_cycle(setup: bool) -> bool {
    run_pg_out(None, false, || {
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
        let (found, retired) = POLICY_SESSION
            .with(|s| s.borrow_mut().lookup_and_gc(1, 2, |u| (crate::host::bindings().crt.sift_cache_used_in_xact)(u)));
        Ok(found.is_none() && retired == vec![dummy])
    })
}
