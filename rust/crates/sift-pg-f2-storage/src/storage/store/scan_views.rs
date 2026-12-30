use super::leaf_is_path_impl;
use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;
use super::scan::store_part_phys_impl;
use super::types::{
    CSiftColDeltaGranMap, CSiftF2ColMap, CSiftGranuleDict, CSiftPartDict, CSiftStorePart,
    SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_COL_TID_IDX, SIFT_COLK_GROUP, SIFT_COLTAG_WIDE_BLOB, SIFT_DICT_KIND_STR,
    SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK, SIFT_VIS_PART_CLEAN, cd_att_bit,
    pg_alloc, pg_alloc0, run_store,
};
use crate::f2::manifest::col_delta_idx::patch_next;
use crate::f2::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_of;
use crate::f2::storage::abi::structs::{CColView, CSiftF2Store};
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::vis::sift_vis_part_class;
use crate::storage::store::pg::{
    pg_decode_payloads, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc, pg_pin_zones,
    pg_snap_is_mvcc,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_l0::scan_algo::active_rows_sparse;
use sift_f2_part::store::scan::{
    build_phys_col_bitmap, has_unsure_live_row, plan_ensure_want_chunks_into,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
fn leaf_has_col_delta(p: *const CSiftStorePart, leaf: usize) -> bool {
    unsafe {
        let gb = &*(*(*p).r).gb;
        if gb.patch.is_null() || gb.patch_arg.is_null() {
            return false;
        }
        let gm = &*gb.patch_arg.cast::<CSiftColDeltaGranMap>();
        let attno = *(*(*(*p).s).store).leaf_attno.add(leaf);
        (gm.attnum_bloom & cd_att_bit(attno)) != 0
    }
}
fn exc_payload(
    p: *mut CSiftStorePart,
    phys: c_int,
    r: c_int,
) -> Result<(*const c_char, u32), SiftError> {
    let gcx = unsafe { (*(*p).r).gcx };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(gcx) };
    let res = crate::storage::store::filter::exc_payload(
        unsafe { (&raw const (*(*(*p).r).gb).view).cast_mut().cast() },
        phys,
        r,
    );
    drop(_mcxt);
    let (op_payload, op_length) = res?;
    Ok((op_payload.cast(), op_length as u32))
}
fn read_wide_blob_raw(
    st: *const CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    attno: i16,
    ref_p: *const c_char,
    ref_len: u32,
    gcx: *mut sift_abi::HostMemCtx,
) -> Result<(*const c_char, u32), SiftError> {
    let (op_data, op_bytes) = crate::storage::store::filter::wide(
        st.cast_mut(),
        rel,
        ref_p.cast_mut().cast(),
        gcx,
        c_int::from(attno),
        u64::from(ref_len),
    )?;
    Ok((op_data.cast(), op_bytes as u32))
}
fn alloc_typed<T>(
    cond: bool,
    gcx: *mut sift_abi::HostMemCtx,
    n: usize,
) -> Result<*mut T, SiftError> {
    if cond {
        Ok(pg_alloc0(gcx, size_of::<T>() * n.max(1))?.cast())
    } else {
        Ok(ptr::null_mut())
    }
}
fn selected_rows(rows: &[u16], n: usize) -> impl Iterator<Item = usize> + '_ {
    let dense = if rows.is_empty() { n } else { 0 };
    (0..dense).chain(rows.iter().copied().map(usize::from))
}
fn constant_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    map: *const CSiftF2ColMap,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let (gb, gcx, store) = (&*(*(*p).r).gb, (*(*p).r).gcx, &*(*(*p).s).store);
        let n = usize::from(gb.nrows);
        let (attno, kind, missing) = (
            *store.leaf_attno.add(leaf),
            *store.kinds.add(leaf),
            *(*map).missing_cell.add(leaf),
        );
        let has_cd = leaf_has_col_delta(p, leaf);
        let isnull = pg_alloc0(gcx, n.max(1))?.cast::<bool>();
        let tags = alloc_typed::<u8>(missing.tag != 0 || has_cd, gcx, n)?;
        let ints = alloc_typed::<i64>(kind as u32 == SIFT_CELL_INT, gcx, n)?;
        let fs = alloc_typed::<f64>(kind as u32 == SIFT_CELL_F8, gcx, n)?;
        let ss = alloc_typed::<*const c_char>(kind as u32 == SIFT_CELL_STR, gcx, n)?;
        let lens = alloc_typed::<u32>(kind as u32 == SIFT_CELL_STR, gcx, n)?;
        let isnull_s = sift_pg_base::guard::opt_slice_mut(isnull, n);
        let tags_s = sift_pg_base::guard::opt_slice_mut(tags, n);
        let ints_s = sift_pg_base::guard::opt_slice_mut(ints, n);
        let fs_s = sift_pg_base::guard::opt_slice_mut(fs, n);
        let ss_s = sift_pg_base::guard::opt_slice_mut(ss, n);
        let lens_s = sift_pg_base::guard::opt_slice_mut(lens, n);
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
            let mut it = CSiftColDeltaPatchIter {
                n: 0,
                at: [ptr::null(); 4],
                end: [ptr::null(); 4],
            };
            sift_col_delta_patches_of(&mut it, gb.patch_arg.cast(), attno);
            loop {
                let patch = patch_next(&mut it);
                if patch.is_null() {
                    break;
                }
                let pf = &*patch;
                let r = usize::from(pf.row_ordinal);
                if r >= n {
                    continue;
                }
                let is_n = (pf.flags & SIFT_CDCOL_IS_NULL) != 0;
                isnull_s[r] = is_n;
                if !tags_s.is_empty() {
                    tags_s[r] = if (pf.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                        pf.tag
                    } else {
                        0
                    };
                }
                if !ints_s.is_empty() {
                    ints_s[r] = if is_n { 0 } else { pf.val_bits as i64 };
                }
                if !fs_s.is_empty() {
                    fs_s[r] = if is_n {
                        0.0
                    } else {
                        f64::from_bits(pf.val_bits)
                    };
                }
                if !ss_s.is_empty() {
                    ss_s[r] = if is_n {
                        ptr::null()
                    } else {
                        pf.val_bits as usize as *const c_char
                    };
                    lens_s[r] = if is_n { 0 } else { u32::from(pf.vlen) };
                }
            }
        }
        let mut v: CColView = FromZeros::new_zeroed();
        v.kind = kind as u32;
        v.isnull = isnull;
        v.tag = tags;
        v.i = ints;
        v.f = fs;
        v.s = ss;
        v.slen = lens;
        Ok(v)
    }
}
fn codes_view(
    p: *mut CSiftStorePart,
    phys: c_int,
    mask: *const u64,
) -> Result<Option<CColView>, SiftError> {
    let (gb, gcx) = unsafe { (&*(*(*p).r).gb, (*(*p).r).gcx) };
    let n = usize::from(gb.nrows);
    let codes = pg_alloc(gcx, size_of::<u32>() * n.max(1))?.cast::<u32>();
    let nulls = pg_alloc0(gcx, n.max(1))?.cast::<bool>();
    let tags = pg_alloc(gcx, n.max(1))?.cast::<u8>();
    let dict = pg_alloc(gcx, size_of::<CSiftGranuleDict>())?.cast::<CSiftGranuleDict>();
    let sc_valid = crate::storage::store::filter::string_codes(
        (&raw const gb.view).cast_mut(),
        codes.cast(),
        nulls.cast(),
        dict.cast(),
        phys,
    )?;
    if !sc_valid {
        return Ok(None);
    }
    crate::storage::store::filter::tags((&raw const gb.view).cast_mut(), tags.cast(), phys)?;
    for r in 0..n {
        if unsafe { *tags.add(r) } == SIFT_COLTAG_WIDE_BLOB {
            let live = mask.is_null() || unsafe { ((*mask.add(r >> 6) >> (r & 63)) & 1) != 0 };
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
fn decode_view_op(
    cdef: *const c_void,
    gview: *const sift_pg_col::host::types::CGranuleView,
    phys: c_int,
    nrows: u32,
    want_codes: bool,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    let mut v: CColView = FromZeros::new_zeroed();
    crate::storage::store::filter::decode_view(
        cdef.cast(),
        gview.cast_mut(),
        if rows.is_empty() {
            ptr::null_mut()
        } else {
            rows.as_ptr().cast_mut().cast()
        },
        (&raw mut v).cast(),
        phys,
        rows.len() as i32,
        u64::from(nrows),
        want_codes,
    )?;
    Ok(v)
}
fn sparse_decoded_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let (s, o, gb, gcx) = (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx);
        let want_codes = kind as u32 == SIFT_CELL_STR
            && !o.dict_leaves.is_null()
            && *o.dict_leaves.add(leaf)
            && gb.patch.is_null();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let res = (|| -> Result<CColView, SiftError> {
            let cdef = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
                .and_then(|sv| sv.col_ptr(leaf))
                .unwrap_or(ptr::null());
            let gview = &raw const gb.view;
            let mut v = decode_view_op(
                cdef.cast(),
                gview,
                phys,
                u32::from(gb.nrows),
                want_codes,
                rows,
            )?;
            if !v.dcode.is_null() && !v.tag.is_null() {
                let has_blob = rows
                    .iter()
                    .any(|&r| *v.tag.add(usize::from(r)) == SIFT_COLTAG_WIDE_BLOB);
                if has_blob {
                    v = decode_view_op(cdef.cast(), gview, phys, u32::from(gb.nrows), false, rows)?;
                }
            }
            if kind as u32 == SIFT_CELL_STR && v.dcode.is_null() && !v.tag.is_null() {
                let attno = *(*s.store).leaf_attno.add(leaf);
                for &row in rows {
                    let r = usize::from(row);
                    if *v.tag.add(r) == SIFT_COLTAG_WIDE_BLOB {
                        let (ref_p, ref_len) = exc_payload(p, phys, r as i32)?;
                        let (val_p, val_len) =
                            read_wide_blob_raw(s.store, o.rel, attno, ref_p, ref_len, gcx)?;
                        v.s.cast_mut().add(r).write(val_p);
                        v.slen.cast_mut().add(r).write(val_len);
                        v.isnull.cast_mut().add(r).write(false);
                    }
                }
            }
            if leaf_is_path_impl(s.store, leaf as i32) && !v.tag.is_null() {
                pg_decode_payloads(gview, phys, &mut v)?;
            }
            Ok(v)
        })();
        drop(_mcxt);
        res
    }
}
fn decoded_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    mask: *const u64,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let (s, o, gb, gcx) = (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx);
        let pu = phys as usize;
        let Some(cdef) = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
            .and_then(|sv| sv.col(leaf))
        else {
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
        if kind as u32 == SIFT_CELL_STR
            && !o.dict_leaves.is_null()
            && *o.dict_leaves.add(leaf)
            && !leaf_has_col_delta(p, leaf)
        {
            if let Some(cv) = codes_view(p, phys, mask)? {
                return Ok(cv);
            }
        }
        if !(*gb.col_decoded.add(pu)) {
            super::op_dispatch_scan::decode_buffer((*(*p).r).gb.cast(), phys, kind)?;
        }
        let mut v: CColView = FromZeros::new_zeroed();
        v.kind = kind as u32;
        v.isnull = *gb.col_isnull.add(pu);
        v.tag = *gb.col_tag.add(pu);
        v.i = *gb.col_i.add(pu);
        v.f = *gb.col_f.add(pu);
        if kind as u32 == SIFT_CELL_STR {
            let n = usize::from(gb.nrows);
            let ss = pg_alloc(gcx, size_of::<*const c_char>() * n.max(1))?.cast::<*const c_char>();
            let lens = pg_alloc(gcx, size_of::<u32>() * n.max(1))?.cast::<u32>();
            let tags = *gb.col_tag.add(pu);
            let nulls = if !tags.is_null() {
                let cp = pg_alloc(gcx, n.max(1))?.cast::<bool>();
                sift_pg_base::guard::copy_opt(*gb.col_isnull.add(pu), cp, n);
                cp
            } else {
                *gb.col_isnull.add(pu)
            };
            let (attno, col_s) = (*(*s.store).leaf_attno.add(leaf), *gb.col_s.add(pu));
            for r in 0..n {
                let wide = !tags.is_null()
                    && *tags.add(r) == SIFT_COLTAG_WIDE_BLOB
                    && (mask.is_null() || { ((*mask.add(r >> 6) >> (r & 63)) & 1) != 0 });
                if wide {
                    let (ref_p, ref_len) = exc_payload(p, phys, r as i32)?;
                    let (val_p, val_len) =
                        read_wide_blob_raw(s.store, o.rel, attno, ref_p, ref_len, gcx)?;
                    ss.add(r).write(val_p);
                    lens.add(r).write(val_len);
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
        if leaf_is_path_impl(s.store, leaf as i32) && !v.tag.is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
            let res = pg_decode_payloads((&raw const gb.view), phys, &mut v);
            drop(_mcxt);
            res?;
        }
        Ok(v)
    }
}
fn widened_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    scale: u8,
    mask: *const u64,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let (gb, gcx, attno) = (
            &*(*(*p).r).gb,
            (*(*p).r).gcx,
            *(*(*(*p).s).store).leaf_attno.add(leaf),
        );
        let n = usize::from(gb.nrows);
        let ss = pg_alloc0(gcx, size_of::<*const c_char>() * n.max(1))?.cast::<*const c_char>();
        let lens = pg_alloc0(gcx, size_of::<u32>() * n.max(1))?.cast::<u32>();
        let nulls = pg_alloc0(gcx, n.max(1))?.cast::<bool>();
        let rows = if !rows.is_empty() && leaf_has_col_delta(p, leaf) {
            &[]
        } else {
            rows
        };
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
                    let (pay, plen) = exc_payload(p, phys, r as i32)?;
                    let d_data = crate::storage::store::filter::numeric_exception(
                        pay.cast_mut().cast(),
                        u64::from(plen),
                        gcx,
                    )?;
                    ss.add(r).write(d_data.cast());
                    lens.add(r).write(plen);
                } else if !is_n {
                    let (d_data, d_bytes) =
                        crate::storage::store::filter::numeric(*dv.i.add(r), c_int::from(scale))?;
                    ss.add(r).write(d_data.cast());
                    lens.add(r).write(d_bytes as u32);
                }
            }
            if rows.is_empty() {
                super::op_dispatch_scan::patch_widened(
                    (*(*p).r).gb.cast(),
                    nulls.cast(),
                    ss.cast(),
                    lens.cast(),
                    c_int::from(attno),
                    c_int::from(scale),
                )?;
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
fn element_view(p: *mut CSiftStorePart, leaf: usize, phys: c_int) -> Result<CColView, SiftError> {
    unsafe {
        let (s, o, gb, gcx) = (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        let res = (|| -> Result<CColView, SiftError> {
            let cdef = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
                .and_then(|sv| sv.col_ptr(leaf))
                .unwrap_or(ptr::null());
            let gview = &raw const gb.view;
            let want_codes = !o.dict_leaves.is_null() && *o.dict_leaves.add(leaf);
            let mut v = decode_view_op(
                cdef.cast(),
                gview,
                phys,
                u32::from(gb.nrows),
                want_codes,
                &[],
            )?;
            pg_decode_payloads(gview, phys, &mut v)?;
            Ok(v)
        })();
        drop(_mcxt);
        res
    }
}
fn resolve_phys_leaf(map: *const CSiftF2ColMap, ncols: c_int, leaf: c_int) -> c_int {
    if leaf < 0 || leaf >= ncols {
        -1
    } else if !map.is_null() {
        c_int::from(unsafe { *(*map).phys_col.add(leaf as usize) })
    } else {
        leaf
    }
}
unsafe extern "C" fn load_group_leaves_cb(ctx: *mut c_void, leaves: *const c_int, nleaves: c_int) {
    unsafe {
        let p = ctx.cast::<CSiftStorePart>();
        run_store(ptr::null_mut(), (), || {
            let (s, o, r) = (&*(*p).s, &*(*(*p).s).o, &*(*p).r);
            let (map, ncols, ls) = (
                (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>(),
                (*s.store).ncols,
                crate::guard::opt_slice(leaves, nleaves.max(0) as usize),
            );
            let mut chunks = Vec::with_capacity(ls.len());
            for &leaf in ls {
                let phys = resolve_phys_leaf(map, ncols, leaf);
                if phys >= 0 && (*r.views.add(leaf as usize)).isnull.is_null() {
                    chunks.push(phys + 1);
                }
            }
            if !chunks.is_empty() {
                let _ = pg_gbuf_ensure_chunks(o.rel, r.gb, &chunks)?;
            }
            for &leaf in ls {
                let phys = resolve_phys_leaf(map, ncols, leaf);
                if phys < 0 || !((*r.views.add(leaf as usize)).isnull.is_null()) {
                    continue;
                }
                let lu = leaf as usize;
                let v = leaf_view_for_phys(p, lu, phys, map, ptr::null(), &[])?;
                r.views.add(lu).write(v);
            }
            Ok(())
        });
    }
}
fn leaf_view_for_phys(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    map: *const CSiftF2ColMap,
    mask: *const u64,
    rows: &[u16],
) -> Result<CColView, SiftError> {
    unsafe {
        let s = &*(*p).s;
        let is_elem = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
            .and_then(|sv| sv.col(leaf))
            .is_some_and(|c| c.parent >= 0);
        if is_elem {
            element_view(p, leaf, phys)
        } else if !map.is_null()
            && (*(*map).phys_kind.add(leaf)) as u32 == SIFT_CELL_INT
            && (*(*s.store).kinds.add(leaf)) as u32 == SIFT_CELL_STR
        {
            widened_view(p, leaf, phys, *(*map).old_scale.add(leaf), mask, rows)
        } else {
            decoded_view(p, leaf, phys, *(*s.store).kinds.add(leaf), mask, rows)
        }
    }
}
fn patch_loaded_elems(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let (s, r) = (&*(*p).s, &*(*p).r);
        let patch_arg = (*r.gb).patch_arg;
        if patch_arg.is_null() {
            return Ok(());
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.gcx);
        let res = super::op_dispatch_scan::patch_granule(
            patch_arg,
            (*s.store).spec.parent.cast_mut().cast(),
            (*s.store).leaf_attno.cast(),
            r.views.cast(),
            r.gcx,
            (load_group_leaves_cb as *const ()).cast_mut().cast(),
            (*s.store).ncols,
            c_int::from((*r.gb).nrows),
            p.cast(),
        );
        drop(_mcxt);
        res
    }
}
pub(crate) unsafe extern "C" fn store_deferred_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    mask: *const u64,
    n: c_int,
) {
    unsafe {
        let p = ctx.cast::<CSiftStorePart>();
        run_store(ptr::null_mut(), (), || {
            if nleaves <= 0 {
                return Ok(());
            }
            let (s, r) = (&*(*p).s, &*(*p).r);
            let ncols = (*s.store).ncols.max(0) as usize;
            let mut want = vec![false; ncols.max(1)];
            let mut any = false;
            let ls = crate::guard::opt_slice(leaves, nleaves.max(0) as usize);
            for &leaf in ls {
                if leaf >= 0
                    && (leaf as usize) < ncols
                    && (*r.views.add(leaf as usize)).isnull.is_null()
                {
                    want[leaf as usize] = true;
                    any = true;
                }
            }
            if !any {
                return Ok(());
            }
            store_ensure_want_chunks(p, want.as_ptr(), false)?;
            let gn = usize::from((*r.gb).nrows);
            let nw = gn.div_ceil(64);
            let mut keep = [0u64; SIFT_DV_MASK_WORDS];
            if mask.is_null() || n as usize != gn {
                for w in 0..nw {
                    keep[w] = r.live[w] | r.maybe[w];
                }
            } else {
                let ms = crate::guard::opt_slice(mask, nw);
                keep[..nw].copy_from_slice(ms);
            }
            let nlive: u32 = keep[..nw].iter().map(|w| w.count_ones()).sum();
            store_scan_load_views(p, &want[..ncols], &keep, nlive)?;
            store_scan_refuse_unsure(p)
        });
    }
}
pub(crate) unsafe extern "C" fn store_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
) {
    let p = ctx.cast::<CSiftStorePart>();
    run_store(ptr::null_mut(), (), || {
        let (s, o, r) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r) };
        let ncols = unsafe { (*s.store).ncols };
        if leaf < 0 || leaf >= ncols || nelems <= 0 {
            return Ok(());
        }
        let map = unsafe { (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>() };
        let phys = if !map.is_null() {
            c_int::from(unsafe { *(*map).phys_col.add(leaf as usize) })
        } else {
            leaf
        };
        if phys < 0 {
            return Ok(());
        }
        let chunk = phys + 1;
        let _ = pg_gbuf_ensure_chunks(o.rel, r.gb, &[chunk])?;
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(r.gcx) };
        let cdef = unsafe { crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema) }
            .and_then(|sv| sv.col_ptr(leaf as usize))
            .unwrap_or(ptr::null());
        let res = crate::storage::store::filter::decode_elems(
            cdef.cast(),
            unsafe { (&raw const (*r.gb).view).cast_mut() },
            elems.cast_mut().cast(),
            unsafe { r.views.add(leaf as usize).cast() },
            phys,
            nelems,
        )
        .and_then(|()| patch_loaded_elems(p));
        drop(_mcxt);
        res
    });
}
pub(crate) unsafe extern "C" fn store_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
) -> bool {
    unsafe {
        let p = ctx.cast::<CSiftStorePart>();
        run_store(ptr::null_mut(), false, || {
            let (s, o, r, pin) = (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin);
            if r.gb.is_null() || pin.is_null() || leaf < 0 || leaf >= (*s.store).ncols {
                return Ok(false);
            }
            if leaf_has_col_delta(p, leaf as usize) {
                return Ok(false);
            }
            let map = (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>();
            let phys = if !map.is_null() {
                sift_cmap_direct_col(map, leaf)
            } else {
                leaf
            };
            if phys < 0 || (phys as u32) >= u32::from((*(*pin).part).hdr.ncols) {
                return Ok(false);
            }
            let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
            let g = (*r.gb).granule_id;
            if nexc_v > 0 && sift_f2_exc_has(exc_p.cast(), nexc_v, g, phys) {
                return Ok(false);
            }
            let zbase = pg_pin_zones(o.rel, pin, phys)?;
            if zbase.is_null() {
                return Ok(false);
            }
            zone_out.write(*zbase.add(g as usize));
            nrows_out.write(u32::from((*r.gb).nrows));
            Ok(true)
        })
    }
}
pub(crate) fn store_ensure_want_chunks(
    p: *mut CSiftStorePart,
    want: *const bool,
    need_tids: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (s, o, r) = (&*(*p).s, &*(*(*p).s).o, &*(*p).r);
        let map = (*(*p).pin).col_map.cast::<CSiftF2ColMap>();
        let nc = (*s.store).ncols.max(0) as usize;
        let loaded: Vec<bool> = (0..nc)
            .map(|l| !((*r.views.add(l)).isnull.is_null()))
            .collect();
        let w = (!want.is_null()).then(|| crate::guard::opt_slice(want, nc));
        let pc = (!map.is_null()).then(|| crate::guard::opt_slice((*map).phys_col, nc));
        let pars = crate::guard::opt_slice((*s.store).parent, nc);
        let mut chunks = vec![0i32; nc * 2 + 1];
        let n = plan_ensure_want_chunks_into(
            w,
            &loaded,
            pc,
            pars,
            need_tids,
            SIFT_COL_TID_IDX,
            &mut chunks,
        );
        if n > 0 {
            let _ = pg_gbuf_ensure_chunks(o.rel, r.gb, &chunks[..n])?;
        }
        Ok(())
    }
}
pub(crate) fn store_scan_load_views(
    p: *mut CSiftStorePart,
    want: &[bool],
    mask: &[u64; SIFT_DV_MASK_WORDS],
    live: u32,
) -> Result<(), SiftError> {
    let (s, r) = unsafe { (&*(*p).s, &*(*p).r) };
    let gb = unsafe { &*r.gb };
    let map = unsafe { (*gb.pin).col_map.cast::<CSiftF2ColMap>() };
    let mut sparse = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
    let count = active_rows_sparse(mask, live, usize::from(gb.nrows), &mut sparse);
    let rows = &sparse[..count];
    let views = unsafe { crate::guard::opt_slice_mut(r.views, want.len()) };
    for (leaf, (&needed, view)) in want.iter().zip(views).enumerate() {
        if !needed || !view.isnull.is_null() {
            continue;
        }
        let phys = if !map.is_null() {
            c_int::from(unsafe { *(*map).phys_col.add(leaf) })
        } else {
            leaf as i32
        };
        if phys < 0 && leaf_is_path_impl(s.store, leaf as i32) {
            let name =
                unsafe { crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema) }
                    .and_then(|sv| sv.col(leaf))
                    .map_or(ptr::null(), |c| c.name);
            crate::storage::store::filter::unsupported_column(name.cast_mut().cast())?;
        }
        let v = if phys < 0 {
            constant_view(p, leaf, map, rows)?
        } else {
            leaf_view_for_phys(p, leaf, phys, map, mask.as_ptr(), rows)?
        };
        *view = v;
    }
    patch_loaded_elems(p)
}
fn build_phys_bitmap(
    p: *mut CSiftStorePart,
    logical_want: *const bool,
) -> Result<(*mut bool, usize), SiftError> {
    unsafe {
        let (s, map, pncols, pcx) = {
            let s = &*(*p).s;
            (
                s,
                (*(*p).pin).col_map.cast::<CSiftF2ColMap>(),
                (*(*(*p).pin).part).hdr.ncols as usize,
                (*p).cx,
            )
        };
        let nc = (*s.store).ncols.max(0) as usize;
        let lw = crate::guard::opt_slice(logical_want, nc);
        let pc = (!map.is_null()).then(|| crate::guard::opt_slice((*map).phys_col, nc));
        let pars = crate::guard::opt_slice((*s.store).parent, nc);
        let (pw, cnt) = build_phys_col_bitmap(lw, pc, pars, pncols);
        let dst = pg_alloc0(pcx, pncols.max(1))?.cast::<bool>();
        sift_pg_base::guard::write_slice(dst, pw.as_ref());
        Ok((dst, cnt))
    }
}
pub(crate) fn store_scan_init_phys(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let (s, r, map, pcx) = (
            &*(*p).s,
            &mut *(*p).r,
            (*(*p).pin).col_map.cast::<CSiftF2ColMap>(),
            (*p).cx,
        );
        r.phys = store_part_phys_impl(s.store, map, pcx)?;
        let (pw, nwant) = build_phys_bitmap(p, s.want)?;
        let (ppw, _) = build_phys_bitmap(p, s.pred_want)?;
        r.phys_want = pw.cast_const();
        r.phys_pred_want = ppw.cast_const();
        r.all_phys_want = nwant == (*(*(*p).pin).part).hdr.ncols as usize;
        let ncols = (*s.store).ncols.max(0) as usize;
        r.has_out_only = (0..ncols).any(|l| *s.out_want.add(l) && !*s.pred_want.add(l));
        Ok(())
    }
}
pub(crate) fn store_part_dicts_answer(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, r, pin) = (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin);
        if o.part_dict_sink.is_null()
            || o.dict_leaves.is_null()
            || s.sink.is_null()
            || o.npreds != 0
            || o.nzones != 0
            || o.ndyn_preds != 0
            || !o.bridge.is_null()
            || !o.row_mask.is_null()
            || !o.router.is_null()
            || o.tid_range
            || !o.bound.is_null()
        {
            return Ok(false);
        }
        let is_mvcc = pg_snap_is_mvcc(o.snap);
        let d = (*p).d;
        if s.tvis.serializable
            || !is_mvcc
            || (*d).ndead != 0
            || sift_vis_part_class(
                d.cast(),
                !(*p).px.is_null() || !s.staged_px.is_null(),
                s.tvis.snap_xmin,
            ) != SIFT_VIS_PART_CLEAN
        {
            return Ok(false);
        }
        let nl = o.nleaves.max(0) as usize;
        if (*p).has_col_delta {
            let mut want_bloom = 0u64;
            for &leaf in sift_pg_base::guard::opt_slice(o.leaves, nl) {
                if leaf < 0 {
                    return Ok(false);
                }
                let attno = *(*s.store).leaf_attno.add(leaf as usize);
                if attno <= 0 {
                    return Ok(false);
                }
                want_bloom |= super::types::cd_att_bit(attno);
            }
            if want_bloom != 0
                && (super::scan_part::store_part_att_bloom(p, want_bloom)? & want_bloom) != 0
            {
                return Ok(false);
            }
        }
        let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
        let exc = crate::guard::opt_slice(exc_p, nexc_v.max(0) as usize);
        let mut dicts: Vec<CSiftGranuleDict> = vec![FromZeros::new_zeroed(); nl.max(1)];
        for (j, &leaf) in sift_pg_base::guard::opt_slice(o.leaves, nl)
            .iter()
            .enumerate()
        {
            let phys = if !r.phys.is_null() {
                c_int::from(*r.phys.add(leaf as usize))
            } else {
                leaf
            };
            if !*o.dict_leaves.add(leaf as usize) || phys < 0 {
                continue;
            }
            if exc.iter().any(|e| i32::from(e.col) == phys) {
                continue;
            }
            let pd_p =
                pg_part_dict_load(o.rel, (*pin).part, phys, c_int::from(SIFT_DICT_KIND_STR))?;
            if !pd_p.is_null() {
                let pd = &*pd_p.cast::<CSiftPartDict>();
                dicts[j].n = pd.n;
                dicts[j].off = pd.off;
                dicts[j].bytes = pd.bytes;
                dicts[j].part = true;
            }
        }
        super::op_dispatch_scan::offer_dicts(
            o.part_dict_sink,
            s.sink_arg,
            d.cast_mut().cast(),
            dicts.as_ptr().cast_mut().cast(),
        )
    }
}
pub(crate) fn store_scan_refuse_unsure(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    let (s, r) = unsafe { (&*(*p).s, &*(*p).r) };
    if s.ncheck <= 0 {
        return Ok(());
    }
    let nr = usize::from(unsafe { (*r.gb).nrows });
    let mut slices: Vec<(&[bool], &[u8])> = Vec::new();
    for k in 0..s.ncheck as usize {
        let col = unsafe { *s.check_cols.add(k) as usize };
        let v = unsafe { &*r.views.add(col) };
        if !v.tag.is_null() {
            slices.push(unsafe {
                (
                    crate::guard::opt_slice(v.isnull, nr),
                    crate::guard::opt_slice(v.tag, nr),
                )
            });
        }
    }
    if !slices.is_empty() && has_unsure_live_row(nr, &r.live[..nr.div_ceil(64)], &slices) {
        crate::storage::store::filter::numeric_nan()?;
    }
    Ok(())
}
