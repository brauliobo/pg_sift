//! Format 2.0 store scan column views (decoded, sparse, constant, widened,
//! element views, deferred loads, part dicts, and NaN/unsure refusal).
//! Replaces `f2_store_pg_scan_views.c` and `store_scan_ffi.rs`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_f2_part::store_scan::{
    build_phys_col_bitmap, has_unsure_live_row, plan_ensure_want_chunks_into,
};
use sift_host::SiftError;

use crate::f2_store::l0::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_part_class;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_find_row;

use super::leaf_is_path_impl;
use super::pg_ops::{
    pg_decode_payloads, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc, pg_pin_zones,
    pg_snap_is_mvcc,
};
use super::scan::store_part_phys_impl;
use super::scan_rows::store_extract_sparse_rows;
use super::types::{
    CSiftColDeltaGranMap, CSiftColDeltaPatch, CSiftF2ColMap, CSiftGranuleDict, CSiftPartDict,
    CSiftStorePart, CStorePgOp, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_TID_IDX, SIFT_COLK_GROUP, SIFT_COLTAG_WIDE_BLOB,
    SIFT_DICT_KIND_STR, SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK,
    SIFT_VIS_PART_CLEAN, cd_att_bit, pg_alloc, pg_alloc0, pg_mcxt_switch, run_store, store_op,
};

use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;

fn leaf_has_col_delta(p: *const CSiftStorePart, leaf: usize) -> bool {
    // SAFETY: `p`, `p.r`, `p.r.gb`, `p.s` are valid.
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
    let old = pg_mcxt_switch(gcx)?;
    let mut op = CStorePgOp {
        n0: 25,
        p0: unsafe { (&raw const (*(*(*p).r).gb).view).cast_mut().cast() },
        n1: phys,
        n2: r,
        ..Default::default()
    };
    let res = store_op(32, &mut op);
    let _ = pg_mcxt_switch(old);
    res?;
    Ok((op.p1.cast(), op.u0 as u32))
}

fn read_wide_blob_raw(
    st: *const CSiftF2Store,
    rel: *mut c_void,
    attno: i16,
    ref_p: *const c_char,
    ref_len: u32,
    gcx: *mut c_void,
) -> Result<(*const c_char, u32), SiftError> {
    let mut op = CStorePgOp {
        n0: 31,
        p0: st.cast_mut().cast(),
        p1: rel,
        p2: ref_p.cast_mut().cast(),
        p3: gcx,
        n1: c_int::from(attno),
        u0: u64::from(ref_len),
        ..Default::default()
    };
    store_op(32, &mut op)?;
    Ok((op.p4.cast(), op.u1 as u32))
}

fn alloc_typed<T>(cond: bool, gcx: *mut c_void, n: usize) -> Result<*mut T, SiftError> {
    if cond {
        Ok(pg_alloc0(gcx, size_of::<T>() * n.max(1))?.cast())
    } else {
        Ok(ptr::null_mut())
    }
}

fn constant_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    map: *const CSiftF2ColMap,
    rows: *const u16,
    nrows: c_int,
) -> Result<CColView, SiftError> {
    // SAFETY: `p`, `p.r`, `p.r.gb`, `p.s`, `map` are valid.
    let (gb, gcx, store) = unsafe { (&*(*(*p).r).gb, (*(*p).r).gcx, &*(*(*p).s).store) };
    let n = usize::from(gb.nrows);
    let attno = unsafe { *store.leaf_attno.add(leaf) };
    let kind = unsafe { *store.kinds.add(leaf) };
    let missing = unsafe { *(*map).missing_cell.add(leaf) };
    let isnull = pg_alloc0(gcx, n.max(1))?.cast::<bool>();
    let tags = alloc_typed::<u8>(missing.tag != 0 || leaf_has_col_delta(p, leaf), gcx, n)?;
    let ints = alloc_typed::<i64>(kind as u32 == SIFT_CELL_INT, gcx, n)?;
    let fs = alloc_typed::<f64>(kind as u32 == SIFT_CELL_F8, gcx, n)?;
    let ss = alloc_typed::<*const c_char>(kind as u32 == SIFT_CELL_STR, gcx, n)?;
    let lens = alloc_typed::<u32>(kind as u32 == SIFT_CELL_STR, gcx, n)?;
    let count = if !rows.is_null() {
        nrows.max(0) as usize
    } else {
        n
    };
    for j in 0..count {
        let r = if !rows.is_null() {
            usize::from(unsafe { *rows.add(j) })
        } else {
            j
        };
        let patch = if !gb.patch.is_null() {
            unsafe { sift_col_delta_find_row(gb.patch_arg.cast(), attno, r as u16) }
                .cast::<CSiftColDeltaPatch>()
        } else {
            ptr::null()
        };
        let mut c = missing;
        if !patch.is_null() {
            let pf = unsafe { &*patch };
            c.tag = if (pf.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pf.tag
            } else {
                0
            };
            c.isnull = (pf.flags & SIFT_CDCOL_IS_NULL) != 0;
            c.i = pf.val_bits as i64;
            c.f = f64::from_bits(pf.val_bits);
            c.s = pf.val_bits as usize as *const c_char;
            c.slen = u32::from(pf.vlen);
        }
        unsafe {
            isnull.add(r).write(c.isnull);
            if !tags.is_null() {
                tags.add(r).write(c.tag);
            }
            if !ints.is_null() {
                ints.add(r).write(c.i);
            }
            if !fs.is_null() {
                fs.add(r).write(c.f);
            }
            if !ss.is_null() {
                ss.add(r).write(c.s);
                lens.add(r).write(c.slen);
            }
        }
    }
    let mut v: CColView = unsafe { core::mem::zeroed() };
    v.kind = kind as u32;
    v.isnull = isnull;
    v.tag = tags;
    v.i = ints;
    v.f = fs;
    v.s = ss;
    v.slen = lens;
    Ok(v)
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
    let mut sc = CStorePgOp {
        n0: 26,
        p0: (&raw const gb.view).cast_mut().cast(),
        n1: phys,
        p1: codes.cast(),
        p2: nulls.cast(),
        p3: dict.cast(),
        ..Default::default()
    };
    store_op(32, &mut sc)?;
    if !sc.b0 {
        return Ok(None);
    }
    let mut tg = CStorePgOp {
        n0: 27,
        p0: (&raw const gb.view).cast_mut().cast(),
        n1: phys,
        p1: tags.cast(),
        ..Default::default()
    };
    store_op(32, &mut tg)?;
    for r in 0..n {
        if unsafe { *tags.add(r) } == SIFT_COLTAG_WIDE_BLOB {
            let live = mask.is_null() || unsafe { ((*mask.add(r >> 6) >> (r & 63)) & 1) != 0 };
            if live {
                return Ok(None);
            }
        }
    }
    let mut v: CColView = unsafe { core::mem::zeroed() };
    v.kind = SIFT_CELL_STR;
    v.isnull = nulls;
    v.tag = tags;
    v.dcode = codes;
    v.dict = dict.cast();
    Ok(Some(v))
}

fn decode_view_op(
    cdef: *const c_void,
    gview: *const c_void,
    phys: c_int,
    nrows: u32,
    want_codes: bool,
    rows: *const u16,
    nsparse: c_int,
) -> Result<CColView, SiftError> {
    let mut v = MaybeUninit::<CColView>::zeroed();
    let mut op = CStorePgOp {
        n0: 28,
        p0: cdef.cast_mut(),
        p1: gview.cast_mut(),
        p2: rows.cast_mut().cast(),
        p3: v.as_mut_ptr().cast(),
        n1: phys,
        n2: nsparse,
        u0: u64::from(nrows),
        b0: want_codes,
        ..Default::default()
    };
    store_op(32, &mut op)?;
    // SAFETY: op 32/28 initialized `v`.
    Ok(unsafe { v.assume_init() })
}

fn sparse_decoded_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    rows: *const u16,
    nrows: c_int,
) -> Result<CColView, SiftError> {
    let (s, o, gb, gcx) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx) };
    let want_codes = kind as u32 == SIFT_CELL_STR
        && !o.dict_leaves.is_null()
        && unsafe { *o.dict_leaves.add(leaf) }
        && gb.patch.is_null();
    let old = pg_mcxt_switch(gcx)?;
    let res = (|| -> Result<CColView, SiftError> {
        let cdef = unsafe { (*(*s.store).schema).cols.add(leaf).cast() };
        let gview = (&raw const gb.view).cast();
        let mut v = decode_view_op(
            cdef,
            gview,
            phys,
            u32::from(gb.nrows),
            want_codes,
            rows,
            nrows,
        )?;
        let nr = nrows.max(0) as usize;
        if !v.dcode.is_null() && !v.tag.is_null() {
            let has_blob = (0..nr)
                .any(|j| unsafe { *v.tag.add(usize::from(*rows.add(j))) == SIFT_COLTAG_WIDE_BLOB });
            if has_blob {
                v = decode_view_op(cdef, gview, phys, u32::from(gb.nrows), false, rows, nrows)?;
            }
        }
        if kind as u32 == SIFT_CELL_STR && v.dcode.is_null() && !v.tag.is_null() {
            let attno = unsafe { *(*s.store).leaf_attno.add(leaf) };
            for j in 0..nr {
                let r = usize::from(unsafe { *rows.add(j) });
                if unsafe { *v.tag.add(r) } == SIFT_COLTAG_WIDE_BLOB {
                    let (ref_p, ref_len) = exc_payload(p, phys, r as c_int)?;
                    let (val_p, val_len) =
                        read_wide_blob_raw(s.store, o.rel, attno, ref_p, ref_len, gcx)?;
                    unsafe {
                        v.s.cast_mut().add(r).write(val_p);
                        v.slen.cast_mut().add(r).write(val_len);
                        v.isnull.cast_mut().add(r).write(false);
                    }
                }
            }
        }
        if leaf_is_path_impl(s.store, leaf as c_int) && !v.tag.is_null() {
            pg_decode_payloads(gview, phys, &mut v)?;
        }
        Ok(v)
    })();
    let _ = pg_mcxt_switch(old);
    res
}

fn decoded_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    kind: c_int,
    mask: *const u64,
    rows: *const u16,
    nrows: c_int,
) -> Result<CColView, SiftError> {
    let (s, o, gb, gcx) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx) };
    let pu = phys as usize;
    let cdef = unsafe { &*(*(*s.store).schema).cols.add(leaf) };
    if !rows.is_null()
        && nrows > 0
        && !unsafe { *gb.col_decoded.add(pu) }
        && !leaf_has_col_delta(p, leaf)
        && cdef.parent < 0
        && cdef.kind != SIFT_COLK_GROUP
    {
        return sparse_decoded_view(p, leaf, phys, kind, rows, nrows);
    }
    if kind as u32 == SIFT_CELL_STR
        && !o.dict_leaves.is_null()
        && unsafe { *o.dict_leaves.add(leaf) }
        && gb.patch.is_null()
    {
        if let Some(cv) = codes_view(p, phys, mask)? {
            return Ok(cv);
        }
    }
    if !unsafe { *gb.col_decoded.add(pu) } {
        let mut dec = CStorePgOp {
            n0: 4,
            p0: unsafe { (*(*p).r).gb.cast() },
            n1: phys,
            n2: kind,
            ..Default::default()
        };
        store_op(31, &mut dec)?;
    }
    let mut v: CColView = unsafe { core::mem::zeroed() };
    unsafe {
        v.kind = kind as u32;
        v.isnull = *gb.col_isnull.add(pu);
        v.tag = *gb.col_tag.add(pu);
        v.i = *gb.col_i.add(pu);
        v.f = *gb.col_f.add(pu);
    }
    if kind as u32 == SIFT_CELL_STR {
        let n = usize::from(gb.nrows);
        let ss = pg_alloc(gcx, size_of::<*const c_char>() * n.max(1))?.cast::<*const c_char>();
        let lens = pg_alloc(gcx, size_of::<u32>() * n.max(1))?.cast::<u32>();
        let tags = unsafe { *gb.col_tag.add(pu) };
        let nulls = if !tags.is_null() {
            let cp = pg_alloc(gcx, n.max(1))?.cast::<bool>();
            unsafe { ptr::copy_nonoverlapping(*gb.col_isnull.add(pu), cp, n) };
            cp
        } else {
            unsafe { *gb.col_isnull.add(pu) }
        };
        let attno = unsafe { *(*s.store).leaf_attno.add(leaf) };
        let col_s = unsafe { *gb.col_s.add(pu) };
        for r in 0..n {
            let wide = !tags.is_null()
                && unsafe { *tags.add(r) } == SIFT_COLTAG_WIDE_BLOB
                && (mask.is_null() || unsafe { ((*mask.add(r >> 6) >> (r & 63)) & 1) != 0 });
            if wide {
                let (ref_p, ref_len) = exc_payload(p, phys, r as c_int)?;
                let (val_p, val_len) =
                    read_wide_blob_raw(s.store, o.rel, attno, ref_p, ref_len, gcx)?;
                unsafe {
                    ss.add(r).write(val_p);
                    lens.add(r).write(val_len);
                    nulls.add(r).write(false);
                }
                continue;
            }
            unsafe {
                let sc = &*col_s.add(r);
                ss.add(r).write(sc.p);
                lens.add(r).write(sc.len);
            }
        }
        v.s = ss;
        v.slen = lens;
        v.isnull = nulls;
    }
    if leaf_is_path_impl(s.store, leaf as c_int) && !v.tag.is_null() {
        let old = pg_mcxt_switch(gcx)?;
        let res = pg_decode_payloads((&raw const gb.view).cast(), phys, &mut v);
        let _ = pg_mcxt_switch(old);
        res?;
    }
    Ok(v)
}

fn widened_view(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    scale: u8,
    mask: *const u64,
    rows: *const u16,
    nrows: c_int,
) -> Result<CColView, SiftError> {
    let (gb, gcx, attno) = unsafe {
        (
            &*(*(*p).r).gb,
            (*(*p).r).gcx,
            *(*(*(*p).s).store).leaf_attno.add(leaf),
        )
    };
    let n = usize::from(gb.nrows);
    let ss = pg_alloc0(gcx, size_of::<*const c_char>() * n.max(1))?.cast::<*const c_char>();
    let lens = pg_alloc0(gcx, size_of::<u32>() * n.max(1))?.cast::<u32>();
    let nulls = pg_alloc0(gcx, n.max(1))?.cast::<bool>();
    let sparse = !rows.is_null() && nrows > 0 && !leaf_has_col_delta(p, leaf);
    let dv = decoded_view(
        p,
        leaf,
        phys,
        SIFT_CELL_INT as c_int,
        mask,
        if sparse { rows } else { ptr::null() },
        if sparse { nrows } else { 0 },
    )?;
    let old = pg_mcxt_switch(gcx)?;
    let res = (|| -> Result<(), SiftError> {
        let count = if sparse { nrows as usize } else { n };
        for j in 0..count {
            let r = if sparse {
                usize::from(unsafe { *rows.add(j) })
            } else {
                j
            };
            let exc = !dv.tag.is_null() && unsafe { *dv.tag.add(r) != 0 };
            let is_n = unsafe { *dv.isnull.add(r) } && !exc;
            unsafe {
                nulls.add(r).write(is_n);
                ss.add(r).write(ptr::null());
                lens.add(r).write(0);
            }
            if exc {
                let (pay, plen) = exc_payload(p, phys, r as c_int)?;
                let mut d = CStorePgOp {
                    n0: 32,
                    p0: pay.cast_mut().cast(),
                    p1: gcx,
                    u0: u64::from(plen),
                    b0: true,
                    ..Default::default()
                };
                store_op(32, &mut d)?;
                unsafe {
                    ss.add(r).write(d.p2.cast());
                    lens.add(r).write(plen);
                }
            } else if !is_n {
                let mut d = CStorePgOp {
                    n0: 32,
                    i0: unsafe { *dv.i.add(r) },
                    n1: c_int::from(scale),
                    b0: false,
                    ..Default::default()
                };
                store_op(32, &mut d)?;
                unsafe {
                    ss.add(r).write(d.p2.cast());
                    lens.add(r).write(d.u1 as u32);
                }
            }
        }
        if !sparse {
            let mut pw = CStorePgOp {
                n0: 9,
                p0: unsafe { (*(*p).r).gb.cast() },
                p1: nulls.cast(),
                p2: ss.cast(),
                p3: lens.cast(),
                n1: c_int::from(attno),
                n2: c_int::from(scale),
                ..Default::default()
            };
            store_op(31, &mut pw)?;
        }
        Ok(())
    })();
    let _ = pg_mcxt_switch(old);
    res?;
    let mut out: CColView = unsafe { core::mem::zeroed() };
    out.kind = SIFT_CELL_STR;
    out.isnull = nulls;
    out.s = ss;
    out.slen = lens;
    Ok(out)
}

fn element_view(p: *mut CSiftStorePart, leaf: usize, phys: c_int) -> Result<CColView, SiftError> {
    let (s, o, gb, gcx) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*(*p).r).gb, (*(*p).r).gcx) };
    let old = pg_mcxt_switch(gcx)?;
    let res = (|| -> Result<CColView, SiftError> {
        let cdef = unsafe { (*(*s.store).schema).cols.add(leaf).cast() };
        let gview = (&raw const gb.view).cast();
        let want_codes = !o.dict_leaves.is_null() && unsafe { *o.dict_leaves.add(leaf) };
        let mut v = decode_view_op(
            cdef,
            gview,
            phys,
            u32::from(gb.nrows),
            want_codes,
            ptr::null(),
            0,
        )?;
        pg_decode_payloads(gview, phys, &mut v)?;
        Ok(v)
    })();
    let _ = pg_mcxt_switch(old);
    res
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
    let p = ctx.cast::<CSiftStorePart>();
    run_store(ptr::null_mut(), (), || {
        let (s, o, r) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r) };
        let map = unsafe { (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>() };
        let ncols = unsafe { (*s.store).ncols };
        let ls = unsafe { crate::guard::opt_slice(leaves, nleaves.max(0) as usize) };
        let mut chunks = Vec::with_capacity(ls.len());
        for &leaf in ls {
            let phys = resolve_phys_leaf(map, ncols, leaf);
            if phys >= 0 && unsafe { (*r.views.add(leaf as usize)).isnull.is_null() } {
                chunks.push(phys + 1);
            }
        }
        if !chunks.is_empty() {
            let _ = pg_gbuf_ensure_chunks(o.rel, r.gb, &chunks)?;
        }
        for &leaf in ls {
            let phys = resolve_phys_leaf(map, ncols, leaf);
            if phys < 0 || !unsafe { (*r.views.add(leaf as usize)).isnull.is_null() } {
                continue;
            }
            let lu = leaf as usize;
            let v = leaf_view_for_phys(p, lu, phys, map, ptr::null(), ptr::null(), 0)?;
            unsafe { r.views.add(lu).write(v) };
        }
        Ok(())
    });
}

fn leaf_view_for_phys(
    p: *mut CSiftStorePart,
    leaf: usize,
    phys: c_int,
    map: *const CSiftF2ColMap,
    mask: *const u64,
    rows: *const u16,
    nrows: c_int,
) -> Result<CColView, SiftError> {
    let s = unsafe { &*(*p).s };
    if unsafe { (*(*(*s.store).schema).cols.add(leaf)).parent >= 0 } {
        element_view(p, leaf, phys)
    } else if !map.is_null()
        && unsafe {
            (*(*map).phys_kind.add(leaf)) as u32 == SIFT_CELL_INT
                && (*(*s.store).kinds.add(leaf)) as u32 == SIFT_CELL_STR
        }
    {
        widened_view(
            p,
            leaf,
            phys,
            unsafe { *(*map).old_scale.add(leaf) },
            mask,
            rows,
            nrows,
        )
    } else {
        decoded_view(
            p,
            leaf,
            phys,
            unsafe { *(*s.store).kinds.add(leaf) },
            mask,
            rows,
            nrows,
        )
    }
}

fn patch_loaded_elems(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    let (s, r) = unsafe { (&*(*p).s, &*(*p).r) };
    let patch_arg = unsafe { (*r.gb).patch_arg };
    if patch_arg.is_null() {
        return Ok(());
    }
    let old = pg_mcxt_switch(r.gcx)?;
    let mut op = CStorePgOp {
        n0: 10,
        p0: patch_arg,
        p1: unsafe { (*s.store).spec.parent.cast_mut().cast() },
        p2: unsafe { (*s.store).leaf_attno.cast() },
        p3: r.views.cast(),
        p4: r.gcx,
        p5: (load_group_leaves_cb as *const ()).cast_mut().cast(),
        n1: unsafe { (*s.store).ncols },
        n2: c_int::from(unsafe { (*r.gb).nrows }),
        u0: p as usize as u64,
        ..Default::default()
    };
    let res = store_op(31, &mut op);
    let _ = pg_mcxt_switch(old);
    res
}

pub(crate) unsafe extern "C" fn store_deferred_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    mask: *const u64,
    n: c_int,
) {
    let p = ctx.cast::<CSiftStorePart>();
    run_store(ptr::null_mut(), (), || {
        if nleaves <= 0 {
            return Ok(());
        }
        let (s, r) = unsafe { (&*(*p).s, &*(*p).r) };
        let ncols = unsafe { (*s.store).ncols.max(0) as usize };
        let mut want = vec![false; ncols.max(1)];
        let mut any = false;
        let ls = unsafe { crate::guard::opt_slice(leaves, nleaves as usize) };
        for &leaf in ls {
            if leaf >= 0
                && (leaf as usize) < ncols
                && unsafe { (*r.views.add(leaf as usize)).isnull.is_null() }
            {
                want[leaf as usize] = true;
                any = true;
            }
        }
        if !any {
            return Ok(());
        }
        store_ensure_want_chunks(p, want.as_ptr(), false)?;
        let gn = usize::from(unsafe { (*r.gb).nrows });
        let nw = gn.div_ceil(64);
        let mut keep = [0u64; SIFT_DV_MASK_WORDS];
        if mask.is_null() || n as usize != gn {
            for w in 0..nw {
                keep[w] = r.live[w] | r.maybe[w];
            }
        } else {
            let ms = unsafe { crate::guard::opt_slice(mask, nw) };
            keep[..nw].copy_from_slice(ms);
        }
        let nlive: u32 = keep[..nw].iter().map(|w| w.count_ones()).sum();
        let mut sparse = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
        let nsparse = store_extract_sparse_rows(&keep, nlive, gn as c_int, &mut sparse);
        let sp_ptr = if nsparse > 0 {
            sparse.as_ptr()
        } else {
            ptr::null()
        };
        store_scan_load_views(p, want.as_ptr(), keep.as_ptr(), sp_ptr, nsparse)?;
        store_scan_refuse_unsure(p)
    });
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
        let old = pg_mcxt_switch(r.gcx)?;
        let mut op = CStorePgOp {
            n0: 30,
            p0: unsafe { (*(*s.store).schema).cols.add(leaf as usize).cast() },
            p1: unsafe { (&raw const (*r.gb).view).cast_mut().cast() },
            p2: elems.cast_mut().cast(),
            p3: unsafe { r.views.add(leaf as usize).cast() },
            n1: phys,
            n2: nelems,
            ..Default::default()
        };
        let res = store_op(32, &mut op).and_then(|()| patch_loaded_elems(p));
        let _ = pg_mcxt_switch(old);
        res
    });
}

pub(crate) unsafe extern "C" fn store_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
) -> bool {
    let p = ctx.cast::<CSiftStorePart>();
    run_store(ptr::null_mut(), false, || {
        let (s, o, r, pin) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin) };
        if r.gb.is_null() || pin.is_null() || leaf < 0 || leaf >= unsafe { (*s.store).ncols } {
            return Ok(false);
        }
        if leaf_has_col_delta(p, leaf as usize) {
            return Ok(false);
        }
        let map = unsafe { (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>() };
        let phys = if !map.is_null() {
            unsafe { sift_cmap_direct_col(map, leaf) }
        } else {
            leaf
        };
        if phys < 0 || (phys as u32) >= u32::from(unsafe { (*(*pin).part).hdr.ncols }) {
            return Ok(false);
        }
        let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
        let g = unsafe { (*r.gb).granule_id };
        if nexc_v > 0 && unsafe { sift_f2_exc_has(exc_p.cast(), nexc_v, g, phys) } {
            return Ok(false);
        }
        let zbase = pg_pin_zones(o.rel, pin, phys)?;
        if zbase.is_null() {
            return Ok(false);
        }
        unsafe {
            zone_out.write(*zbase.add(g as usize));
            nrows_out.write(u32::from((*r.gb).nrows));
        }
        Ok(true)
    })
}

pub(crate) fn store_ensure_want_chunks(
    p: *mut CSiftStorePart,
    want: *const bool,
    need_tids: bool,
) -> Result<(), SiftError> {
    let (s, o, r) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r) };
    let map = unsafe { (*(*p).pin).col_map.cast::<CSiftF2ColMap>() };
    let nc = unsafe { (*s.store).ncols.max(0) as usize };
    let loaded: Vec<bool> = (0..nc)
        .map(|l| !unsafe { (*r.views.add(l)).isnull.is_null() })
        .collect();
    let w = (!want.is_null()).then(|| unsafe { crate::guard::opt_slice(want, nc) });
    let pc = (!map.is_null()).then(|| unsafe { crate::guard::opt_slice((*map).phys_col, nc) });
    let pars = unsafe { crate::guard::opt_slice((*s.store).parent, nc) };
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

pub(crate) fn store_scan_load_views(
    p: *mut CSiftStorePart,
    want: *const bool,
    mask: *const u64,
    rows: *const u16,
    nrows: c_int,
) -> Result<(), SiftError> {
    let (s, r) = unsafe { (&*(*p).s, &*(*p).r) };
    let map = unsafe { (*(*r.gb).pin).col_map.cast::<CSiftF2ColMap>() };
    let ncols = unsafe { (*s.store).ncols.max(0) as usize };
    for leaf in 0..ncols {
        if !unsafe { *want.add(leaf) } || !unsafe { (*r.views.add(leaf)).isnull.is_null() } {
            continue;
        }
        let phys = if !map.is_null() {
            c_int::from(unsafe { *(*map).phys_col.add(leaf) })
        } else {
            leaf as c_int
        };
        if phys < 0 && leaf_is_path_impl(s.store, leaf as c_int) {
            let name = unsafe { (*(*(*s.store).schema).cols.add(leaf)).name };
            let mut err = CStorePgOp {
                n0: 33,
                n1: 0,
                p0: name.cast_mut().cast(),
                ..Default::default()
            };
            store_op(32, &mut err)?;
        }
        let v = if phys < 0 {
            constant_view(p, leaf, map, rows, nrows)?
        } else {
            leaf_view_for_phys(p, leaf, phys, map, mask, rows, nrows)?
        };
        unsafe { r.views.add(leaf).write(v) };
    }
    patch_loaded_elems(p)
}

fn build_phys_bitmap(
    p: *mut CSiftStorePart,
    logical_want: *const bool,
) -> Result<(*mut bool, usize), SiftError> {
    let (s, map, pncols, pcx) = unsafe {
        let s = &*(*p).s;
        (
            s,
            (*(*p).pin).col_map.cast::<CSiftF2ColMap>(),
            (*(*(*p).pin).part).hdr.ncols as usize,
            (*p).cx,
        )
    };
    let nc = unsafe { (*s.store).ncols.max(0) as usize };
    let lw = unsafe { crate::guard::opt_slice(logical_want, nc) };
    let pc = (!map.is_null()).then(|| unsafe { crate::guard::opt_slice((*map).phys_col, nc) });
    let pars = unsafe { crate::guard::opt_slice((*s.store).parent, nc) };
    let (pw, cnt) = build_phys_col_bitmap(lw, pc, pars, pncols);
    let dst = pg_alloc0(pcx, pncols.max(1))?.cast::<bool>();
    if !pw.is_empty() {
        unsafe { ptr::copy_nonoverlapping(pw.as_ptr(), dst, pw.len()) };
    }
    Ok((dst, cnt))
}

pub(crate) fn store_scan_init_phys(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    let (s, r, map, pcx) = unsafe {
        (
            &*(*p).s,
            &mut *(*p).r,
            (*(*p).pin).col_map.cast::<CSiftF2ColMap>(),
            (*p).cx,
        )
    };
    r.phys = store_part_phys_impl(s.store, map, pcx)?;
    let (pw, nwant) = build_phys_bitmap(p, s.want)?;
    let (ppw, _) = build_phys_bitmap(p, s.pred_want)?;
    r.phys_want = pw.cast_const();
    r.phys_pred_want = ppw.cast_const();
    r.all_phys_want = nwant == unsafe { (*(*(*p).pin).part).hdr.ncols as usize };
    let ncols = unsafe { (*s.store).ncols.max(0) as usize };
    r.has_out_only = (0..ncols).any(|l| unsafe { *s.out_want.add(l) && !*s.pred_want.add(l) });
    Ok(())
}

pub(crate) fn store_part_dicts_answer(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    let (s, o, r, pin) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin) };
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
    let is_mvcc = pg_snap_is_mvcc(o.snap)?;
    let d = unsafe { (*p).d };
    if s.tvis.serializable
        || !is_mvcc
        || unsafe { (*p).has_col_delta }
        || unsafe { (*d).ndead != 0 }
        || unsafe {
            sift_vis_part_class(
                d.cast(),
                !(*p).px.is_null() || !s.staged_px.is_null(),
                s.tvis.snap_xmin,
            ) != SIFT_VIS_PART_CLEAN
        }
    {
        return Ok(false);
    }
    let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
    let exc = unsafe { crate::guard::opt_slice(exc_p, nexc_v.max(0) as usize) };
    let nl = o.nleaves.max(0) as usize;
    let mut dicts: Vec<CSiftGranuleDict> = vec![unsafe { core::mem::zeroed() }; nl.max(1)];
    for j in 0..nl {
        let leaf = unsafe { *o.leaves.add(j) };
        let phys = if !r.phys.is_null() {
            c_int::from(unsafe { *r.phys.add(leaf as usize) })
        } else {
            leaf
        };
        if !unsafe { *o.dict_leaves.add(leaf as usize) } || phys < 0 {
            continue;
        }
        if exc.iter().any(|e| e.col as c_int == phys) {
            continue;
        }
        let pd_p = pg_part_dict_load(
            o.rel,
            unsafe { (*pin).part },
            phys,
            c_int::from(SIFT_DICT_KIND_STR),
        )?;
        if !pd_p.is_null() {
            let pd = unsafe { &*pd_p.cast::<CSiftPartDict>() };
            dicts[j].n = pd.n;
            dicts[j].off = pd.off;
            dicts[j].bytes = pd.bytes;
            dicts[j].part = true;
        }
    }
    let mut ds = CStorePgOp {
        n0: 27,
        p0: o.part_dict_sink,
        p1: s.sink_arg,
        p2: d.cast_mut().cast(),
        p3: dicts.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    store_op(31, &mut ds)?;
    Ok(ds.b0)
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
        let mut err = CStorePgOp {
            n0: 33,
            n1: 1,
            ..Default::default()
        };
        store_op(32, &mut err)?;
    }
    Ok(())
}
