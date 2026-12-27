use core::ptr;
use core::sync::atomic::Ordering as AtomicOrdering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::super::col_delta_core::cd_att_bit;
use super::super::{
    err_from_buf_u32, internal_err, sift_r3_mcxt_delete, sift_r3_mcxt_mem_allocated,
    sift_r3_mcxt_set_parent, sift_r3_pfree, try_alloc,
};
use super::map::{first_not_before, iter_init, part_map_ref, patch_next};
use super::*;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, SIFT_CDCOL_IS_NULL, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, col_kind,
};

///
/// # Safety
/// `m` must be null or a valid unshared `CSiftColDeltaPartMap`; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_delta_part_map_free(
    m: *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        if m.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let map = unsafe { &*m };
        if !map.under.is_null() {
            return Err(internal_err(
                "a column delta part map that lies over a shared one was freed as one owner's",
            ));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if !map.strpool.is_null() {
                sift_r3_pfree(map.strpool);
            }
            sift_r3_pfree(map.granule_dirty_bits);
            sift_r3_pfree(map.patch_pool);
            sift_r3_pfree(map.grans);
            sift_r3_pfree(m);
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// # Safety
/// `cx` and `out` must be valid.
pub unsafe fn sift_rs_col_delta_part_map_context(
    cx: *mut HostMemCtx,
    out: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let res = unsafe {
        sift_r3_cache_create_context_in_try(
            cx,
            c"sift cache f2 column delta part map".as_ptr(),
            &mut eb,
        )
    };
    if res.is_null() {
        return Err(err_from_buf_u32(eb.status, &eb));
    }
    *out = res;
    Ok(())
}

/// # Safety
/// `map_cx` and `out` must be valid; `map` valid or null.
pub unsafe fn sift_rs_col_delta_part_map_share(
    map_cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
    out: &mut *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if map.is_null() {
            sift_r3_mcxt_delete(map_cx);
            *out = ptr::null_mut();

            return Ok(());
        }
        let mut root = PM_ROOT.load(AtomicOrdering::Relaxed);
        if root.is_null() {
            let mut eb = SiftErrBuf::default();
            root = sift_r3_cache_create_context_try(
                c"sift cache f2 column delta part maps".as_ptr(),
                &mut eb,
            );
            if root.is_null() {
                return Err(err_from_buf_u32(eb.status, &eb));
            }
            PM_ROOT.store(root, AtomicOrdering::Relaxed);
        }
        sift_r3_mcxt_set_parent(map_cx, root);
        let m = &mut *map;
        m.cx = map_cx;
        m.refcnt = 1;
        let under_bytes = if m.under.is_null() {
            0
        } else {
            (*m.under).bytes
        };
        m.bytes = sift_r3_mcxt_mem_allocated(map_cx, true) + under_bytes;
        *out = map;
        Ok(())
    }
}

/// FFI entrypoint for `sift_col_delta_part_map_unref`.
///
/// # Safety
/// `map` must be null or a valid shared `CSiftColDeltaPartMap`; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_delta_part_map_unref(
    mut map: *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            loop {
                sift_r3_phase_visit_pm_unref();
                if map.is_null() {
                    return Ok(());
                }
                let m = &mut *map;
                if m.cx.is_null() || m.refcnt == 0 {
                    return Err(internal_err(
                        "a column delta part map was given back more often than it was held",
                    ));
                }
                m.refcnt -= 1;
                if m.refcnt == 1 {
                    for owner in m.owners {
                        if !owner.is_null() {
                            sift_r3_lru_release(owner);
                        }
                    }
                    return Ok(());
                }
                if m.refcnt == 0 {
                    let under = m.under;
                    let under_bytes = if under.is_null() { 0 } else { (*under).bytes };
                    let freed = m.bytes.saturating_sub(under_bytes);
                    let cx = m.cx;

                    sift_r3_cache_delete_context(cx);
                    sift_r3_mem_release_os(freed);

                    map = under;
                } else {
                    return Ok(());
                }
            }
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// # Safety
/// `cx` must be valid; `map` valid or null.
pub unsafe fn sift_rs_col_delta_part_map_hold_in(
    cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let held = part_map_ref(map);
        if let Err(e) = sift_r3_register_pm_hold_try(cx, held) {
            if !held.is_null() {
                let mut eb2 = SiftErrBuf::default();
                let _ = sift_rs_col_delta_part_map_unref(held, &mut eb2);
            }
            return Err(e);
        }
        Ok(())
    }
}

/// Direct C-ABI export replacing `sift_col_delta_gran_map`.
///
/// # Safety
/// `m` must be null or a valid `CSiftColDeltaPartMap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_gran_map(
    m: *const CSiftColDeltaPartMap,
    granule_id: u32,
) -> *const CSiftColDeltaGranMap {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if m.is_null() {
            return ptr::null();
        }
        let map = &*m;
        if granule_id >= map.ngranules
            || ((*map.granule_dirty_bits.add((granule_id / 64) as usize))
                & (1u64 << (granule_id % 64)))
                == 0
        {
            return ptr::null();
        }
        let grans = crate::guard::opt_slice(map.grans, map.ndirty_granules as usize);
        let lo = grans.partition_point(|g| g.granule_id < granule_id);
        map.grans.add(lo)
    }
}

/// Direct C-ABI export replacing `sift_col_delta_patches_all`.
///
/// # Safety
/// `it` must be writable; `gm` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_patches_all(
    it: *mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
) {
    // SAFETY: caller provides valid `it`.
    unsafe { iter_init(&mut *it, gm, SIFT_COL_DELTA_MAP_LAYERS, 0, true) };
}

/// Direct C-ABI export replacing `sift_col_delta_patches_of`.
///
/// # Safety
/// `it` must be writable; `gm` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_patches_of(
    it: *mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
) {
    // SAFETY: caller provides valid `it`.
    unsafe { iter_init(&mut *it, gm, SIFT_COL_DELTA_MAP_LAYERS, attnum, false) };
}

/// # Safety
/// `gm` must be valid or null.
pub unsafe fn sift_col_delta_find_row(
    mut gm: *const CSiftColDeltaGranMap,
    attnum: i16,
    row: u16,
) -> *const CSiftColDeltaPatch {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if gm.is_null() || ((*gm).attnum_bloom & cd_att_bit(attnum)) == 0 {
            return ptr::null();
        }
        while !gm.is_null() {
            let g = &*gm;
            let at = first_not_before(g.patches, g.npatches, attnum, i32::from(row));
            let end = g.patches.add(g.npatches as usize).cast_const();
            if at < end {
                let p = &*at;
                if p.attnum == attnum && p.row_ordinal == row {
                    return at;
                }
            }
            gm = g.under;
        }
        ptr::null()
    }
}

fn apply_cell(
    cells: &mut COverlayCells,
    p: &CSiftColDeltaPatch,
    attnum: i16,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = p.row_ordinal as usize;
        let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        if col_kind(p.flags) != cells.kind {
            return Err(internal_err(format!(
                "a column delta of attribute {attnum} is of another kind than its column"
            )));
        }
        *cells.isnull.add(r) = isnull;
        if p.tag != 0 && (*cells.tagp).is_null() {
            let tags = try_alloc(cells.cx, cells.nrows as usize, true, false)?;
            *cells.tagp = tags;
        }
        let tag_arr = *cells.tagp;
        if !tag_arr.is_null() {
            *tag_arr.add(r) = p.tag;
        }
        if cells.kind == SIFT_CELL_INT {
            *cells.i.add(r) = if isnull { 0 } else { p.val_bits as i64 };
        } else if cells.kind == SIFT_CELL_F8 {
            *cells.f.add(r) = if isnull {
                0.0
            } else {
                f64::from_bits(p.val_bits)
            };
        } else {
            let copy = if isnull {
                ptr::null()
            } else {
                let len = p.vlen as usize;
                let dst = try_alloc(cells.cx, len + 1, false, false)?;
                if len > 0 {
                    ptr::copy_nonoverlapping(p.val_bits as usize as *const u8, dst, len);
                }
                *dst.add(len) = 0;
                dst.cast_const()
            };

            *cells.s.add(r) = CSiftStrCell {
                p: copy.cast(),
                len: if isnull { 0 } else { u32::from(p.vlen) },
                isnull,
            };
        }
        Ok(())
    }
}

/// # Safety
/// `cells` must be valid; `gm` valid or null.
pub unsafe fn sift_rs_col_delta_apply_cells(
    cells: *mut COverlayCells,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &mut *cells;
        let mut it = CSiftColDeltaPatchIter {
            n: 0,
            at: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
            end: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
        };
        iter_init(&mut it, gm, SIFT_COL_DELTA_MAP_LAYERS, attnum, false);
        if c.kind == SIFT_CELL_STR {
            loop {
                let p = patch_next(&mut it);
                if p.is_null() {
                    break;
                }
                apply_cell(c, &*p, attnum)?;
            }
            return Ok(());
        }
        let mut i = it.n;
        while i > 0 {
            i -= 1;
            let mut p = it.at[i as usize];
            let end = it.end[i as usize];
            while p < end {
                apply_cell(c, &*p, attnum)?;
                p = p.add(1);
            }
        }
        Ok(())
    }
}
