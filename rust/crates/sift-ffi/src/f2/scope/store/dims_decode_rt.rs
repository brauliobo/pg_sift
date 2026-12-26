//! Pure-Rust dimension canonical dict & granule/slab dimension decoding runtime
//! (split from `dims_rt.rs`).

#![allow(private_interfaces)]

use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftStatus;

use crate::f2::cube::sdict::{sift_rs_f2a_scope_dict_count, sift_rs_f2a_scope_dict_get};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::cfg_structs::{
    CF2Store, CGranuleView, CRowBuf, CScopeCfgFull, sift_pg_granule_ints,
    sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_rowbuf_is_group,
    sift_pg_slot_phys_direct,
};
use super::delta_rt::sift_pg_mcxt_of;
use super::dims_ent_slot::{
    sift_rs_f2b_decode_arr_flags_cells, sift_rs_f2b_decode_arr_flags_coded,
    sift_rs_f2b_decode_dict_coded, sift_rs_f2b_decode_int_dim, sift_rs_f2b_decode_key_exists,
    sift_rs_f2b_dim_slab_arr_exact, sift_rs_f2b_dim_slab_dict_exact, sift_rs_f2b_match_flag_bits,
};
use super::dims_p1::CSiftScopeDimPlan;
use super::dims_rt::{
    doc_present_leaf, sift_f2s_plan_dict_find, sift_pg_w4_cdict_create, sift_pg_w4_cdict_intern,
    sift_pg_w4_decode_keyp,
};
use super::handoff_exec_rt::sift_pg_phase_visit_w4;
use super::list_meas_rt::CScopeRows;
use super::map_cells::{CSiftGranuleDict, CSiftStrCell};
use super::pg_leaf::{sift_pg_invariant_fail, sift_pg_mcxt_switch};
use super::state::sift_rs_f2b_list_elem_offsets;
use super::structs::{CScopeParts, CScopeSlot};

use crate::f2::scope::common::SIFT_SCOPE_DIM_DICT_NULL;
use crate::f2::scope::common::SIFT_SCOPE_DIM_DICT_UNSEEN;
use crate::f2::scope::common::SIFT_SCOPE_DIM_NULL;
use crate::f2::scope::common::SIFT_SCOPE_DIMS_CAP;
use crate::f2::scope::common::SIFT_SDIM_ARR_FLAGS;
use crate::f2::scope::common::SIFT_SDIM_DICT;
use crate::f2::scope::common::SIFT_SDIM_INT;
use crate::f2::scope::common::SIFT_SDIM_KEY_EXISTS;

unsafe fn for_each_selected_dim(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    dim_mask: u32,
    mut f: impl FnMut(
        usize,
        &super::cfg_structs::CScopeDimDesc,
        i32,
        *mut sift_abi::SiftErrBuf,
    ) -> SiftStatus,
) {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    unsafe {
        pg_rs_call(p.rel, |eb| {
            for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
                if ((dim_mask >> d) & 1) == 0 {
                    continue;
                }
                let desc = &sc.dim_desc[d];
                let mut phys = -1i32;
                let rs = sift_pg_slot_phys_direct(
                    p_ptr.cast(),
                    s_ptr.cast(),
                    i32::from(desc.leaf),
                    false,
                    &mut phys,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let rs = f(d, desc, phys, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
            SiftStatus::Ok
        });
    }
}

/// Replaces `sift_f2s_dims_want` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_want(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    dim_mask: u32,
    want: *mut bool,
) {
    let store = unsafe { &*(*p_ptr).store.cast::<CF2Store>() };
    unsafe {
        for_each_selected_dim(p_ptr, s_ptr, dim_mask, |_d, desc, phys, eb| {
            if phys >= 0 {
                *want.add(phys as usize) = true;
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
                let rs = sift_pg_slot_phys_direct(
                    p_ptr.cast(),
                    s_ptr.cast(),
                    extra_leaf,
                    false,
                    &mut pphys,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
                if pphys >= 0 {
                    *want.add(pphys as usize) = true;
                }
            }
            SiftStatus::Ok
        });
    }
}

unsafe fn canon_plan(p_ptr: *mut CScopeParts) -> *const CSiftScopeDimPlan {
    let p = unsafe { &mut *p_ptr };
    if p.dim_plan.is_null() && !p.meta.is_null() {
        let cx = unsafe { sift_pg_mcxt_of(p_ptr.cast()) };
        let prev = unsafe { sift_pg_mcxt_switch(cx) };
        let mut plan_ptr: *mut CSiftScopeDimPlan = ptr::null_mut();
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_phase_visit_w4(11);
                let pl = crate::f2::scope::store::common::host_alloc_cur(
                    size_of::<CSiftScopeDimPlan>(),
                    true,
                    eb,
                )
                .cast::<CSiftScopeDimPlan>();
                if pl.is_null() {
                    return SiftStatus::ErrOom;
                }
                let mut n = 0u32;
                let rs = sift_rs_f2a_scope_dict_count(p.meta.cast(), &mut n, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let rs = sift_pg_w4_cdict_create(cx, &mut (*pl).lookup, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let cap = n.max(1) as usize;
                let ds = crate::f2::scope::store::common::host_alloc_cur(
                    cap * size_of::<*mut c_char>(),
                    false,
                    eb,
                )
                .cast::<*mut c_char>();
                let dl = crate::f2::scope::store::common::host_alloc_cur(cap * 4, false, eb)
                    .cast::<u32>();
                if ds.is_null() || dl.is_null() {
                    return SiftStatus::ErrOom;
                }
                (*pl).dict_str = ds;
                (*pl).dict_len = dl;
                for c in 0..n {
                    let (mut owned, mut s_p, mut slen) =
                        (ptr::null_mut::<c_char>(), ptr::null::<c_char>(), 0u32);
                    let rs = sift_rs_f2a_scope_dict_get(
                        p.meta.cast(),
                        c,
                        &mut slen,
                        &mut owned,
                        &mut s_p,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    *dl.add(c as usize) = slen;
                    let mut interned = 0u32;
                    let rs = sift_pg_w4_cdict_intern((*pl).lookup, s_p, slen, &mut interned, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    if interned != c {
                        return sift_pg_invariant_fail(
                            c"scope object: repeated dictionary string".as_ptr(),
                            eb,
                        );
                    }
                    *ds.add(c as usize) = if !owned.is_null() {
                        owned
                    } else {
                        let cp = crate::f2::scope::store::common::host_alloc_cur(
                            (slen as usize) + 1,
                            false,
                            eb,
                        )
                        .cast::<c_char>();
                        if cp.is_null() {
                            return SiftStatus::ErrOom;
                        }
                        if slen > 0 {
                            ptr::copy_nonoverlapping(s_p, cp, slen as usize);
                        }
                        *cp.add(slen as usize) = 0;
                        cp
                    };
                }
                (*pl).ndict = n;
                plan_ptr = pl;
                SiftStatus::Ok
            });
            let _ = sift_pg_mcxt_switch(prev);
        }
        p.dim_plan = plan_ptr.cast();
    }
    p.dim_plan.cast()
}

/// Replaces `sift_f2s_dim_canon_str` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dim_canon_str(
    p: *mut CScopeParts,
    s: *const c_char,
    len: u32,
) -> i64 {
    let plan = unsafe { canon_plan(p) };
    if plan.is_null() {
        -1
    } else {
        unsafe { sift_f2s_plan_dict_find(plan, s, len) }
    }
}

unsafe fn get_flag_str(p: *mut CScopeParts, code: u32, len: &mut u32) -> *const c_char {
    *len = 0;
    let plan = unsafe { canon_plan(p) };
    if plan.is_null() || code >= unsafe { (*plan).ndict } {
        return ptr::null();
    }
    unsafe {
        *len = *(*plan).dict_len.add(code as usize);
        *(*plan).dict_str.add(code as usize)
    }
}

/// Replaces `sift_f2s_dims_decode` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_decode(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    v: *const CGranuleView,
    at: *const u16,
    nsel: u32,
    dim_mask: u32,
    r_ptr: *mut CScopeRows,
) {
    let store = unsafe { &*(*p_ptr).store.cast::<CF2Store>() };
    let nr = u32::from(unsafe { (*(*v).hdr).nrows });
    let r = unsafe { &mut *r_ptr };
    let out_n = nsel.max(1) as usize;
    unsafe {
        for_each_selected_dim(p_ptr, s_ptr, dim_mask, |d, desc, phys, eb| {
            if phys < 0 {
                return SiftStatus::Ok;
            }
            match desc.kind {
                SIFT_SDIM_INT => {
                    let out = crate::f2::scope::store::common::host_alloc_cur(out_n * 8, false, eb)
                        .cast::<i64>();
                    if out.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    let mut all = vec![0i64; nr.max(1) as usize];
                    let mut nl = vec![false; nr.max(1) as usize];
                    let rs = sift_pg_granule_ints(v, phys, all.as_mut_ptr(), nl.as_mut_ptr(), eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    sift_rs_f2b_decode_int_dim(all.as_ptr(), nl.as_ptr(), nr, at, nsel, out);
                    r.dim[d] = out;
                }
                SIFT_SDIM_DICT => {
                    let out = crate::f2::scope::store::common::host_alloc_cur(out_n * 8, false, eb)
                        .cast::<i64>();
                    if out.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    let (codes, nl, gd, coded) =
                        match load_granule_str_codes(v, phys, nr.max(1) as usize, eb) {
                            Ok(t) => t,
                            Err(rs) => return rs,
                        };
                    if coded {
                        let cmap = map_dict_entries(&gd, |bytes, len| {
                            let canon = sift_f2s_dim_canon_str(p_ptr, bytes, len);
                            if canon >= 0 {
                                canon
                            } else {
                                SIFT_SCOPE_DIM_DICT_UNSEEN
                            }
                        });
                        sift_rs_f2b_decode_dict_coded(
                            codes.as_ptr(),
                            nl.as_ptr(),
                            nr,
                            cmap.as_ptr(),
                            gd.n,
                            at,
                            nsel,
                            out,
                        );
                    } else {
                        let cells = match load_granule_str_cells(v, phys, nr.max(1) as usize, eb) {
                            Ok(c) => c,
                            Err(rs) => return rs,
                        };
                        for i in 0..nsel as usize {
                            let row = if at.is_null() {
                                i
                            } else {
                                usize::from(*at.add(i))
                            };
                            *out.add(i) = if cells[row].isnull {
                                SIFT_SCOPE_DIM_DICT_NULL
                            } else {
                                let canon = sift_f2s_dim_canon_str(
                                    p_ptr,
                                    cells[row].p.cast(),
                                    cells[row].len,
                                );
                                if canon >= 0 {
                                    canon
                                } else {
                                    SIFT_SCOPE_DIM_DICT_UNSEEN
                                }
                            };
                        }
                    }
                    r.dim[d] = out;
                }
                SIFT_SDIM_KEY_EXISTS => {
                    let out = crate::f2::scope::store::common::host_alloc_cur(out_n * 8, false, eb)
                        .cast::<i64>();
                    if out.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    let mut kp: *mut bool = ptr::null_mut();
                    let rs = sift_pg_w4_decode_keyp(v, phys, nr, &mut kp, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let pleaf = doc_present_leaf(store, i32::from(desc.leaf));
                    let mut pphys = -1i32;
                    if pleaf >= 0 {
                        let rs = sift_pg_slot_phys_direct(
                            p_ptr.cast(),
                            s_ptr.cast(),
                            pleaf,
                            false,
                            &mut pphys,
                            eb,
                        );
                        if rs != SiftStatus::Ok {
                            return rs;
                        }
                    }
                    let mut pnl = Vec::new();
                    if pphys >= 0 {
                        let mut pvals = vec![0i64; nr.max(1) as usize];
                        pnl.resize(nr.max(1) as usize, false);
                        let rs = sift_pg_granule_ints(
                            v,
                            pphys,
                            pvals.as_mut_ptr(),
                            pnl.as_mut_ptr(),
                            eb,
                        );
                        if rs != SiftStatus::Ok {
                            return rs;
                        }
                    }
                    sift_rs_f2b_decode_key_exists(
                        kp,
                        if pnl.is_empty() {
                            ptr::null()
                        } else {
                            pnl.as_ptr()
                        },
                        nr,
                        at,
                        nsel,
                        out,
                    );
                    r.dim[d] = out;
                }
                SIFT_SDIM_ARR_FLAGS => {
                    let parent = i32::from(
                        (*(*store.schema).cols.add(usize::from(desc.leaf as u16))).parent,
                    );
                    let mut pphys = -1i32;
                    if parent >= 0 {
                        let rs = sift_pg_slot_phys_direct(
                            p_ptr.cast(),
                            s_ptr.cast(),
                            parent,
                            false,
                            &mut pphys,
                            eb,
                        );
                        if rs != SiftStatus::Ok {
                            return rs;
                        }
                    }
                    if pphys < 0 {
                        return SiftStatus::Ok;
                    }
                    let out = crate::f2::scope::store::common::host_alloc_cur(out_n * 8, true, eb)
                        .cast::<i64>();
                    if out.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    let mut lens = vec![0i64; nr.max(1) as usize];
                    let mut lnl = vec![false; nr.max(1) as usize];
                    let mut eoff = vec![0u32; (nr as usize) + 1];
                    let rs =
                        sift_pg_granule_ints(v, pphys, lens.as_mut_ptr(), lnl.as_mut_ptr(), eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let rs = sift_rs_f2b_list_elem_offsets(
                        lens.as_ptr(),
                        lnl.as_ptr(),
                        nr,
                        eoff.as_mut_ptr(),
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let ne = eoff[nr as usize];
                    if ne > 0 && desc.nflag_codes > 0 {
                        let mut fstr = [ptr::null::<u8>(); 3];
                        let mut flen = [0u32; 3];
                        for b in 0..usize::from(desc.nflag_codes).min(3) {
                            fstr[b] = get_flag_str(p_ptr, desc.flag_codes[b], &mut flen[b]).cast();
                        }
                        let (codes, cnl, gd, coded) =
                            match load_granule_str_codes(v, phys, ne as usize, eb) {
                                Ok(t) => t,
                                Err(rs) => return rs,
                            };
                        if coded {
                            let fbit = map_dict_entries(&gd, |bytes, len| {
                                sift_rs_f2b_match_flag_bits(
                                    bytes.cast(),
                                    len,
                                    fstr.as_ptr(),
                                    flen.as_ptr(),
                                    desc.nflag_codes,
                                )
                            });
                            sift_rs_f2b_decode_arr_flags_coded(
                                eoff.as_ptr(),
                                nr,
                                codes.as_ptr(),
                                cnl.as_ptr(),
                                ne,
                                fbit.as_ptr(),
                                gd.n,
                                at,
                                nsel,
                                out,
                            );
                        } else {
                            let cells = match load_granule_str_cells(v, phys, ne as usize, eb) {
                                Ok(c) => c,
                                Err(rs) => return rs,
                            };
                            sift_rs_f2b_decode_arr_flags_cells(
                                eoff.as_ptr(),
                                nr,
                                cells.as_ptr(),
                                ne,
                                fstr.as_ptr(),
                                flen.as_ptr(),
                                desc.nflag_codes,
                                at,
                                nsel,
                                out,
                            );
                        }
                    }
                    r.dim[d] = out;
                }
                _ => {}
            }
            SiftStatus::Ok
        });
    }
}

/// Replaces `sift_f2s_dim_slab` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dim_slab(
    p_ptr: *mut CScopeParts,
    rb_ptr: *const CRowBuf,
    row: i32,
    d: i32,
) -> i64 {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let desc = &sc.dim_desc[d as usize];
    let leaf = usize::from(desc.leaf as u16);
    let rb = unsafe { &*rb_ptr };
    let r = row as usize;
    match desc.kind {
        SIFT_SDIM_INT => unsafe {
            if *(*rb.isnull.add(leaf)).add(r) {
                SIFT_SCOPE_DIM_NULL
            } else {
                *(*rb.i.add(leaf)).add(r)
            }
        },
        SIFT_SDIM_DICT => unsafe {
            if *(*rb.isnull.add(leaf)).add(r) {
                SIFT_SCOPE_DIM_DICT_NULL
            } else {
                let c = sift_f2s_dim_canon_str(
                    p_ptr,
                    *(*rb.s.add(leaf)).add(r),
                    *(*rb.slen.add(leaf)).add(r),
                );
                if c >= 0 {
                    c
                } else {
                    SIFT_SCOPE_DIM_DICT_UNSEEN
                }
            }
        },
        SIFT_SDIM_KEY_EXISTS => unsafe {
            let store = &*p.store.cast::<CF2Store>();
            let pleaf = doc_present_leaf(store, leaf as i32);
            if pleaf >= 0 && *(*rb.isnull.add(pleaf as usize)).add(r) {
                return SIFT_SCOPE_DIM_NULL;
            }
            let isnull = *(*rb.isnull.add(leaf)).add(r);
            let tag = if !rb.tag.is_null() && !(*rb.tag.add(leaf)).is_null() {
                *(*rb.tag.add(leaf)).add(r)
            } else {
                0
            };
            i64::from(!isnull || tag != 0)
        },
        SIFT_SDIM_ARR_FLAGS => unsafe {
            let store = &*p.store.cast::<CF2Store>();
            let parent = i32::from((*(*store.schema).cols.add(leaf)).parent);
            if parent < 0
                || !sift_pg_rowbuf_is_group(rb_ptr.cast(), parent)
                || desc.nflag_codes == 0
            {
                return 0;
            }
            let mut fstr = [ptr::null::<u8>(); 3];
            let mut flen = [0u32; 3];
            for b in 0..usize::from(desc.nflag_codes).min(3) {
                fstr[b] = get_flag_str(p_ptr, desc.flag_codes[b], &mut flen[b]).cast();
            }
            let es = *rb.estart.add(parent as usize);
            let mut mask = 0u8;
            for e in *es.add(r)..*es.add(r + 1) {
                let eu = e as usize;
                if !*(*rb.isnull.add(leaf)).add(eu) {
                    mask |= sift_rs_f2b_match_flag_bits(
                        (*(*rb.s.add(leaf)).add(eu)).cast(),
                        *(*rb.slen.add(leaf)).add(eu),
                        fstr.as_ptr(),
                        flen.as_ptr(),
                        desc.nflag_codes,
                    );
                }
            }
            i64::from(mask)
        },
        _ => SIFT_SCOPE_DIM_NULL,
    }
}

/// Replaces `sift_f2s_dims_slab_exact` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_slab_exact(
    p_ptr: *const CScopeParts,
    rb_ptr: *const CRowBuf,
    want: u32,
) -> u32 {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let rb = unsafe { &*rb_ptr };
    let mut exact = want;
    for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if ((want >> d) & 1) == 0 {
            continue;
        }
        let desc = &sc.dim_desc[d];
        let leaf = usize::from(desc.leaf as u16);
        let col = unsafe { &*(*store.schema).cols.add(leaf) };
        let ok = if desc.kind == SIFT_SDIM_DICT
            && !col.path.is_null()
            && unsafe { *col.path } != 0
            && !rb.tag.is_null()
            && !unsafe { *rb.tag.add(leaf) }.is_null()
        {
            unsafe { sift_rs_f2b_dim_slab_dict_exact(*rb.tag.add(leaf), rb.n as u32) }
        } else if desc.kind == SIFT_SDIM_ARR_FLAGS {
            let parent = i32::from(col.parent);
            parent >= 0
                && unsafe { sift_pg_rowbuf_is_group(rb_ptr.cast(), parent) }
                && unsafe {
                    sift_rs_f2b_dim_slab_arr_exact(
                        rb.n as u32,
                        *rb.estart.add(parent as usize),
                        if !rb.tag.is_null() {
                            *rb.tag.add(parent as usize)
                        } else {
                            ptr::null()
                        },
                        if !rb.tag.is_null() {
                            *rb.tag.add(leaf)
                        } else {
                            ptr::null()
                        },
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

unsafe fn load_granule_str_codes(
    v: *const CGranuleView,
    phys: i32,
    n: usize,
    eb: *mut sift_abi::SiftErrBuf,
) -> Result<(Vec<u32>, Vec<bool>, CSiftGranuleDict, bool), SiftStatus> {
    let mut codes = vec![0u32; n];
    let mut nl = vec![false; n];
    // SAFETY: zero-initializes C POD dict descriptor and fills via `SIFT_HOST_TRY`.
    let mut gd: CSiftGranuleDict = unsafe { core::mem::zeroed() };
    let mut coded = false;
    let rs = unsafe {
        sift_pg_granule_str_codes(
            v,
            phys,
            codes.as_mut_ptr(),
            nl.as_mut_ptr(),
            &mut gd,
            &mut coded,
            eb,
        )
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok((codes, nl, gd, coded))
    }
}

unsafe fn map_dict_entries<T>(
    gd: &CSiftGranuleDict,
    mut f: impl FnMut(*const c_char, u32) -> T,
) -> Vec<T> {
    (0..gd.n as usize)
        .map(|c| {
            // SAFETY: `gd.off` has `gd.n + 1` offsets into `gd.bytes`.
            let (o0, o1) = unsafe { (*gd.off.add(c), *gd.off.add(c + 1)) };
            f(unsafe { gd.bytes.add(o0 as usize) }, o1 - o0)
        })
        .collect()
}

unsafe fn load_granule_str_cells(
    v: *const CGranuleView,
    phys: i32,
    n: usize,
    eb: *mut sift_abi::SiftErrBuf,
) -> Result<Vec<CSiftStrCell>, SiftStatus> {
    // SAFETY: `CSiftStrCell` is C-ABI POD and filled by `sift_pg_granule_strs`.
    let mut cells = vec![unsafe { core::mem::zeroed::<CSiftStrCell>() }; n];
    let rs = unsafe { sift_pg_granule_strs(v, phys, cells.as_mut_ptr(), eb) };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(cells)
    }
}
