use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::base::{
    CExtent, CRelFileLocator, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_create,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_switch, sift_f2d_part_read_sec_try, sift_f2d_rel_locator,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf, pg_rs_call_out};
use crate::f2::storage::compact::xform::root_cache::{
    CSiftManifestScopeRef, CSiftTransformRoot, CSiftTransformRootView, SiftRsRcacheInstallArgs,
    SiftRsRcacheLookupFastArgs, SiftRsRcacheLookupRefArgs, sift_rs_rcache_bytes,
    sift_rs_rcache_est_bytes, sift_rs_rcache_evict_one, sift_rs_rcache_install,
    sift_rs_rcache_lookup_fast, sift_rs_rcache_lookup_ref, sift_rs_rcache_oldest,
    sift_rs_rcache_pin_release, sift_rs_rcache_repoint, sift_transform_root_cache_invalidate,
};
use crate::f2::storage::compact::xform::sift_rs_xform_parse_root;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open;
use crate::f2::storage::part::base::read::sift_r3_part_blocks;
pub use crate::host::sift_cache_room;
use crate::host::{sift_cache_limit_bytes, sift_cache_tick};
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use crate::storage::compact::runner::xform_lineage_api::sift_xform_pg_visit;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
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
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_xform_pg_cache_counted, sift_xform_pg_cache_register,
};
use crate::storage::compact::runner::pg_leaves::{
    sift_xform_pg_attach_pin, sift_xform_pg_meta_dir_fields, sift_xform_pg_take_pin_id,
};
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_meta_read;
#[inline]
unsafe fn sift_transform_find_lineage_ref(
    rel: *mut HostRel,
    meta: *const c_void,
    out: *mut CSiftManifestScopeRef,
) -> bool {
    unsafe {
        crate::storage::compact::runner::pg_leaves::sift_transform_find_lineage_ref(
            rel,
            meta.cast(),
            out,
        )
    }
}
#[cfg(feature = "testing")]
pub(crate) fn sift_xform_test_stats_take(
    reset: bool,
    reads: &mut u64,
    hits: &mut u64,
    writes: &mut u64,
    sorts: &mut u64,
) {
    *reads = XFORM_ROOT_READS.load(Ordering::Relaxed);
    *hits = XFORM_ROOT_HITS.load(Ordering::Relaxed);
    *writes = XFORM_ROOT_WRITES.load(Ordering::Relaxed);
    *sorts = XFORM_FULL_SORTS.load(Ordering::Relaxed);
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
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftError> {
    let (mut part, mut eb) = (ptr::null_mut(), SiftErrBuf::default());
    let st = unsafe { sift_r3_part_open(rel, header_blk, part_gen, 0, &mut part, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(part)
}
pub(crate) fn part_blocks_raw_try(
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<(*mut CExtent, c_int), SiftError> {
    let (mut n, mut exts) = (0, ptr::null_mut());
    unsafe { sift_r3_part_blocks(part, &mut n, &mut exts) }?;
    Ok((exts, n))
}
pub(crate) fn read_sec_raw_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> Result<(*mut c_void, u64), SiftError> {
    let (mut len, mut raw) = (0u64, ptr::null_mut());
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_f2d_part_read_sec_try(rel, part, tag, &mut len, &mut raw, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok((raw, len))
}
pub(crate) fn read_meta_dir_try(
    rel: *mut HostRel,
    meta_buf: &mut [u8; 512],
) -> Result<(u64, u32, u32, u64), SiftError> {
    let mp = meta_buf.as_mut_ptr();
    unsafe {
        pg_try_void(move || sift_f2v_meta_read(rel, mp))?;
        let mver = *mp.add(56).cast::<u64>();
        let (mut nscopes, mut dir_blk, mut dir_gen) = (0u32, 0u32, 0u64);
        sift_xform_pg_meta_dir_fields(mp.cast(), &mut nscopes, &mut dir_blk, &mut dir_gen);
        Ok((mver, nscopes, dir_blk, dir_gen))
    }
}
pub(crate) fn find_lineage_ref_try(
    rel: *mut HostRel,
    meta_buf: *const u8,
) -> Result<Option<CSiftManifestScopeRef>, SiftError> {
    unsafe {
        let mut sref: CSiftManifestScopeRef = FromZeros::new_zeroed();
        let sp = &raw mut sref;
        let found = pg_try(move || sift_transform_find_lineage_ref(rel, meta_buf.cast(), sp))?;
        Ok(found.then_some(sref))
    }
}
pub(crate) fn with_scratch_mcxt<T, F>(name: *const c_char, f: F) -> Result<T, SiftError>
where
    F: FnOnce(*mut HostMemCtx) -> Result<T, SiftError>,
{
    unsafe {
        let caller = sift_f2d_current_mcxt();
        let mut eb = SiftErrBuf::default();
        let cx = sift_f2d_mcxt_create(caller, name, &mut eb);
        if cx.is_null() {
            return Err(err_from_buf(SiftStatus::ErrHostPropagate, &eb));
        }
        sift_f2d_mcxt_switch(cx);
        let res = f(caller);
        sift_f2d_mcxt_switch(caller);
        sift_f2d_mcxt_delete(cx);
        res
    }
}
pub(crate) fn rcache_install_or_invalidate(
    rel: *mut HostRel,
    sref: &CSiftManifestScopeRef,
    raw: *mut u8,
    raw_len: u64,
) {
    unsafe {
        if !raw.is_null() {
            let _ = rcache_install_try(RcacheInstallTryArgs {
                rel,
                scope_dir_gen: 0,
                scope_dir_blk: INVALID_BLOCK_NUMBER,
                sref,
                raw: raw.cast(),
                raw_len,
                root_ext: ptr::null(),
                nroot_ext: 0,
                pin_out: ptr::null_mut(),
            });
            pg_free(raw);
        } else {
            let mut loc = CRelFileLocator::default();
            sift_f2d_rel_locator(rel, &mut loc);
            sift_transform_root_cache_invalidate(&loc);
        }
    }
}
fn guard_bool<F>(ok_out: *mut bool, err: &mut SiftErrBuf, f: F) -> SiftStatus
where
    F: FnOnce() -> Result<bool, SiftError>,
{
    unsafe {
        {
            let _f = || {
                let ok = f()?;
                *ok_out = ok;
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
unsafe extern "C" fn rcache_oldest_cb(_ctx: *mut c_void) -> u64 {
    unsafe {
        sift_xform_pg_visit(22);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return u64::MAX;
        }
        pg_global::result_out(u64::MAX, |t| sift_rs_rcache_oldest(t))
    }
}
unsafe extern "C" fn rcache_evict_one_cb(_ctx: *mut c_void) -> bool {
    unsafe {
        sift_xform_pg_visit(23);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return false;
        }
        pg_global::result_out(false, |e| sift_rs_rcache_evict_one(e))
    }
}
unsafe extern "C" fn rcache_bytes_cb(_ctx: *mut c_void) -> usize {
    unsafe {
        sift_xform_pg_visit(24);
        if !RCACHE_REGISTERED.with(Cell::get) {
            return 0;
        }
        pg_global::result_out(0usize, |b| sift_rs_rcache_bytes(b))
    }
}
fn ensure_root_cache() {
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
    unsafe {
        sift_xform_pg_cache_counted(true);
        note_root_hit();
        sift_xform_pg_attach_pin(out, pin_id);
    }
}
struct RcacheLookupRefInnerArgs<'a0> {
    loc: &'a0 CRelFileLocator,
    header_blk: u32,
    meta_gen: u64,
    update_dir: bool,
    dir_gen: u64,
    dir_blk: u32,
    out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
}
unsafe fn rcache_lookup_ref_inner(
    RcacheLookupRefInnerArgs {
        loc,
        header_blk,
        meta_gen,
        update_dir,
        dir_gen,
        dir_blk,
        out,
        ext_out,
        next_out,
    }: RcacheLookupRefInnerArgs<'_>,
) -> Result<bool, SiftError> {
    let (mut pin_id, mut hit, tick) = (0u64, false, sift_cache_tick());
    unsafe {
        sift_rs_rcache_lookup_ref(SiftRsRcacheLookupRefArgs {
            locator: loc,
            header_blk,
            meta_gen,
            update_dir,
            scope_dir_gen: dir_gen,
            scope_dir_blk: dir_blk,
            tick,
            view_out: out,
            ext_out,
            next_out,
            pin_id_out: &mut pin_id,
            hit_out: &mut hit,
        })
    }?;
    if hit {
        attach_pin_hit(out, pin_id);
    }
    Ok(hit)
}
pub(crate) unsafe fn parse_root_bytes_try(
    raw: *mut c_void,
    len: u64,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    let (mut rc, mut ver) = (0, 0u16);
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        *out = FromZeros::new_zeroed();
        sift_rs_xform_parse_root(raw.cast(), len, out, &mut rc, &mut ver, &mut eb)
    };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    if rc == 1 {
        return Ok(false);
    }
    if rc != 0 {
        return Err(root_parse_err(rc, ver));
    }
    Ok(true)
}
pub(crate) struct RcacheLookupTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) meta_buf: *const u8,
    pub(crate) nscopes: u32,
    pub(crate) dir_blk: u32,
    pub(crate) dir_gen: u64,
    pub(crate) ref_out: *mut CSiftManifestScopeRef,
    pub(crate) out: *mut CSiftTransformRootView,
    pub(crate) ext_out: *mut *mut CExtent,
    pub(crate) next_out: *mut c_int,
    pub(crate) found_ref_out: &'a0 mut bool,
}
pub(crate) unsafe fn rcache_lookup_try(
    RcacheLookupTryArgs {
        rel,
        meta_buf,
        nscopes,
        dir_blk,
        dir_gen,
        ref_out,
        out,
        ext_out,
        next_out,
        found_ref_out,
    }: RcacheLookupTryArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        *found_ref_out = false;
        sift_pg_base::guard::write_opt(ext_out, ptr::null_mut());
        sift_pg_base::guard::write_opt(next_out, 0);
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        if nscopes == 0 || dir_blk == INVALID_BLOCK_NUMBER {
            sift_transform_root_cache_invalidate(&loc);
            return Ok(false);
        }
        let (mut pin_id, mut hit) = (0u64, false);
        let tick = sift_cache_tick();
        sift_rs_rcache_lookup_fast(SiftRsRcacheLookupFastArgs {
            locator: &loc,
            scope_dir_gen: dir_gen,
            scope_dir_blk: dir_blk,
            tick,
            ref_out,
            view_out: out,
            ext_out,
            next_out,
            pin_id_out: &mut pin_id,
            hit_out: &mut hit,
        })?;
        if hit {
            *found_ref_out = true;
            attach_pin_hit(out, pin_id);
            return Ok(true);
        }
        let Some(sref) = find_lineage_ref_try(rel, meta_buf)? else {
            sift_transform_root_cache_invalidate(&loc);
            return Ok(false);
        };
        *found_ref_out = true;
        sift_pg_base::guard::write_opt(ref_out, sref);
        if rcache_lookup_ref_inner(RcacheLookupRefInnerArgs {
            loc: &loc,
            header_blk: sref.header_blk,
            meta_gen: sref.meta_gen,
            update_dir: true,
            dir_gen,
            dir_blk,
            out,
            ext_out,
            next_out,
        })? {
            return Ok(true);
        }
        sift_xform_pg_cache_counted(false);
        Ok(false)
    }
}
pub(crate) unsafe fn rcache_lookup_part_try(
    rel: *mut HostRel,
    header_blk: u32,
    meta_gen: u64,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        rcache_lookup_ref_inner(RcacheLookupRefInnerArgs {
            loc: &loc,
            header_blk,
            meta_gen,
            update_dir: false,
            dir_gen: 0,
            dir_blk: INVALID_BLOCK_NUMBER,
            out,
            ext_out: ptr::null_mut(),
            next_out: ptr::null_mut(),
        })
    }
}
pub(crate) struct RcacheInstallTryArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) scope_dir_gen: u64,
    pub(crate) scope_dir_blk: u32,
    pub(crate) sref: *const CSiftManifestScopeRef,
    pub(crate) raw: *const c_void,
    pub(crate) raw_len: u64,
    pub(crate) root_ext: *const CExtent,
    pub(crate) nroot_ext: c_int,
    pub(crate) pin_out: *mut CSiftTransformRootView,
}
pub(crate) unsafe fn rcache_install_try(
    RcacheInstallTryArgs {
        rel,
        scope_dir_gen,
        scope_dir_blk,
        sref,
        raw,
        raw_len,
        root_ext,
        nroot_ext,
        pin_out,
    }: RcacheInstallTryArgs,
) -> Result<bool, SiftError> {
    unsafe {
        sift_xform_pg_visit(26);
        if raw.is_null() || (raw_len as usize) < size_of::<CSiftTransformRoot>() {
            return Ok(false);
        }
        ensure_root_cache();
        let mut est = 0usize;
        sift_rs_rcache_est_bytes(raw_len, nroot_ext, &mut est)?;
        let _ = sift_cache_room(est);
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        let limit = sift_cache_limit_bytes();
        let tick = sift_cache_tick();
        let (mut pin_id, mut rc, mut ver) = (0u64, 0, 0u16);
        sift_rs_rcache_install(SiftRsRcacheInstallArgs {
            locator: &loc,
            scope_dir_gen,
            scope_dir_blk,
            sref,
            raw: raw.cast(),
            raw_len,
            root_ext,
            nroot_ext,
            limit_bytes: limit,
            tick,
            want_pin: !pin_out.is_null(),
            view_out: pin_out,
            pin_id_out: &mut pin_id,
            rc_out: &mut rc,
            ver_out: &mut ver,
        })?;
        if rc == 1 {
            return Ok(false);
        }
        if rc != 0 {
            return Err(root_parse_err(rc, ver));
        }
        if !pin_out.is_null() && pin_id != 0 {
            sift_xform_pg_attach_pin(pin_out, pin_id);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn read_root_try(
    rel: *mut HostRel,
    out: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    unsafe {
        *out = FromZeros::new_zeroed();
        let mut meta_buf = [0u8; 512];
        let (_, nscopes, dir_blk, dir_gen) = read_meta_dir_try(rel, &mut meta_buf)?;
        let (mut sref, mut found_ref) = (CSiftManifestScopeRef::default(), false);
        if rcache_lookup_try(RcacheLookupTryArgs {
            rel,
            meta_buf: meta_buf.as_ptr(),
            nscopes,
            dir_blk,
            dir_gen,
            ref_out: &mut sref,
            out,
            ext_out: ptr::null_mut(),
            next_out: ptr::null_mut(),
            found_ref_out: &mut found_ref,
        })? {
            return Ok(true);
        }
        if !found_ref {
            return Ok(false);
        }
        with_scratch_mcxt(c"sift transform root part".as_ptr(), |caller| {
            let part = open_part_try(rel, sref.header_blk, sref.meta_gen)?;
            let (raw, len) = read_sec_raw_try(rel, part, SEC_TRANSFORM_EVENT)?;
            let (ext, next) = part_blocks_raw_try(part)?;
            sift_f2d_mcxt_switch(caller);
            note_root_read();
            rcache_install_try(RcacheInstallTryArgs {
                rel,
                scope_dir_gen: dir_gen,
                scope_dir_blk: dir_blk,
                sref: &sref,
                raw,
                raw_len: len,
                root_ext: ext,
                nroot_ext: next,
                pin_out: out,
            })
        })
    }
}
pub unsafe fn sift_transform_root_pin_release(cache_pin: *mut c_void) {
    unsafe {
        let id = sift_xform_pg_take_pin_id(cache_pin);
        if id == 0 {
            return;
        }
        let tick = sift_cache_tick();
        pg_global::result(|| sift_rs_rcache_pin_release(id, tick));
    }
}
pub unsafe fn sift_transform_root_cache_repoint(
    rel: *mut HostRel,
    old_ref: *const CSiftManifestScopeRef,
    new_ref: *const CSiftManifestScopeRef,
) {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        pg_result(rel, || sift_rs_rcache_repoint(&loc, old_ref, new_ref));
    }
}
pub unsafe extern "C" fn sift_transform_read_root(
    rel: *mut HostRel,
    out: *mut CSiftTransformRootView,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            guard_bool(ok, eb, || read_root_try(rel, out))
        })
    }
}
pub unsafe extern "C" fn sift_transform_root_free(v: *mut CSiftTransformRootView) {
    if v.is_null() {
        return;
    }
    unsafe {
        if !(*v).cache_pin.is_null() {
            sift_transform_root_pin_release((*v).cache_pin);
        }
        if !(*v).backing.is_null() {
            pg_free((*v).backing);
        }
        *v = FromZeros::new_zeroed();
    }
}
