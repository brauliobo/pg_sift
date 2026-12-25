//! Policy catalog session cache, tier refs cache, cutoff, backend/cache opening,
//! and error raising (replaces `src/host_pg/f2_tier_pg_policy.c`).

pub mod op_dispatch;
pub mod sql;

use core::cell::{Cell, RefCell};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::curl_state::{PolicySignature, TierPolicySession};
use sift_f2_tier::policy::compute_cutoff;
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_storage::col_delta::{McxtGuard, run_pg, run_pg_out};
use crate::f2_storage::tier::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NO_CRED,
    SIFT_TIER_E_NO_CURL, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_E_URI,
    SiftTierErrC,
};
use crate::f2_storage::tier_obj::SiftTierPartRefC;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_tick, sift_cache_used_in_xact};
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
use crate::r3_f2_pc_ffi::tier_io::{CTierBackend, CTierOpen};
use crate::r3_f2_pc_ffi::tier_misc_ffi::{
    refs_cache_find, refs_cache_forget, refs_cache_get, refs_cache_put,
};
use crate::r3_f2_pc_ffi::tier_remote_api::sift_tier_close;
use crate::r3_f2_pc_ffi::{pg_alloc_in, pg_mcxt_reset};

pub(crate) const PG_DEBUG1: c_int = 14;
pub(crate) const PG_LOG: c_int = 15;
pub(crate) const PG_WARNING: c_int = 19;
pub(crate) const PG_ERROR: c_int = 21;

pub(crate) const fn pg_errcode(s: &[u8; 5]) -> c_int {
    let b0 = ((s[0].wrapping_sub(b'0')) & 0x3F) as i32;
    let b1 = ((s[1].wrapping_sub(b'0')) & 0x3F) as i32;
    let b2 = ((s[2].wrapping_sub(b'0')) & 0x3F) as i32;
    let b3 = ((s[3].wrapping_sub(b'0')) & 0x3F) as i32;
    let b4 = ((s[4].wrapping_sub(b'0')) & 0x3F) as i32;
    b0 | (b1 << 6) | (b2 << 12) | (b3 << 18) | (b4 << 24)
}

pub(crate) const ERRCODE_FEATURE_NOT_SUPPORTED: c_int = pg_errcode(b"0A000");
pub(crate) const ERRCODE_INVALID_AUTH: c_int = pg_errcode(b"28000");
pub(crate) const ERRCODE_INVALID_PARAM: c_int = pg_errcode(b"22023");
pub(crate) const ERRCODE_DATA_CORRUPTED: c_int = pg_errcode(b"XX001");
pub(crate) const ERRCODE_UNDEFINED_OBJECT: c_int = pg_errcode(b"42704");
pub(crate) const ERRCODE_IO_ERROR: c_int = pg_errcode(b"58030");
pub(crate) const ERRCODE_INSUFFICIENT_PRIV: c_int = pg_errcode(b"42501");
pub(crate) const ERRCODE_WRONG_OBJECT_TYPE: c_int = pg_errcode(b"42809");
pub(crate) const ERRCODE_DATETIME_RANGE: c_int = pg_errcode(b"22008");
pub(crate) const ERRCODE_PREREQ_STATE: c_int = pg_errcode(b"55000");
pub(crate) const ERRCODE_LOCK_NOT_AVAIL: c_int = pg_errcode(b"55P03");
pub(crate) const ERRCODE_SYSTEM_ERROR: c_int = pg_errcode(b"58000");
pub(crate) const ERRCODE_NOT_NULL: c_int = pg_errcode(b"23502");

/// C-ABI mirror of `SiftTierPolicy` (`src/col/f2/tier/host.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTierPolicy {
    pub policy_id: u32,
    pub _pad0: u32,
    pub uri: *mut c_char,
    pub endpoint: *mut c_char,
    pub move_after_us: i64,
    pub cache_mb: u32,
    pub _pad1: u32,
    pub scope_id: u64,
    pub db_oid: u32,
    pub _pad2: u32,
}

impl Default for CSiftTierPolicy {
    fn default() -> Self {
        // SAFETY: POD zero init.
        unsafe { zeroed() }
    }
}

/// C-ABI mirror of `SiftTtlPolicy` (`src/col/f2/tier/host.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTtlPolicy {
    pub col: *mut c_char,
    pub retention_us: i64,
}

impl Default for CSiftTtlPolicy {
    fn default() -> Self {
        // SAFETY: POD zero init.
        unsafe { zeroed() }
    }
}

/// C-ABI mirror of `SiftTierPolicyRow` (`src/col/f2/tier/host.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTierPolicyRow {
    pub relid: u32,
    pub _pad0: u32,
    pub uri: *mut c_char,
    pub scope_id: u64,
}

/// C-ABI mirror of `SiftTierPgOp` in `src/host_pg/f2_tier_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierPgOp {
    pub rel: *mut c_void,
    pub store: *mut CSiftF2Store,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub part: *const CSiftPart,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub s0: *const c_char,
    pub s1: *const c_char,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i0: i64,
    pub i1: i64,
    pub n0: c_int,
    pub n1: c_int,
    pub n2: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub _pad0: u8,
}

impl Default for CTierPgOp {
    fn default() -> Self {
        // SAFETY: POD zero init.
        unsafe { zeroed() }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_tier_pg_op_try(
        op: c_int,
        a: *mut CTierPgOp,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_tier_pg_info(op: c_int, a: *mut CTierPgOp);
    pub(crate) fn sift_tier_phase_visit(which: c_int);
}

pub(crate) fn tier_op_c(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_tier_pg_op_try` runs inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_tier_pg_op_try(op, a, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

pub(crate) fn tier_op(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    op_dispatch::dispatch_tier_op(op, a)
}

pub(crate) fn pg_ereport(
    level: c_int,
    code: c_int,
    msg: &str,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let m = CString::new(msg).unwrap_or_default();
    let h = hint.map(|s| CString::new(s).unwrap_or_default());
    let mut op = CTierPgOp {
        n0: level,
        n1: code,
        s0: m.as_ptr(),
        s1: h.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        ..Default::default()
    };
    tier_op(8, &mut op)
}

#[repr(C)]
struct Opened {
    policy_id: u32,
    loaded: bool,
    policy: CSiftTierPolicy,
    backend: *mut CTierBackend,
    cache: *mut c_void,
    cx: *mut c_void,
}

thread_local! {
    static POLICY_SESSION: RefCell<TierPolicySession> = RefCell::new(TierPolicySession::new());
    static POLICY_CX: Cell<usize> = const { Cell::new(0) };
}

unsafe fn sig_from_pol(p: &CSiftTierPolicy) -> PolicySignature {
    let uri = if p.uri.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p.uri) }
            .to_string_lossy()
            .into_owned()
    };
    let endpoint = if p.endpoint.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(p.endpoint) }
                .to_string_lossy()
                .into_owned(),
        )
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

fn opened_close(o: *mut Opened) {
    if o.is_null() {
        return;
    }
    // SAFETY: `o` is a live `Opened` owned by `POLICY_SESSION`.
    let or = unsafe { &mut *o };
    if !or.cache.is_null() {
        let mut op = CTierPgOp {
            p0: or.cache,
            ..Default::default()
        };
        let _ = tier_op(30, &mut op);
        or.cache = ptr::null_mut();
    }
    if !or.backend.is_null() {
        // SAFETY: closes backend.
        unsafe { sift_tier_close(or.backend) };
        or.backend = ptr::null_mut();
    }
    if !or.cx.is_null() {
        // SAFETY: deletes PG context.
        unsafe { sift_cache_delete_context(or.cx) };
        or.cx = ptr::null_mut();
    }
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_oldest_cb(_ctx: *mut c_void) -> u64 {
    POLICY_SESSION.with(|s| {
        s.borrow()
            .oldest_evictable(|u| sift_cache_used_in_xact(u))
            .map_or(u64::MAX, |(t, _)| t)
    })
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_evict_one_cb(_ctx: *mut c_void) -> bool {
    let victim = POLICY_SESSION.with(|s| s.borrow_mut().evict_one(|u| sift_cache_used_in_xact(u)));
    if let Some(h) = victim {
        let ptr = h as *mut Opened;
        opened_close(ptr);
        unsafe { sift_host_free(ptr.cast()) };
        true
    } else {
        false
    }
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_evict_all_cb(_ctx: *mut c_void) {
    let handles = POLICY_SESSION.with(|s| s.borrow_mut().evict_all());
    for h in handles {
        opened_close(h as *mut Opened);
    }
    refs_cache_forget(0, 0, 0, true);
    let cx = POLICY_CX.with(Cell::get);
    if cx != 0 {
        unsafe { pg_mcxt_reset(cx as *mut c_void) };
    }
}

/// # Safety
/// Syscache invalidation callback registered in `src/host_pg/f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_policies_inval_cb(_hashvalue: u32) {
    POLICY_SESSION.with(|s| s.borrow_mut().note_invalidation());
}

fn ensure_policy_cx() -> Result<*mut c_void, SiftError> {
    let cur = POLICY_CX.with(Cell::get);
    if cur != 0 {
        return Ok(cur as *mut c_void);
    }
    let mut op = CTierPgOp::default();
    tier_op(5, &mut op)?;
    POLICY_CX.with(|c| c.set(op.p0 as usize));
    Ok(op.p0)
}

pub(crate) fn policy_row_by_relid(
    relid: u32,
    out: &mut CSiftTierPolicy,
) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        p0: (out as *mut CSiftTierPolicy).cast(),
        u0: u64::from(relid),
        b0: false,
        ..Default::default()
    };
    tier_op(1, &mut op)?;
    Ok(op.b1)
}

fn policy_row_by_id(policy_id: u32, out: &mut CSiftTierPolicy) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        p0: (out as *mut CSiftTierPolicy).cast(),
        u0: u64::from(policy_id),
        b0: true,
        ..Default::default()
    };
    tier_op(1, &mut op)?;
    Ok(op.b1)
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
            Some(unsafe { sig_from_pol(&now) })
        } else {
            None
        };
        POLICY_SESSION.with(|s| s.borrow_mut().apply_revalidation(slot_id, sig.as_ref()));
        if found {
            unsafe {
                if !now.uri.is_null() {
                    sift_host_free(now.uri.cast());
                }
                if !now.endpoint.is_null() {
                    sift_host_free(now.endpoint.cast());
                }
            }
        }
    }
    POLICY_SESSION.with(|s| s.borrow_mut().mark_revalidated(seen));
    Ok(())
}

fn dup_opt_cstr(cx: *mut c_void, src: *const c_char) -> Result<*mut c_char, SiftError> {
    if src.is_null() {
        return Ok(ptr::null_mut());
    }
    let bytes = unsafe { CStr::from_ptr(src) }.to_bytes();
    let dst = pg_alloc_in(cx, bytes.len() + 1, true)?;
    if !bytes.is_empty() {
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    }
    Ok(dst.cast())
}

fn opened_for(policy_id: u32) -> Result<*mut Opened, SiftError> {
    unsafe { sift_tier_phase_visit(9) };
    revalidate_policies()?;
    let tick = sift_cache_tick();
    let (found, retired) = POLICY_SESSION.with(|s| {
        s.borrow_mut()
            .lookup_and_gc(policy_id, tick, |u| sift_cache_used_in_xact(u))
    });
    for h in retired {
        let ptr = h as *mut Opened;
        opened_close(ptr);
        unsafe { sift_host_free(ptr.cast()) };
    }
    if let Some(h) = found {
        return Ok(h as *mut Opened);
    }
    let root_cx = ensure_policy_cx()?;
    let o = pg_alloc_in(root_cx, size_of::<Opened>(), true)?.cast::<Opened>();
    let mut cop = CTierPgOp {
        p1: root_cx,
        ..Default::default()
    };
    tier_op(6, &mut cop)?;
    unsafe {
        (*o).policy_id = policy_id;
        (*o).cx = cop.p0;
    }
    POLICY_SESSION.with(|s| {
        let _ = s.borrow_mut().insert(policy_id, o as usize, tick);
    });
    Ok(o)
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
    let sig = unsafe { sig_from_pol(&or.policy) };
    POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(o as usize, sig));
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_of`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_of(rel: *mut c_void, out: *mut CSiftTierPolicy) -> bool {
    run_pg_out(rel, false, || {
        let mut info = CTierPgOp {
            rel,
            ..Default::default()
        };
        unsafe { sift_tier_pg_info(1, &mut info) };
        policy_row_by_relid(info.u0 as u32, unsafe { &mut *out })
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_ttl_policy_of`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ttl_policy_of(rel: *mut c_void, out: *mut CSiftTtlPolicy) -> bool {
    run_pg_out(rel, false, || {
        let mut op = CTierPgOp {
            rel,
            p0: out.cast(),
            ..Default::default()
        };
        tier_op(2, &mut op)?;
        Ok(op.b1)
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_refs_forget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_refs_forget(locator: *const CRelFileLocator) {
    if let Some(loc) = unsafe { locator.as_ref() } {
        refs_cache_forget(loc.spc_oid, loc.db_oid, loc.rel_number, false);
    }
}

pub(crate) unsafe fn tier_policy_by_id_impl(
    rel: *mut c_void,
    policy_id: u32,
    out: *mut CSiftTierPolicy,
) -> Result<(), SiftError> {
    let o = opened_for(policy_id)?;
    let or = unsafe { &mut *o };
    if !or.loaded {
        let found = {
            let _mg = unsafe { McxtGuard::switch_to(or.cx) };
            policy_row_by_id(policy_id, &mut or.policy)?
        };
        if !found {
            return Err(SiftError::corrupt_data(format!(
                "The tier directory names policy {policy_id}, which sift.tier_policies does not have."
            )));
        }
        or.loaded = true;
        let sig = unsafe { sig_from_pol(&or.policy) };
        POLICY_SESSION.with(|s| s.borrow_mut().mark_loaded(o as usize, sig));
    }
    let _ = rel;
    unsafe { *out = or.policy };
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_by_id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_by_id(
    rel: *mut c_void,
    policy_id: u32,
    out: *mut CSiftTierPolicy,
) {
    run_pg(rel, || unsafe {
        tier_policy_by_id_impl(rel, policy_id, out)
    });
}

pub(crate) unsafe fn tier_backend_try_impl(
    p: *const CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> Result<*mut CTierBackend, SiftError> {
    let pr = unsafe { &*p };
    let o = opened_for(pr.policy_id)?;
    let or = unsafe { &mut *o };
    if !or.loaded {
        unsafe { keep_policy(o, pr)? };
    }
    if or.backend.is_null() {
        let _mg = unsafe { McxtGuard::switch_to(or.cx) };
        let open = CTierOpen {
            uri: pr.uri,
            endpoint: pr.endpoint,
            curl_soname: ptr::null(),
            getenv_fn: None,
        };
        let mut be = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            crate::r3_f2_pc_ffi::tier_io::sift_rs_tier_open(&open, err, &mut be, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        or.backend = be;
    }
    Ok(or.backend)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_backend_try`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_backend_try(
    p: *const CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> *mut CTierBackend {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || unsafe {
        tier_backend_try_impl(p, err)
    })
}

pub(crate) fn tier_raise_err(st: c_int, err: &SiftTierErrC, what: &str) -> Result<(), SiftError> {
    let code = if st == SIFT_TIER_E_NO_CURL {
        ERRCODE_FEATURE_NOT_SUPPORTED
    } else if st == SIFT_TIER_E_NO_CRED {
        ERRCODE_INVALID_AUTH
    } else if st == SIFT_TIER_E_ARG || st == SIFT_TIER_E_URI || st == SIFT_TIER_E_TOO_LARGE {
        ERRCODE_INVALID_PARAM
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_raise`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_raise(st: c_int, err: *const SiftTierErrC, what: *const c_char) {
    run_pg(ptr::null_mut(), || {
        let w = unsafe { CStr::from_ptr(what) }.to_string_lossy();
        tier_raise_err(st, unsafe { &*err }, &w)
    });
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

fn rel_refs_header(rel: *mut c_void) -> Result<(u32, u32, u32, usize, u64), SiftError> {
    let mut ri = CTierPgOp {
        rel,
        ..Default::default()
    };
    unsafe { sift_tier_pg_info(1, &mut ri) };
    let (spc, db, rnum) = ((ri.u2 >> 32) as u32, ri.u2 as u32, ri.u1 as u32);
    let mut mo = CTierPgOp {
        rel,
        n0: 0,
        ..Default::default()
    };
    tier_op(9, &mut mo)?;
    Ok((spc, db, rnum, mo.u0 as usize, mo.u1))
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_backend`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_backend(p: *const CSiftTierPolicy) -> *mut CTierBackend {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        open_or_raise(
            |err| unsafe { tier_backend_try_impl(p, err) },
            "cannot open the object store of the tier policy",
        )
    })
}

pub(crate) unsafe fn tier_cache_try_impl(
    p: *const CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> Result<*mut c_void, SiftError> {
    let pr = unsafe { &*p };
    let o = opened_for(pr.policy_id)?;
    let or = unsafe { &mut *o };
    if !or.loaded {
        unsafe { keep_policy(o, pr)? };
    }
    if or.cache.is_null() {
        let mut gi = CTierPgOp::default();
        unsafe { sift_tier_pg_info(0, &mut gi) };
        let cfg_dir = if gi.s0.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(gi.s0) }.to_str().unwrap_or("")
        };
        let data_dir = if gi.s1.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(gi.s1) }.to_str().unwrap_or("")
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
        let _mg = unsafe { McxtGuard::switch_to(or.cx) };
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_cache_try`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_try(
    p: *const CSiftTierPolicy,
    err: *mut SiftTierErrC,
) -> *mut c_void {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || unsafe {
        tier_cache_try_impl(p, err)
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_cache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache(p: *const CSiftTierPolicy) -> *mut c_void {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        open_or_raise(
            |err| unsafe { tier_cache_try_impl(p, err) },
            "cannot open the local cache of the tier policy",
        )
    })
}

pub(crate) unsafe fn tier_refs_impl(
    rel: *mut c_void,
    n_out: *mut c_int,
) -> Result<*const SiftTierPartRefC, SiftError> {
    let (spc, db, rnum, n, ver) = rel_refs_header(rel)?;
    unsafe { *n_out = n as c_int };
    if n == 0 {
        return Ok(ptr::null());
    }
    let hit = refs_cache_get(spc, db, rnum, ver, n);
    if !hit.is_null() {
        return Ok(hit);
    }
    let mut ro = CTierPgOp {
        rel,
        n0: 1,
        ..Default::default()
    };
    tier_op(9, &mut ro)?;
    let got_n = ro.n1.max(0) as usize;
    unsafe { *n_out = ro.n1 };
    let slice = unsafe { crate::guard::opt_slice(ro.p0.cast::<SiftTierPartRefC>(), got_n) };
    let cached = refs_cache_put(spc, db, rnum, ro.u1, slice);
    if !ro.p0.is_null() {
        unsafe { sift_host_free(ro.p0) };
    }
    Ok(cached)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_refs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_refs(
    rel: *mut c_void,
    n: *mut c_int,
) -> *const SiftTierPartRefC {
    run_pg_out(rel, ptr::null(), || unsafe { tier_refs_impl(rel, n) })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_ref_find`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_ref_find(
    rel: *mut c_void,
    part_gen: u64,
    out: *mut SiftTierPartRefC,
) -> bool {
    run_pg_out(rel, false, || {
        let (spc, db, rnum, n, ver) = rel_refs_header(rel)?;
        if n == 0 {
            return Ok(false);
        }
        let mut r_arr: [SiftTierPartRefC; 1] = [unsafe { zeroed() }];
        let mut f_arr = [false];
        if refs_cache_find(spc, db, rnum, ver, n, &[part_gen], &mut r_arr, &mut f_arr).is_some() {
            if f_arr[0] {
                unsafe { *out = r_arr[0] };
            }
            return Ok(f_arr[0]);
        }
        let mut fo = CTierPgOp {
            rel,
            n0: 2,
            i1: part_gen as i64,
            p0: out.cast(),
            p1: ptr::null_mut(),
            ..Default::default()
        };
        tier_op(9, &mut fo)?;
        Ok(fo.b0)
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_ref_find_batch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_ref_find_batch(
    rel: *mut c_void,
    part_gens: *const u64,
    n: c_int,
    out: *mut SiftTierPartRefC,
    found: *mut bool,
) -> c_int {
    run_pg_out(rel, 0, || {
        if n <= 0 {
            return Ok(0);
        }
        let nu = n as usize;
        let (spc, db, rnum, cnt, ver) = rel_refs_header(rel)?;
        if cnt == 0 {
            unsafe { ptr::write_bytes(found, 0, nu) };
            return Ok(0);
        }
        let (gens_sl, out_sl, f_sl) = unsafe {
            (
                crate::guard::opt_slice(part_gens, nu),
                crate::guard::opt_slice_mut(out, nu),
                crate::guard::opt_slice_mut(found, nu),
            )
        };
        if let Some(nf) = refs_cache_find(spc, db, rnum, ver, cnt, gens_sl, out_sl, f_sl) {
            return Ok(nf as c_int);
        }
        let mut fo = CTierPgOp {
            rel,
            n0: 3,
            p0: part_gens.cast_mut().cast(),
            n1: n,
            p1: out.cast(),
            p2: found.cast(),
            ..Default::default()
        };
        tier_op(9, &mut fo)?;
        Ok(fo.n1)
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_time_slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_time_slot(
    rel: *mut c_void,
    store: *const CSiftF2Store,
    col: *const c_char,
) -> c_int {
    if rel.is_null() || store.is_null() || col.is_null() {
        return -1;
    }
    let st = unsafe { &*store };
    let want = unsafe { CStr::from_ptr(col) }.to_bytes();
    for s in 0..2usize {
        let leaf = st.spec.time_cols[s] - 1;
        let attno = if leaf >= 0 {
            unsafe { *st.leaf_attno.add(leaf as usize) }
        } else {
            0
        };
        if attno > 0 {
            let mut op = CTierPgOp {
                rel,
                n0: c_int::from(attno),
                ..Default::default()
            };
            unsafe { sift_tier_pg_info(2, &mut op) };
            if !op.s0.is_null() && unsafe { CStr::from_ptr(op.s0) }.to_bytes() == want {
                return s as c_int;
            }
        }
    }
    -1
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_cutoff`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cutoff(
    store: *const CSiftF2Store,
    slot: c_int,
    now: i64,
    span_us: i64,
) -> i64 {
    let unit = unsafe { (*store).time_unit[slot as usize] };
    compute_cutoff(now, span_us, unit)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_put`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_put(
    rel: *mut c_void,
    uri: *const c_char,
    move_after: *mut c_void,
    endpoint: *const c_char,
    scope_id: u64,
) {
    run_pg(rel, || {
        let mut op = CTierPgOp {
            rel,
            n0: 0,
            s0: uri,
            p0: move_after,
            s1: endpoint,
            u0: scope_id,
            ..Default::default()
        };
        tier_op(4, &mut op)
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_set_move_after`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_set_move_after(
    rel: *mut c_void,
    move_after: *mut c_void,
) {
    run_pg(rel, || {
        let mut op = CTierPgOp {
            rel,
            n0: 1,
            p0: move_after,
            ..Default::default()
        };
        tier_op(4, &mut op)
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_delete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_delete(rel: *mut c_void) {
    run_pg(rel, || {
        let mut op = CTierPgOp {
            rel,
            n0: 2,
            ..Default::default()
        };
        tier_op(4, &mut op)
    });
}

/// Unit-test hook replacing `test/unit/col/f2/tier_policy.c`'s direct call to static `revalidate()`.
///
/// # Safety
/// Called only by standalone unit test `tier_policy.c`.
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
