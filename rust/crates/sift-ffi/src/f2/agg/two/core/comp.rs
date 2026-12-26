//! Two-level preagg companion filter cubes, entity/cluster lookup expansion,
//! `TwoGranSet`, and shifted-month verification (`two_preagg_comp.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::kmap::enum_hash_collision_free;
use sift_f2_agg::preagg::plan_live::{find_dict_str_code, match_companion_dims};
use sift_f2_agg::two_preagg::comp_exec::{TwoGranSet, lookup_common_distinct};

use crate::agg_core::plan::star_abi::CSiftStarDim;
use crate::f2_source::err_failed;
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftPartDesc};
use crate::f2e_f2agg_ffi::preagg_dist::{
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_zone_const_col_ok,
    sift_agg_preagg_zone_const_part_ok,
};
use crate::f2e_f2agg_ffi::preagg_elem::sift_agg_preagg_find_meas;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS,
};
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_tail_ffi::sift_agg_ldim_keys_unique;

use super::abi::{
    CMemoryContextCallback, CSiftTwoExtPlan, CTwoPartBind, CTwoPreaggCtx, TWO_COLK_SCALAR,
    TWO_COLT_DATE, TWO_DICT_KIND_STR, TWO_KEY_ATTR, TWO_MAX_AGGS, TWO_MAX_KEYS, TWO_PDIM_DATE_DAY,
    TWO_PG_DATEOID, TWO_SAGG_C_TEXT, TWO_STAR_MAX_KEYS, TWO_SVEC_STRVIEW, agg_class, offer_leaf,
    star_pay_bits, star_pay_len, star_pay_null,
};
use super::pg::{
    sift_agg_star_dim_try, sift_f2_def_top_key, sift_f2pg_two_col_def_is_wide,
    sift_f2pg_two_list_expr_type, sift_f2pg_two_mcxt_reg_cb, sift_f2pg_two_part_dict_load,
    sift_f2pg_two_rel_id,
};

pub(super) use crate::agg_core::consts::{SSC_STR, SSP_EXACT};

/// Heap-owned `TwoGranSet` anchored to a PG `MemoryContext` via reset callback.
#[repr(C)]
pub struct TwoGranSetBox {
    cb: CMemoryContextCallback,
    inner: TwoGranSet,
}

unsafe extern "C" fn gran_set_gone(arg: *mut c_void) {
    if !arg.is_null() {
        // SAFETY: `arg` was allocated via `Box::into_raw` in `two_preagg_gran_set_new`.
        drop(unsafe { Box::from_raw(arg.cast::<TwoGranSetBox>()) });
    }
}

/// Allocates a `TwoGranSet` bound to PG memory context `cx` (`two_preagg_gran_set_new`).
///
/// # Safety
/// `cx` must be a valid PostgreSQL `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_gran_set_new(cx: *mut HostMemCtx) -> *mut c_void {
    let mut out = ptr::null_mut();
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let mut bx = Box::new(TwoGranSetBox {
            cb: CMemoryContextCallback {
                func: Some(gran_set_gone),
                arg: ptr::null_mut(),
                next: ptr::null_mut(),
            },
            inner: TwoGranSet::new(),
        });
        let raw = (&mut *bx) as *mut TwoGranSetBox;
        bx.cb.arg = raw.cast::<c_void>();
        let leaked = Box::into_raw(bx);
        // SAFETY: `cx` is a valid `MemoryContext` and `cb` lives until reset callback frees it.
        unsafe { sift_f2pg_two_mcxt_reg_cb(cx, &raw mut (*leaked).cb) };
        out = leaked.cast::<c_void>();
        Ok(())
    });
    out
}

pub(crate) unsafe fn gran_set_contains(s: *const c_void, o: *const CSiftF2GranOffer) -> bool {
    if s.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: `s` is a live `TwoGranSetBox`, `o` and `o.desc` are valid.
    unsafe {
        let gs = &*s.cast::<TwoGranSetBox>();
        let offer = &*o;
        let desc = &*offer.desc.cast::<CSiftPartDesc>();
        let relid = sift_f2pg_two_rel_id(offer.rel);
        gs.inner
            .contains(relid, desc.part_gen, offer.gd.is_null(), offer.g)
    }
}

pub(crate) unsafe fn two_preagg_gran_set_add(s: *mut c_void, o: *const CSiftF2GranOffer) {
    if s.is_null() || o.is_null() {
        return;
    }
    // SAFETY: `s` is a live `TwoGranSetBox`, `o` and `o.desc` are valid.
    unsafe {
        let gs = &mut *s.cast::<TwoGranSetBox>();
        let offer = &*o;
        let desc = &*offer.desc.cast::<CSiftPartDesc>();
        let relid = sift_f2pg_two_rel_id(offer.rel);
        let g = if offer.gd.is_null() {
            u32::MAX
        } else {
            offer.g
        };
        gs.inner.add(relid, desc.part_gen, g);
    }
}

pub(crate) unsafe fn two_preagg_pair_gran_ok(
    ctx: &CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> bool {
    let s = if ctx.ext.is_null() {
        ptr::null()
    } else {
        // SAFETY: `ctx.ext` checked non-null.
        unsafe { (*ctx.ext).pair_check_grans as *const c_void }
    };
    s.is_null() || unsafe { gran_set_contains(s, o) }
}

pub(crate) unsafe fn two_preagg_pair_note_gran(ctx: &CTwoPreaggCtx, o: *const CSiftF2GranOffer) {
    // SAFETY: `ctx.served` and optional `pair_ok_grans` are valid `TwoGranSetBox` handles.
    unsafe {
        two_preagg_gran_set_add(ctx.served, o);
        if !ctx.ext.is_null() {
            two_preagg_gran_set_add((*ctx.ext).pair_ok_grans, o);
        }
    }
}

/// Callback for `SiftF2PullSpec.gran_sink` that skips granules already present in `TwoGranSet`.
pub(crate) unsafe extern "C" fn two_preagg_gran_set_skip(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: `arg` is a live `TwoGranSetBox`.
    unsafe { gran_set_contains(arg, o) }
}

/// Compares payload columns masked by `pay_mask` between two 1-based rows of `dim` (`sift_two_payload_equal`).
///
/// # Safety
/// `dim` must be a valid `SiftStarDim` and `left`, `right` must be valid 1-based row indices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_payload_equal(
    dim: *const CSiftStarDim,
    left: u32,
    right: u32,
    pay_mask: u32,
) -> bool {
    if dim.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `dim` and 1-based row indices.
    let d = unsafe { &*dim };
    let mut m = pay_mask;
    while m != 0 {
        let c = m.trailing_zeros() as usize;
        m &= m - 1;
        // SAFETY: `d` is valid and `left`/`right` are valid 1-based row indices.
        let (lnull, rnull) = unsafe { (star_pay_null(d, c, left), star_pay_null(d, c, right)) };
        if lnull != rnull {
            return false;
        }
        if !lnull {
            // SAFETY: `d` is valid and `left`/`right` are non-null payloads.
            let (lbits, rbits) = unsafe { (star_pay_bits(d, c, left), star_pay_bits(d, c, right)) };
            if d.shape.pcls[c] == SSC_STR {
                // SAFETY: `d` is valid string payload column.
                let (len, rlen) = unsafe { (star_pay_len(d, c, left), star_pay_len(d, c, right)) };
                if len != rlen {
                    return false;
                }
                // SAFETY: `arena` offsets `lbits`/`rbits` cover `len` bytes.
                let same = unsafe {
                    let ls = opt_slice(d.arena.add(lbits as usize), len as usize);
                    let rs = opt_slice(d.arena.add(rbits as usize), len as usize);
                    ls == rs
                };
                if !same {
                    return false;
                }
            } else if lbits != rbits {
                return false;
            }
        }
    }
    true
}

unsafe fn lookup_common_distinct_dim(dim: &CSiftStarDim, group_pay: u32, common_pay: u32) -> bool {
    // SAFETY: `head` covers `ht_cap` and `next` covers `nrows`.
    let (h, nx) = unsafe {
        (
            opt_slice(dim.head, dim.ht_cap as usize),
            opt_slice(dim.next, dim.nrows as usize),
        )
    };
    lookup_common_distinct(dim.unique_keys, group_pay, common_pay, h, nx, |a, b, pm| {
        // SAFETY: `dim` is valid and `a, b` are 1-based row indices.
        unsafe { sift_two_payload_equal(dim, a, b, pm) }
    })
}

/// Checks whether lookup dimensions preserve distinct-id uniqueness (`two_preagg_lookup_distinct_ok`).
///
/// # Safety
/// `star` and `ext` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_lookup_distinct_ok(
    star: *const c_void,
    ext: *const CSiftTwoExtPlan,
) -> bool {
    if ext.is_null() {
        return false;
    }
    // SAFETY: `ext` checked non-null.
    let e = unsafe { &*ext };
    if e.mapping_entity_dim >= 0 {
        // SAFETY: `star` is valid `SiftAggStarRun *`.
        let dim = unsafe { sift_agg_star_dim_try(star, e.mapping_entity_dim) };
        if dim.is_null() {
            return false;
        }
        // SAFETY: `dim` checked non-null.
        let dr = unsafe { &*dim };
        let ok = if dr.shape.nkeys > 0 {
            unsafe { sift_agg_ldim_keys_unique(dim) }
        } else {
            dr.nrows == 1
        };
        if !ok {
            return false;
        }
    }
    let mut m = e.lookup_dims;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        // SAFETY: `star` is valid.
        let dim = unsafe { sift_agg_star_dim_try(star, d as c_int) };
        if dim.is_null() {
            return false;
        }
        // SAFETY: `dim` checked non-null.
        let dr = unsafe { &*dim };
        if dr.shape.nkeys == 0 && dr.nrows != 1 {
            return false;
        }
        if e.base.rewrite_dist_id != 0
            && dr.shape.nkeys > 0
            && !unsafe {
                lookup_common_distinct_dim(dr, e.lookup_group_pay[d], e.lookup_common_pay[d])
            }
        {
            return false;
        }
    }
    true
}

#[inline]
pub(crate) fn has_nn_enum(pb: &CTwoPartBind, cd: &CSiftPreaggCubeDesc) -> bool {
    pb.nn_meas >= 0
        && c_int::from(cd.bin_meas) == pb.nn_meas + 1
        && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
}

unsafe fn bind_attr_key(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    typid: u32,
    require_const: bool,
    dim_out: &mut c_int,
    zleaf_out: &mut c_int,
    score_io: Option<&mut c_int>,
) -> bool {
    // SAFETY: `o` and `cd` are valid.
    let offer = unsafe { &*o };
    let phys = offer_leaf(offer, raw_leaf);
    let is_str = agg_class(typid) == TWO_SAGG_C_TEXT;
    let kind = if is_str {
        SIFT_PDIM_DICT32
    } else {
        SIFT_PDIM_INT64
    };
    // SAFETY: direct Rust call into `f2e_f2agg_ffi`.
    let mut d = unsafe { sift_agg_preagg_find_dim_kind(cd, phys, u32::from(kind)) };
    if d < 0 && !is_str && typid == TWO_PG_DATEOID && raw_leaf >= 0 {
        // SAFETY: `offer.schema` is valid and `raw_leaf` is in bounds.
        let col_type = unsafe {
            let sc = &*offer.schema.cast::<CSiftColSchema>();
            (*sc.cols.add(raw_leaf as usize)).r#type
        };
        if col_type == TWO_COLT_DATE {
            d = unsafe { sift_agg_preagg_find_dim_kind(cd, phys, u32::from(TWO_PDIM_DATE_DAY)) };
        }
    }
    *dim_out = -1;
    *zleaf_out = -1;
    if d >= 0 {
        *dim_out = d;
        return true;
    }
    if !is_str {
        let zok = if require_const {
            unsafe { sift_agg_preagg_zone_const_part_ok(o, raw_leaf, phys) }
        } else {
            unsafe { sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys) }
        };
        if zok {
            if let Some(sc) = score_io {
                *sc += 50;
            }
            *zleaf_out = phys;
            return true;
        }
    }
    false
}

unsafe fn match_companion_cube(
    ctx: &CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
    cand: &CSiftPreaggCubeDesc,
    filter_phys: c_int,
    filter_kind: u8,
    pb: &mut CTwoPartBind,
) -> bool {
    let cn = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    let rn = usize::from(cand.ndims).min(SIFT_PREAGG_MAX_DIMS);
    let Some(fdim) = match_companion_dims(
        cd.flags,
        &cd.dim_leaf[..cn],
        &cd.dim_kind[..cn],
        cand.flags,
        &cand.dim_leaf[..rn],
        &cand.dim_kind[..rn],
        SIFT_PCUBE_KIND,
        filter_phys,
        filter_kind,
        &mut pb.comp_dim_map[..cn],
    ) else {
        pb.comp_filter_dim = -1;
        return false;
    };
    pb.comp_filter_dim = fdim;
    if pb.nn_meas >= 0 {
        // SAFETY: `ctx.ext` and `ctx.inner_spec->ext` are valid.
        let nn_phys = unsafe {
            let nn_ecol = (*ctx.ext).elem_notnull_cols.trailing_zeros() as usize;
            let raw = (*(*ctx.inner_spec).ext).elem.col_leaf[nn_ecol];
            offer_leaf(o, raw)
        };
        pb.comp_nn_meas = unsafe { sift_agg_preagg_find_meas(cand, nn_phys) };
        if pb.comp_nn_meas < 0 {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn two_preagg_bind_ext_part(
    ctx: &CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
    score_io: &mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    pb.entity_key.dim = -1;
    pb.entity_key.zleaf = -1;
    pb.nn_meas = -1;
    pb.mapped_zleaf = -1;
    pb.comp_cube = -1;
    pb.comp_filter_dim = -1;
    pb.comp_nn_meas = -1;
    pb.enum_used = false;
    pb.attr_dim = [-1; TWO_MAX_KEYS];
    pb.attr_zleaf = [-1; TWO_MAX_KEYS];
    pb.spine_attr_dim = [-1; TWO_STAR_MAX_KEYS];
    pb.spine_attr_zleaf = [-1; TWO_STAR_MAX_KEYS];
    pb.filter_code = [-1; TWO_MAX_AGGS];
    pb.enum_hash = [0; TWO_MAX_AGGS];
    if ctx.ext.is_null() {
        return true;
    }
    // SAFETY: `ctx.ext`, `o`, `cd`, `ctx.outer_spec`, `ctx.inner_spec`, `ctx.u` are valid.
    unsafe {
        let ext = &*ctx.ext;
        let offer = &*o;
        let cdr = &*cd;
        if ext.mapped_raw_leaf >= 0 && pb.derived.is_null() {
            let raw = ext.mapped_raw_leaf;
            let phys = offer_leaf(offer, raw);
            let sc = &*offer
                .schema
                .cast::<crate::f2c_preagg_derived_ffi::preagg_decl::SiftColSchema>();
            let col = sc.cols.add(raw as usize);
            let mut kname: *const c_char = ptr::null();
            let mut klen: c_int = 0;
            if phys < 0
                || (*col).parent >= 0
                || (*col).lane != 0
                || (*col).kind != TWO_COLK_SCALAR
                || sift_f2pg_two_col_def_is_wide(col)
                || !sift_f2_def_top_key(col, &mut kname, &mut klen)
            {
                return false;
            }
            pb.mapped_zleaf = phys;
        }
        if ext.elem_notnull_cols != 0 {
            let nn_ecol = ext.elem_notnull_cols.trailing_zeros() as usize;
            let nn_phys = offer_leaf(offer, (*(*ctx.inner_spec).ext).elem.col_leaf[nn_ecol]);
            pb.nn_meas = sift_agg_preagg_find_meas(cd, nn_phys);
            if pb.nn_meas < 0 {
                return false;
            }
        }
        let nkeys = (*ctx.outer_spec).nkeys as usize;
        for i in 0..nkeys {
            if ext.keys[i].kind == TWO_KEY_ATTR
                && !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.attr_raw_leaf[i],
                    (*(*ctx.outer_spec).key.add(i)).typid,
                    true,
                    &mut pb.attr_dim[i],
                    &mut pb.attr_zleaf[i],
                    Some(score_io),
                )
            {
                return false;
            }
        }
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            if ext.spine_keys[s].kind == TWO_KEY_ATTR {
                let typid = sift_f2pg_two_list_expr_type(ext.spine_cell_keys, s as c_int);
                if !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.spine_attr_raw_leaf[s],
                    typid,
                    true,
                    &mut pb.spine_attr_dim[s],
                    &mut pb.spine_attr_zleaf[s],
                    Some(score_io),
                ) {
                    return false;
                }
            }
        }
        let mut m = ext.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            pb.lookup[d].dim = -1;
            pb.lookup[d].zleaf = -1;
            if ctx.sp.lookup_leaf[d] >= 0
                && !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.lookup_leaf[d],
                    (*(*ctx.u).x).dim[d].ftype[0],
                    true,
                    &mut pb.lookup[d].dim,
                    &mut pb.lookup[d].zleaf,
                    Some(score_io),
                )
            {
                return false;
            }
        }
        if ext.mapping_entity_dim >= 0
            && ctx.sp.entity_raw_leaf >= 0
            && !bind_attr_key(
                o,
                cd,
                ctx.sp.entity_raw_leaf,
                (*(*ctx.u).x).dim[ext.mapping_entity_dim as usize].ftype[0],
                ctx.sp.entity_star.is_null(),
                &mut pb.entity_key.dim,
                &mut pb.entity_key.zleaf,
                Some(score_io),
            )
        {
            return false;
        }
        if ext.filter_ecol >= 0 {
            let fe = ext.filter_ecol as usize;
            let f_phys = offer_leaf(offer, (*(*ctx.inner_spec).ext).elem.col_leaf[fe]);
            let is_str = ctx.ev[fe].r#type == TWO_SVEC_STRVIEW;
            let f_kind = if is_str {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            let has_enum = is_str
                && (cdr.flags & SIFT_PCUBE_ELEM_ENUM) != 0
                && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
                && i32::from(cdr.enum_leaf) == f_phys;
            let pp = &*pb.pp;
            if !has_enum
                || (pb.nn_meas >= 0
                    && (c_int::from(cdr.bin_meas) != pb.nn_meas + 1
                        || (cdr.flags & SIFT_PCUBE_ELEM_ENUM_NN) == 0))
            {
                for k in 0..(pp.hdr.ncubes as usize) {
                    let cand = &pp.cube[k] as *const _ as *const CSiftPreaggCubeDesc;
                    if match_companion_cube(ctx, offer, cdr, &*cand, f_phys, f_kind, pb) {
                        pb.comp_cube = k as c_int;
                        break;
                    }
                }
            }
            let naggs = (*ctx.outer_spec).naggs as usize;
            if has_enum && pb.comp_cube < 0 {
                let pd = sift_f2pg_two_part_dict_load(
                    offer.rel,
                    offer.part,
                    f_phys,
                    TWO_DICT_KIND_STR,
                    err,
                );
                if pd.is_null() || err_failed(err) {
                    return false;
                }
                let pdr = &*pd;
                let offs = opt_slice(pdr.off, (pdr.n as usize) + 1);
                let total = offs.last().copied().unwrap_or(0) as usize;
                let bytes = opt_slice(pdr.bytes, total);
                for j in 0..naggs {
                    if ext.agg_fclause[j] > 0 {
                        if !ctx.sp.filter_is_str[j] {
                            return false;
                        }
                        let val = opt_slice(
                            ctx.sp.filter_str[j].cast::<u8>(),
                            ctx.sp.filter_len[j] as usize,
                        );
                        let Some(th) = enum_hash_collision_free(
                            offs,
                            unsafe {
                                core::slice::from_raw_parts(
                                    bytes.as_ptr().cast::<u8>(),
                                    bytes.len(),
                                )
                            },
                            val,
                        ) else {
                            return false;
                        };
                        pb.enum_hash[j] = th;
                    }
                }
                pb.enum_used = true;
                return true;
            }
            if pb.comp_cube < 0 {
                return false;
            }
            let pd = if is_str {
                let p = sift_f2pg_two_part_dict_load(
                    offer.rel,
                    offer.part,
                    f_phys,
                    TWO_DICT_KIND_STR,
                    err,
                );
                if p.is_null() || err_failed(err) {
                    return false;
                }
                p
            } else {
                ptr::null()
            };
            pb.comp_is_str = is_str;
            for j in 0..naggs {
                if ext.agg_fclause[j] > 0 {
                    if ctx.sp.filter_is_str[j] != is_str {
                        return false;
                    }
                    pb.filter_code[j] = if is_str {
                        let pdr = &*pd;
                        let offs = opt_slice(pdr.off, (pdr.n as usize) + 1);
                        let total = offs.last().copied().unwrap_or(0) as usize;
                        let bytes = opt_slice(pdr.bytes, total);
                        let needle = opt_slice(
                            ctx.sp.filter_str[j].cast::<u8>(),
                            ctx.sp.filter_len[j] as usize,
                        );
                        i64::from(find_dict_str_code(
                            offs,
                            unsafe {
                                core::slice::from_raw_parts(
                                    bytes.as_ptr().cast::<u8>(),
                                    bytes.len(),
                                )
                            },
                            needle,
                        ))
                    } else {
                        ctx.sp.filter_int[j]
                    };
                }
            }
        }
        true
    }
}

pub(crate) use super::comp_exec::*;
