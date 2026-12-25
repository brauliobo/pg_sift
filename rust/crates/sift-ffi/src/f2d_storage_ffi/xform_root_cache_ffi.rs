//! FFI bridge for `sift-f2-compact::root_cache::RootCache`
//! backing `src/col/f2/compact/transform_root_cache.c`.

use crate::f2d_storage_ffi::compact_visit;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_compact::visit::CompactVisit;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::root_cache::{
    CacheExtent, PinnedRootRef, RelLocator, RootCache, RootPinId, ScopeRefKey,
};
use sift_f2_compact::xform_wire::RootParseErr;

use crate::f2d_storage_ffi::abi::{CExtent, CRelFileLocator, INVALID_BLOCK_NUMBER, pg_alloc};
use crate::f2d_storage_ffi::{invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

pub use sift_abi::ffi::CSiftManifestScopeRef;

/// C-ABI mirror of `SiftTransformRoot` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformRoot {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub next_seq: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub by_output_blk: u32,
    pub by_sequence_blk: u32,
    pub directory_gen: u64,
}

/// C-ABI mirror of `SiftTransformDirHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformDirHdr {
    pub ndir: u32,
    pub nout_idx: u32,
    pub retired_seq: u64,
}

/// C-ABI mirror of `SiftTransformDirEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformDirEntry {
    pub seq: u64,
    pub event_gen: u64,
    pub header_blk: u32,
    pub flags: u32,
    pub manifest_after: u64,
}

/// C-ABI mirror of `SiftTransformOutEntry` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformOutEntry {
    pub out_gen: u64,
    pub dir_idx: u32,
    pub dst_idx: u32,
}

/// C-ABI mirror of `SiftTransformRootView` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformRootView {
    pub root: CSiftTransformRoot,
    pub dir_hdr: CSiftTransformDirHdr,
    pub dir: *const CSiftTransformDirEntry,
    pub out_idx: *const CSiftTransformOutEntry,
    pub backing: *mut c_void,
    pub cache_pin: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CSiftManifestScopeRef>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformRoot>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftTransformDirHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformDirEntry>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftTransformOutEntry>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformRootView>() == 96);

thread_local! {
    static ROOT_CACHE: RefCell<RootCache> = RefCell::new(RootCache::new());
}

#[inline]
fn to_locator(loc: &CRelFileLocator) -> RelLocator {
    RelLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

#[inline]
fn to_scope_key(r: &CSiftManifestScopeRef) -> ScopeRefKey {
    ScopeRefKey {
        scope_ord: r.scope_ord,
        flags: r.flags,
        pad: r.pad,
        header_blk: r.header_blk,
        meta_gen: r.meta_gen,
    }
}

#[inline]
fn from_scope_key(r: &ScopeRefKey) -> CSiftManifestScopeRef {
    CSiftManifestScopeRef {
        scope_ord: r.scope_ord,
        flags: r.flags,
        pad: r.pad,
        header_blk: r.header_blk,
        meta_gen: r.meta_gen,
    }
}

/// Writes `PinnedRootRef` fields into `out` and optionally copies cached extents via `pg_alloc`.
///
/// # Safety
/// `out` must be null or writable. `ext_out`/`next_out` must be null or writable.
unsafe fn write_pinned_outputs(
    pinned: &PinnedRootRef<'_>,
    ref_out: *mut CSiftManifestScopeRef,
    view_out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    pin_id_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    compact_visit(CompactVisit::PinRootEntry);
    if !ref_out.is_null() {
        // SAFETY: `ref_out` is non-null and writable.
        unsafe { *ref_out = from_scope_key(pinned.scope_ref) };
    }
    if !pin_id_out.is_null() {
        // SAFETY: `pin_id_out` is non-null and writable.
        unsafe { *pin_id_out = pinned.pin_id.0 };
    }
    if !ext_out.is_null() && !next_out.is_null() {
        compact_visit(CompactVisit::CopyExtIfWanted);
        if !pinned.extents.is_empty() {
            let n = pinned.extents.len();
            let bytes = n * core::mem::size_of::<CExtent>();
            // SAFETY: allocates `n` `CExtent` entries in caller PG memory context.
            let dst = unsafe { pg_alloc(ptr::null_mut(), bytes, false) }.cast::<CExtent>();
            if dst.is_null() {
                return Err(oom_err());
            }
            for (i, e) in pinned.extents.iter().enumerate() {
                // SAFETY: `i < n` within allocated buffer.
                unsafe {
                    *dst.add(i) = CExtent {
                        start: e.start,
                        nblocks: e.nblocks,
                    };
                }
            }
            // SAFETY: `ext_out` and `next_out` are non-null and writable.
            unsafe {
                *ext_out = dst;
                *next_out = n as c_int;
            }
        } else {
            // SAFETY: `ext_out` and `next_out` are non-null and writable.
            unsafe {
                *ext_out = ptr::null_mut();
                *next_out = 0;
            }
        }
    }
    if !view_out.is_null() {
        let base = pinned.raw.as_ptr();
        let l = pinned.layout;
        // SAFETY: `parse_root_bytes_layout` verified bounds for header, dir, and out_idx in `raw`.
        unsafe {
            let mut root = CSiftTransformRoot::default();
            ptr::copy_nonoverlapping(
                base,
                ptr::addr_of_mut!(root).cast::<u8>(),
                core::mem::size_of::<CSiftTransformRoot>(),
            );
            let mut dir_hdr = CSiftTransformDirHdr::default();
            ptr::copy_nonoverlapping(
                base.add(core::mem::size_of::<CSiftTransformRoot>()),
                ptr::addr_of_mut!(dir_hdr).cast::<u8>(),
                core::mem::size_of::<CSiftTransformDirHdr>(),
            );
            let dir = if l.ndir > 0 {
                base.add(l.dir_off).cast::<CSiftTransformDirEntry>()
            } else {
                ptr::null()
            };
            let out_idx = if l.nout_idx > 0 {
                base.add(l.out_idx_off).cast::<CSiftTransformOutEntry>()
            } else {
                ptr::null()
            };
            *view_out = CSiftTransformRootView {
                root,
                dir_hdr,
                dir,
                out_idx,
                backing: ptr::null_mut(),
                cache_pin: ptr::null_mut(),
            };
        }
    }
    Ok(())
}

/// Returns the oldest evictable tick in the per-backend `RootCache`.
///
/// # Safety
/// `tick_out` must be writable.
pub(crate) unsafe extern "C" fn sift_rs_rcache_oldest(
    tick_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if tick_out.is_null() {
            return Err(invalid_err("null tick_out"));
        }
        let oldest = ROOT_CACHE.with(|c| c.borrow().oldest_evictable_tick());
        // SAFETY: `tick_out` is non-null.
        unsafe { *tick_out = oldest };
        Ok(())
    })
}

/// Evicts the oldest unpinned entry from the per-backend `RootCache`.
///
/// # Safety
/// `evicted_out` must be writable.
pub(crate) unsafe extern "C" fn sift_rs_rcache_evict_one(
    evicted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if evicted_out.is_null() {
            return Err(invalid_err("null evicted_out"));
        }
        let evicted = ROOT_CACHE.with(|c| c.borrow_mut().evict_one());
        // SAFETY: `evicted_out` is non-null.
        unsafe { *evicted_out = evicted };
        Ok(())
    })
}

/// Returns total cached bytes in the per-backend `RootCache`.
///
/// # Safety
/// `bytes_out` must be writable.
pub(crate) unsafe extern "C" fn sift_rs_rcache_bytes(
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if bytes_out.is_null() {
            return Err(invalid_err("null bytes_out"));
        }
        let bytes = ROOT_CACHE.with(|c| c.borrow().total_bytes());
        // SAFETY: `bytes_out` is non-null.
        unsafe { *bytes_out = bytes };
        Ok(())
    })
}

/// Releases one pin on a cached `TransformRoot` entry.
///
/// # Safety
/// Always safe to call with any `pin_id` and `tick`.
pub(crate) unsafe extern "C" fn sift_rs_rcache_pin_release(
    pin_id: u64,
    tick: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        ROOT_CACHE.with(|c| c.borrow_mut().release_pin(RootPinId(pin_id), tick));
        Ok(())
    })
}

/// Direct C-ABI export of `sift_transform_root_cache_invalidate` (`transform_root_cache.c`).
///
/// # Safety
/// `locator` may be null or a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_root_cache_invalidate(locator: *const CRelFileLocator) {
    if !locator.is_null() {
        // SAFETY: `locator` is non-null.
        let loc = to_locator(unsafe { &*locator });
        ROOT_CACHE.with(|c| c.borrow_mut().invalidate(loc));
    }
}

/// Repoints a cached entry after a root relocation, or invalidates on mismatch.
///
/// # Safety
/// `locator`, `old_ref`, and `new_ref` must be non-null valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rcache_repoint(
    locator: *const CRelFileLocator,
    old_ref: *const CSiftManifestScopeRef,
    new_ref: *const CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if locator.is_null() || old_ref.is_null() || new_ref.is_null() {
            return Err(invalid_err("null repoint arg"));
        }
        // SAFETY: pointers validated non-null above.
        let (loc, oref, nref) = unsafe { (&*locator, &*old_ref, &*new_ref) };
        ROOT_CACHE.with(|c| {
            c.borrow_mut().repoint(
                to_locator(loc),
                oref.header_blk,
                oref.meta_gen,
                to_scope_key(nref),
                INVALID_BLOCK_NUMBER,
            );
        });
        Ok(())
    })
}

/// Fast-path cache lookup by `(locator, scope_dir_gen, scope_dir_blk)`.
///
/// # Safety
/// Output pointers must be valid or null where optional.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_rcache_lookup_fast(
    locator: *const CRelFileLocator,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    tick: u64,
    ref_out: *mut CSiftManifestScopeRef,
    view_out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    pin_id_out: *mut u64,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if locator.is_null() || hit_out.is_null() {
            return Err(invalid_err("null lookup_fast arg"));
        }
        // SAFETY: `locator` is non-null.
        let loc = to_locator(unsafe { &*locator });
        ROOT_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if let Some(pinned) = cache.lookup_fast(loc, scope_dir_gen, scope_dir_blk, tick) {
                // SAFETY: caller-provided output pointers.
                unsafe {
                    write_pinned_outputs(&pinned, ref_out, view_out, ext_out, next_out, pin_id_out)?
                };
                // SAFETY: `hit_out` is non-null.
                unsafe { *hit_out = true };
            } else {
                // SAFETY: `hit_out` is non-null.
                unsafe { *hit_out = false };
            }
            Ok(())
        })
    })
}

/// Secondary cache lookup by `(locator, header_blk, meta_gen)`.
///
/// # Safety
/// Output pointers must be valid or null where optional.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_rcache_lookup_ref(
    locator: *const CRelFileLocator,
    header_blk: u32,
    meta_gen: u64,
    update_dir: bool,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    tick: u64,
    view_out: *mut CSiftTransformRootView,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    pin_id_out: *mut u64,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if locator.is_null() || hit_out.is_null() {
            return Err(invalid_err("null lookup_ref arg"));
        }
        // SAFETY: `locator` is non-null.
        let loc = to_locator(unsafe { &*locator });
        let upd = if update_dir {
            Some((scope_dir_gen, scope_dir_blk))
        } else {
            None
        };
        ROOT_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if let Some(pinned) = cache.lookup_by_ref(loc, header_blk, meta_gen, upd, tick) {
                // SAFETY: caller-provided output pointers.
                unsafe {
                    write_pinned_outputs(
                        &pinned,
                        ptr::null_mut(),
                        view_out,
                        ext_out,
                        next_out,
                        pin_id_out,
                    )?
                };
                // SAFETY: `hit_out` is non-null.
                unsafe { *hit_out = true };
            } else {
                // SAFETY: `hit_out` is non-null.
                unsafe { *hit_out = false };
            }
            Ok(())
        })
    })
}

/// Computes estimated entry bytes for `sift_cache_room` before installing.
///
/// # Safety
/// `bytes_out` must be writable.
pub(crate) unsafe extern "C" fn sift_rs_rcache_est_bytes(
    raw_len: u64,
    nroot_ext: c_int,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if bytes_out.is_null() {
            return Err(invalid_err("null bytes_out"));
        }
        let est = RootCache::estimate_entry_bytes(raw_len as usize, nroot_ext.max(0) as usize);
        // SAFETY: `bytes_out` is non-null.
        unsafe { *bytes_out = est };
        Ok(())
    })
}

/// Validates and installs a `TransformRoot` byte slice into the per-backend `RootCache`.
///
/// `rc_out`: 0 = ok, 1 = bad magic/short, 2 = bad version (`*ver_out`), 3 = truncated, 4 = bad len.
///
/// # Safety
/// `locator`, `sref`, `rc_out`, `ver_out` must be valid; `raw` must hold `raw_len` bytes when non-null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_rcache_install(
    locator: *const CRelFileLocator,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    sref: *const CSiftManifestScopeRef,
    raw: *const u8,
    raw_len: u64,
    root_ext: *const CExtent,
    nroot_ext: c_int,
    limit_bytes: usize,
    tick: u64,
    want_pin: bool,
    view_out: *mut CSiftTransformRootView,
    pin_id_out: *mut u64,
    rc_out: *mut c_int,
    ver_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if locator.is_null() || sref.is_null() || rc_out.is_null() || ver_out.is_null() {
            return Err(invalid_err("null rcache_install arg"));
        }
        // SAFETY: `rc_out` and `ver_out` are non-null.
        unsafe {
            *rc_out = 0;
            *ver_out = 0;
        }
        if raw.is_null() || raw_len < core::mem::size_of::<CSiftTransformRoot>() as u64 {
            // SAFETY: `rc_out` is non-null.
            unsafe { *rc_out = 1 };
            return Ok(());
        }
        // SAFETY: `locator` and `sref` are non-null.
        let (loc, sr) = unsafe { (to_locator(&*locator), to_scope_key(&*sref)) };
        // SAFETY: `raw` is non-null with `raw_len` bytes.
        let raw_slice = unsafe { opt_slice(raw, raw_len as usize) };
        // SAFETY: `root_ext` holds `nroot_ext` entries when `nroot_ext > 0`.
        let ext_slice = unsafe { opt_slice(root_ext, nroot_ext.max(0) as usize) };
        let exts: Vec<CacheExtent> = ext_slice
            .iter()
            .map(|e| CacheExtent {
                start: e.start,
                nblocks: e.nblocks,
            })
            .collect();

        ROOT_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            match cache.install(
                loc,
                scope_dir_gen,
                scope_dir_blk,
                sr,
                raw_slice,
                &exts,
                limit_bytes,
                tick,
                want_pin,
            ) {
                Ok(Some(pinned)) => {
                    // SAFETY: caller output pointers.
                    unsafe {
                        write_pinned_outputs(
                            &pinned,
                            ptr::null_mut(),
                            view_out,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            pin_id_out,
                        )?;
                    }
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(RootParseErr::NotRoot) => {
                    // SAFETY: `rc_out` is non-null.
                    unsafe { *rc_out = 1 };
                    Ok(())
                }
                Err(RootParseErr::UnsupportedVersion(v)) => {
                    // SAFETY: `rc_out` and `ver_out` are non-null.
                    unsafe {
                        *rc_out = 2;
                        *ver_out = v;
                    }
                    Ok(())
                }
                Err(RootParseErr::Truncated) => {
                    // SAFETY: `rc_out` is non-null.
                    unsafe { *rc_out = 3 };
                    Ok(())
                }
                Err(RootParseErr::InvalidLength) => {
                    // SAFETY: `rc_out` is non-null.
                    unsafe { *rc_out = 4 };
                    Ok(())
                }
            }
        })
    })
}
