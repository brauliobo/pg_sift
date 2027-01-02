use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{
    CExtent, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_create, sift_f2d_mcxt_delete,
};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::xform::root_cache::{
    self, CSiftManifestScopeRef, CSiftTransformRoot, CSiftTransformRootView, RootHit,
    sift_transform_root_cache_invalidate,
};
use crate::f2::storage::part::base::format_exports::sift_r3_part_open;
use crate::storage::compact::runner::pg_leaves::TransformRootPin;
use crate::storage::compact::runner::pg_try::pg_try;
use crate::storage::compact::runner::xform_lineage_api::sift_xform_pg_visit;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::root_cache::{RootCache, RootPinId};
use sift_f2_compact::xform_wire::RootParseErr;
use sift_f2_compact::xform_wire::parse_root_bytes_layout;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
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
use crate::f2::storage::compact::runner::f2cv_op::{sift_xform_pg_cache_counted, sift_xform_pg_cache_register};
use crate::storage::compact::runner::pg_leaves::sift_transform_find_lineage_ref;
use crate::storage::compact::runner::pg_leaves::{sift_xform_pg_attach_pin, sift_xform_pg_take_pin_id};
pub(crate) use crate::storage::root::rel::meta_ops::read_meta_inner as read_meta_dir_try;
#[cfg(feature = "testing")]
pub fn sift_xform_test_stats_take(reset: bool, reads: &mut u64, hits: &mut u64, writes: &mut u64, sorts: &mut u64) {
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
pub fn sift_xform_test_stats_restore(reads: u64, hits: u64) {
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
pub(crate) fn with_open_part<T>(
    rel: &HostRel,
    header_blk: u32,
    part_gen: u64,
    read: impl for<'a> FnOnce(PartViewRef<'a>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut part = { sift_r3_part_open(rel, header_blk, part_gen, 0) }?;
    read(unsafe { sift_pg_col::host::types::OpenPart::borrow(ptr::from_mut(&mut *part))? }.into())
}
pub(crate) fn find_lineage_ref_try(
    rel: &HostRel,
    meta_buf: &SiftColMetaPageData,
) -> Result<Option<CSiftManifestScopeRef>, SiftError> {
    unsafe {
        let mut sref: CSiftManifestScopeRef = sift_pg_base::zero::FromZeros::new_zeroed();
        let sp = &raw mut sref;
        let found = pg_try(move || sift_transform_find_lineage_ref(rel.as_ptr(), meta_buf, sp))?;
        Ok(found.then_some(sref))
    }
}
pub(crate) fn with_scratch_mcxt<T, F>(name: &core::ffi::CStr, f: F) -> Result<T, SiftError>
where
    F: FnOnce(&HostMemCtx) -> Result<T, SiftError>,
{
    unsafe {
        let caller = sift_f2d_current_mcxt();
        let cx = sift_f2d_mcxt_create(caller.as_ref(), name)?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = f(&*caller);
        drop(_mcxt);
        sift_f2d_mcxt_delete(cx);
        res
    }
}
pub(crate) fn rcache_install_or_invalidate(rel: &HostRel, sref: &CSiftManifestScopeRef, wire: &[u8]) {
    if wire.is_empty() {
        sift_transform_root_cache_invalidate(&rel.locator());
    } else {
        crate::storage::common::or_raise(rcache_install_try(rel, 0, INVALID_BLOCK_NUMBER, sref, wire, &[], None));
    }
}
pub(super) unsafe extern "C" fn rcache_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_xform_pg_visit(22);
    if RCACHE_REGISTERED.with(Cell::get) {
        unsafe {
            pg_global::result_out(u64::MAX, |t| {
                *t = root_cache::oldest();
                Ok(())
            })
        }
    } else {
        u64::MAX
    }
}
pub(super) unsafe extern "C" fn rcache_evict_one_cb(_ctx: *mut c_void) -> bool {
    sift_xform_pg_visit(23);
    RCACHE_REGISTERED.with(Cell::get)
        && unsafe {
            pg_global::result_out(false, |e| {
                *e = root_cache::evict_one();
                Ok(())
            })
        }
}
pub(super) unsafe extern "C" fn rcache_bytes_cb(_ctx: *mut c_void) -> usize {
    sift_xform_pg_visit(24);
    if RCACHE_REGISTERED.with(Cell::get) {
        unsafe {
            pg_global::result_out(0, |b| {
                *b = root_cache::bytes();
                Ok(())
            })
        }
    } else {
        0
    }
}
fn ensure_root_cache() {
    {
        sift_xform_pg_visit(25);
        if !RCACHE_REGISTERED.with(Cell::get) {
            sift_xform_pg_cache_register();
            RCACHE_REGISTERED.with(|c| c.set(true));
        }
    }
}
fn parse_error(error: RootParseErr) -> Result<bool, SiftError> {
    match error {
        RootParseErr::NotRoot => Ok(false),
        RootParseErr::UnsupportedVersion(ver) => {
            Err(corrupt_err(format!("The transformation log root has unsupported version {ver}.")))
        }
        RootParseErr::Truncated => Err(corrupt_err("The transformation log root is truncated.")),
        RootParseErr::InvalidLength => Err(corrupt_err("The transformation log root has invalid length.")),
    }
}

fn attach(mut hit: RootHit, out: &mut CSiftTransformRootView, cached: bool) -> Result<(), SiftError> {
    if cached {
        sift_xform_pg_cache_counted(true);
        note_root_hit();
    }
    if let Err(error) = sift_xform_pg_attach_pin(&mut hit.view, hit.pin.0) {
        root_cache::release(hit.pin, (crate::host::bindings().crt.sift_cache_tick)());
        return Err(error);
    }
    *out = hit.view;
    Ok(())
}

pub(crate) fn parse_root_bytes_try(
    raw: Option<sift_pg_base::pg::PgSlice<'_, u8>>,
) -> Result<Option<CSiftTransformRootView>, SiftError> {
    let Some(raw) = raw else { return Ok(None) };
    match parse_root_bytes_layout(&raw) {
        Ok(layout) => {
            let mut view = crate::storage::compact::xform::root_view(&raw, layout);
            view.backing = raw.into_raw().cast();
            Ok(Some(view))
        }
        Err(error) => {
            parse_error(error)?;
            Ok(None)
        }
    }
}

pub(crate) fn rcache_lookup_try(
    rel: &HostRel,
    meta: &SiftColMetaPageData,
    out: &mut CSiftTransformRootView,
    extents: Option<&mut Vec<CExtent>>,
) -> Result<(Option<CSiftManifestScopeRef>, bool), SiftError> {
    let loc = rel.locator();
    let (nscopes, dir_blk, dir_gen) = (meta.nscopes, meta.scope_dir_blk, meta.scope_dir_gen);
    if nscopes == 0 || dir_blk == INVALID_BLOCK_NUMBER {
        sift_transform_root_cache_invalidate(&loc);
        return Ok((None, false));
    }
    let copy = extents.is_some();
    let mut hit = if let Some(hit) =
        root_cache::lookup_fast(&loc, dir_gen, dir_blk, (crate::host::bindings().crt.sift_cache_tick)(), copy)
    {
        hit
    } else {
        let Some(scope) = find_lineage_ref_try(rel, meta)? else {
            sift_transform_root_cache_invalidate(&loc);
            return Ok((None, false));
        };
        let Some(hit) = root_cache::lookup_ref(
            &loc,
            scope.header_blk,
            scope.meta_gen,
            Some((dir_gen, dir_blk)),
            (crate::host::bindings().crt.sift_cache_tick)(),
            copy,
        ) else {
            sift_xform_pg_cache_counted(false);
            return Ok((Some(scope), false));
        };
        RootHit { scope, ..hit }
    };
    if let Some(extents) = extents {
        *extents = core::mem::take(&mut hit.extents);
    }
    let scope = hit.scope;
    attach(hit, out, true)?;
    Ok((Some(scope), true))
}

pub(crate) fn rcache_lookup_part_try(
    rel: &HostRel,
    header_blk: u32,
    meta_gen: u64,
    out: &mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    let Some(hit) = root_cache::lookup_ref(
        &rel.locator(),
        header_blk,
        meta_gen,
        None,
        (crate::host::bindings().crt.sift_cache_tick)(),
        false,
    ) else {
        return Ok(false);
    };
    attach(hit, out, true)?;
    Ok(true)
}

pub(crate) fn rcache_install_try(
    rel: &HostRel,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    sref: &CSiftManifestScopeRef,
    raw: &[u8],
    extents: &[CExtent],
    pin_out: Option<&mut CSiftTransformRootView>,
) -> Result<bool, SiftError> {
    sift_xform_pg_visit(26);
    if raw.len() < size_of::<CSiftTransformRoot>() {
        return Ok(false);
    }
    ensure_root_cache();
    let est = RootCache::estimate_entry_bytes(raw.len(), extents.len());
    unsafe { (crate::host::bindings().crt.sift_cache_room)(est) };
    match root_cache::install(
        &rel.locator(),
        scope_dir_gen,
        scope_dir_blk,
        sref,
        raw,
        extents,
        (crate::host::bindings().crt.sift_cache_limit_bytes)(),
        (crate::host::bindings().crt.sift_cache_tick)(),
        pin_out.is_some(),
    ) {
        Ok(Some(hit)) => {
            attach(hit, pin_out.ok_or_else(|| SiftError::invariant("unrequested root cache pin"))?, false)?
        }
        Ok(None) => (),
        Err(error) => return parse_error(error),
    }
    Ok(true)
}

pub(crate) fn read_root_try(rel: &HostRel, out: &mut CSiftTransformRootView) -> Result<bool, SiftError> {
    *out = CSiftTransformRootView::default();
    let meta = read_meta_dir_try(rel)?;
    let (scope, hit) = rcache_lookup_try(rel, &meta, out, None)?;
    if hit {
        return Ok(true);
    }
    let Some(sref) = scope else { return Ok(false) };
    with_scratch_mcxt(c"sift transform root part", |caller| {
        with_open_part(rel, sref.header_blk, sref.meta_gen, |part| {
            note_root_read();
            let Some(section) = part.section(SEC_TRANSFORM_EVENT) else { return Ok(false) };
            let raw = section.read(rel)?;
            let ext = part.blocks();
            // SAFETY: the section lives in the scratch context until installation has copied it.
            unsafe {
                let _caller_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(caller.as_ptr());
                rcache_install_try(rel, meta.scope_dir_gen, meta.scope_dir_blk, &sref, &*raw, &ext, Some(out))
            }
        })
    })
}
pub(crate) fn sift_transform_root_pin_release(cache_pin: Option<&mut TransformRootPin>) {
    let id = sift_xform_pg_take_pin_id(cache_pin);
    if id != 0 {
        let tick = (crate::host::bindings().crt.sift_cache_tick)();
        unsafe {
            pg_global::result(|| {
                root_cache::release(RootPinId(id), tick);
                Ok(())
            })
        };
    }
}
pub fn sift_transform_root_cache_repoint(
    rel: &HostRel,
    old_ref: &CSiftManifestScopeRef,
    new_ref: &CSiftManifestScopeRef,
) {
    root_cache::repoint(&rel.locator(), old_ref, new_ref);
}
pub unsafe extern "C" fn sift_transform_read_root(rel: *mut HostRel, out: *mut CSiftTransformRootView) -> bool {
    unsafe {
        pg_result_out(rel, false, |ok| {
            *ok = read_root_try(&*rel, &mut *out)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_transform_root_free(v: *mut CSiftTransformRootView) {
    let Some(vr) = (unsafe { v.as_mut() }) else {
        return;
    };
    if !vr.cache_pin.is_null() {
        unsafe { sift_transform_root_pin_release(vr.cache_pin.cast::<TransformRootPin>().as_mut()) };
    }
    if !vr.backing.is_null() {
        unsafe { pg_free(vr.backing) };
    }
    *vr = sift_pg_base::zero::FromZeros::new_zeroed();
}
