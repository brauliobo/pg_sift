//! Live C-ABI FFI exports replacing pure RDEP dirty-granule evaluation and build-view
//! packing in `src/col/f2/lookup/read_rdep.c`.

#[inline]
unsafe fn sift_derived_list_stamps_current(
    verdict: *mut c_void,
    lookup: *const SiftDerivedListPart,
    snap: *mut c_void,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_derived_list_stamps_current(
            verdict.cast(),
            lookup,
            snap,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_dirty_view, sift_derived_list_view_cache,
    sift_host_lookup_cache_reset_scratch,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_f2_derived::lookup::make_lookup_spec;
use sift_f2_part::rdep::{
    SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_part_l0_ffi::rdep_read::{
    SiftRdepBmCtx, sift_rdep_lookup_hash, sift_rdep_lookup_i64, sift_rdep_mark_bm,
};

use super::lookup_deps::{SiftDerivedListHdr, SiftDerivedListPart, SiftLookupDirtyView};
use super::preagg_decl::cstr_bytes;
#[cfg(feature = "testing")]
use super::sift_preagg_refresh_stats;

// Verified byte offsets in `SiftDerivedListPart` (408 bytes) and `SiftDerivedListBuildView` (280 bytes):
const DLP_OFF_RDEP_DATA: usize = 376;
const DLP_OFF_RDEP_LEN: usize = 384;

const VIEW_OFF_STAMPS: usize = 16;
const VIEW_STAMPS_SIZE: usize = 48;
const VIEW_OFF_PROBE: usize = 64;
const VIEW_OFF_PROBE_BYTES: usize = 72;
const VIEW_OFF_HEADER: usize = 80;
const VIEW_OFF_WHERE: usize = 248;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ViewPackMeta {
    stamps: [u8; VIEW_STAMPS_SIZE],
    header: SiftDerivedListHdr,
    probe_bytes: usize,
    where_bytes: usize,
}

/// Evaluates embedded RDEP postings for a derived-list part against `dirty` into a newly
/// host-allocated granule bitmap `*dirty_bm_out`.
///
/// # Safety
/// `dlp`, `dirty`, `dirty_bm_out`, and `nchanged_out` must match the C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_rdep_dirty_granules(
    dlp: *const SiftDerivedListPart,
    ng: u32,
    dirty: *const SiftLookupDirtyView,
    dirty_bm_out: *mut *mut u8,
    nchanged_out: *mut u32,
) -> bool {
    // SAFETY: `dirty_bm_out` and `nchanged_out` are writable per caller contract.
    unsafe {
        *dirty_bm_out = ptr::null_mut();
        *nchanged_out = 0;
    }
    if dlp.is_null() || dirty.is_null() || ng == 0 {
        return false;
    }
    // SAFETY: `dlp` is a valid 408-byte `SiftDerivedListPart`.
    let rdep_data = unsafe {
        dlp.cast::<u8>()
            .add(DLP_OFF_RDEP_DATA)
            .cast::<*const c_void>()
            .read()
    };
    if rdep_data.is_null() {
        return false;
    }
    // SAFETY: `dlp` is valid.
    let rdep_len = unsafe { dlp.cast::<u8>().add(DLP_OFF_RDEP_LEN).cast::<u64>().read() };
    // SAFETY: `dirty` is valid.
    let dv = unsafe { &*dirty };
    if !dv.entity_unchanged && (!dv.entity_exact || dv.entity_unkeyed_add) {
        return false;
    }
    if !dv.lookup_unchanged && !dv.lookup_exact {
        return false;
    }
    // SAFETY: `dlp` is valid.
    let p = unsafe { &*dlp };
    let spec64 = make_lookup_spec(
        p.hdr.lk_attr_attnum,
        p.hdr.lk_key_attnum[0],
        p.hdr.lk_key_attnum[1],
    );
    #[cfg(feature = "testing")]
    {
        // SAFETY: single-threaded PG backend stats struct.
        unsafe { sift_preagg_refresh_stats.rdep_payload_evals += 1 };
    }
    let bm_bytes = (ng as usize).div_ceil(8);
    // SAFETY: active PG memory context.
    let bm = unsafe { host_alloc_bytes(bm_bytes, true) };
    let mut ctx = SiftRdepBmCtx {
        bm,
        limit: ng,
        nset: 0,
    };
    // SAFETY: `rdep_data` covers `rdep_len` bytes; `ctx` is valid.
    unsafe {
        let _ = sift_rdep_lookup_i64(
            rdep_data,
            rdep_len,
            SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
            0,
            0,
            Some(sift_rdep_mark_bm),
            (&raw mut ctx).cast::<c_void>(),
        );
    }
    if !dv.entity_unchanged && dv.entity_ids.n > 0 && !dv.entity_ids.keys.is_null() {
        // SAFETY: `dv.entity_ids.keys` holds `dv.entity_ids.n` entries.
        let keys = unsafe { slice::from_raw_parts(dv.entity_ids.keys, dv.entity_ids.n as usize) };
        for &k in keys {
            // SAFETY: valid pointers.
            unsafe {
                let _ = sift_rdep_lookup_i64(
                    rdep_data,
                    rdep_len,
                    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
                    spec64,
                    k,
                    Some(sift_rdep_mark_bm),
                    (&raw mut ctx).cast::<c_void>(),
                );
            }
        }
    }
    if !dv.lookup_unchanged && dv.map_hashes.n > 0 && !dv.map_hashes.keys.is_null() {
        // SAFETY: `dv.map_hashes.keys` holds `dv.map_hashes.n` entries.
        let keys = unsafe { slice::from_raw_parts(dv.map_hashes.keys, dv.map_hashes.n as usize) };
        for &k in keys {
            // SAFETY: valid pointers.
            unsafe {
                let _ = sift_rdep_lookup_hash(
                    rdep_data,
                    rdep_len,
                    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                    spec64,
                    k as u64,
                    ptr::null(),
                    0,
                    Some(sift_rdep_mark_bm),
                    (&raw mut ctx).cast::<c_void>(),
                );
            }
        }
    }
    #[cfg(feature = "testing")]
    {
        // SAFETY: single-threaded PG backend stats struct.
        unsafe { sift_preagg_refresh_stats.logical_slices_changed += i64::from(ctx.nset) };
    }
    // SAFETY: `dirty_bm_out` and `nchanged_out` are writable.
    unsafe {
        *dirty_bm_out = ctx.bm;
        *nchanged_out = ctx.nset;
    }
    true
}

unsafe fn view_probe_and_where(base: *const u8) -> (usize, *const core::ffi::c_char, usize) {
    // SAFETY: verified offsets in `SiftDerivedListBuildView`.
    let probe_bytes = unsafe { base.add(VIEW_OFF_PROBE_BYTES).cast::<usize>().read() };
    // SAFETY: verified offset for `where` string pointer.
    let where_ptr = unsafe {
        base.add(VIEW_OFF_WHERE)
            .cast::<*const core::ffi::c_char>()
            .read()
    };
    let where_bytes = if where_ptr.is_null() {
        0
    } else {
        // SAFETY: `where_ptr` is NUL-terminated.
        unsafe { cstr_bytes(where_ptr).len() + 1 }
    };
    (probe_bytes, where_ptr, where_bytes)
}

/// Computes the packed byte size of a `SiftDerivedListBuildView` for parallel DSM transfer.
///
/// # Safety
/// `view` may be null or a valid `SiftDerivedListBuildView`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_view_pack_size(view: *const c_void) -> usize {
    if view.is_null() {
        return 0;
    }
    // SAFETY: verified offsets in `SiftDerivedListBuildView`.
    let (probe_bytes, _, where_bytes) = unsafe { view_probe_and_where(view.cast::<u8>()) };
    size_of::<ViewPackMeta>()
        .saturating_add(probe_bytes)
        .saturating_add(where_bytes)
}

/// Serializes a `SiftDerivedListBuildView` into `buf` for parallel DSM transfer.
///
/// # Safety
/// `view` must be valid; `buf` must hold at least `sift_derived_list_view_pack_size(view)` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_view_pack(view: *const c_void, buf: *mut c_void) {
    let base = view.cast::<u8>();
    let mut stamps = [0u8; VIEW_STAMPS_SIZE];
    // SAFETY: verified offsets in `SiftDerivedListBuildView`.
    unsafe {
        ptr::copy_nonoverlapping(
            base.add(VIEW_OFF_STAMPS),
            stamps.as_mut_ptr(),
            VIEW_STAMPS_SIZE,
        );
    }
    // SAFETY: verified offset for `header`.
    let header = unsafe {
        base.add(VIEW_OFF_HEADER)
            .cast::<SiftDerivedListHdr>()
            .read()
    };
    // SAFETY: verified offset for `probe`.
    let probe_ptr = unsafe { base.add(VIEW_OFF_PROBE).cast::<*const u8>().read() };
    // SAFETY: verified offsets in `SiftDerivedListBuildView`.
    let (probe_bytes, where_ptr, where_bytes) = unsafe { view_probe_and_where(base) };
    let meta = ViewPackMeta {
        stamps,
        header,
        probe_bytes,
        where_bytes,
    };
    let dst = buf.cast::<u8>();
    // SAFETY: `buf` has sufficient capacity per caller contract.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const meta).cast::<u8>(),
            dst,
            size_of::<ViewPackMeta>(),
        );
        let tail = dst.add(size_of::<ViewPackMeta>());
        if probe_bytes > 0 && !probe_ptr.is_null() {
            ptr::copy_nonoverlapping(probe_ptr, tail, probe_bytes);
        }
        if where_bytes > 0 && !where_ptr.is_null() {
            ptr::copy_nonoverlapping(where_ptr.cast::<u8>(), tail.add(probe_bytes), where_bytes);
        }
    }
}

#[inline]
unsafe fn rdep_bm_bit_clear(bm: *const u8, g: u32) -> bool {
    // SAFETY: `bm` covers `g >> 3` when non-null.
    !bm.is_null() && (unsafe { *bm.add((g >> 3) as usize) } & (1u8 << (g & 7))) == 0
}

unsafe fn eval_rdep_dirty_bm(
    src: *const SiftDerivedListPart,
    cache: *mut c_void,
    ng: u32,
) -> *mut u8 {
    // SAFETY: `src` and `cache` are valid.
    unsafe {
        let dh =
            (&raw const (*src).hdr).cast::<crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr>();
        let dirty = sift_derived_list_dirty_view(cache, dh);
        let mut dirty_bm: *mut u8 = ptr::null_mut();
        let mut nchanged: u32 = 0;
        let _ = sift_lookup_rdep_dirty_granules(src, ng, dirty, &mut dirty_bm, &mut nchanged);
        dirty_bm
    }
}

/// Checks whether granule `g` of `src` is current using cached RDEP bitmap (`sift_lookup_granule_current_rdep`).
///
/// # Safety
/// `src` and `cache` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_granule_current_rdep(
    src: *const SiftDerivedListPart,
    g: u32,
    cache: *mut c_void,
) -> bool {
    use super::lookup_read_api::{
        sift_derived_list_granule_dependent, sift_derived_list_refs_match,
    };
    let msrc = src.cast_mut();
    // SAFETY: zero live `Drop` locals across PG/cache calls.
    unsafe {
        if !sift_derived_list_granule_dependent(src, g) {
            #[cfg(feature = "testing")]
            {
                super::sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            return true;
        }
        if !(*msrc).rdep_dirty_ready {
            let old = MemoryContextSwitchTo((*msrc).cx);
            let ng = (*(*src)
                .part
                .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
            .hdr
            .ngranules;
            (*msrc).rdep_dirty_bm = eval_rdep_dirty_bm(src, cache, ng);
            MemoryContextSwitchTo(old);
            (*msrc).rdep_dirty_ready = true;
        }
        if rdep_bm_bit_clear((*msrc).rdep_dirty_bm, g) {
            #[cfg(feature = "testing")]
            {
                super::sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            return true;
        }
        let unchanged = sift_derived_list_refs_match(src, g, cache, ptr::null_mut());
        #[cfg(feature = "testing")]
        if unchanged {
            super::sift_preagg_refresh_stats.lookup_exact_matches += 1;
        }
        unchanged
    }
}

unsafe fn rdep_slot_current(
    src: *const SiftDerivedListPart,
    g: u32,
    cache: *mut c_void,
    require_same_route: bool,
    dirty_bm: *const u8,
) -> bool {
    use super::lookup_read_api::{
        sift_derived_list_granule_dependent, sift_derived_list_refs_match,
    };
    // SAFETY: `src` and `cache` are valid.
    unsafe {
        if rdep_bm_bit_clear(dirty_bm, g) {
            #[cfg(feature = "testing")]
            {
                super::sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            return true;
        }
        let mut route_changed = false;
        let unchanged = !sift_derived_list_granule_dependent(src, g)
            || sift_derived_list_refs_match(
                src,
                g,
                cache,
                if require_same_route {
                    &mut route_changed
                } else {
                    ptr::null_mut()
                },
            );
        #[cfg(feature = "testing")]
        if unchanged && !route_changed {
            super::sift_preagg_refresh_stats.lookup_exact_matches += 1;
        }
        sift_host_lookup_cache_reset_scratch(cache);
        unchanged && !route_changed
    }
}

/// Checks whether slots `[first_slot, first_slot + nslots)` are current (`sift_lookup_refs_current_rdep`).
///
/// # Safety
/// `src` and `cache` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_refs_current_rdep(
    src: *const SiftDerivedListPart,
    first_slot: u32,
    nslots: u32,
    cache: *mut c_void,
    require_same_route: bool,
) -> bool {
    // SAFETY: `src` and `cache` are valid.
    unsafe {
        let ng = (*(*src)
            .part
            .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
        .hdr
        .ngranules;
        if u64::from(first_slot) + u64::from(nslots) > u64::from(ng) {
            return false;
        }
        let dirty_bm = eval_rdep_dirty_bm(src, cache, ng);
        let mut current = true;
        for g in first_slot..(first_slot + nslots) {
            if !rdep_slot_current(src, g, cache, require_same_route, dirty_bm) {
                current = false;
                break;
            }
        }
        if !dirty_bm.is_null() {
            crate::c_host::sift_host_free(dirty_bm.cast());
        }
        current
    }
}

/// Alias delegating to `sift_lookup_refs_current_rdep` (`sift_derived_list_refs_current`).
///
/// # Safety
/// `src` and `cache` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_refs_current(
    src: *const SiftDerivedListPart,
    first_slot: u32,
    nslots: u32,
    cache: *mut c_void,
    require_same_route: bool,
) -> bool {
    // SAFETY: delegates directly.
    unsafe { sift_lookup_refs_current_rdep(src, first_slot, nslots, cache, require_same_route) }
}

/// Computes per-slot staleness bitmap for `src` (`sift_derived_list_stale_slots`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_stale_slots(
    source: *const c_void,
    ncols: core::ffi::c_int,
    view: *mut crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView,
    src: *const SiftDerivedListPart,
    verdict: *mut c_void,
) -> *mut u8 {
    // SAFETY: zero live `Drop` locals across PG/cache calls.
    unsafe {
        if view.is_null()
            || (*view).snapshot.is_null()
            || !super::lookup_read_api::sift_derived_list_matches_view(src, view)
        {
            return ptr::null_mut();
        }
        let ng = (*(*src)
            .part
            .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
        .hdr
        .ngranules;
        let stale = host_alloc_bytes((ng as usize) / 8 + 1, true);
        if sift_derived_list_stamps_current(verdict, src, (*view).snapshot) {
            return stale;
        }
        let cache = sift_derived_list_view_cache(source, ncols, view);
        if cache.is_null() {
            crate::c_host::sift_host_free(stale.cast());
            return ptr::null_mut();
        }
        let dirty_bm = eval_rdep_dirty_bm(src, cache, ng);
        for g in 0..ng {
            if !rdep_slot_current(src, g, cache, true, dirty_bm) {
                *stale.add((g >> 3) as usize) |= 1u8 << (g & 7);
            }
        }
        if !dirty_bm.is_null() {
            crate::c_host::sift_host_free(dirty_bm.cast());
        }
        stale
    }
}

/// Unpacks a serialized parallel-worker `SiftDerivedListBuildView` (`sift_derived_list_view_unpack`).
///
/// # Safety
/// `buf[..len]` must be valid when `len > 0`; `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_view_unpack(
    buf: *const c_void,
    len: usize,
    snapshot: *mut c_void,
    cx: *mut c_void,
) -> *mut crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView {
    use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
    if len == 0 {
        return ptr::null_mut();
    }
    // SAFETY: zero live `Drop` locals; allocates in `cx`.
    unsafe {
        let mut meta = core::mem::MaybeUninit::<ViewPackMeta>::zeroed();
        ptr::copy_nonoverlapping(
            buf.cast::<u8>(),
            meta.as_mut_ptr().cast::<u8>(),
            size_of::<ViewPackMeta>(),
        );
        let meta = meta.assume_init();
        let tail = buf.cast::<u8>().add(size_of::<ViewPackMeta>());
        let old = MemoryContextSwitchTo(cx);
        let view = host_alloc_bytes(size_of::<CDerivedListBuildView>(), true)
            .cast::<CDerivedListBuildView>();
        (*view).snapshot = snapshot;
        (*view).stamps_raw = meta.stamps;
        ptr::copy_nonoverlapping(
            (&raw const meta.header).cast::<u8>(),
            (&raw mut (*view).header).cast::<u8>(),
            size_of::<SiftDerivedListHdr>(),
        );
        if meta.probe_bytes > 0 {
            (*view).probe = tail.cast();
        }
        (*view).probe_bytes = meta.probe_bytes;
        if meta.where_bytes > 0 {
            let src_w = tail.add(meta.probe_bytes);
            let wbuf = host_alloc_bytes(meta.where_bytes, false);
            ptr::copy_nonoverlapping(src_w, wbuf, meta.where_bytes);
            (*view).where_str = wbuf.cast();
        }
        (*view).cx = cx;
        MemoryContextSwitchTo(old);
        view
    }
}
