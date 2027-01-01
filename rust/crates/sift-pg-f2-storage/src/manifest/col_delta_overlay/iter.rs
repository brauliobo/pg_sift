use super::super::{internal_err, sift_r3_mcxt_mem_allocated, sift_r3_mcxt_set_parent, sift_r3_pfree, try_alloc};
use super::map::{first_not_before, iter_init, part_map_ref, patch_next};
use super::*;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, SIFT_CDCOL_IS_NULL, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, col_kind,
};
use crate::manifest::col_delta::cd_att_bit;
use core::ptr;
use core::sync::atomic::Ordering as AtomicOrdering;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
pub unsafe extern "C" fn sift_rs_col_delta_part_map_free(
    m: *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if m.is_null() {
                return Ok(());
            }
            let map = &*m;
            if !map.under.is_null() {
                return Err(internal_err(
                    "a column delta part map that lies over a shared one was freed as one owner's",
                ));
            }
            if !map.strpool.is_null() {
                sift_r3_pfree(map.strpool);
            }
            sift_r3_pfree(map.granule_dirty_bits);
            sift_r3_pfree(map.patch_pool);
            sift_r3_pfree(map.grans);
            sift_r3_pfree(m);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub fn sift_rs_col_delta_part_map_context(cx: McxtRef<'_>) -> Result<sift_pg_base::pg::PgMemCtx<'_>, SiftError> {
    unsafe {
        let p = sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().crt.sift_cache_create_context_in)(
                cx.as_ptr(),
                c"sift cache f2 column delta part map".as_ptr(),
            )
        })?;
        sift_pg_base::pg::PgMemCtx::from_owned(p).ok_or_else(crate::manifest::oom_err)
    }
}
pub unsafe fn sift_rs_col_delta_part_map_share(
    cx: sift_pg_base::pg::PgMemCtx<'_>,
    m: &mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    unsafe {
        let mut root = PM_ROOT.load(AtomicOrdering::Relaxed);
        if root.is_null() {
            root = sift_pg_base::pg::pg_try_call(|| {
                (crate::host::bindings().crt.sift_cache_create_context)(
                    c"sift cache f2 column delta part maps".as_ptr(),
                )
            })?;
            PM_ROOT.store(root, AtomicOrdering::Relaxed);
        }
        sift_r3_mcxt_set_parent(cx.mcxt(), &*root);
        m.refcnt = 1;
        let under_bytes = m.under.as_ref().map_or(0, |u| u.bytes);
        m.bytes = sift_r3_mcxt_mem_allocated(cx.mcxt(), true) + under_bytes;
        m.cx = cx.into_raw();
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_col_delta_part_map_unref(
    mut map: *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            loop {
                sift_r3_phase_visit_pm_unref();
                if map.is_null() {
                    return Ok(());
                }
                let m = &mut *map;
                if m.cx.is_null() || m.refcnt == 0 {
                    return Err(internal_err("a column delta part map was given back more often than it was held"));
                }
                m.refcnt -= 1;
                if m.refcnt == 1 {
                    for owner in m.owners {
                        if !owner.is_null() {
                            crate::manifest::core_f2::sift_lru_hold(&*owner.cast(), false);
                        }
                    }
                    return Ok(());
                }
                if m.refcnt == 0 {
                    let under = m.under;
                    let under_bytes = if under.is_null() { 0 } else { (*under).bytes };
                    let freed = m.bytes.saturating_sub(under_bytes);
                    let cx = m.cx;
                    (crate::host::bindings().crt.sift_cache_delete_context)(cx);
                    (crate::host::bindings().crt.sift_mem_release_os)(freed);
                    map = under;
                } else {
                    return Ok(());
                }
            }
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_col_delta_part_map_hold_in(
    cx: &HostMemCtx,
    map: Option<&mut CSiftColDeltaPartMap>,
) -> Result<(), SiftError> {
    unsafe {
        let held = part_map_ref(map).map_or(ptr::null_mut(), ptr::from_mut);
        if let Err(e) = sift_pg_base::guard::call_host(|eb| {
            sift_pg_base::pg::server::sift_host_mcxt_register_cb(cx.as_ptr(), pm_unref_cb, held.cast(), eb)
        }) {
            if !held.is_null() {
                let mut eb2 = SiftErrBuf::default();
                let _ = sift_rs_col_delta_part_map_unref(held, &mut eb2);
            }
            return Err(e);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_delta_gran_map(
    m: *const CSiftColDeltaPartMap,
    granule_id: u32,
) -> *const CSiftColDeltaGranMap {
    unsafe {
        if m.is_null() {
            return ptr::null();
        }
        let map = &*m;
        if granule_id >= map.ngranules
            || ((*map.granule_dirty_bits.add((granule_id / 64) as usize)) & (1u64 << (granule_id % 64))) == 0
        {
            return ptr::null();
        }
        let grans = crate::guard::opt_slice(map.grans, map.ndirty_granules as usize);
        let lo = grans.partition_point(|g| g.granule_id < granule_id);
        map.grans.add(lo)
    }
}
pub unsafe extern "C" fn sift_col_delta_patches_all(it: *mut CSiftColDeltaPatchIter, gm: *const CSiftColDeltaGranMap) {
    unsafe { iter_init(&mut *it, gm.as_ref(), SIFT_COL_DELTA_MAP_LAYERS, 0, true) };
}
pub unsafe fn sift_col_delta_patches_of(it: *mut CSiftColDeltaPatchIter, gm: *const CSiftColDeltaGranMap, attnum: i16) {
    unsafe { iter_init(&mut *it, gm.as_ref(), SIFT_COL_DELTA_MAP_LAYERS, attnum, false) };
}
pub unsafe fn sift_col_delta_find_row(
    mut gm: *const CSiftColDeltaGranMap,
    attnum: i16,
    row: u16,
) -> *const CSiftColDeltaPatch {
    unsafe {
        if gm.is_null() || ((*gm).attnum_bloom & cd_att_bit(attnum)) == 0 {
            return ptr::null();
        }
        while !gm.is_null() {
            let g = &*gm;
            let patches = sift_pg_base::guard::opt_slice(g.patches, g.npatches as usize);
            if let Some(p) = patches.get(first_not_before(patches, attnum, row))
                && p.attnum == attnum
                && p.row_ordinal == row
            {
                return p;
            }
            gm = g.under;
        }
        ptr::null()
    }
}
unsafe fn apply_cell(cells: &mut COverlayCells, p: &CSiftColDeltaPatch, attnum: i16) -> Result<(), SiftError> {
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
            let tags = try_alloc(McxtRef::from_raw(cells.cx), cells.nrows as usize, true, false)?;
            *cells.tagp = tags;
        }
        let tag_arr = *cells.tagp;
        if !tag_arr.is_null() {
            *tag_arr.add(r) = p.tag;
        }
        if cells.kind == SIFT_CELL_INT {
            *cells.i.add(r) = if isnull { 0 } else { p.val_bits as i64 };
        } else if cells.kind == SIFT_CELL_F8 {
            *cells.f.add(r) = if isnull { 0.0 } else { f64::from_bits(p.val_bits) };
        } else {
            let copy = if isnull {
                ptr::null()
            } else {
                let len = p.vlen as usize;
                let dst = try_alloc(McxtRef::from_raw(cells.cx), len + 1, false, false)?;
                if len > 0 {
                    sift_pg_base::guard::copy_opt(p.val_bits as usize as *const u8, dst, len);
                }
                *dst.add(len) = 0;
                dst.cast_const()
            };
            *cells.s.add(r) = CSiftStrCell { p: copy.cast(), len: if isnull { 0 } else { u32::from(p.vlen) }, isnull };
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_apply_cells(
    c: &mut COverlayCells,
    gm: Option<&CSiftColDeltaGranMap>,
    attnum: i16,
) -> Result<(), SiftError> {
    unsafe {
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
            let base = it.at[i as usize];
            let len = it.end[i as usize].offset_from(base).max(0) as usize;
            for patch in sift_pg_base::guard::opt_slice(base, len) {
                apply_cell(c, patch, attnum)?;
            }
        }
        Ok(())
    }
}
