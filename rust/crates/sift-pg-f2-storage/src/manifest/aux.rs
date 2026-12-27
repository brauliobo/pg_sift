use super::{CSiftPartTailView, page_mut, page_ref, require_rel};
use crate::c::{CAbiHost, sift_host_alloc};
use core::{ptr, slice};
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
fn host_alloc_copy<T: Copy>(items: &[T]) -> Result<*mut T, SiftError> {
    unsafe {
        if items.is_empty() {
            return Ok(ptr::null_mut());
        }
        let bytes = core::mem::size_of_val(items);
        let align = core::mem::align_of::<T>();
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes,
            align,
            false,
            &mut eb,
        );
        if raw.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let st = if st.is_ok() { SiftStatus::ErrOom } else { st };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        let dst = raw.cast::<T>();
        sift_pg_base::guard::write_slice(dst, items.as_ref());
        Ok(dst)
    }
}
unsafe fn require_rel_meta<'a>(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    fn_name: &str,
) -> Result<(sift_host::RelHandle, &'a SiftColMetaPageData), SiftError> {
    let rel_h = require_rel(rel, fn_name)?;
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
    unsafe {
        *out_ptr = ptr_out;
        *out_len = items.len() as i32;
    }
    Ok(())
}
pub unsafe fn sift_rs_scopedir_read(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_refs: *mut *mut SiftManifestScopeRef,
    out_nscopes: *mut i32,
    out_blocks: *mut *mut u32,
    out_nblocks: *mut i32,
    out_pages: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_refs.is_null() || out_nscopes.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_scopedir_read: output pointers must not be null".to_owned(),
            });
        }
        let (rel_h, m) = require_rel_meta(rel, meta, "sift_rs_scopedir_read")?;
        let res = read_scope_dir(&CAbiHost, rel_h, m)?;
        write_host_vec(&res.refs, out_refs, out_nscopes)?;
        if !out_blocks.is_null() && !out_nblocks.is_null() {
            let blks: Vec<u32> = res.blocks.iter().map(|b| b.as_u32()).collect();
            write_host_vec(&blks, out_blocks, out_nblocks)?;
        }
        if let Some(p) = out_pages.as_mut() {
            *p += res.pages_read as i32;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_scopedir_from(
    rel: *mut HostRel,
    lo: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if out.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_scopedir_from: out pointer must not be null".to_owned(),
                });
            }
            let rel_h = require_rel(rel, "sift_rs_scopedir_from")?;
            let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
            let has_high =
                scope_dir_has_blocks_from(&CAbiHost, rel_h, &meta.data, BlockNo::new(lo))?;
            *out = has_high;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_scopedir_format_page(
    img: *mut u8,
    generation: u64,
    manifest_version: u64,
    next_blk: u32,
    refs: *const SiftManifestScopeRef,
    n: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let page = page_mut(img, "sift_rs_scopedir_format_page")?;
        let slice = if n <= 0 || refs.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(refs, n as usize)
        };
        format_scope_dir_page(
            page,
            generation,
            manifest_version,
            BlockNo::new(next_blk),
            slice,
        )
    }
}
pub unsafe fn sift_rs_scopedir_merge(
    existing: *const SiftManifestScopeRef,
    nexisting: i32,
    updates: *const SiftManifestScopeRef,
    nupdates: i32,
    expect: *const SiftManifestScopeRef,
    out_applied: &mut bool,
    out_changed: &mut bool,
    out_merged: *mut *mut SiftManifestScopeRef,
    out_nmerged: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_merged.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_scopedir_merge: output pointers must not be null".to_owned(),
            });
        }
        let ex = if nexisting <= 0 || existing.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(existing, nexisting as usize)
        };
        let upd = if nupdates <= 0 || updates.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(updates, nupdates as usize)
        };
        let exp = if expect.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(expect, upd.len()))
        };
        match merge_scope_refs(ex, upd, exp)? {
            None => {
                *out_applied = false;
                *out_changed = false;
                *out_merged = ptr::null_mut();
                *out_nmerged = 0;
            }
            Some(merged) => {
                let changed = merged.as_slice() != ex;
                let ptr_out = host_alloc_copy(&merged)?;
                *out_applied = true;
                *out_changed = changed;
                *out_merged = ptr_out;
                *out_nmerged = merged.len() as i32;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_tierdir_read(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_refs: *mut *mut SiftTierPartRef,
    out_ntier: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_refs.is_null() || out_ntier.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_read: output pointers must not be null".to_owned(),
            });
        }
        let (rel_h, m) = require_rel_meta(rel, meta, "sift_rs_tierdir_read")?;
        let res = read_tier_dir(&CAbiHost, rel_h, m)?;
        write_host_vec(&res.refs, out_refs, out_ntier)
    }
}
pub unsafe fn sift_rs_tierdir_blocks(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    out_blocks: *mut *mut u32,
    out_nblocks: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_blocks.is_null() || out_nblocks.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_blocks: output pointers must not be null".to_owned(),
            });
        }
        let (rel_h, m) = require_rel_meta(rel, meta, "sift_rs_tierdir_blocks")?;
        let res = read_tier_dir(&CAbiHost, rel_h, m)?;
        let blks: Vec<u32> = res.blocks.iter().map(|b| b.as_u32()).collect();
        write_host_vec(&blks, out_blocks, out_nblocks)
    }
}
pub unsafe fn sift_rs_tierdir_find(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    part_gen: u64,
    out_ref: *mut SiftTierPartRef,
    out_found: *mut bool,
    out_pages: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_found.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_find: out_found must not be null".to_owned(),
            });
        }
        let (rel_h, m) = require_rel_meta(rel, meta, "sift_rs_tierdir_find")?;
        let (found, pages) = find_tier(&CAbiHost, rel_h, m, part_gen)?;
        if let Some(p) = out_pages.as_mut() {
            *p = pages as i32;
        }
        if let Some(tref) = found
            && !out_ref.is_null()
        {
            *out_ref = tref;
        }
        *out_found = found.is_some();
        Ok(())
    }
}
pub unsafe fn sift_rs_tierdir_find_batch(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    part_gens: *const u64,
    n: i32,
    out_refs: *mut SiftTierPartRef,
    out_found: *mut bool,
    out_pages: *mut i32,
    out_hits: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out_hits.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_tierdir_find_batch: out_hits must not be null".to_owned(),
            });
        }
        let (rel_h, m) = require_rel_meta(rel, meta, "sift_rs_tierdir_find_batch")?;
        let gens = if n <= 0 || part_gens.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(part_gens, n as usize)
        };
        let (results, pages) = find_tier_batch(&CAbiHost, rel_h, m, gens)?;
        let mut hits = 0i32;
        for (i, r) in results.into_iter().enumerate() {
            let hit = r.is_some();
            if let Some(tref) = r {
                hits += 1;
                if !out_refs.is_null() {
                    *out_refs.add(i) = tref;
                }
            }
            if !out_found.is_null() {
                *out_found.add(i) = hit;
            }
        }
        if let Some(p) = out_pages.as_mut() {
            *p = pages as i32;
        }
        *out_hits = hits;
        Ok(())
    }
}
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
pub unsafe fn sift_l0_bounds_widen(
    has_existing: bool,
    cur: *const SiftL0Bounds,
    add: *const SiftL0Bounds,
) -> SiftL0Bounds {
    let (cur_ref, add_ref) = unsafe { (cur.as_ref(), add.as_ref()) };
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
pub unsafe fn sift_l0_bounds_contains(cur: *const SiftL0Bounds, add: *const SiftL0Bounds) -> bool {
    match unsafe { (cur.as_ref(), add.as_ref()) } {
        (Some(c), Some(a)) => l0_bounds_contains(c, a),
        _ => false,
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_decode_page(
    page: *const u8,
    blk: u32,
    out: *mut CSiftPartTailView,
) {
    unsafe {
        if out.is_null() {
            return;
        }
        let Ok(buf) = page_ref(page, "sift_part_tail_decode_page") else {
            return;
        };
        let Ok(reader) = sift_f2_wire::page::PageReader::open(buf) else {
            return;
        };
        let part_id = reader.opaque().part_id;
        if let Ok(tv) = decode_part_tail_page(buf, BlockNo::new(blk), part_id) {
            *out = CSiftPartTailView::from(tv);
        }
    }
}
