use crate::f2::cube::sdict::{sift_rs_f2a_scope_dict_count, sift_rs_f2a_scope_dict_get};
use crate::f2::scope::common::{
    SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, SIFT_SCOPE_DIMS_CAP,
    SIFT_SDIM_ARR_FLAGS, SIFT_SDIM_DICT, SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS,
};
use crate::scope::store::Phase;
use crate::scope::store::abi::CScopeDimPlan;
use crate::scope::store::cfg::structs::{
    CGranuleView, CRowBuf, sift_pg_granule_ints, sift_pg_granule_str_codes, sift_pg_granule_strs,
    sift_pg_rowbuf_is_group, sift_pg_slot_phys_direct,
};
use crate::scope::store::dims::ent_slot::{decode_flags, sift_rs_f2b_dim_slab_dict_exact};
use crate::scope::store::dims::rt::{
    doc_present_leaf, sift_f2s_plan_dict_find, sift_pg_w4_cdict_intern, sift_pg_w4_decode_keyp,
};
use crate::scope::store::slot_abi::SiftScopeRowsFullC;

use crate::scope::store::map_cells::{CSiftGranuleDict, CSiftStrCell};
use crate::scope::store::pg_leaf::sift_pg_invariant_fail;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_f2_scope_store::dims_decode::{
    decode_arr_flags_coded, decode_dict_dim_coded_rows, decode_int_dim_rows, decode_key_exists_rows,
};
use sift_f2_scope_store::dims_decode::{match_flag_bits, slab_arr_flags_tags_exact};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
unsafe fn for_each_selected_dim(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    dim_mask: u32,
    mut f: impl FnMut(usize, &crate::scope::store::cfg::structs::CScopeDimDesc, i32) -> Result<(), sift_host::SiftError>,
) {
    let p = p_ptr;
    let sc = p.cfg();
    unsafe {
        crate::pg_result(p.relation().as_ptr(), || {
            for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
                if ((dim_mask >> d) & 1) == 0 {
                    continue;
                }
                let desc = &sc.dim_desc[d];
                let mut phys = -1i32;
                sift_pg_slot_phys_direct(p_ptr, s, i32::from(desc.leaf), false, &mut phys)?;
                f(d, desc, phys)?;
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_f2s_dims_want(p_ptr: &CScopeParts, s: &CScopeSlot, dim_mask: u32, want: &mut [bool]) {
    unsafe {
        let store = p_ptr.f2_store();
        for_each_selected_dim(p_ptr, s, dim_mask, |_d, desc, phys| {
            if phys >= 0 {
                want[phys as usize] = true;
            }
            let extra_leaf = if desc.kind == SIFT_SDIM_ARR_FLAGS {
                i32::from((*(*store.schema).cols.add(usize::from(desc.leaf as u16))).parent)
            } else if desc.kind == SIFT_SDIM_KEY_EXISTS {
                doc_present_leaf(store, i32::from(desc.leaf))
            } else {
                -1
            };
            if extra_leaf >= 0 {
                let mut pphys = -1i32;
                sift_pg_slot_phys_direct(p_ptr, s, extra_leaf, false, &mut pphys)?;
                if pphys >= 0 {
                    want[pphys as usize] = true;
                }
            }
            Ok(())
        });
    }
}
unsafe fn canon_plan(p: &CScopeParts) -> *const CScopeDimPlan {
    unsafe {
        if p.dim_plan.get().is_null() && !p.meta.is_null() {
            let cx = p.cx;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut plan_ptr: *mut CScopeDimPlan = ptr::null_mut();
            {
                crate::pg_try_fn(p.relation().as_ptr(), || {
                    Phase::CanonPlanOf.visit();
                    let pl = crate::f2::scope::store::common::host_palloc(size_of::<CScopeDimPlan>(), true)?
                        .cast::<CScopeDimPlan>();
                    if pl.is_null() {
                        return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
                    }
                    let meta = &*p.meta.cast();
                    let n = sift_rs_f2a_scope_dict_count(meta)?;
                    let pl_ref = &mut *pl;
                    pl_ref.lookup = crate::scope::store::pg::pg_try_copy(|| crate::host::sift_cdict_create(cx))?;
                    let cap = n.max(1) as usize;
                    let ds = crate::f2::scope::store::common::host_palloc(cap * size_of::<*mut c_char>(), false)?
                        .cast::<*mut c_char>();
                    let dl = crate::f2::scope::store::common::host_palloc(cap * 4, false)?.cast::<u32>();
                    if ds.is_null() || dl.is_null() {
                        return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
                    }
                    pl_ref.dict_str = ds;
                    pl_ref.dict_len = dl;
                    for c in 0..n {
                        let text = sift_rs_f2a_scope_dict_get(meta, c)?
                            .ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope object: missing string"))?;
                        *dl.add(c as usize) = text.len() as u32;
                        let mut interned = 0u32;
                        sift_pg_w4_cdict_intern(
                            pl_ref.lookup.cast(),
                            text.as_ptr().cast(),
                            text.len() as u32,
                            &mut interned,
                        )?;
                        if interned != c {
                            return sift_pg_invariant_fail(c"scope object: repeated dictionary string".as_ptr());
                        }
                        let cp = crate::f2::scope::store::common::host_palloc(text.len() + 1, true)?;
                        if cp.is_null() {
                            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
                        }
                        sift_pg_base::guard::write_slice(cp.cast::<u8>(), &text);
                        *ds.add(c as usize) = cp.cast();
                    }
                    pl_ref.ndict = n;
                    plan_ptr = pl;
                    Ok(())
                });
                drop(_mcxt);
            }
            p.dim_plan.set(plan_ptr);
        }
        p.dim_plan.get()
    }
}
pub(crate) unsafe fn sift_f2s_dim_canon_str(p: &CScopeParts, bytes: &[u8]) -> i64 {
    unsafe {
        let plan = canon_plan(p);
        if plan.is_null() { -1 } else { sift_f2s_plan_dict_find(&*plan, bytes) }
    }
}
unsafe fn flag_strings<'a>(
    p: &'a CScopeParts,
    desc: &crate::scope::store::cfg::structs::CScopeDimDesc,
) -> [Option<&'a [u8]>; 3] {
    let mut flags = [None; 3];
    unsafe {
        if let Some(plan) = canon_plan(p).as_ref() {
            for (slot, &code) in flags.iter_mut().take(desc.nflag_codes as usize).zip(&desc.flag_codes) {
                if code < plan.ndict {
                    let ptr = *plan.dict_str.add(code as usize);
                    if !ptr.is_null() {
                        *slot = Some(opt_slice(ptr.cast(), *plan.dict_len.add(code as usize) as usize));
                    }
                }
            }
        }
    }
    flags
}
pub(crate) unsafe fn sift_f2s_dims_decode(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    v: &CGranuleView,
    sel: Option<&[u16]>,
    nsel: u32,
    dim_mask: u32,
    r: &mut SiftScopeRowsFullC,
) {
    unsafe {
        let store = p_ptr.f2_store();
        let nr = u32::from((*(*v).hdr).nrows);
        let (rows, out_n) = (nr as usize, nsel.max(1) as usize);

        for_each_selected_dim(p_ptr, s, dim_mask, |d, desc, phys| {
            if phys < 0 {
                return Ok(());
            }
            match desc.kind {
                SIFT_SDIM_INT => {
                    let out = crate::f2::scope::store::common::host_palloc(out_n * 8, false)?.cast::<i64>();
                    let mut all = vec![0i64; nr.max(1) as usize];
                    let mut nl = vec![false; nr.max(1) as usize];
                    sift_pg_granule_ints(v, phys, all.as_mut_ptr(), nl.as_mut_ptr())?;
                    decode_int_dim_rows(&all, &nl, sel, opt_slice_mut(out, nsel as usize));
                    r.dim[d] = out;
                }
                SIFT_SDIM_DICT => {
                    let out = crate::f2::scope::store::common::host_palloc(out_n * 8, false)?.cast::<i64>();
                    let (codes, nl, gd, coded) = load_granule_str_codes(v, phys, nr.max(1) as usize)?;
                    if coded {
                        let cmap = map_dict_entries(&gd, |bytes| {
                            let canon = sift_f2s_dim_canon_str(p_ptr, bytes);
                            if canon >= 0 { canon } else { SIFT_SCOPE_DIM_DICT_UNSEEN }
                        });
                        decode_dict_dim_coded_rows(&codes, &nl, &cmap, sel, opt_slice_mut(out, nsel as usize));
                    } else {
                        let cells = load_granule_str_cells(v, phys, nr.max(1) as usize)?;
                        let out_s = opt_slice_mut(out, nsel as usize);
                        for i in 0..nsel as usize {
                            let row = sel.map_or(i, |a| usize::from(a[i]));
                            out_s[i] = if cells[row].isnull {
                                SIFT_SCOPE_DIM_DICT_NULL
                            } else {
                                let canon = sift_f2s_dim_canon_str(
                                    p_ptr,
                                    opt_slice(cells[row].p.cast(), cells[row].len as usize),
                                );
                                if canon >= 0 { canon } else { SIFT_SCOPE_DIM_DICT_UNSEEN }
                            };
                        }
                    }
                    r.dim[d] = out;
                }
                SIFT_SDIM_KEY_EXISTS => {
                    let out = crate::f2::scope::store::common::host_palloc(out_n * 8, false)?.cast::<i64>();
                    let mut kp = ptr::null_mut();
                    sift_pg_w4_decode_keyp(v, phys, nr, &mut kp)?;
                    let pleaf = doc_present_leaf(store, i32::from(desc.leaf));
                    let mut pphys = -1i32;
                    if pleaf >= 0 {
                        sift_pg_slot_phys_direct(p_ptr, s, pleaf, false, &mut pphys)?;
                    }
                    let mut pnl = Vec::new();
                    if pphys >= 0 {
                        let mut pvals = vec![0i64; nr.max(1) as usize];
                        pnl.resize(nr.max(1) as usize, false);
                        sift_pg_granule_ints(v, pphys, pvals.as_mut_ptr(), pnl.as_mut_ptr())?;
                    }
                    let parent_null = (!pnl.is_empty()).then_some(&pnl[..]);
                    decode_key_exists_rows(opt_slice(kp, rows), parent_null, sel, opt_slice_mut(out, nsel as usize));
                    r.dim[d] = out;
                }
                SIFT_SDIM_ARR_FLAGS => {
                    let parent = i32::from((*(*store.schema).cols.add(usize::from(desc.leaf as u16))).parent);
                    let mut pphys = -1i32;
                    if parent >= 0 {
                        sift_pg_slot_phys_direct(p_ptr, s, parent, false, &mut pphys)?;
                    }
                    if pphys < 0 {
                        return Ok(());
                    }
                    let out = crate::f2::scope::store::common::host_palloc(out_n * 8, true)?.cast::<i64>();
                    let mut lens = vec![0i64; nr.max(1) as usize];
                    let mut lnl = vec![false; nr.max(1) as usize];

                    sift_pg_granule_ints(v, pphys, lens.as_mut_ptr(), lnl.as_mut_ptr())?;
                    let eoff = sift_f2_scope_store::list_meas::compute_elem_offsets(&lens[..rows], &lnl[..rows]);
                    let ne = eoff[nr as usize];
                    if ne > 0 && desc.nflag_codes > 0 {
                        let flags = flag_strings(p_ptr, desc);
                        let (codes, cnl, gd, coded) = load_granule_str_codes(v, phys, ne as usize)?;
                        if coded {
                            let fbit = map_dict_entries(&gd, |bytes| match_flag_bits(bytes, &flags));
                            decode_arr_flags_coded(&eoff, &codes, &cnl, &fbit, sel, opt_slice_mut(out, nsel as usize));
                        } else {
                            let cells = load_granule_str_cells(v, phys, ne as usize)?;
                            decode_flags(&eoff, &cells, &flags, sel, opt_slice_mut(out, nsel as usize));
                        }
                    }
                    r.dim[d] = out;
                }
                _ => {}
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_f2s_dim_slab(p: &CScopeParts, rb_ptr: &CRowBuf, row: i32, d: i32) -> i64 {
    unsafe {
        let sc = p.cfg();
        let desc = &sc.dim_desc[d as usize];
        let (leaf, rb, r) = (usize::from(desc.leaf as u16), &*rb_ptr, row as usize);
        match desc.kind {
            SIFT_SDIM_INT => {
                if *(*rb.isnull.add(leaf)).add(r) {
                    SIFT_SCOPE_DIM_NULL
                } else {
                    *(*rb.i.add(leaf)).add(r)
                }
            }
            SIFT_SDIM_DICT => {
                if *(*rb.isnull.add(leaf)).add(r) {
                    SIFT_SCOPE_DIM_DICT_NULL
                } else {
                    let c = sift_f2s_dim_canon_str(
                        p,
                        opt_slice((*(*rb.s.add(leaf)).add(r)).cast(), *(*rb.slen.add(leaf)).add(r) as usize),
                    );
                    if c >= 0 { c } else { SIFT_SCOPE_DIM_DICT_UNSEEN }
                }
            }
            SIFT_SDIM_KEY_EXISTS => {
                let store = p.f2_store();
                let pleaf = doc_present_leaf(store, leaf as i32);
                if pleaf >= 0 && *(*rb.isnull.add(pleaf as usize)).add(r) {
                    return SIFT_SCOPE_DIM_NULL;
                }
                let isnull = *(*rb.isnull.add(leaf)).add(r);
                let tag =
                    if !rb.tag.is_null() && !(*rb.tag.add(leaf)).is_null() { *(*rb.tag.add(leaf)).add(r) } else { 0 };
                i64::from(!isnull || tag != 0)
            }
            SIFT_SDIM_ARR_FLAGS => {
                let store = p.f2_store();
                let parent = i32::from((*(*store.schema).cols.add(leaf)).parent);
                if parent < 0
                    || !sift_pg_rowbuf_is_group(core::ptr::from_ref(rb_ptr).cast(), parent)
                    || desc.nflag_codes == 0
                {
                    return 0;
                }
                let flags = flag_strings(p, desc);
                let es = *rb.estart.add(parent as usize);
                let mut mask = 0u8;
                for e in *es.add(r)..*es.add(r + 1) {
                    let eu = e as usize;
                    if !*(*rb.isnull.add(leaf)).add(eu) {
                        mask |= match_flag_bits(
                            opt_slice((*(*rb.s.add(leaf)).add(eu)).cast(), *(*rb.slen.add(leaf)).add(eu) as usize),
                            &flags,
                        );
                    }
                }
                i64::from(mask)
            }
            _ => SIFT_SCOPE_DIM_NULL,
        }
    }
}
pub(crate) unsafe fn sift_f2s_dims_slab_exact(p: &CScopeParts, rb_ptr: &CRowBuf, want: u32) -> u32 {
    unsafe {
        let (sc, store, rb) = (p.cfg(), p.f2_store(), &*rb_ptr);
        let mut exact = want;
        for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if ((want >> d) & 1) == 0 {
                continue;
            }
            let desc = &sc.dim_desc[d];
            let leaf = usize::from(desc.leaf as u16);
            let col = &*(*store.schema).cols.add(leaf);
            let ok = if desc.kind == SIFT_SDIM_DICT
                && !col.path.is_null()
                && *col.path != 0
                && !rb.tag.is_null()
                && !(*rb.tag.add(leaf)).is_null()
            {
                sift_rs_f2b_dim_slab_dict_exact(opt_slice(*rb.tag.add(leaf), (rb.n as u32) as usize))
            } else if desc.kind == SIFT_SDIM_ARR_FLAGS {
                let parent = i32::from(col.parent);
                parent >= 0 && sift_pg_rowbuf_is_group(core::ptr::from_ref(rb_ptr).cast(), parent) && {
                    let nr = rb.n as usize;
                    let offsets = opt_slice(*rb.estart.add(parent as usize), nr + 1);
                    let tags = |col: usize, n| {
                        if rb.tag.is_null() {
                            None
                        } else {
                            crate::scope::store::list::lineage::opt_some_slice(sift_pg_base::guard::some_slice(
                                *rb.tag.add(col),
                                n,
                            ))
                        }
                    };
                    nr == 0
                        || slab_arr_flags_tags_exact(
                            nr,
                            offsets,
                            tags(parent as usize, nr),
                            tags(leaf, offsets[nr] as usize),
                        )
                }
            } else {
                true
            };
            if !ok {
                exact &= !(1u32 << d);
            }
        }
        exact
    }
}
unsafe fn load_granule_str_codes(
    v: &CGranuleView,
    phys: i32,
    n: usize,
) -> Result<(Vec<u32>, Vec<bool>, CSiftGranuleDict, bool), sift_host::SiftError> {
    unsafe {
        let mut codes = vec![0u32; n];
        let mut nl = vec![false; n];
        let mut gd: CSiftGranuleDict = FromZeros::new_zeroed();
        let coded = sift_pg_granule_str_codes(v, phys, codes.as_mut_ptr(), nl.as_mut_ptr(), &mut gd)?;
        Ok((codes, nl, gd, coded))
    }
}
unsafe fn map_dict_entries<T>(gd: &CSiftGranuleDict, mut f: impl FnMut(&[u8]) -> T) -> Vec<T> {
    unsafe {
        (0..gd.n as usize)
            .map(|c| {
                let (o0, o1) = (*gd.off.add(c), *gd.off.add(c + 1));
                f(opt_slice(gd.bytes.add(o0 as usize).cast(), (o1 - o0) as usize))
            })
            .collect()
    }
}
unsafe fn load_granule_str_cells(
    v: &CGranuleView,
    phys: i32,
    n: usize,
) -> Result<Vec<CSiftStrCell>, sift_host::SiftError> {
    unsafe {
        let mut cells = vec![<CSiftStrCell as FromZeros>::new_zeroed(); n];
        sift_pg_granule_strs(v, phys, cells.as_mut_ptr())?;
        Ok(cells)
    }
}
