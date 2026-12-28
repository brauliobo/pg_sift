use crate::abi::consts::SIFT_CHUNK_HAS_KINDS;
use crate::f2::consts::{SIFT_MEAS_ASIDE, SIFT_SCOPE_LIST_ENUM_MAX};
use crate::f2::scope::common::SIFT_CHUNK_HAS_OVERFLOW;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::{
    CChunkRef, CF2Store, CGranuleView, CRowBuf, CScopeCfgFull, sift_pg_granule_f8,
    sift_pg_granule_ints, sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_part_dict_load,
    sift_pg_rowbuf_is_group, sift_pg_slot_leaf_exact,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::list::lineage::{
    ListEnumLeafFfi, SiftRsF2bListFoldGranuleArgs, SiftRsF2bListSlabExactArgs,
    SiftRsF2bListSlabRowArgs, sift_rs_f2b_list_fold_granule, sift_rs_f2b_list_slab_exact,
    sift_rs_f2b_list_slab_row,
};
use crate::scope::store::list::meas_exec::{
    CSiftScopeListMeasures, sift_rs_f2b_list_entry_mask, sift_rs_f2b_list_find_slot,
    sift_rs_f2b_list_plan_decode_enums,
};
use crate::scope::store::list::meas_rt::{
    CScopeRows, CVariantExcSummary, for_each_matching_list, mm_from_c, phys_direct,
    sift_pg_w4_granule_tags, sift_pg_w4_path_granule_exact, sift_pg_w4_slot_exc,
};
use crate::scope::store::map_cells::{CSiftGranuleDict, CSiftStrCell};
use crate::scope::store::map_rows::sift_scope_dict_code;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::query_rt::sift_pg_over_slot_gdir;
use crate::scope::store::state::{CSiftScopeListMeasure, sift_rs_f2b_list_elem_offsets};
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::shared::SiftMeasMaskC;
use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
unsafe fn read_chunk_tags(
    v: *const CGranuleView,
    phys: i32,
    n: u32,
    err: &mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    unsafe {
        let chunks_base = (*v).hdr.add(1).cast::<CChunkRef>();
        let flags = (*chunks_base.add((phys + 1) as usize)).flags;
        if (flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(ptr::null());
        }
        let tags = (crate::f2::scope::store::common::host_alloc_cur(n.max(1) as usize, true, err))
            .cast::<u8>();
        if tags.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        let rs = sift_pg_w4_granule_tags(v, phys, tags, err);
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(tags)
        }
    }
}
unsafe fn init_list_slot(
    r: &mut CScopeRows,
    slot: u16,
    err: &mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe {
        let n = r.n.max(1) as usize;
        let nl = crate::f2::scope::store::common::host_alloc_cur(n, false, err).cast::<u8>();
        let vals = crate::f2::scope::store::common::host_alloc_cur(n * 8, true, err);
        if nl.is_null() || vals.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        ptr::write_bytes(nl, 1, r.n as usize);
        r.meas[usize::from(slot)] = vals.cast();
        r.meas_null[usize::from(slot)] = nl;
        Ok(nl)
    }
}
struct DecodeOneListArgs<'a0, 'a1, 'a2> {
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    v: *const CGranuleView,
    at: *const u16,
    list_mask: CSiftMeasMask,
    m: &'a0 CSiftScopeListMeasure,
    r: &'a1 mut CScopeRows,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn decode_one_list(
    DecodeOneListArgs {
        p_ptr,
        s_ptr,
        v,
        at,
        list_mask,
        m,
        r,
        err,
    }: DecodeOneListArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let pphys = sift_pg_base::try_status!(
            value,
            phys_direct(p_ptr, s_ptr, i32::from(m.parent_leaf), err)
        );
        let vphys =
            sift_pg_base::try_status!(value, phys_direct(p_ptr, s_ptr, i32::from(m.val_leaf), err));
        let p = &*p_ptr;
        let store = &*p.store.cast::<CF2Store>();
        let vstore = (*(*store.schema).cols.add(usize::from(m.val_leaf))).store;
        let is_float = vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8;
        let want_avg = list_mask.test(u32::from(m.avg_slot));
        let want_cnt = list_mask.test(u32::from(m.cnt_slot));
        let nr = u32::from((*(*v).hdr).nrows);
        let avg_nl = if want_avg {
            match init_list_slot(r, m.avg_slot, err) {
                Ok(x) => x,
                Err(st) => return st,
            }
        } else {
            ptr::null_mut()
        };
        let cnt_nl = if want_cnt {
            match init_list_slot(r, m.cnt_slot, err) {
                Ok(x) => x,
                Err(st) => return st,
            }
        } else {
            ptr::null_mut()
        };
        let mut enum_nl = [ptr::null_mut::<u8>(); SIFT_SCOPE_LIST_ENUM_MAX];
        let mut want_en = [false; SIFT_SCOPE_LIST_ENUM_MAX];
        let mut em_ptrs = [ptr::null_mut::<i64>(); SIFT_SCOPE_LIST_ENUM_MAX];
        let mut ev_ptrs = [ptr::null::<c_char>(); SIFT_SCOPE_LIST_ENUM_MAX];
        let mut ev_lens = [0u32; SIFT_SCOPE_LIST_ENUM_MAX];
        let nenums = usize::from(m.nenums).min(SIFT_SCOPE_LIST_ENUM_MAX);
        for e in 0..nenums {
            ev_ptrs[e] = m.enums[e].val.as_ptr().cast();
            ev_lens[e] = m.enums[e]
                .val
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(m.enums[e].val.len()) as u32;
            want_en[e] = list_mask.test(u32::from(m.enums[e].slot));
            if want_en[e] {
                enum_nl[e] = match init_list_slot(r, m.enums[e].slot, err) {
                    Ok(x) => x,
                    Err(st) => return st,
                };
                em_ptrs[e] = r.meas[usize::from(m.enums[e].slot)].cast();
            }
        }
        if pphys < 0 || vphys < 0 {
            if want_avg {
                ptr::write_bytes(avg_nl, SIFT_MEAS_ASIDE, r.n as usize);
            }
            if want_cnt {
                ptr::write_bytes(cnt_nl, SIFT_MEAS_ASIDE, r.n as usize);
            }
            for j in 0..nenums {
                if want_en[j] {
                    ptr::write_bytes(enum_nl[j], SIFT_MEAS_ASIDE, r.n as usize);
                }
            }
            return SiftStatus::Ok;
        }
        let mut len = vec![0i64; nr.max(1) as usize];
        let mut len_null = vec![false; nr.max(1) as usize];
        let mut eoff = vec![0u32; (nr as usize) + 1];
        let rs = sift_pg_granule_ints(v, pphys, len.as_mut_ptr(), len_null.as_mut_ptr(), err);
        sift_pg_base::try_status!(rs);
        let ptags = sift_pg_base::try_status!(value, read_chunk_tags(v, pphys, nr, err));
        crate::try_status!(sift_rs_f2b_list_elem_offsets(
            len.as_ptr(),
            len_null.as_ptr(),
            nr,
            eoff.as_mut_ptr(),
            err
        ));
        let n = eoff[nr as usize];
        let mut vnull = vec![false; n.max(1) as usize];
        let (mut fvals, mut ivals) = (Vec::new(), Vec::new());
        let mut vtags: *const u8 = ptr::null();
        let mut uniq_leaves = [0u16; SIFT_SCOPE_LIST_ENUM_MAX];
        let mut el_of_enum = [-1i32; SIFT_SCOPE_LIST_ENUM_MAX];
        let mut nel = 0i32;
        let mut el_ffi: [ListEnumLeafFfi; SIFT_SCOPE_LIST_ENUM_MAX] = FromZeros::new_zeroed();
        let mut code_vecs: Vec<Vec<u32>> = Vec::new();
        let mut cnull_vecs: Vec<Vec<bool>> = Vec::new();
        let mut cell_vecs: Vec<Vec<CSiftStrCell>> = Vec::new();
        if n > 0 {
            if is_float {
                fvals.resize(n as usize, 0.0);
                crate::try_status!(sift_pg_granule_f8(
                    v,
                    vphys,
                    fvals.as_mut_ptr(),
                    vnull.as_mut_ptr(),
                    err
                ));
            } else {
                ivals.resize(n as usize, 0);
                crate::try_status!(sift_pg_granule_ints(
                    v,
                    vphys,
                    ivals.as_mut_ptr(),
                    vnull.as_mut_ptr(),
                    err
                ));
            }
            vtags = match read_chunk_tags(v, vphys, n, err) {
                Ok(x) => x,
                Err(st) => return st,
            };
            sift_rs_f2b_list_plan_decode_enums(
                m,
                SiftMeasMaskC { w: list_mask.w },
                uniq_leaves.as_mut_ptr(),
                el_of_enum.as_mut_ptr(),
                &mut nel,
            );
            let nel_u = nel.max(0) as usize;
            code_vecs.resize_with(nel_u, || vec![0u32; n as usize]);
            cnull_vecs.resize_with(nel_u, || vec![false; n as usize]);
            cell_vecs.resize_with(nel_u, || vec![FromZeros::new_zeroed(); n as usize]);
            for k in 0..nel_u {
                let ephys = sift_pg_base::try_status!(
                    value,
                    phys_direct(p_ptr, s_ptr, i32::from(uniq_leaves[k]), err)
                );
                el_ffi[k].phys = ephys;
                el_ffi[k].target_code = [-2; SIFT_SCOPE_LIST_ENUM_MAX];
                if ephys < 0 {
                    continue;
                }
                el_ffi[k].tags = match read_chunk_tags(v, ephys, n, err) {
                    Ok(x) => x,
                    Err(st) => return st,
                };
                el_ffi[k].code = code_vecs[k].as_ptr();
                el_ffi[k].cnull = cnull_vecs[k].as_ptr();
                let mut gd: CSiftGranuleDict = FromZeros::new_zeroed();
                let mut coded = false;
                crate::try_status!(sift_pg_granule_str_codes(
                    v,
                    ephys,
                    code_vecs[k].as_mut_ptr(),
                    cnull_vecs[k].as_mut_ptr(),
                    &mut gd,
                    &mut coded,
                    err,
                ));
                if coded {
                    let (gd_part, mut pd) = (gd.part, ptr::null());
                    if gd_part {
                        let mut part = ptr::null_mut();
                        crate::try_status!(sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err));
                        crate::try_status!(sift_pg_part_dict_load(
                            p.rel, part, ephys, &mut pd, err
                        ));
                    }
                    el_ffi[k].is_code = true;
                    for j in 0..nenums {
                        if m.enums[j].leaf == uniq_leaves[k] {
                            let key_p = m.enums[j].val.as_ptr().cast::<c_char>();
                            el_ffi[k].target_code[j] = if !gd_part {
                                sift_scope_dict_code(gd.n, gd.off, gd.bytes, key_p)
                            } else if !pd.is_null() {
                                let d = &*pd;
                                sift_scope_dict_code(d.n, d.off, d.bytes, key_p)
                            } else {
                                -1
                            };
                        }
                    }
                } else {
                    crate::try_status!(sift_pg_granule_strs(
                        v,
                        ephys,
                        cell_vecs[k].as_mut_ptr(),
                        err
                    ));
                    el_ffi[k].cells = cell_vecs[k].as_ptr();
                }
            }
        }
        crate::guard::run_ffi(err, || {
            sift_rs_f2b_list_fold_granule(SiftRsF2bListFoldGranuleArgs {
                nrows: r.n,
                at,
                eoff: eoff.as_ptr(),
                nelem: n,
                ptags,
                vtags,
                vnull: if n > 0 { vnull.as_ptr() } else { ptr::null() },
                is_float,
                fvals: if fvals.is_empty() {
                    ptr::null()
                } else {
                    fvals.as_ptr()
                },
                ivals: if ivals.is_empty() {
                    ptr::null()
                } else {
                    ivals.as_ptr()
                },
                el: opt_slice(el_ffi.as_ptr(), (nel.max(0) as u32) as usize),
                el_of_enum: el_of_enum.as_ptr(),
                enum_vals: ev_ptrs.as_ptr(),
                enum_lens: ev_lens.as_ptr(),
                nenums: u32::from(m.nenums),
                want_avg,
                want_cnt,
                want_enum: want_en.as_ptr(),
                avg_meas: if want_avg {
                    r.meas[usize::from(m.avg_slot)].cast()
                } else {
                    ptr::null_mut()
                },
                avg_nl,
                cnt_meas: if want_cnt {
                    r.meas[usize::from(m.cnt_slot)].cast()
                } else {
                    ptr::null_mut()
                },
                cnt_nl,
                enum_meas: em_ptrs.as_mut_ptr(),
                enum_nl: enum_nl.as_mut_ptr(),
            })
        })
    }
}
pub(crate) unsafe fn sift_f2s_lists_decode(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    v: &CGranuleView,
    at: *const u16,
    list_mask: CSiftMeasMask,
    r: *mut CScopeRows,
) {
    unsafe {
        for_each_matching_list(p_ptr, list_mask, |m, eb| {
            decode_one_list(DecodeOneListArgs {
                p_ptr,
                s_ptr,
                v,
                at,
                list_mask,
                m,
                r: &mut *r,
                err: eb,
            })
        });
    }
}
pub(crate) unsafe fn sift_f2s_leaf_path_exact(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
) -> bool {
    let mut res = true;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            let phys = sift_pg_base::try_status!(value, phys_direct(p_ptr, s_ptr, leaf, eb));
            if phys < 0 {
                res = false;
                return SiftStatus::Ok;
            }
            let mut ex = false;
            let rs = sift_pg_slot_leaf_exact(p_ptr, s_ptr.cast(), phys, &mut ex, eb);
            if rs != SiftStatus::Ok || ex {
                res = ex;
                return rs;
            }
            let (mut exc, mut nexc) = (ptr::null::<CVariantExcSummary>(), 0u32);
            crate::try_status!(sift_pg_w4_slot_exc(p_ptr, s_ptr, &mut exc, &mut nexc, eb));
            let (mut part, mut gdir) = (
                ptr::null_mut::<sift_pg_col::host::types::CSiftPart>(),
                ptr::null::<c_void>(),
            );
            for ex_e in opt_slice(exc, nexc as usize) {
                if i32::from(ex_e.col) == phys {
                    if part.is_null() {
                        crate::try_status!(sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, eb));
                        let mut gd_p = ptr::null();
                        crate::try_status!(sift_pg_over_slot_gdir(
                            p_ptr,
                            s_ptr.cast(),
                            &mut gd_p,
                            eb
                        ));
                        gdir = gd_p.cast();
                    }
                    let mut ok = false;
                    crate::try_status!(sift_pg_w4_path_granule_exact(
                        (*p_ptr).rel,
                        part.cast(),
                        gdir,
                        ex_e,
                        &mut ok,
                        eb,
                    ));
                    if !ok {
                        res = false;
                        return SiftStatus::Ok;
                    }
                }
            }
            SiftStatus::Ok
        });
    }
    res
}
pub(crate) unsafe fn sift_f2s_list_part_exact(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    list_mask: CSiftMeasMask,
) -> bool {
    let mut res = true;
    unsafe {
        for_each_matching_list(p_ptr, list_mask, |m, eb| {
            if !res {
                return SiftStatus::Ok;
            }
            let pphys = sift_pg_base::try_status!(
                value,
                phys_direct(p_ptr, s_ptr, i32::from(m.parent_leaf), eb)
            );
            let mut pe = false;
            if pphys >= 0 {
                crate::try_status!(sift_pg_slot_leaf_exact(
                    p_ptr,
                    s_ptr.cast(),
                    pphys,
                    &mut pe,
                    eb
                ));
            }
            if pphys < 0 || !pe || !sift_f2s_leaf_path_exact(p_ptr, s_ptr, i32::from(m.val_leaf)) {
                res = false;
                return SiftStatus::Ok;
            }
            for j in 0..usize::from(m.nenums).min(m.enums.len()) {
                if list_mask.test(u32::from(m.enums[j].slot))
                    && !sift_f2s_leaf_path_exact(p_ptr, s_ptr, i32::from(m.enums[j].leaf))
                {
                    res = false;
                    return SiftStatus::Ok;
                }
            }
            SiftStatus::Ok
        });
    }
    res
}
#[inline]
pub(crate) fn scale_time(v: i64, unit: i64) -> i64 {
    if unit <= 1 { v } else { v.saturating_mul(unit) }
}
pub(crate) unsafe fn sift_f2s_lists_slab_exact(
    p: &CScopeParts,
    rb_ptr: *const CRowBuf,
    want: CSiftMeasMask,
    span_ptr: &CSiftScopeSpan,
) -> CSiftMeasMask {
    unsafe {
        let (sc, rb, span) = (&*p.sc.cast::<CScopeCfgFull>(), &*rb_ptr, span_ptr);
        let mut exact = want;
        if sc.list_meas.is_null() || !want.any() {
            return exact;
        }
        let lists = &*sc.list_meas.cast::<CSiftScopeListMeasures>();
        let mut row_ok = Vec::new();
        if !span.all && sc.time_leaf >= 0 && rb.n > 0 {
            let tl = sc.time_leaf as usize;
            let isnull = slice::from_raw_parts(*rb.isnull.add(tl), rb.n as usize);
            let ivals = slice::from_raw_parts(*rb.i.add(tl), rb.n as usize);
            row_ok.reserve(rb.n as usize);
            for r in 0..rb.n as usize {
                let t = scale_time(ivals[r], sc.time_unit);
                row_ok.push(!isnull[r] && t >= span.lo && t < span.hi);
            }
        }
        let store = &*p.store.cast::<CF2Store>();
        let cols = (*store.schema).cols;
        for i in 0..usize::from(lists.n).min(lists.entry.len()) {
            let m = &lists.entry[i];
            let em = mm_from_c(sift_rs_f2b_list_entry_mask(&*m));
            if !want.and(em).any() {
                continue;
            }
            let mut etags = [ptr::null::<u8>(); SIFT_SCOPE_LIST_ENUM_MAX];
            let mut netags = 0u32;
            for j in 0..usize::from(m.nenums).min(SIFT_SCOPE_LIST_ENUM_MAX) {
                if want.test(u32::from(m.enums[j].slot)) && !rb.tag.is_null() {
                    let tp = *rb.tag.add(usize::from(m.enums[j].leaf));
                    if !tp.is_null() {
                        etags[netags as usize] = tp;
                        netags += 1;
                    }
                }
            }
            let (pl, vl) = (usize::from(m.parent_leaf), usize::from(m.val_leaf));
            let vstore = (*cols.add(vl)).store;
            let ok = sift_pg_rowbuf_is_group(rb_ptr.cast(), pl as i32)
                && sift_rs_f2b_list_slab_exact(SiftRsF2bListSlabExactArgs {
                    nrows: rb.n as u32,
                    estart: opt_slice(*rb.estart.add(pl), ((rb.n as u32) as usize) + 1),
                    ptags: if !rb.tag.is_null() {
                        *rb.tag.add(pl)
                    } else {
                        ptr::null()
                    },
                    vtags: if !rb.tag.is_null() {
                        *rb.tag.add(vl)
                    } else {
                        ptr::null()
                    },
                    vnull: *rb.isnull.add(vl),
                    is_float: vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8,
                    fvals: *rb.f.add(vl),
                    row_ok: if row_ok.is_empty() {
                        ptr::null()
                    } else {
                        row_ok.as_ptr()
                    },
                    enum_tags: opt_slice(etags.as_ptr(), netags as usize),
                });
            if !ok {
                let [e0, e1] = exact.w;
                let [m0, m1] = em.w;
                exact = CSiftMeasMask {
                    w: [e0 & !m0, e1 & !m1],
                };
            }
        }
        exact
    }
}
pub(crate) unsafe fn sift_f2s_list_slab(
    p: &CScopeParts,
    rb_ptr: *const CRowBuf,
    row: i32,
    m: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    unsafe {
        *value = 0;
        *isnull = 1;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        if sc.list_meas.is_null() {
            return;
        }
        let lists = &*sc.list_meas.cast::<CSiftScopeListMeasures>();
        let (mut ei, mut enum_idx, mut kind) = (-1i32, -1i32, 0u8);
        if !sift_rs_f2b_list_find_slot(lists, m as u16, &mut ei, &mut kind, &mut enum_idx) {
            return;
        }
        let lm = &lists.entry[ei as usize];
        let (pl, vl) = (usize::from(lm.parent_leaf), usize::from(lm.val_leaf));
        let (rb, r) = (&*rb_ptr, row as usize);
        let ptag_nz = !rb.tag.is_null() && {
            let tp = *rb.tag.add(pl);
            !tp.is_null() && *tp.add(r) != 0
        };
        if !sift_pg_rowbuf_is_group(rb_ptr.cast(), pl as i32) || ptag_nz {
            *isnull = SIFT_MEAS_ASIDE;
            return;
        }
        let store = &*p.store.cast::<CF2Store>();
        let (vstore, es) = ((*(*store.schema).cols.add(vl)).store, *rb.estart.add(pl));
        let en = if enum_idx >= 0 {
            Some(&lm.enums[enum_idx as usize])
        } else {
            None
        };
        let (etags, enull, es_p, eslen, eval, evlen) = if let Some(e) = en {
            let el = usize::from(e.leaf);
            let len = e.val.iter().position(|&b| b == 0).unwrap_or(e.val.len()) as u32;
            (
                if !rb.tag.is_null() {
                    (*rb.tag.add(el)).cast_const()
                } else {
                    ptr::null()
                },
                (*rb.isnull.add(el)).cast_const(),
                (*rb.s.add(el)).cast_const(),
                (*rb.slen.add(el)).cast_const(),
                e.val.as_ptr().cast::<c_char>(),
                len,
            )
        } else {
            (
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        sift_rs_f2b_list_slab_row(SiftRsF2bListSlabRowArgs {
            e0: *es.add(r),
            e1: *es.add(r + 1),
            vnull: *rb.isnull.add(vl),
            vtags: if !rb.tag.is_null() {
                *rb.tag.add(vl)
            } else {
                ptr::null()
            },
            is_float: vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8,
            fvals: *rb.f.add(vl),
            ivals: *rb.i.add(vl),
            kind,
            enum_tags: etags,
            enum_null: enull,
            enum_s: es_p,
            enum_slen: eslen,
            target_val: opt_slice(eval, evlen as usize),
            target_len: evlen,
            val_out: value,
            isnull_out: isnull,
        });
    }
}
