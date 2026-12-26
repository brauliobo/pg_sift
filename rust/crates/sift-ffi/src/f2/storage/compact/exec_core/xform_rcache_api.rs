//! Direct C-ABI entrypoints and non-throwing Rust helpers for the TransformRoot
//! cache (`transform_root_cache.c`).

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_room;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CExtent, CRelFileLocator, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_create,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_switch, sift_f2d_part_read_sec_try, sift_f2d_rel_locator,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::{
    CSiftManifestScopeRef, CSiftTransformRoot, CSiftTransformRootView, sift_rs_rcache_bytes,
    sift_rs_rcache_est_bytes, sift_rs_rcache_evict_one, sift_rs_rcache_install,
    sift_rs_rcache_lookup_fast, sift_rs_rcache_lookup_ref, sift_rs_rcache_oldest,
    sift_rs_rcache_pin_release, sift_rs_rcache_repoint, sift_transform_root_cache_invalidate,
};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_limit_bytes, sift_cache_tick};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_blocks;
use crate::r3_f2_pc_ffi::compact_xform_ffi::sift_rs_xform_parse_root;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use super::pg_try::{pg_try, pg_try_void};
use super::xform_lineage_api::sift_xform_pg_visit;

const SEC_TRANSFORM_EVENT: u16 = sift_f2_wire::tags::SiftSectionTag::SecTransformEvent as u16;

#[cfg(feature = "testing")]
static XFORM_ROOT_READS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static XFORM_ROOT_HITS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static XFORM_ROOT_WRITES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static XFORM_FULL_SORTS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static RCACHE_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_xform_pg_cache_counted, sift_xform_pg_cache_register,
};

use super::pg_leaves::{
    sift_xform_pg_attach_pin, sift_xform_pg_meta_dir_fields, sift_xform_pg_take_pin_id,
};
use super::vac_pg_leaves::sift_f2v_meta_read;

#[inline]
unsafe fn sift_transform_find_lineage_ref(
    rel: *mut c_void,
    meta: *const c_void,
    out: *mut CSiftManifestScopeRef,
) -> bool {
    unsafe { super::pg_leaves::sift_transform_find_lineage_ref(rel, meta.cast(), out) }
}

#[cfg(feature = "testing")]
/// # Safety
/// Output pointers must be valid writable storage.
pub(crate) unsafe fn sift_xform_test_stats_take(
    reset: bool,
    reads: *mut u64,
    hits: *mut u64,
    writes: *mut u64,
    sorts: *mut u64,
) {
    // SAFETY: caller provides valid writable out pointers.
    unsafe {
        *reads = XFORM_ROOT_READS.load(Ordering::Relaxed);
        *hits = XFORM_ROOT_HITS.load(Ordering::Relaxed);
        *writes = XFORM_ROOT_WRITES.load(Ordering::Relaxed);
        *sorts = XFORM_FULL_SORTS.load(Ordering::Relaxed);
    }
    if reset {
        XFORM_ROOT_READS.store(0, Ordering::Relaxed);
        XFORM_ROOT_HITS.store(0, Ordering::Relaxed);
        XFORM_ROOT_WRITES.store(0, Ordering::Relaxed);
        XFORM_FULL_SORTS.store(0, Ordering::Relaxed);
    }
}

#[cfg(feature = "testing")]
pub(crate) fn sift_xform_test_stats_restore(reads: u64, hits: u64) {
    XFORM_ROOT_READS.store(reads, Ordering::Relaxed);
    XFORM_ROOT_HITS.store(hits, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_root_hit() {
    #[cfg(feature = "testing")]
    XFORM_ROOT_HITS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_root_read() {
    #[cfg(feature = "testing")]
    XFORM_ROOT_READS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_root_write() {
    #[cfg(feature = "testing")]
    XFORM_ROOT_WRITES.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_full_sort() {
    #[cfg(feature = "testing")]
    XFORM_FULL_SORTS.fetch_add(1, Ordering::Relaxed);
}

/* ---- Shared non-throwing Rust helpers for xform_log/gc/batch ---- */

pub(crate) fn open_part_try(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
) -> Result<*mut c_void, SiftError> {
    let mut part = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    // SAFETY: opens part via Rust `sift_r3_part_open`.
    let st = unsafe { sift_r3_part_open(rel, header_blk, part_gen, 0, &mut part, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(part)
}

pub(crate) fn part_blocks_raw_try(part: *const c_void) -> Result<(*mut CExtent, c_int), SiftError> {
    let mut n = 0;
    let mut exts = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    // SAFETY: collects part block extents via Rust `sift_r3_part_blocks`.
    let st = unsafe { sift_r3_part_blocks(part, &mut n, &mut exts, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((exts, n))
}

pub(crate) fn read_sec_raw_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
) -> Result<(*mut c_void, u64), SiftError> {
    let mut len = 0u64;
    let mut raw = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    // SAFETY: reads section under `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2d_part_read_sec_try(rel, part, tag, &mut len, &mut raw, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((raw, len))
}

pub(crate) fn read_meta_dir_try(
    rel: *mut c_void,
    meta_buf: &mut [u8; 512],
) -> Result<(u64, u32, u32, u64), SiftError> {
    let mp = meta_buf.as_mut_ptr();
    // SAFETY: reads metapage into `meta_buf` under `pg_try` and extracts dir fields.
    unsafe {
        pg_try_void(move || sift_f2v_meta_read(rel, mp))?;
        let mver = *mp.add(56).cast::<u64>();
        let (mut nscopes, mut dir_blk, mut dir_gen) = (0u32, 0u32, 0u64);
        sift_xform_pg_meta_dir_fields(mp.cast(), &mut nscopes, &mut dir_blk, &mut dir_gen);
        Ok((mver, nscopes, dir_blk, dir_gen))
    }
}

pub(crate) fn find_lineage_ref_try(
    rel: *mut c_void,
    meta_buf: *const u8,
) -> Result<Option<CSiftManifestScopeRef>, SiftError> {
    // SAFETY: finds lineage scope ref under `pg_try`.
    unsafe {
        let mut sref: CSiftManifestScopeRef = zeroed();
        let sp = &raw mut sref;
        let found = pg_try(move || sift_transform_find_lineage_ref(rel, meta_buf.cast(), sp))?;
        Ok(found.then_some(sref))
    }
}

pub(crate) fn with_scratch_mcxt<T, F>(name: *const c_char, f: F) -> Result<T, SiftError>
where
    F: FnOnce(*mut HostMemCtx) -> Result<T, SiftError>,
{
    // SAFETY: creates temporary child MemoryContext and restores/deletes unconditionally.
    let caller = unsafe { sift_f2d_current_mcxt() };
    let mut eb = SiftErrBuf::default();
    // SAFETY: creates child MemoryContext.
    let cx = unsafe { sift_f2d_mcxt_create(caller, name, &mut eb) };
    if cx.is_null() {
        return Err(err_from_buf(SiftStatus::ErrHostPropagate, &eb));
    }
    // SAFETY: switches into `cx`.
    unsafe { sift_f2d_mcxt_switch(cx) };
    let res = f(caller);
    // SAFETY: restores `caller` and deletes `cx` unconditionally.
    unsafe {
        sift_f2d_mcxt_switch(caller);
        sift_f2d_mcxt_delete(cx);
    }
    res
}

pub(crate) fn rcache_install_or_invalidate(
    rel: *mut c_void,
    sref: &CSiftManifestScopeRef,
    raw: *mut u8,
    raw_len: u64,
) {
    if !raw.is_null() {
        // SAFETY: installs newly written root into cache and frees temporary copy.
        unsafe {
            let _ = rcache_install_try(
                rel,
                0,
                INVALID_BLOCK_NUMBER,
                sref,
                raw.cast(),
                raw_len,
                ptr::null(),
                0,
                ptr::null_mut(),
            );
            pg_free(raw.cast());
        }
    } else {
        let mut loc = CRelFileLocator::default();
        // SAFETY: invalidates root cache for `rel`.
        unsafe {
            sift_f2d_rel_locator(rel, &mut loc);
            sift_transform_root_cache_invalidate(&loc);
        }
    }
}

fn guard_bool<F>(ok_out: *mut bool, err: *mut SiftErrBuf, f: F) -> SiftStatus
where
    F: FnOnce() -> Result<bool, SiftError>,
{
    crate::ffi_guard!(err, {
        let ok = f()?;
        // SAFETY: `ok_out` is a valid stack output from `pg_rs_call_out`.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

unsafe extern "C" fn rcache_oldest_cb(_ctx: *mut c_void) -> u64 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(22);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return u64::MAX;
        }
        pg_rs_call_out(ptr::null_mut(), u64::MAX, |t, eb| {
            sift_rs_rcache_oldest(t, eb)
        })
    }
}

unsafe extern "C" fn rcache_evict_one_cb(_ctx: *mut c_void) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(23);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return false;
        }
        pg_rs_call_out(ptr::null_mut(), false, |e, eb| {
            sift_rs_rcache_evict_one(e, eb)
        })
    }
}

unsafe extern "C" fn rcache_bytes_cb(_ctx: *mut c_void) -> usize {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(24);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return 0;
        }
        pg_rs_call_out(ptr::null_mut(), 0usize, |b, eb| sift_rs_rcache_bytes(b, eb))
    }
}

unsafe fn ensure_root_cache() {
    // SAFETY: registers static `SiftCacheKind` callbacks once per backend.
    unsafe {
        sift_xform_pg_visit(25);
        if !RCACHE_REGISTERED.with(Cell::get) {
            sift_xform_pg_cache_register(rcache_oldest_cb, rcache_evict_one_cb, rcache_bytes_cb);
            RCACHE_REGISTERED.with(|c| c.set(true));
        }
    }
}

fn root_parse_err(rc: c_int, ver: u16) -> SiftError {
    if rc == 2 {
        corrupt_err(format!(
            "The transformation log root has unsupported version {ver}."
        ))
    } else if rc == 3 {
        corrupt_err("The transformation log root is truncated.")
    } else {
        corrupt_err("The transformation log root has invalid length.")
    }
}

fn attach_pin_hit(out: *mut CSiftTransformRootView, pin_id: u64) {
    // SAFETY: counts hit and attaches MemoryContext reset callback pin.
    unsafe {
        sift_xform_pg_cache_counted(true);
        note_root_hit();
        sift_xform_pg_attach_pin(out, pin_id);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn rcache_lookup_ref_inner(
    loc: &CRelFileLocator,
    header_blk: u32,
    meta_gen: u64,
    update_dir: bool,
    dir_gen: u64,
    dir_blk: u32,
    out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
) -> Result<bool, SiftError> {
    let (mut pin_id, mut hit, tick) = (0u64, false, sift_cache_tick());
    // SAFETY: ref-keyed cache lookup.
    crate::guard::host_try(|eb| unsafe {
        sift_rs_rcache_lookup_ref(
            loc,
            header_blk,
            meta_gen,
            update_dir,
            dir_gen,
            dir_blk,
            tick,
            out,
            ext_out,
            next_out,
            &mut pin_id,
            &mut hit,
            eb,
        )
    })?;
    if hit {
        attach_pin_hit(out, pin_id);
    }
    Ok(hit)
}

/// Non-throwing root bytes parser for Rust `ffi_guard!` callers.
///
/// # Safety
/// `raw` holds `len` bytes; `out` is writable.
pub(crate) unsafe fn parse_root_bytes_try(
    raw: *mut c_void,
    len: u64,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    let (mut rc, mut ver) = (0, 0u16);
    let mut eb = SiftErrBuf::default();
    // SAFETY: parses root bytes into `out`.
    let st = unsafe {
        *out = zeroed();
        sift_rs_xform_parse_root(raw.cast(), len, out.cast(), &mut rc, &mut ver, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if rc == 1 {
        return Ok(false);
    }
    if rc != 0 {
        return Err(root_parse_err(rc, ver));
    }
    Ok(true)
}

/// Non-throwing root cache lookup for Rust `ffi_guard!` callers.
///
/// # Safety
/// Pointers follow `sift_transform_root_cache_lookup` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rcache_lookup_try(
    rel: *mut c_void,
    meta_buf: *const u8,
    nscopes: u32,
    dir_blk: u32,
    dir_gen: u64,
    ref_out: *mut CSiftManifestScopeRef,
    out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    found_ref_out: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: initializes optional out pointers and reads locator.
    unsafe {
        if !found_ref_out.is_null() {
            *found_ref_out = false;
        }
        if !ext_out.is_null() {
            *ext_out = ptr::null_mut();
        }
        if !next_out.is_null() {
            *next_out = 0;
        }
    }
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `rel->rd_locator`.
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    if nscopes == 0 || dir_blk == INVALID_BLOCK_NUMBER {
        // SAFETY: invalidates cache entry for `loc`.
        unsafe { sift_transform_root_cache_invalidate(&loc) };
        return Ok(false);
    }
    let mut pin_id = 0u64;
    let mut hit = false;
    let mut eb = SiftErrBuf::default();
    let tick = sift_cache_tick();
    // SAFETY: fast path cache lookup.
    let st = unsafe {
        sift_rs_rcache_lookup_fast(
            &loc,
            dir_gen,
            dir_blk,
            tick,
            ref_out,
            out,
            ext_out,
            next_out,
            &mut pin_id,
            &mut hit,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if hit {
        if !found_ref_out.is_null() {
            // SAFETY: `found_ref_out` validated non-null.
            unsafe { *found_ref_out = true };
        }
        attach_pin_hit(out, pin_id);
        return Ok(true);
    }
    let Some(sref) = find_lineage_ref_try(rel, meta_buf)? else {
        // SAFETY: invalidates cache entry for `loc`.
        unsafe { sift_transform_root_cache_invalidate(&loc) };
        return Ok(false);
    };
    // SAFETY: writes optional outputs.
    unsafe {
        if !found_ref_out.is_null() {
            *found_ref_out = true;
        }
        if !ref_out.is_null() {
            *ref_out = sref;
        }
    }
    // SAFETY: ref-keyed lookup.
    if unsafe {
        rcache_lookup_ref_inner(
            &loc,
            sref.header_blk,
            sref.meta_gen,
            true,
            dir_gen,
            dir_blk,
            out,
            ext_out,
            next_out,
        )?
    } {
        return Ok(true);
    }
    // SAFETY: counts cache miss.
    unsafe { sift_xform_pg_cache_counted(false) };
    Ok(false)
}

/// Non-throwing part-keyed root cache lookup for Rust `ffi_guard!` callers.
///
/// # Safety
/// `rel` and `out` must be valid.
pub(crate) unsafe fn rcache_lookup_part_try(
    rel: *mut c_void,
    header_blk: u32,
    meta_gen: u64,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `rel->rd_locator`.
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    // SAFETY: ref-keyed lookup without dir update.
    unsafe {
        rcache_lookup_ref_inner(
            &loc,
            header_blk,
            meta_gen,
            false,
            0,
            INVALID_BLOCK_NUMBER,
            out,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    }
}

/// Non-throwing root cache install for Rust `ffi_guard!` callers.
///
/// # Safety
/// `rel`, `sref`, `raw`, and optional `root_ext`/`pin_out` match C invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rcache_install_try(
    rel: *mut c_void,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    sref: *const CSiftManifestScopeRef,
    raw: *const c_void,
    raw_len: u64,
    root_ext: *const CExtent,
    nroot_ext: c_int,
    pin_out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    // SAFETY: records visit.
    unsafe { sift_xform_pg_visit(26) };
    if raw.is_null() || (raw_len as usize) < size_of::<CSiftTransformRoot>() {
        return Ok(false);
    }
    // SAFETY: registers root cache callbacks once.
    unsafe { ensure_root_cache() };
    let mut est = 0usize;
    let mut eb = SiftErrBuf::default();
    // SAFETY: estimates cache bytes.
    let st = unsafe { sift_rs_rcache_est_bytes(raw_len, nroot_ext, &mut est, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: evicts if needed to make room in cache budget.
    let _ = unsafe { sift_cache_room(est) };
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `rel->rd_locator`.
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    let limit = sift_cache_limit_bytes();
    let tick = sift_cache_tick();
    let (mut pin_id, mut rc, mut ver) = (0u64, 0, 0u16);
    // SAFETY: installs entry into Rust root cache.
    let st = unsafe {
        sift_rs_rcache_install(
            &loc,
            scope_dir_gen,
            scope_dir_blk,
            sref,
            raw.cast(),
            raw_len,
            root_ext,
            nroot_ext,
            limit,
            tick,
            !pin_out.is_null(),
            pin_out,
            &mut pin_id,
            &mut rc,
            &mut ver,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if rc == 1 {
        return Ok(false);
    }
    if rc != 0 {
        return Err(root_parse_err(rc, ver));
    }
    if !pin_out.is_null() && pin_id != 0 {
        // SAFETY: attaches reset callback pin.
        unsafe { sift_xform_pg_attach_pin(pin_out, pin_id) };
    }
    Ok(true)
}

/// Non-throwing `sift_transform_read_root` for Rust `ffi_guard!` callers.
///
/// # Safety
/// `rel` and `out` must be valid.
pub(crate) unsafe fn read_root_try(
    rel: *mut c_void,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    // SAFETY: zero-init output.
    unsafe { *out = zeroed() };
    let mut meta_buf = [0u8; 512];
    let (_, nscopes, dir_blk, dir_gen) = read_meta_dir_try(rel, &mut meta_buf)?;
    // SAFETY: POD zero-init.
    let mut sref: CSiftManifestScopeRef = unsafe { zeroed() };
    let mut found_ref = false;
    // SAFETY: checks root cache first.
    if unsafe {
        rcache_lookup_try(
            rel,
            meta_buf.as_ptr(),
            nscopes,
            dir_blk,
            dir_gen,
            &mut sref,
            out,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut found_ref,
        )?
    } {
        return Ok(true);
    }
    if !found_ref {
        return Ok(false);
    }
    with_scratch_mcxt(c"sift transform root part".as_ptr(), |caller| {
        let part = open_part_try(rel, sref.header_blk, sref.meta_gen)?;
        let (raw, len) = read_sec_raw_try(rel, part, SEC_TRANSFORM_EVENT)?;
        let (ext, next) = part_blocks_raw_try(part)?;
        // SAFETY: switches back to caller context before cache install (attaches pin in caller cx).
        unsafe { sift_f2d_mcxt_switch(caller) };
        note_root_read();
        // SAFETY: installs parsed root into cache.
        unsafe { rcache_install_try(rel, dir_gen, dir_blk, &sref, raw, len, ext, next, out) }
    })
}

/// # Safety
/// `cache_pin` must be null or a `TransformRootPin *` created by `sift_xform_pg_attach_pin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_pin_release(cache_pin: *mut c_void) {
    // SAFETY: atomically zeroes `pin_id` and releases pin in Rust `RootCache`.
    unsafe {
        let id = sift_xform_pg_take_pin_id(cache_pin);
        if id == 0 {
            return;
        }
        let tick = sift_cache_tick();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_rcache_pin_release(id, tick, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_root_cache_lookup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_cache_lookup(
    rel: *mut c_void,
    meta: *const c_void,
    ref_out: *mut CSiftManifestScopeRef,
    out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    found_ref_out: *mut bool,
) -> bool {
    let (mut nscopes, mut dir_blk, mut dir_gen) = (0u32, 0u32, 0u64);
    // SAFETY: extracts dir fields from `meta` and delegates to `rcache_lookup_try`.
    unsafe {
        sift_xform_pg_meta_dir_fields(meta, &mut nscopes, &mut dir_blk, &mut dir_gen);
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || {
                rcache_lookup_try(
                    rel,
                    meta.cast(),
                    nscopes,
                    dir_blk,
                    dir_gen,
                    ref_out,
                    out,
                    ext_out,
                    next_out,
                    found_ref_out,
                )
            })
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_root_cache_lookup_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_cache_lookup_part(
    rel: *mut c_void,
    header_blk: u32,
    meta_gen: u64,
    out: *mut CSiftTransformRootView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || {
                rcache_lookup_part_try(rel, header_blk, meta_gen, out)
            })
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_root_cache_install`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_root_cache_install(
    rel: *mut c_void,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    sref: *const CSiftManifestScopeRef,
    raw: *const c_void,
    raw_len: u64,
    root_ext: *const CExtent,
    nroot_ext: c_int,
    pin_out: *mut CSiftTransformRootView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || {
                rcache_install_try(
                    rel,
                    scope_dir_gen,
                    scope_dir_blk,
                    sref,
                    raw,
                    raw_len,
                    root_ext,
                    nroot_ext,
                    pin_out,
                )
            })
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_root_cache_repoint`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_cache_repoint(
    rel: *mut c_void,
    old_ref: *const CSiftManifestScopeRef,
    new_ref: *const CSiftManifestScopeRef,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        pg_rs_call(rel, |eb| sift_rs_rcache_repoint(&loc, old_ref, new_ref, eb));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_parse_root_bytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_parse_root_bytes(
    rel: *mut c_void,
    _part_gen: u64,
    raw: *mut c_void,
    len: u64,
    out: *mut CSiftTransformRootView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || parse_root_bytes_try(raw, len, out))
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_read_root`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_read_root(
    rel: *mut c_void,
    out: *mut CSiftTransformRootView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || read_root_try(rel, out))
        })
    }
}

/// # Safety
/// `v` must be null or point to a valid `SiftTransformRootView`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_free(v: *mut CSiftTransformRootView) {
    if v.is_null() {
        return;
    }
    // SAFETY: releases pin and frees backing buffer, then zeroes `v`.
    unsafe {
        if !(*v).cache_pin.is_null() {
            sift_transform_root_pin_release((*v).cache_pin);
        }
        if !(*v).backing.is_null() {
            pg_free((*v).backing);
        }
        *v = zeroed();
    }
}
