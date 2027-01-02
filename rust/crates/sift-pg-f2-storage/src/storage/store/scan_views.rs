use super::leaf_is_path_impl;
use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;
use super::scan::store_part_phys_impl;
use super::types::{
    CSiftColDeltaGranMap, CSiftF2ColMap, CSiftGranuleDict, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_TID_IDX, SIFT_COLK_GROUP, SIFT_COLTAG_WIDE_BLOB, SIFT_DICT_KIND_STR,
    SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK, SIFT_VIS_PART_CLEAN, cd_att_bit, run_store,
};
use super::types_scan::CSiftStorePart;
use crate::f2::manifest::col_delta_idx::patch_next;
use crate::f2::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_of;
use crate::f2::storage::abi::structs::CColView;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::vis::sift_vis_part_class;
use crate::storage::store::pg::{
    pg_decode_payloads, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc, pg_pin_zones, sift_store_mvcc,
};
use core::ffi::{c_char, c_int};

use core::ptr;
use sift_f2_l0::scan_algo::active_rows_sparse;
use sift_f2_part::store::scan::{build_phys_col_bitmap, has_unsure_live_row, plan_ensure_want_chunks_into};
use sift_host::SiftError;
use sift_pg_base::{pg::McxtOps, zero::FromZeros};
fn leaf_has_col_delta(p: &CSiftStorePart, leaf: usize) -> bool {
    unsafe {
        let pv = p.view();
        let Some(gb) = pv.read.view(0, 0, 0).gb else {
            return false;
        };
        if gb.patch.is_none() || gb.patch_arg.is_null() {
            return false;
        }
        let gm = &*gb.patch_arg.cast::<CSiftColDeltaGranMap>();
        let attno = pv.sv.leaf_attno[leaf];
        (gm.attnum_bloom & cd_att_bit(attno)) != 0
    }
}
fn exc_payload<'a>(p: &'a CSiftStorePart, phys: c_int, r: c_int) -> Result<&'a [u8], SiftError> {
    // SAFETY: `p` has a live granule context and buffer.
    unsafe {
        let pv = p.view();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pv.read.gcx);
        let gb = pv.read.buffer()?;
        crate::storage::store::filter::exc_payload(&gb.view, phys, r)
    }
}
fn selected_values<T: FromZeros>(
    cond: bool,
    gcx: sift_pg_base::pg::McxtRef<'_>,
    n: usize,
) -> Result<&mut [T], SiftError> {
    if cond { gcx.alloc_zeroed_slice(n.max(1)) } else { Ok(&mut []) }
}
fn selected_rows(rows: &[u16], n: usize) -> impl Iterator<Item = usize> + '_ {
    let dense = if rows.is_empty() { n } else { 0 };
    (0..dense).chain(rows.iter().copied().map(usize::from))
}
fn constant_view(p: &CSiftStorePart, leaf: usize, rows: &[u16]) -> Result<CColView, SiftError> {
    let map = p.view().col_map.ok_or_else(|| SiftError::invariant("missing column map"))?;
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let gcx = pv.read.gcx;
        let n = usize::from(gb.nrows);
        let (attno, kind, missing) = (pv.sv.leaf_attno[leaf], pv.sv.kinds[leaf], *map.missing_cell.add(leaf));
        let has_cd = leaf_has_col_delta(p, leaf);
        let gcx_ref = &*gcx;
        let isnull_s = gcx_ref.alloc_zeroed_slice::<bool>(n.max(1))?;
        let tags_s = selected_values::<u8>(missing.tag != 0 || has_cd, gcx_ref, n)?;
        let ints_s = selected_values::<i64>(kind as u32 == SIFT_CELL_INT, gcx_ref, n)?;
        let fs_s = selected_values::<f64>(kind as u32 == SIFT_CELL_F8, gcx_ref, n)?;
        let ss_s = selected_values::<*const c_char>(kind as u32 == SIFT_CELL_STR, gcx_ref, n)?;
        let lens_s = selected_values::<u32>(kind as u32 == SIFT_CELL_STR, gcx_ref, n)?;
        for r in selected_rows(rows, n) {
            isnull_s[r] = missing.isnull;
            if !tags_s.is_empty() {
                tags_s[r] = missing.tag;
            }
            if !ints_s.is_empty() {
                ints_s[r] = missing.i;
            }
            if !fs_s.is_empty() {
                fs_s[r] = missing.f;
            }
            if !ss_s.is_empty() {
                ss_s[r] = missing.s;
                lens_s[r] = missing.slen;
            }
        }
        if has_cd {
            let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
            sift_col_delta_patches_of(
                &mut it,
                gb.patch_arg.cast::<crate::manifest::col_delta_overlay::CSiftColDeltaGranMap>().as_ref(),
                attno,
            );
            while let Some(pf) = patch_next(&mut it) {
                let r = usize::from(pf.row_ordinal);
                if r >= n {
                    continue;
                }
                let is_n = (pf.flags & SIFT_CDCOL_IS_NULL) != 0;
                isnull_s[r] = is_n;
                if !tags_s.is_empty() {
                    tags_s[r] = if (pf.flags & SIFT_CDCOL_HAS_TAG) != 0 { pf.tag } else { 0 };
                }
                if !ints_s.is_empty() {
                    ints_s[r] = if is_n { 0 } else { pf.val_bits as i64 };
                }
                if !fs_s.is_empty() {
                    fs_s[r] = if is_n { 0.0 } else { f64::from_bits(pf.val_bits) };
                }
                if !ss_s.is_empty() {
                    ss_s[r] = if is_n { ptr::null() } else { pf.val_bits as usize as *const c_char };
                    lens_s[r] = if is_n { 0 } else { u32::from(pf.vlen) };
                }
            }
        }
        let mut v: CColView = FromZeros::new_zeroed();
        v.kind = kind as u32;
        v.isnull = isnull_s.as_mut_ptr();
        if !tags_s.is_empty() {
            v.tag = tags_s.as_mut_ptr();
        }
        if !ints_s.is_empty() {
            v.i = ints_s.as_mut_ptr();
        }
        if !fs_s.is_empty() {
            v.f = fs_s.as_mut_ptr();
        }
        if !ss_s.is_empty() {
            v.s = ss_s.as_mut_ptr();
        }
        if !lens_s.is_empty() {
            v.slen = lens_s.as_mut_ptr();
        }
        Ok(v)
    }
}
fn codes_view(p: &CSiftStorePart, phys: c_int, mask: Option<&[u64]>) -> Result<Option<CColView>, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let gcx = pv.read.gcx;
        let n = usize::from(gb.nrows);
        let codes = sift_pg_base::pg::mem::alloc_typed_in::<u32>(gcx, n.max(1), false)?;
        let nulls = sift_pg_base::pg::mem::alloc_typed_in::<bool>(gcx, n.max(1), true)?;
        let tags = sift_pg_base::pg::mem::alloc_typed_in::<u8>(gcx, n.max(1), false)?;
        let dict = sift_pg_base::pg::mem::alloc_typed_in::<CSiftGranuleDict>(gcx, 1, false)?;
        let sc_valid = crate::storage::store::filter::string_codes(
            &gb.view,
            sift_pg_base::guard::opt_slice_mut(codes, n),
            sift_pg_base::guard::opt_slice_mut(nulls, n),
            &mut *dict,
            phys,
        )?;
        if !sc_valid {
            return Ok(None);
        }
        crate::storage::store::filter::tags(&gb.view, sift_pg_base::guard::opt_slice_mut(tags, n), phys)?;
        for r in 0..n {
            if *tags.add(r) == SIFT_COLTAG_WIDE_BLOB {
                let live = mask.is_none_or(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
                if live {
                    return Ok(None);
                }
            }
        }
        let mut v: CColView = FromZeros::new_zeroed();
        v.kind = SIFT_CELL_STR;
        v.isnull = nulls;
        v.tag = tags;
        v.dcode = codes;
        v.dict = dict;
        Ok(Some(v))
    }
}
fn sparse_decoded_view(
    p: &CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let gcx = pv.read.gcx;
        let want_codes =
            kind as u32 == SIFT_CELL_STR && pv.sv.dict_leaves.is_some_and(|dl| dl[leaf]) && gb.patch.is_none();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let res = (|| -> Result<CColView, SiftError> {
            let cdef = pv.sv.schema.and_then(|sv| sv.col(leaf));
            let mut v = crate::storage::store::filter::decode_view(
                cdef.map(|d| d),
                &gb.view,
                rows,
                phys,
                u32::from(gb.nrows),
                want_codes,
            )?;
            if !v.dcode.is_null() && !v.tag.is_null() {
                let has_blob = rows.iter().any(|&r| *v.tag.add(usize::from(r)) == SIFT_COLTAG_WIDE_BLOB);
                if has_blob {
                    v = crate::storage::store::filter::decode_view(
                        cdef.map(|d| d),
                        &gb.view,
                        rows,
                        phys,
                        u32::from(gb.nrows),
                        false,
                    )?;
                }
            }
            if kind as u32 == SIFT_CELL_STR && v.dcode.is_null() && !v.tag.is_null() {
                let attno = pv.sv.leaf_attno[leaf];
                for &row in rows {
                    let r = usize::from(row);
                    if *v.tag.add(r) == SIFT_COLTAG_WIDE_BLOB {
                        let ref_bytes = exc_payload(p, phys, r as i32)?;
                        let val = crate::storage::store::filter::wide(
                            pv.sv.store,
                            pv.sv.rel,
                            ref_bytes,
                            &*gcx,
                            c_int::from(attno),
                        )?;
                        v.s.cast_mut().add(r).write(val.as_ptr().cast());
                        v.slen.cast_mut().add(r).write(val.len() as u32);
                        v.isnull.cast_mut().add(r).write(false);
                    }
                }
            }
            if leaf_is_path_impl(Some(pv.sv.store), leaf as i32) && !v.tag.is_null() {
                pg_decode_payloads(&gb.view, phys, &mut v)?;
            }
            Ok(v)
        })();
        drop(_mcxt);
        res
    }
}
fn decoded_view(
    p: &mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    mask: Option<&[u64]>,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let gcx = pv.read.gcx;
        let pu = phys as usize;
        let Some(cdef) = pv.sv.schema.and_then(|sv| sv.col(leaf)) else {
            return Err(SiftError::invariant("leaf out of schema bounds"));
        };
        if !rows.is_empty()
            && !(*gb.col_decoded.add(pu))
            && !leaf_has_col_delta(p, leaf)
            && cdef.parent < 0
            && cdef.kind != SIFT_COLK_GROUP
        {
            return sparse_decoded_view(p, leaf, phys, kind, rows);
        }
        if kind as u32 == SIFT_CELL_STR && pv.sv.dict_leaves.is_some_and(|dl| dl[leaf]) && !leaf_has_col_delta(p, leaf)
        {
            if let Some(cv) = codes_view(p, phys, mask)? {
                return Ok(cv);
            }
        }
        if !(*gb.col_decoded.add(pu)) {
            let gb_mut =
                p.read_mut().view_mut(0, 0).gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
            super::op_dispatch_scan::decode_buffer(gb_mut, phys, kind)?;
        }
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let mut v: CColView = FromZeros::new_zeroed();
        v.kind = kind as u32;
        v.isnull = *gb.col_isnull.add(pu);
        v.tag = *gb.col_tag.add(pu);
        v.i = *gb.col_i.add(pu);
        v.f = *gb.col_f.add(pu);
        if kind as u32 == SIFT_CELL_STR {
            let n = usize::from(gb.nrows);
            let ss = sift_pg_base::pg::mem::alloc_typed_in::<*const c_char>(gcx, n.max(1), false)?;
            let lens = sift_pg_base::pg::mem::alloc_typed_in::<u32>(gcx, n.max(1), false)?;
            let tags = *gb.col_tag.add(pu);
            let nulls = if !tags.is_null() {
                let cp = sift_pg_base::pg::mem::alloc_typed_in::<bool>(gcx, n.max(1), false)?;
                sift_pg_base::guard::copy_opt(*gb.col_isnull.add(pu), cp, n);
                cp
            } else {
                *gb.col_isnull.add(pu)
            };
            let (attno, col_s) = (pv.sv.leaf_attno[leaf], *gb.col_s.add(pu));
            for r in 0..n {
                let wide = !tags.is_null()
                    && *tags.add(r) == SIFT_COLTAG_WIDE_BLOB
                    && mask.is_none_or(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
                if wide {
                    let ref_bytes = exc_payload(p, phys, r as i32)?;
                    let val = crate::storage::store::filter::wide(
                        pv.sv.store,
                        pv.sv.rel,
                        ref_bytes,
                        &*gcx,
                        c_int::from(attno),
                    )?;
                    ss.add(r).write(val.as_ptr().cast());
                    lens.add(r).write(val.len() as u32);
                    nulls.add(r).write(false);
                    continue;
                }
                {
                    let sc = &*col_s.add(r);
                    ss.add(r).write(sc.p);
                    lens.add(r).write(sc.len);
                }
            }
            v.s = ss;
            v.slen = lens;
            v.isnull = nulls;
        }
        if leaf_is_path_impl(Some(pv.sv.store), leaf as i32) && !v.tag.is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
            let res = pg_decode_payloads(&gb.view, phys, &mut v);
            drop(_mcxt);
            res?;
        }
        Ok(v)
    }
}
fn widened_view(
    p: &mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    scale: u8,
    mask: Option<&[u64]>,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let (gcx, attno) = (pv.read.gcx, pv.sv.leaf_attno[leaf]);
        let n = usize::from(gb.nrows);
        let ss = sift_pg_base::pg::mem::alloc_typed_in::<*const c_char>(gcx, n.max(1), true)?;
        let lens = sift_pg_base::pg::mem::alloc_typed_in::<u32>(gcx, n.max(1), true)?;
        let nulls = sift_pg_base::pg::mem::alloc_typed_in::<bool>(gcx, n.max(1), true)?;
        let rows = if !rows.is_empty() && leaf_has_col_delta(p, leaf) { &[] } else { rows };
        let dv = decoded_view(p, leaf, phys, SIFT_CELL_INT as i32, mask, rows)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let res = (|| -> Result<(), SiftError> {
            for r in selected_rows(rows, n) {
                let exc = !dv.tag.is_null() && *dv.tag.add(r) != 0;
                let is_n = *dv.isnull.add(r) && !exc;
                nulls.add(r).write(is_n);
                ss.add(r).write(ptr::null());
                lens.add(r).write(0);
                if exc {
                    let pay_bytes = exc_payload(p, phys, r as i32)?;
                    let d_data = crate::storage::store::filter::numeric_exception(pay_bytes, &*gcx)?;
                    ss.add(r).write(d_data.as_ptr().cast());
                    lens.add(r).write(pay_bytes.len() as u32);
                } else if !is_n {
                    let d_data = crate::storage::store::filter::numeric(*dv.i.add(r), c_int::from(scale), &*gcx)?;
                    ss.add(r).write(d_data.as_ptr().cast());
                    lens.add(r).write(d_data.len() as u32);
                }
            }
            if rows.is_empty() {
                let gb_mut =
                    p.read_mut().view_mut(0, 0).gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
                crate::host::sift_col_delta_patch_widened(gb_mut, attno, scale, |r, value| {
                    assert!(r < n, "a column delta row past the end of its granule");
                    nulls.add(r).write(value.is_none());
                    ss.add(r).write(value.map_or(ptr::null(), |v| v.as_ptr().cast()));
                    lens.add(r).write(value.map_or(0, |v| v.len() as u32));
                })?;
            }
            Ok(())
        })();
        drop(_mcxt);
        res?;
        let mut out: CColView = FromZeros::new_zeroed();
        out.kind = SIFT_CELL_STR;
        out.isnull = nulls;
        out.s = ss;
        out.slen = lens;
        Ok(out)
    }
}
fn element_view(p: &CSiftStorePart, leaf: usize, phys: c_int) -> Result<CColView, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        let gcx = pv.read.gcx;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let res = (|| -> Result<CColView, SiftError> {
            let cdef = pv.sv.schema.and_then(|sv| sv.col(leaf));
            let want_codes = pv.sv.dict_leaves.is_some_and(|dl| dl[leaf]);
            let mut v = crate::storage::store::filter::decode_view(
                cdef.map(|d| d),
                &gb.view,
                &[],
                phys,
                u32::from(gb.nrows),
                want_codes,
            )?;
            pg_decode_payloads(&gb.view, phys, &mut v)?;
            Ok(v)
        })();
        drop(_mcxt);
        res
    }
}
fn resolve_phys_leaf(p: &CSiftStorePart, ncols: c_int, leaf: c_int) -> c_int {
    let map = p.view().col_map;
    if leaf < 0 || leaf >= ncols {
        -1
    } else if let Some(map) = map {
        c_int::from(unsafe { *map.phys_col.add(leaf as usize) })
    } else {
        leaf
    }
}
fn load_group_leaves(p: &mut CSiftStorePart, ls: &[c_int]) -> Result<(), SiftError> {
    unsafe {
        let ncols = p.view().sv.store.ncols;
        let mut chunks = Vec::with_capacity(ls.len());
        for &leaf in ls {
            let phys = resolve_phys_leaf(p, ncols, leaf);
            if phys >= 0 && p.read_view(0, ncols.max(0) as usize, 0).views[leaf as usize].isnull.is_null() {
                chunks.push(phys + 1);
            }
        }
        if !chunks.is_empty() {
            let rel = p.rel();
            let gb = p.read_mut().view_mut(0, 0).gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
            let _ = pg_gbuf_ensure_chunks(rel, gb, &chunks)?;
        }
        for &leaf in ls {
            let phys = resolve_phys_leaf(p, ncols, leaf);
            if phys < 0 || !p.read_view(0, ncols.max(0) as usize, 0).views[leaf as usize].isnull.is_null() {
                continue;
            }
            let lu = leaf as usize;
            let v = leaf_view_for_phys(p, lu, phys, None, &[])?;
            p.read_view_mut(0, ncols.max(0) as usize).views[lu] = v;
        }
        Ok(())
    }
}
fn leaf_view_for_phys(
    p: &mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    mask: Option<&[u64]>,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let pv = p.view();
        let map = pv.col_map;
        let is_elem = pv.sv.schema.and_then(|sv| sv.col(leaf)).is_some_and(|c| c.parent >= 0);
        let kind = pv.sv.kinds[leaf];
        if is_elem {
            element_view(p, leaf, phys)
        } else if let Some(map) = map
            && (*map.phys_kind.add(leaf)) as u32 == SIFT_CELL_INT
            && kind as u32 == SIFT_CELL_STR
        {
            let scale = *map.old_scale.add(leaf);
            widened_view(p, leaf, phys, scale, mask, rows)
        } else {
            decoded_view(p, leaf, phys, kind, mask, rows)
        }
    }
}
fn patch_loaded_elems(p: &mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let store = &*(*p.s).store;
        let ncols = store.ncols.max(0) as usize;
        let parents = (!store.spec.parent.is_null()).then(|| crate::guard::opt_slice(store.parent, ncols));
        let leaf_attno = (!store.leaf_attno.is_null()).then(|| crate::guard::opt_slice(store.leaf_attno, ncols));
        let (patch_arg, gcx, nrows) = {
            let pv = p.view();
            let gb = pv.read.buffer()?;
            if gb.patch_arg.is_null() {
                return Ok(());
            }
            (gb.patch_arg, pv.read.gcx, c_int::from(gb.nrows))
        };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        use crate::manifest::col_delta_idx::patch::exports;
        let patch = &*patch_arg.cast();
        exports::load_group_leaves(patch, parents, |ls| load_group_leaves(p, ls))?;
        let res = exports::sift_rs_cdi_patch_granule_att(
            patch,
            parents,
            leaf_attno,
            p.read_view_mut(0, ncols).views,
            None,
            nrows,
            &*gcx,
        );
        drop(_mcxt);
        res
    }
}
pub(crate) fn store_deferred_load_leaves(p: &mut CSiftStorePart, ls: &[c_int], mask: Option<&[u64]>, n: c_int) {
    run_store(None, (), || {
        if ls.is_empty() {
            return Ok(());
        }
        let ncols = p.view().sv.store.ncols.max(0) as usize;
        let mut want = vec![false; ncols.max(1)];
        let mut any = false;
        let rv = p.read_view(0, ncols, 0);
        for &leaf in ls {
            if leaf >= 0 && (leaf as usize) < ncols && rv.views[leaf as usize].isnull.is_null() {
                want[leaf as usize] = true;
                any = true;
            }
        }
        if !any {
            return Ok(());
        }
        store_ensure_want_chunks(p, Some(&want[..ncols]), false)?;
        let gn = usize::from(p.buffer()?.nrows);
        let nw = gn.div_ceil(64);
        let mut keep = [0u64; SIFT_DV_MASK_WORDS];
        if let Some(ms) = mask.filter(|_| n as usize == gn) {
            keep[..nw].copy_from_slice(ms);
        } else {
            let r = p.view().read;
            for w in 0..nw {
                keep[w] = r.live[w] | r.maybe[w];
            }
        }
        let nlive: u32 = keep[..nw].iter().map(|w| w.count_ones()).sum();
        store_scan_load_views(p, &want[..ncols], &keep, nlive)?;
        store_scan_refuse_unsure(p)
    });
}
pub(crate) fn store_deferred_load_elems(p: &mut CSiftStorePart, leaf: c_int, elems_s: &[u16]) {
    run_store(None, (), || {
        let (s, o, r) = unsafe { (&*p.s, &*(*p.s).o, &*p.r) };
        let res = unsafe {
            let ncols = (*s.store).ncols;
            if leaf < 0 || leaf >= ncols || elems_s.is_empty() {
                return Ok(());
            }
            let map = (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>();
            let phys = if !map.is_null() { c_int::from(*(*map).phys_col.add(leaf as usize)) } else { leaf };
            if phys < 0 {
                return Ok(());
            }
            let _ = pg_gbuf_ensure_chunks(&*o.rel, &mut *r.gb, &[phys + 1])?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.gcx);
            let cdef = (*s.store)
                .schema
                .as_ref()
                .map(crate::f2::storage::abi::ColSchemaRef::from_ref)
                .and_then(|sv| sv.col(leaf as usize));

            let r = crate::storage::store::filter::decode_elems(
                cdef.map(|d| d),
                &(*r.gb).view,
                elems_s,
                &mut *r.views.add(leaf as usize),
                phys,
            )
            .and_then(|()| patch_loaded_elems(p));
            drop(_mcxt);
            r
        };
        res
    });
}
pub(crate) fn store_deferred_leaf_zone(p: &mut CSiftStorePart, leaf: c_int) -> Option<(SiftZone, u32)> {
    unsafe {
        run_store(None, None, || {
            let (s, o, r, pin) = (&*p.s, &*(*p.s).o, &*p.r, p.pin);
            if r.gb.is_null() || pin.is_null() || leaf < 0 || leaf >= (*s.store).ncols {
                return Ok(None);
            }
            if leaf_has_col_delta(p, leaf as usize) {
                return Ok(None);
            }
            let map = (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>().as_ref();
            let phys = sift_cmap_direct_col(map.map(|m| m), leaf);
            if phys < 0 || (*pin).header().is_none_or(|hdr| phys >= i32::from(hdr.ncols)) {
                return Ok(None);
            }
            let exc_p = pg_pin_exc(&*o.rel, &mut *pin)?;
            let g = (*r.gb).granule_id;
            if sift_f2_exc_has(exc_p.as_ptr().cast(), exc_p.len() as c_int, g, phys) {
                return Ok(None);
            }
            let zbase = pg_pin_zones(&*o.rel, &mut *pin, phys)?;
            if zbase.is_empty() {
                return Ok(None);
            }
            Ok(Some((zbase[g as usize], u32::from((*r.gb).nrows))))
        })
    }
}
pub(crate) fn store_ensure_want_chunks(
    p: &mut CSiftStorePart,
    want: Option<&[bool]>,
    need_tids: bool,
) -> Result<(), SiftError> {
    unsafe {
        let rel = p.rel();
        let (nc, loaded, chunks, n) = {
            let pv = p.view();
            let nc = pv.sv.store.ncols.max(0) as usize;
            let rv = p.read_view(0, nc, 0);
            let loaded: Vec<bool> = rv.views.iter().map(|v| !v.isnull.is_null()).collect();
            let pc = pv.col_map.map(|m| crate::guard::opt_slice(m.phys_col, nc));
            let pars = crate::guard::opt_slice(pv.sv.store.parent, nc);
            let mut chunks = vec![0i32; nc * 2 + 1];
            let n = plan_ensure_want_chunks_into(want, &loaded, pc, pars, need_tids, SIFT_COL_TID_IDX, &mut chunks);
            (nc, loaded, chunks, n)
        };
        let _ = (nc, loaded);
        if n > 0 {
            let gb_mut =
                p.read_mut().view_mut(0, 0).gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
            let _ = pg_gbuf_ensure_chunks(rel, gb_mut, &chunks[..n])?;
        }
        Ok(())
    }
}
pub(crate) fn store_scan_load_views(
    p: &mut CSiftStorePart,
    want: &[bool],
    mask: &[u64; SIFT_DV_MASK_WORDS],
    live: u32,
) -> Result<(), SiftError> {
    unsafe {
        let nrows = usize::from(p.buffer()?.nrows);
        let mut sparse = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
        let count = active_rows_sparse(mask, live, nrows, &mut sparse);
        let rows = &sparse[..count];
        for (leaf, &needed) in want.iter().enumerate() {
            if !needed || !p.read_view(0, want.len(), 0).views[leaf].isnull.is_null() {
                continue;
            }
            let (phys, has_map) = {
                let pv = p.view();
                let map = pv.col_map;
                let phys = match map {
                    Some(m) => c_int::from(*m.phys_col.add(leaf)),
                    None => leaf as i32,
                };
                if phys < 0 && leaf_is_path_impl(Some(pv.sv.store), leaf as i32) {
                    let name = pv
                        .sv
                        .schema
                        .and_then(|sv| sv.col(leaf))
                        .and_then(|c| sift_pg_base::guard::opt_cstr(c.name))
                        .unwrap_or("");
                    crate::storage::store::filter::unsupported_column(name)?;
                }
                (phys, map.is_some())
            };
            let view = if phys < 0 && has_map {
                constant_view(p, leaf, rows)?
            } else {
                leaf_view_for_phys(p, leaf, phys, Some(mask), rows)?
            };
            p.read_view_mut(0, want.len()).views[leaf] = view;
        }
        patch_loaded_elems(p)
    }
}
fn build_phys_bitmap<'a>(p: &'a CSiftStorePart, lw: &[bool]) -> Result<(&'a mut [bool], usize), SiftError> {
    unsafe {
        let pv = p.view();
        let pncols = pv.part()?.hdr().ncols as usize;
        let nc = pv.sv.store.ncols.max(0) as usize;
        let pc = pv.col_map.map(|m| crate::guard::opt_slice(m.phys_col, nc));
        let (pw, cnt) = build_phys_col_bitmap(lw, pc, pv.sv.parent, pncols);
        let dst = sift_pg_base::pg::mem::alloc_typed_in::<bool>(pv.cx.as_ptr(), pncols.max(1), true)?;
        sift_pg_base::guard::write_slice(dst, pw.as_ref());
        Ok((sift_pg_base::guard::opt_slice_mut(dst, pncols.max(1)), cnt))
    }
}
pub(crate) fn store_scan_init_phys(p: &mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let (phys, pw_ptr, ppw_ptr, all_phys_want, has_out_only) = {
            let pv = p.view();
            let phys = store_part_phys_impl(pv.sv.store, pv.col_map.map(|m| m), Some(pv.cx))?
                .map_or(ptr::null(), |v| v.into_raw().cast());
            let ncols = pv.sv.store.ncols.max(0) as usize;
            let (pw, nwant) = build_phys_bitmap(p, crate::guard::opt_slice(pv.scan.want, ncols))?;
            let (ppw, _) = build_phys_bitmap(p, crate::guard::opt_slice(pv.scan.pred_want, ncols))?;
            let all_phys_want = nwant == pv.part()?.hdr().ncols as usize;
            let out_want = crate::guard::opt_slice(pv.scan.out_want, ncols);
            let pred_want = crate::guard::opt_slice(pv.scan.pred_want, ncols);
            let has_out_only = out_want.iter().zip(pred_want.iter()).any(|(&o, &pr)| o && !pr);
            (phys, pw.as_ptr(), ppw.as_ptr(), all_phys_want, has_out_only)
        };
        let r = p.read_mut();
        r.phys = phys;
        r.phys_want = pw_ptr;
        r.phys_pred_want = ppw_ptr;
        r.all_phys_want = all_phys_want;
        r.has_out_only = has_out_only;
        Ok(())
    }
}
pub(crate) fn store_part_dicts_answer(
    p: &mut CSiftStorePart,
    offer: &super::scan::DictOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let pv = p.view();
        let o = pv.sv.opts;
        let Some(dict_leaves) = pv.sv.dict_leaves else {
            return Ok(false);
        };
        if !pv.sv.preds.is_empty()
            || o.nzones != 0
            || !pv.sv.dyn_preds.is_empty()
            || !o.bridge.is_null()
            || !o.row_mask.is_null()
            || !o.router.is_null()
            || o.tid_range
            || !o.bound.is_null()
        {
            return Ok(false);
        }
        let is_mvcc = sift_store_mvcc(pv.sv.snap);
        if pv.scan.tvis.serializable
            || !is_mvcc
            || pv.desc.ndead != 0
            || sift_vis_part_class(
                &*ptr::from_ref(pv.desc).cast(),
                pv.px.is_some() || pv.sv.staged_px.is_some(),
                pv.scan.tvis.snap_xmin,
            ) != SIFT_VIS_PART_CLEAN
        {
            return Ok(false);
        }
        let nl = o.nleaves.max(0) as usize;
        let leaves = sift_pg_base::guard::opt_slice(o.leaves, nl);
        if p.has_col_delta {
            let mut want_bloom = 0u64;
            for &leaf in leaves {
                if leaf < 0 {
                    return Ok(false);
                }
                let attno = pv.sv.leaf_attno[leaf as usize];
                if attno <= 0 {
                    return Ok(false);
                }
                want_bloom |= super::types::cd_att_bit(attno);
            }
            if want_bloom != 0 && (super::scan_part::store_part_att_bloom(p, want_bloom)? & want_bloom) != 0 {
                return Ok(false);
            }
        }
        let pin_mut = p.pin.as_mut().ok_or_else(|| SiftError::invariant("missing store part pin"))?;
        let exc_p = pg_pin_exc(pv.sv.rel, pin_mut)?;
        let exc = exc_p;
        let phys_s = pv.read.view(0, pv.sv.store.ncols.max(0) as usize, 0).phys;
        let mut dicts: Vec<CSiftGranuleDict> = vec![FromZeros::new_zeroed(); nl.max(1)];
        for (j, &leaf) in leaves.iter().enumerate() {
            let phys = phys_s.map_or(leaf, |ps| c_int::from(ps[leaf as usize]));
            if !dict_leaves[leaf as usize] || phys < 0 {
                continue;
            }
            if exc.iter().any(|e| i32::from(e.col) == phys) {
                continue;
            }
            let pd_p = pg_part_dict_load(pv.sv.rel, pv.part()?, phys, c_int::from(SIFT_DICT_KIND_STR))?;
            if let Some(pd) = pd_p {
                dicts[j].n = pd.n;
                dicts[j].off = pd.off;
                dicts[j].bytes = pd.bytes;
                dicts[j].part = true;
            }
        }
        sift_pg_base::pg::pg_try_call(|| offer(pv.desc, &dicts))
    }
}
pub(crate) fn store_scan_refuse_unsure(p: &CSiftStorePart) -> Result<(), SiftError> {
    let pv = p.view();
    if pv.scan.ncheck <= 0 {
        return Ok(());
    }
    let nc = pv.sv.store.ncols.max(0) as usize;
    let rv = unsafe { pv.read.view(0, nc, 0) };
    let nr = usize::from(unsafe { pv.read.buffer()? }.nrows);
    let check_cols = unsafe { crate::guard::opt_slice(pv.scan.check_cols, pv.scan.ncheck as usize) };
    let mut slices: Vec<(&[bool], &[u8])> = Vec::new();
    for &col in check_cols {
        let v = &rv.views[col as usize];
        if !v.tag.is_null() {
            slices.push(unsafe { (crate::guard::opt_slice(v.isnull, nr), crate::guard::opt_slice(v.tag, nr)) });
        }
    }
    if !slices.is_empty() && has_unsure_live_row(nr, &pv.read.live[..nr.div_ceil(64)], &slices) {
        crate::storage::store::filter::numeric_nan()?;
    }
    Ok(())
}
