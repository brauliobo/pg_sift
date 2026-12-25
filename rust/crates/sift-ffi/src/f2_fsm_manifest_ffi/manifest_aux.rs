//! Live C-ABI FFI exports backed by `sift-f2-manifest` + `CAbiHost` for
//! `ScopeDir` (`SCPD`), `TierDir` (`TRDR`/`TRDI`), `PartTail` (`PTAL` ver 1/2),
//! and `PackOwners` (`POWN`), replacing `src/core/f2/manifest/scopedir.c` and
//! cutting over core tier/tail/owner operations.

use core::ptr;
use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::MetaPage;
use sift_f2_manifest::part_tail::{decode_part_tail_page, l0_bounds_contains, l0_bounds_widen};
use sift_f2_manifest::scopedir::{
    format_scope_dir_page, merge_scope_refs, read_scope_dir, scope_dir_has_blocks_from,
};
use sift_f2_manifest::tierdir::{find_tier, find_tier_batch, read_tier_dir};
use sift_f2_manifest::wire::{
    SiftColMetaPageData, SiftL0Bounds, SiftManifestScopeRef, SiftTierPartRef,
};
use sift_host::{BlockNo, SiftError};

use crate::c_host::{CAbiHost, sift_host_alloc};
use crate::ffi_guard;

use super::{CSiftPartTailView, page_mut, page_ref, require_rel};

fn host_alloc_copy<T: Copy>(items: &[T]) -> Result<*mut T, SiftError> {
    if items.is_empty() {
        return Ok(ptr::null_mut());
    }
    let bytes = core::mem::size_of_val(items);
    let align = core::mem::align_of::<T>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates in caller's `CurrentMemoryContext` via `SIFT_HOST_TRY`.
    let raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes,
            align,
            false,
            &mut eb,
        )
    };
    if raw.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        let st = if st.is_ok() { SiftStatus::ErrOom } else { st };
        return Err(SiftError::from_err_buf(st, &eb));
    }
    let dst = raw.cast::<T>();
    // SAFETY: `dst` is freshly allocated for `items.len()` elements of `T`.
    unsafe { ptr::copy_nonoverlapping(items.as_ptr(), dst, items.len()) };
    Ok(dst)
}

unsafe fn require_rel_meta<'a>(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    fn_name: &str,
) -> Result<(sift_host::RelHandle, &'a SiftColMetaPageData), SiftError> {
    let rel_h = require_rel(rel, fn_name)?;
    // SAFETY: caller passes a valid `SiftColMetaPageData`.
    let m = unsafe { meta.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{fn_name}: meta pointer must not be null"),
    })?;
    Ok((rel_h, m))
}

unsafe fn write_host_vec<T: Copy>(
    items: &[T],
    out_ptr: *mut *mut T,
    out_len: *mut i32,
) -> Result<(), SiftError> {
    let ptr_out = host_alloc_copy(items)?;
    // SAFETY: caller validated `out_ptr` and `out_len` are non-null and writable.
    unsafe {
        *out_ptr = ptr_out;
        *out_len = items.len() as i32;
    }
    Ok(())
}

// ============================================================================
// 1. ScopeDir (`src/core/f2/manifest/scopedir.c`)
// ============================================================================

/// Live `read_scope_chain` / `sift_manifest_read_scopes` backed by `sift-f2-manifest::scopedir`.
///
/// Allocates `out_refs` and optional `out_blocks` in PG's `CurrentMemoryContext`.
///
/// # Safety
/// `rel` and `meta` must be valid; `out_refs` and `out_nscopes` must be writable;
/// `out_blocks`, `out_nblocks`, `out_pages`, `err` are optional.
pub unsafe extern "C" fn sift_rs_scopedir_read(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_refs: *mut *mut SiftManifestScopeRef,
    out_nscopes: *mut i32,
    out_blocks: *mut *mut u32,
    out_nblocks: *mut i32,
    out_pages: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_refs.is_null() || out_nscopes.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_scopedir_read: output pointers must not be null".to_owned(),
            });
        }
        // SAFETY: `rel` and `meta` validated per caller contract.
        let (rel_h, m) = unsafe { require_rel_meta(rel, meta, "sift_rs_scopedir_read") }?;
        let res = read_scope_dir(&CAbiHost, rel_h, m)?;
        // SAFETY: `out_refs` and `out_nscopes` checked non-null above.
        unsafe { write_host_vec(&res.refs, out_refs, out_nscopes) }?;
        if !out_blocks.is_null() && !out_nblocks.is_null() {
            let blks: Vec<u32> = res.blocks.iter().map(|b| b.as_u32()).collect();
            // SAFETY: checked non-null above.
            unsafe { write_host_vec(&blks, out_blocks, out_nblocks) }?;
        }
        // SAFETY: `out_pages` is optional; checked for non-null before write.
        if let Some(p) = unsafe { out_pages.as_mut() } {
            *p += res.pages_read as i32;
        }
        Ok(())
    })
}

/// Live `sift_manifest_scopedir_from` backed by `scope_dir_has_blocks_from`.
///
/// # Safety
/// `rel` must be valid; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_scopedir_from(
    rel: *mut HostRel,
    lo: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_scopedir_from: out pointer must not be null".to_owned(),
            });
        }
        let rel_h = require_rel(rel, "sift_rs_scopedir_from")?;
        let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
        let has_high = scope_dir_has_blocks_from(&CAbiHost, rel_h, &meta.data, BlockNo::new(lo))?;
        // SAFETY: `out` is non-null and writable.
        unsafe { *out = has_high };
        Ok(())
    })
}

/// Formats one sealed `SCPD` page via `sift-f2-manifest::scopedir::format_scope_dir_page`.
///
/// # Safety
/// `img` must be a writable BLCKSZ buffer; `refs` holds `n` readable entries.
pub unsafe extern "C" fn sift_rs_scopedir_format_page(
    img: *mut u8,
    generation: u64,
    manifest_version: u64,
    next_blk: u32,
    refs: *const SiftManifestScopeRef,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `img` is a writable BLCKSZ page buffer.
        let page = unsafe { page_mut(img, "sift_rs_scopedir_format_page") }?;
        let slice = if n <= 0 || refs.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `refs` holds `n` readable entries.
            unsafe { slice::from_raw_parts(refs, n as usize) }
        };
        format_scope_dir_page(
            page,
            generation,
            manifest_version,
            BlockNo::new(next_blk),
            slice,
        )
    })
}

/// Merges `updates` into `existing` with optional `expect` CAS check, returning a
/// PG-allocated merged array when applied.
///
/// # Safety
/// Slice pointers must match their lengths when > 0; output pointers must be writable.
pub unsafe extern "C" fn sift_rs_scopedir_merge(
    existing: *const SiftManifestScopeRef,
    nexisting: i32,
    updates: *const SiftManifestScopeRef,
    nupdates: i32,
    expect: *const SiftManifestScopeRef,
    out_applied: *mut bool,
    out_changed: *mut bool,
    out_merged: *mut *mut SiftManifestScopeRef,
    out_nmerged: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_applied.is_null()
            || out_changed.is_null()
            || out_merged.is_null()
            || out_nmerged.is_null()
        {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_scopedir_merge: output pointers must not be null".to_owned(),
            });
        }
        let ex = if nexisting <= 0 || existing.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `existing` has `nexisting` readable items.
            unsafe { slice::from_raw_parts(existing, nexisting as usize) }
        };
        let upd = if nupdates <= 0 || updates.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `updates` has `nupdates` readable items.
            unsafe { slice::from_raw_parts(updates, nupdates as usize) }
        };
        let exp = if expect.is_null() {
            None
        } else {
            // SAFETY: when `expect` is non-null, it has `nupdates` readable items.
            Some(unsafe { slice::from_raw_parts(expect, upd.len()) })
        };
        match merge_scope_refs(ex, upd, exp)? {
            None => {
                // SAFETY: output pointers checked non-null above.
                unsafe {
                    *out_applied = false;
                    *out_changed = false;
                    *out_merged = ptr::null_mut();
                    *out_nmerged = 0;
                }
            }
            Some(merged) => {
                let changed = merged.as_slice() != ex;
                let ptr_out = host_alloc_copy(&merged)?;
                // SAFETY: output pointers checked non-null above.
                unsafe {
                    *out_applied = true;
                    *out_changed = changed;
                    *out_merged = ptr_out;
                    *out_nmerged = merged.len() as i32;
                }
            }
        }
        Ok(())
    })
}

// ============================================================================
// 2. TierDir (`src/core/f2/manifest/tierdir.c`)
// ============================================================================

/// Live `sift_manifest_read_tier` backed by `sift-f2-manifest::tierdir::read_tier_dir`.
///
/// # Safety
/// `rel`, `meta`, `out_refs`, `out_ntier` must be valid; `err` null or writable.
pub unsafe extern "C" fn sift_rs_tierdir_read(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_refs: *mut *mut SiftTierPartRef,
    out_ntier: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_refs.is_null() || out_ntier.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_read: output pointers must not be null".to_owned(),
            });
        }
        // SAFETY: `rel` and `meta` validated per caller contract.
        let (rel_h, m) = unsafe { require_rel_meta(rel, meta, "sift_rs_tierdir_read") }?;
        let res = read_tier_dir(&CAbiHost, rel_h, m)?;
        // SAFETY: output pointers checked non-null above.
        unsafe { write_host_vec(&res.refs, out_refs, out_ntier) }
    })
}

/// Live `sift_manifest_tier_blocks` backed by `sift-f2-manifest::tierdir::read_tier_dir`.
///
/// # Safety
/// `rel`, `meta`, `out_blocks`, `out_nblocks` must be valid; `err` null or writable.
pub unsafe extern "C" fn sift_rs_tierdir_blocks(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_blocks: *mut *mut u32,
    out_nblocks: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_blocks.is_null() || out_nblocks.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_blocks: output pointers must not be null".to_owned(),
            });
        }
        // SAFETY: `rel` and `meta` validated per caller contract.
        let (rel_h, m) = unsafe { require_rel_meta(rel, meta, "sift_rs_tierdir_blocks") }?;
        let res = read_tier_dir(&CAbiHost, rel_h, m)?;
        let blks: Vec<u32> = res.blocks.iter().map(|b| b.as_u32()).collect();
        // SAFETY: output pointers checked non-null above.
        unsafe { write_host_vec(&blks, out_blocks, out_nblocks) }
    })
}

/// Live `sift_manifest_find_tier` backed by `sift-f2-manifest::tierdir::find_tier`.
///
/// # Safety
/// `rel`, `meta`, `out_found` must be valid; `out_ref` and `out_pages` optional.
pub unsafe extern "C" fn sift_rs_tierdir_find(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    part_gen: u64,
    out_ref: *mut SiftTierPartRef,
    out_found: *mut bool,
    out_pages: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_found.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_find: out_found must not be null".to_owned(),
            });
        }
        // SAFETY: `rel` and `meta` validated per caller contract.
        let (rel_h, m) = unsafe { require_rel_meta(rel, meta, "sift_rs_tierdir_find") }?;
        let (found, pages) = find_tier(&CAbiHost, rel_h, m, part_gen)?;
        // SAFETY: `out_pages` is optional; checked for non-null before write.
        if let Some(p) = unsafe { out_pages.as_mut() } {
            *p = pages as i32;
        }
        if let Some(tref) = found
            && !out_ref.is_null()
        {
            // SAFETY: `out_ref` checked non-null above.
            unsafe { *out_ref = tref };
        }
        // SAFETY: `out_found` checked non-null above.
        unsafe { *out_found = found.is_some() };
        Ok(())
    })
}

/// Live `sift_manifest_find_tier_batch` backed by `sift-f2-manifest::tierdir::find_tier_batch`.
///
/// # Safety
/// `part_gens` holds `n` u64s; `out_refs` and `out_found` hold `n` writable slots when non-null.
pub unsafe extern "C" fn sift_rs_tierdir_find_batch(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    part_gens: *const u64,
    n: i32,
    out_refs: *mut SiftTierPartRef,
    out_found: *mut bool,
    out_pages: *mut i32,
    out_hits: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_hits.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_find_batch: out_hits must not be null".to_owned(),
            });
        }
        // SAFETY: `rel` and `meta` validated per caller contract.
        let (rel_h, m) = unsafe { require_rel_meta(rel, meta, "sift_rs_tierdir_find_batch") }?;
        let gens = if n <= 0 || part_gens.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `part_gens` holds `n` readable u64s.
            unsafe { slice::from_raw_parts(part_gens, n as usize) }
        };
        let (results, pages) = find_tier_batch(&CAbiHost, rel_h, m, gens)?;
        let mut hits = 0i32;
        for (i, r) in results.into_iter().enumerate() {
            let hit = r.is_some();
            if let Some(tref) = r {
                hits += 1;
                if !out_refs.is_null() {
                    // SAFETY: `out_refs` holds `n` writable `SiftTierPartRef` slots.
                    unsafe { *out_refs.add(i) = tref };
                }
            }
            if !out_found.is_null() {
                // SAFETY: `out_found` holds `n` writable `bool` slots.
                unsafe { *out_found.add(i) = hit };
            }
        }
        // SAFETY: `out_pages` is optional; checked for non-null before write.
        if let Some(p) = unsafe { out_pages.as_mut() } {
            *p = pages as i32;
        }
        // SAFETY: `out_hits` checked non-null above.
        unsafe { *out_hits = hits };
        Ok(())
    })
}

// ============================================================================
// 3. PartTail (`src/core/f2/manifest/tail.c`)
// ============================================================================

fn zero_l0_bounds() -> SiftL0Bounds {
    SiftL0Bounds {
        time_min: [0, 0],
        time_max: [0, 0],
        key_lo: [0u8; 40],
        key_hi: [0u8; 40],
        flags: 0,
        key_sig: 0,
    }
}

/// Direct C-ABI export replacing `sift_l0_bounds_widen` (`src/core/f2/manifest/tail.c`).
///
/// # Safety
/// `cur` and `add` must point to valid `SiftL0Bounds` (or be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_bounds_widen(
    has_existing: bool,
    cur: *const SiftL0Bounds,
    add: *const SiftL0Bounds,
) -> SiftL0Bounds {
    // SAFETY: caller passes valid `SiftL0Bounds` pointers (or null).
    let cur_ref = unsafe { cur.as_ref() };
    // SAFETY: caller passes valid `SiftL0Bounds` pointers (or null).
    let add_ref = unsafe { add.as_ref() };
    if !has_existing {
        return add_ref.copied().unwrap_or_else(zero_l0_bounds);
    }
    let (Some(c), Some(a)) = (cur_ref, add_ref) else {
        return zero_l0_bounds();
    };
    if c.flags == 0 || a.flags == 0 {
        return zero_l0_bounds();
    }
    let mut out = l0_bounds_widen(true, c, a);
    if (out.flags & sift_f2_manifest::wire::SIFT_L0B_HAS_TIME0) == 0 {
        out.time_min[0] = 0;
        out.time_max[0] = 0;
    }
    if (out.flags & sift_f2_manifest::wire::SIFT_L0B_HAS_TIME1) == 0 {
        out.time_min[1] = 0;
        out.time_max[1] = 0;
    }
    if (out.flags & sift_f2_manifest::wire::SIFT_L0B_HAS_KEYS) == 0 {
        out.key_sig = 0;
    }
    out
}

/// Direct C-ABI export replacing `sift_l0_bounds_contains` (`src/core/f2/manifest/tail.c`).
///
/// # Safety
/// `cur` and `add` must point to valid `SiftL0Bounds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_bounds_contains(
    cur: *const SiftL0Bounds,
    add: *const SiftL0Bounds,
) -> bool {
    // SAFETY: caller passes valid `SiftL0Bounds` pointers (or null).
    match unsafe { (cur.as_ref(), add.as_ref()) } {
        (Some(c), Some(a)) => l0_bounds_contains(c, a),
        _ => false,
    }
}

/// Direct C-ABI export replacing `sift_part_tail_decode_page` (`src/core/f2/manifest/tail.c`).
///
/// # Safety
/// `page` must be a readable BLCKSZ page; `out` must be a writable `CSiftPartTailView`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_decode_page(
    page: *const u8,
    blk: u32,
    out: *mut CSiftPartTailView,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: `page` is a readable BLCKSZ page buffer.
    let Ok(buf) = (unsafe { page_ref(page, "sift_part_tail_decode_page") }) else {
        return;
    };
    let Ok(reader) = sift_f2_wire::page::PageReader::open(buf) else {
        return;
    };
    let part_id = reader.opaque().part_id;
    if let Ok(tv) = decode_part_tail_page(buf, BlockNo::new(blk), part_id) {
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = CSiftPartTailView::from(tv) };
    }
}
