//! Pure-Rust list-measure granule/slab decoding & exactness runtime
//! (split from `list_meas_rt.rs`).

#![allow(private_interfaces)]

use core::ffi::{c_char, c_void};
use core::{ptr, slice};

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::shared::SiftMeasMaskC;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::CChunkRef;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CGranuleView;
use crate::scope::store::cfg::structs::CRowBuf;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::sift_pg_granule_f8;
use crate::scope::store::cfg::structs::sift_pg_granule_ints;
use crate::scope::store::cfg::structs::sift_pg_granule_str_codes;
use crate::scope::store::cfg::structs::sift_pg_granule_strs;
use crate::scope::store::cfg::structs::sift_pg_part_dict_load;
use crate::scope::store::cfg::structs::sift_pg_rowbuf_is_group;
use crate::scope::store::cfg::structs::sift_pg_slot_leaf_exact;
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::list::lineage::ListEnumLeafFfi;
use crate::scope::store::list::lineage::sift_rs_f2b_list_fold_granule;
use crate::scope::store::list::lineage::sift_rs_f2b_list_slab_exact;
use crate::scope::store::list::lineage::sift_rs_f2b_list_slab_row;
use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::scope::store::list::meas_exec::sift_rs_f2b_list_entry_mask;
use crate::scope::store::list::meas_exec::sift_rs_f2b_list_find_slot;
use crate::scope::store::list::meas_exec::sift_rs_f2b_list_plan_decode_enums;
use crate::scope::store::list::meas_rt::CScopeRows;
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::list::meas_rt::for_each_matching_list;
use crate::scope::store::list::meas_rt::mm_from_c;
use crate::scope::store::list::meas_rt::phys_direct;
use crate::scope::store::list::meas_rt::sift_pg_w4_granule_tags;
use crate::scope::store::list::meas_rt::sift_pg_w4_path_granule_exact;
use crate::scope::store::list::meas_rt::sift_pg_w4_slot_exc;
use crate::scope::store::map_cells::CSiftGranuleDict;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::map_rows::sift_scope_dict_code;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::query_rt::sift_pg_over_slot_gdir;
use crate::scope::store::state::CSiftScopeListMeasure;
use crate::scope::store::state::sift_rs_f2b_list_elem_offsets;
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::structs::CScopeSlot;

use crate::abi::consts::SIFT_CHUNK_HAS_KINDS;
use crate::f2::consts::{SIFT_MEAS_ASIDE, SIFT_SCOPE_LIST_ENUM_MAX};
use crate::f2::scope::common::SIFT_CHUNK_HAS_OVERFLOW;

unsafe fn read_chunk_tags(
    v: *const CGranuleView,
    phys: i32,
    n: u32,
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    let chunks_base = unsafe { (*v).hdr.add(1).cast::<CChunkRef>() };
    let flags = unsafe { (*chunks_base.add((phys + 1) as usize)).flags };
    if (flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
        return Ok(ptr::null());
    }
    let tags =
        unsafe { crate::f2::scope::store::common::host_alloc_cur(n.max(1) as usize, true, err) }
            .cast::<u8>();
    if tags.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    let rs = unsafe { sift_pg_w4_granule_tags(v, phys, tags, err) };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(tags)
    }
}

unsafe fn init_list_slot(
    r: &mut CScopeRows,
    slot: u16,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let n = r.n.max(1) as usize;
    let nl = unsafe { crate::f2::scope::store::common::host_alloc_cur(n, false, err) }.cast::<u8>();
    let vals = unsafe { crate::f2::scope::store::common::host_alloc_cur(n * 8, true, err) };
    if nl.is_null() || vals.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    unsafe { ptr::write_bytes(nl, 1, r.n as usize) };
    r.meas[usize::from(slot)] = vals;
    r.meas_null[usize::from(slot)] = nl;
    Ok(nl)
}

#[allow(clippy::too_many_arguments)]
unsafe fn decode_one_list(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    v: *const CGranuleView,
    at: *const u16,
    list_mask: CSiftMeasMask,
    m: &CSiftScopeListMeasure,
    r: &mut CScopeRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pphys = match unsafe { phys_direct(p_ptr, s_ptr, i32::from(m.parent_leaf), err) } {
        Ok(x) => x,
        Err(st) => return st,
    };
    let vphys = match unsafe { phys_direct(p_ptr, s_ptr, i32::from(m.val_leaf), err) } {
        Ok(x) => x,
        Err(st) => return st,
    };
    let p = unsafe { &*p_ptr };
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let vstore = unsafe { (*(*store.schema).cols.add(usize::from(m.val_leaf))).store };
    let is_float = vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8;
    let want_avg = list_mask.test(u32::from(m.avg_slot));
    let want_cnt = list_mask.test(u32::from(m.cnt_slot));
    let nr = u32::from(unsafe { (*(*v).hdr).nrows });
    let avg_nl = if want_avg {
        match unsafe { init_list_slot(r, m.avg_slot, err) } {
            Ok(x) => x,
            Err(st) => return st,
        }
    } else {
        ptr::null_mut()
    };
    let cnt_nl = if want_cnt {
        match unsafe { init_list_slot(r, m.cnt_slot, err) } {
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
            enum_nl[e] = match unsafe { init_list_slot(r, m.enums[e].slot, err) } {
                Ok(x) => x,
                Err(st) => return st,
            };
            em_ptrs[e] = r.meas[usize::from(m.enums[e].slot)].cast();
        }
    }
    if pphys < 0 || vphys < 0 {
        unsafe {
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
        }
        return SiftStatus::Ok;
    }
    let mut len = vec![0i64; nr.max(1) as usize];
    let mut len_null = vec![false; nr.max(1) as usize];
    let mut eoff = vec![0u32; (nr as usize) + 1];
    let rs =
        unsafe { sift_pg_granule_ints(v, pphys, len.as_mut_ptr(), len_null.as_mut_ptr(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let ptags = match unsafe { read_chunk_tags(v, pphys, nr, err) } {
        Ok(x) => x,
        Err(st) => return st,
    };
    crate::try_status!(unsafe {
        sift_rs_f2b_list_elem_offsets(len.as_ptr(), len_null.as_ptr(), nr, eoff.as_mut_ptr(), err)
    });
    let n = eoff[nr as usize];
    let mut vnull = vec![false; n.max(1) as usize];
    let mut fvals = Vec::new();
    let mut ivals = Vec::new();
    let mut vtags: *const u8 = ptr::null();
    let mut uniq_leaves = [0u16; SIFT_SCOPE_LIST_ENUM_MAX];
    let mut el_of_enum = [-1i32; SIFT_SCOPE_LIST_ENUM_MAX];
    let mut nel = 0i32;
    let mut el_ffi: [ListEnumLeafFfi; SIFT_SCOPE_LIST_ENUM_MAX] = unsafe { core::mem::zeroed() };
    let mut code_vecs: Vec<Vec<u32>> = Vec::new();
    let mut cnull_vecs: Vec<Vec<bool>> = Vec::new();
    let mut cell_vecs: Vec<Vec<CSiftStrCell>> = Vec::new();
    if n > 0 {
        if is_float {
            fvals.resize(n as usize, 0.0);
            crate::try_status!(unsafe {
                sift_pg_granule_f8(v, vphys, fvals.as_mut_ptr(), vnull.as_mut_ptr(), err)
            });
        } else {
            ivals.resize(n as usize, 0);
            crate::try_status!(unsafe {
                sift_pg_granule_ints(v, vphys, ivals.as_mut_ptr(), vnull.as_mut_ptr(), err)
            });
        }
        vtags = match unsafe { read_chunk_tags(v, vphys, n, err) } {
            Ok(x) => x,
            Err(st) => return st,
        };
        unsafe {
            sift_rs_f2b_list_plan_decode_enums(
                m,
                SiftMeasMaskC { w: list_mask.w },
                uniq_leaves.as_mut_ptr(),
                el_of_enum.as_mut_ptr(),
                &mut nel,
            );
        }
        let nel_u = nel.max(0) as usize;
        code_vecs.resize_with(nel_u, || vec![0u32; n as usize]);
        cnull_vecs.resize_with(nel_u, || vec![false; n as usize]);
        cell_vecs.resize_with(nel_u, || vec![unsafe { core::mem::zeroed() }; n as usize]);
        for k in 0..nel_u {
            let ephys = match unsafe { phys_direct(p_ptr, s_ptr, i32::from(uniq_leaves[k]), err) } {
                Ok(x) => x,
                Err(st) => return st,
            };
            el_ffi[k].phys = ephys;
            el_ffi[k].target_code = [-2; SIFT_SCOPE_LIST_ENUM_MAX];
            if ephys < 0 {
                continue;
            }
            el_ffi[k].tags = match unsafe { read_chunk_tags(v, ephys, n, err) } {
                Ok(x) => x,
                Err(st) => return st,
            };
            el_ffi[k].code = code_vecs[k].as_ptr();
            el_ffi[k].cnull = cnull_vecs[k].as_ptr();
            let mut gd: CSiftGranuleDict = unsafe { core::mem::zeroed() };
            let mut coded = false;
            crate::try_status!(unsafe {
                sift_pg_granule_str_codes(
                    v,
                    ephys,
                    code_vecs[k].as_mut_ptr(),
                    cnull_vecs[k].as_mut_ptr(),
                    &mut gd,
                    &mut coded,
                    err,
                )
            });
            if coded {
                let gd_part = gd.part;
                let mut pd = ptr::null();
                if gd_part {
                    let mut part = ptr::null_mut();
                    crate::try_status!(unsafe {
                        sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err)
                    });
                    crate::try_status!(unsafe {
                        sift_pg_part_dict_load(p.rel, part, ephys, &mut pd, err)
                    });
                }
                el_ffi[k].is_code = true;
                for j in 0..nenums {
                    if m.enums[j].leaf == uniq_leaves[k] {
                        let key_p = m.enums[j].val.as_ptr().cast::<c_char>();
                        el_ffi[k].target_code[j] = if !gd_part {
                            unsafe { sift_scope_dict_code(gd.n, gd.off, gd.bytes, key_p) }
                        } else if !pd.is_null() {
                            let d = unsafe { &*pd };
                            unsafe { sift_scope_dict_code(d.n, d.off, d.bytes, key_p) }
                        } else {
                            -1
                        };
                    }
                }
            } else {
                crate::try_status!(unsafe {
                    sift_pg_granule_strs(v, ephys, cell_vecs[k].as_mut_ptr(), err)
                });
                el_ffi[k].cells = cell_vecs[k].as_ptr();
            }
        }
    }
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_f2b_list_fold_granule(
                r.n,
                at,
                eoff.as_ptr(),
                n,
                ptags,
                vtags,
                if n > 0 { vnull.as_ptr() } else { ptr::null() },
                is_float,
                if fvals.is_empty() {
                    ptr::null()
                } else {
                    fvals.as_ptr()
                },
                if ivals.is_empty() {
                    ptr::null()
                } else {
                    ivals.as_ptr()
                },
                el_ffi.as_ptr(),
                nel.max(0) as u32,
                el_of_enum.as_ptr(),
                ev_ptrs.as_ptr(),
                ev_lens.as_ptr(),
                u32::from(m.nenums),
                want_avg,
                want_cnt,
                want_en.as_ptr(),
                if want_avg {
                    r.meas[usize::from(m.avg_slot)].cast()
                } else {
                    ptr::null_mut()
                },
                avg_nl,
                if want_cnt {
                    r.meas[usize::from(m.cnt_slot)].cast()
                } else {
                    ptr::null_mut()
                },
                cnt_nl,
                em_ptrs.as_mut_ptr(),
                enum_nl.as_mut_ptr(),
            )
        })
    }
}

/// Replaces `sift_f2s_lists_decode` (`src/col/f2/scope/list_meas.c`).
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
            decode_one_list(p_ptr, s_ptr, v, at, list_mask, m, &mut *r, eb)
        });
    }
}

/// Replaces `sift_f2s_leaf_path_exact` (`src/col/f2/scope/list_meas.c`).
pub(crate) unsafe fn sift_f2s_leaf_path_exact(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
) -> bool {
    let mut res = true;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            let phys = match phys_direct(p_ptr, s_ptr, leaf, eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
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
            for ex_e in sift_pg_base::guard::opt_slice(exc, nexc as usize) {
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

/// Replaces `sift_f2s_list_part_exact` (`src/col/f2/scope/list_meas.c`).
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
            let pphys = match phys_direct(p_ptr, s_ptr, i32::from(m.parent_leaf), eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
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

/// Replaces `sift_f2s_lists_slab_exact` (`src/col/f2/scope/list_meas.c`).
pub(crate) unsafe fn sift_f2s_lists_slab_exact(
    p_ptr: *const CScopeParts,
    rb_ptr: *const CRowBuf,
    want: CSiftMeasMask,
    span_ptr: *const CSiftScopeSpan,
) -> CSiftMeasMask {
    let p = unsafe { &*p_ptr };
    let (sc, rb, span) = unsafe { (&*p.sc.cast::<CScopeCfgFull>(), &*rb_ptr, &*span_ptr) };
    let mut exact = want;
    if sc.list_meas.is_null() || !want.any() {
        return exact;
    }
    let lists = unsafe { &*sc.list_meas.cast::<CSiftScopeListMeasures>() };
    let mut row_ok = Vec::new();
    if !span.all && sc.time_leaf >= 0 && rb.n > 0 {
        let tl = sc.time_leaf as usize;
        let isnull = unsafe { slice::from_raw_parts(*rb.isnull.add(tl), rb.n as usize) };
        let ivals = unsafe { slice::from_raw_parts(*rb.i.add(tl), rb.n as usize) };
        row_ok.reserve(rb.n as usize);
        for r in 0..rb.n as usize {
            let t = scale_time(ivals[r], sc.time_unit);
            row_ok.push(!isnull[r] && t >= span.lo && t < span.hi);
        }
    }
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let cols = unsafe { (*store.schema).cols };
    for i in 0..usize::from(lists.n).min(lists.entry.len()) {
        let m = &lists.entry[i];
        let em = mm_from_c(unsafe { sift_rs_f2b_list_entry_mask(m) });
        if !want.and(em).any() {
            continue;
        }
        let mut etags = [ptr::null::<u8>(); SIFT_SCOPE_LIST_ENUM_MAX];
        let mut netags = 0u32;
        for j in 0..usize::from(m.nenums).min(SIFT_SCOPE_LIST_ENUM_MAX) {
            if want.test(u32::from(m.enums[j].slot)) && !rb.tag.is_null() {
                let tp = unsafe { *rb.tag.add(usize::from(m.enums[j].leaf)) };
                if !tp.is_null() {
                    etags[netags as usize] = tp;
                    netags += 1;
                }
            }
        }
        let pl = usize::from(m.parent_leaf);
        let vl = usize::from(m.val_leaf);
        let vstore = unsafe { (*cols.add(vl)).store };
        let ok = unsafe {
            sift_pg_rowbuf_is_group(rb_ptr.cast(), pl as i32)
                && sift_rs_f2b_list_slab_exact(
                    rb.n as u32,
                    *rb.estart.add(pl),
                    if !rb.tag.is_null() {
                        *rb.tag.add(pl)
                    } else {
                        ptr::null()
                    },
                    if !rb.tag.is_null() {
                        *rb.tag.add(vl)
                    } else {
                        ptr::null()
                    },
                    *rb.isnull.add(vl),
                    vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8,
                    *rb.f.add(vl),
                    if row_ok.is_empty() {
                        ptr::null()
                    } else {
                        row_ok.as_ptr()
                    },
                    etags.as_ptr(),
                    netags,
                )
        };
        if !ok {
            exact = CSiftMeasMask {
                w: [exact.w[0] & !em.w[0], exact.w[1] & !em.w[1]],
            };
        }
    }
    exact
}

/// Replaces `sift_f2s_list_slab` (`src/col/f2/scope/list_meas.c`).
pub(crate) unsafe fn sift_f2s_list_slab(
    p_ptr: *const CScopeParts,
    rb_ptr: *const CRowBuf,
    row: i32,
    m: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *value = 0;
        *isnull = 1;

        let p = &*p_ptr;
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
        let pl = usize::from(lm.parent_leaf);
        let vl = usize::from(lm.val_leaf);
        let rb = &*rb_ptr;
        let r = row as usize;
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

        sift_rs_f2b_list_slab_row(
            *es.add(r),
            *es.add(r + 1),
            *rb.isnull.add(vl),
            if !rb.tag.is_null() {
                *rb.tag.add(vl)
            } else {
                ptr::null()
            },
            vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8,
            *rb.f.add(vl),
            *rb.i.add(vl),
            kind,
            etags,
            enull,
            es_p,
            eslen,
            eval,
            evlen,
            value,
            isnull,
        );
    }
}
