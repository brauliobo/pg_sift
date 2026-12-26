//! Direct Rust cutover for `src/col/f2/agg/map_preagg_bind.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::{contract_emit, fold_cover}`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_bind_filter_clause, sift_pg_map_where_bin_mask,
};
pub(crate) mod payload;
pub(crate) mod stored;
pub(crate) use payload::*;
pub(crate) use stored::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::sync::Mutex;

use sift_abi::agg::{SAGG_C_TEXT, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::{
    SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_SRC_ELEM, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PMEAS_F4, agg_class_for_oid, bin_pred_mask, compute_bin_direct_masks,
    validate_bin_aggs,
};
use sift_f2_agg::map_preagg::fold_cover::{MapSpecRingCache, MapSpecRingEntry};
use sift_f2_preagg::{DimKind, trunc_stride};

use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{CMapBind, CMapPreagg, SIFT_AGG_XELEM_COLS};
use crate::f2e_f2agg_ffi::map_contract_ffi::{
    map_enum_bind_dispatch_rs, sift_pg_map_dist_notnull_elem,
};
use crate::f2e_f2agg_ffi::map_dim_ffi::sift_agg_map_dim_bind_cube;
use crate::f2e_f2agg_ffi::preagg_dist::{
    sift_agg_preagg_bind_dist_attr, sift_agg_preagg_row_dim_leaf,
};
use crate::f2e_f2agg_ffi::preagg_elem::dicts::{
    sift_agg_preagg_bind_nullflag_preds, sift_agg_preagg_find_dim, sift_agg_preagg_find_meas,
    sift_agg_preagg_fn_map,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::flip5_agg_exec::filter_eval::CSiftClause;
use crate::guard::opt_slice_mut;
use crate::r3_f2as_ffi::err_failed;

use crate::f2::agg::consts::DIST_SRC_DIM;
use crate::f2::agg::consts::DIST_SRC_NONE;
use crate::f2::agg::consts::MAP_BIN_COUNT;
use crate::f2::agg::consts::MAP_DIST_ONLY;
use crate::f2::agg::consts::MAP_ROWS_COUNT;
use crate::f2::agg::consts::MAP_ROWS_ONLY;
use crate::f2::agg::consts::SIFT_PDIM_DATE_MONTH;
use crate::f2::agg::consts::SIFT_PDIM_MONTH;

const BIND_LAYOUT_BYTES: usize = 7304;
const MAP_SPEC_CACHE_SIZE: usize = 16;

static SPEC_RING: Mutex<Option<MapSpecRingCache<[u8; BIND_LAYOUT_BYTES]>>> = Mutex::new(None);

#[inline]
pub(crate) unsafe fn sift_agg_elem_eval_cols(eev: *const c_void) -> u64 {
    unsafe { crate::unnest_pg::test_eval::sift_agg_elem_eval_cols(eev) }
}

#[inline]
unsafe fn col_dim_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *const CMapBind,
    c: c_int,
) -> c_int {
    // SAFETY: `m`, `o`, `cd`, `pb` valid.
    unsafe {
        let leaf = crate::r3_f2as_ffi::agg_two_fill_ffi::derived::sift_derived_list_elem_leaf(
            (*m).u.cast(),
            (*m).list_ext.cast(),
            o.cast(),
            (*pb).derived.cast(),
            c,
        );
        sift_agg_preagg_find_dim(cd, leaf)
    }
}

#[inline]
unsafe fn dist_notnull_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    fclause: c_int,
    dist_mode: u8,
    nn_out: *mut c_int,
) -> bool {
    // SAFETY: `m`, `o`, `cd`, `nn_out` valid.
    unsafe {
        let nn_slot = sift_pg_map_dist_notnull_elem((*m).spec, fclause);
        if nn_slot < 0 {
            return true;
        }
        let nn_leaf = (*o).offer_leaf((*(*(*m).spec).ext).elem.col_leaf[nn_slot as usize]);
        let cdr = &*cd;
        if cdr.bin_meas > 0 && c_int::from(cdr.meas_leaf[(cdr.bin_meas - 1) as usize]) == nn_leaf {
            return true;
        }
        let mi = sift_agg_preagg_find_meas(cd, nn_leaf);
        if dist_mode != DIST_SRC_DIM || mi < 0 {
            return false;
        }
        *nn_out = mi;
        true
    }
}

/// Evaluates `bin_pred_mask` for a `SiftPred` (callback for `sift_agg_elem_eval_where_mask`).
///
/// # Safety
/// `pred`, `ctx` (`CSiftPreaggCubeDesc`), and `mask_out` must be valid.
pub(crate) unsafe extern "C" fn bin_pred_mask_cb(
    pred: *const u8,
    ctx: *const c_void,
    mask_out: *mut u8,
) -> bool {
    if pred.is_null() || ctx.is_null() || mask_out.is_null() {
        return false;
    }
    // SAFETY: `pred` is a 128-byte `SiftPred` and `ctx` is `CSiftPreaggCubeDesc`.
    unsafe {
        let cd = &*ctx.cast::<CSiftPreaggCubeDesc>();
        let op = *pred.cast::<u32>();
        let kind = *pred.add(4).cast::<u32>();
        let pi = *pred.add(16).cast::<i64>();
        let pf = *pred.add(24).cast::<f64>();
        let is_f = cd.bin_meas > 0 && cd.meas_kind[(cd.bin_meas - 1) as usize] >= SIFT_PMEAS_F4;
        if let Some(m) = bin_pred_mask(op, kind, pi, pf, is_f, cd.bin_cut) {
            *mask_out = m;
            true
        } else {
            false
        }
    }
}

/// Rust implementation of `bind_aggs` (`map_preagg_bind.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn bind_aggs_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
    dict: *const CSiftF2GranOffer,
) -> bool {
    if m.is_null() || o.is_null() || cd.is_null() || pb.is_null() || dict.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        let u = &*mr.u;
        let pbr = &mut *pb;
        let spec = &*mr.spec;
        let e = &(*spec.ext).elem;
        pbr.has_dist = false;
        for j in 0..(spec.naggs.max(0) as usize) {
            let a = &*spec.agg.add(j);
            let c = if a.kind == SAGG_COUNT && a.arg.src == 2 && a.arg.derive == 0 {
                a.arg.slot
            } else {
                -1
            };
            let d = if c >= 0 {
                col_dim_rs(m, o, cd, pb, c)
            } else {
                -1
            };
            *pbr.dist_mode.add(j) = DIST_SRC_NONE;
            *pbr.dist.add(j) = -1;
            *pbr.dist_str.add(j) = false;
            *pbr.dist_nn_meas.add(j) = -1;
            if a.kind == SAGG_COUNT_STAR {
                *pbr.meas.add(j) = MAP_ROWS_ONLY;
            } else if a.kind == SAGG_GROUPING {
                *pbr.meas.add(j) = MAP_DIST_ONLY;
            } else if a.kind == SAGG_COUNT_ROWS {
                *pbr.meas.add(j) = MAP_ROWS_COUNT;
            } else if a.kind == SAGG_COUNT_DISTINCT {
                let is_str = agg_class_for_oid(a.arg.typid) == SAGG_C_TEXT;
                let raw_leaf: c_int;
                let leaf: c_int;
                let zone_ok: bool;
                if a.arg.src == SAGG_SRC_ELEM {
                    raw_leaf = e.col_leaf[a.arg.slot as usize];
                    leaf = (*o).offer_leaf(raw_leaf);
                    zone_ok = false;
                } else {
                    let slot = *(*u.pipe).arg_slot.add(j);
                    if slot < 0 || slot >= u.ncols {
                        return false;
                    }
                    let uc = &*u.cols.add(slot as usize);
                    raw_leaf = uc.leaf;
                    leaf = (*o).offer_leaf(raw_leaf);
                    zone_ok = !uc.month && !uc.json && !uc.member && uc.mask == 0 && !uc.jtype;
                }
                if !sift_agg_preagg_bind_dist_attr(
                    dict,
                    cd,
                    raw_leaf,
                    leaf,
                    is_str,
                    zone_ok,
                    true,
                    pbr.ddict.as_mut_ptr().cast(),
                    pbr.dist_mode.add(j),
                    pbr.dist.add(j),
                ) {
                    return false;
                }
                *pbr.meas.add(j) = MAP_DIST_ONLY;
                *pbr.dist_str.add(j) = is_str;
                if a.fclause > 0
                    && !dist_notnull_rs(
                        m,
                        o,
                        cd,
                        a.fclause,
                        *pbr.dist_mode.add(j),
                        pbr.dist_nn_meas.add(j),
                    )
                {
                    return false;
                }
                pbr.has_dist = true;
            } else if d >= 0 {
                *pbr.meas.add(j) = -2 - d;
            } else {
                let mi =
                    sift_agg_preagg_find_meas(cd, (*o).offer_leaf(e.col_leaf[a.arg.slot as usize]));
                if mi < 0
                    || (a.kind != SAGG_COUNT
                        && ((*cd).meas_kind[mi as usize] >= SIFT_PMEAS_F4)
                            != (agg_class_for_oid(a.arg.typid) == SAGG_C_F64))
                {
                    return false;
                }
                *pbr.meas.add(j) = mi;
            }
        }
        true
    }
}

/// Rust implementation of `bind_dims` (`map_preagg_bind.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn bind_dims_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
    nf_covered: *mut c_int,
    dim_score: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    if m.is_null() || o.is_null() || cd.is_null() || pb.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        let cdr = &*cd;
        let pbr = &mut *pb;
        let spec = &*mr.spec;
        let kind = if sift_agg_preagg_fn_map((*spec.ext).elem.r#fn) {
            SIFT_PCUBE_ELEMENTS
        } else {
            SIFT_PCUBE_KIND
        };
        let is_map = kind == SIFT_PCUBE_ELEMENTS;
        let mut bound_mask = 0u32;
        let mut nf_dim: c_int = -1;
        if !nf_covered.is_null() {
            *nf_covered = 0;
        }
        if !dim_score.is_null() {
            *dim_score = 0;
        }
        pbr.key_dim = -1;
        pbr.enum_direct = false;
        pbr.enum_where = false;
        pbr.enum_nn = false;
        pbr.enum_group_col = -1;
        pbr.enum_dict = ptr::null();
        pbr.enum_where_hash = 0;
        pbr.is_per_fact = !is_map && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0;
        pbr.cdim = [-1; SIFT_AGG_XELEM_COLS];
        if (cdr.flags & SIFT_PCUBE_KIND) != kind || (is_map && cdr.ndims < 1) {
            return false;
        }
        let nel = (*mr.u).nel.max(0) as usize;
        for c in 0..nel {
            if ((mr.dims >> c) & 1) == 0 {
                continue;
            }
            let ev_t = mr.ev[c].r#type;
            let want = if ev_t == SVEC_STRVIEW {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            let d = col_dim_rs(m, o, cd, pb, c as c_int);
            pbr.cdim[c] = d;
            if d < 0 && ((mr.fonly >> c) & 1) != 0 {
                continue;
            }
            if d < 0 && spec.nfilters > 0 && map_enum_bind_dispatch_rs(0, m, o, cd, pb, -1, err) {
                continue;
            }
            if err_failed(err) {
                return false;
            }
            if d < 0
                && !mr.eev.is_null()
                && spec.nfilters == 0
                && map_enum_bind_dispatch_rs(1, m, o, cd, pb, c as c_int, err)
            {
                continue;
            }
            if err_failed(err) {
                return false;
            }
            if d < 0
                && mr.eev.is_null()
                && spec.nfilters == 0
                && map_enum_bind_dispatch_rs(2, m, o, cd, pb, c as c_int, err)
            {
                continue;
            }
            if err_failed(err) {
                return false;
            }
            if d < 0
                && !mr.eev.is_null()
                && cdr.bin_meas != 0
                && c_int::from(cdr.meas_leaf[(cdr.bin_meas - 1) as usize])
                    == (*o).offer_leaf((*spec.ext).elem.col_leaf[c])
                && ((sift_agg_elem_eval_cols(mr.eev) >> c) & 1) != 0
            {
                continue;
            }
            if d < 0
                || cdr.dim_kind[d as usize] != want
                || (ev_t != SVEC_STRVIEW && ev_t != SVEC_I64)
            {
                return false;
            }
            bound_mask |= 1u32 << (d as u32);
        }
        if mr.dim_ctx.resid_uses_elem0 && pbr.cdim[0] < 0 {
            return false;
        }
        if is_map {
            pbr.key_dim = col_dim_rs(m, o, cd, pb, 0);
            if (mr.has_count_rows || mr.dim_ctx.kdim >= 0)
                && (pbr.key_dim < 0 || cdr.dim_kind[pbr.key_dim as usize] != SIFT_PDIM_DICT32)
            {
                return false;
            }
            if pbr.key_dim >= 0 {
                bound_mask |= 1u32 << (pbr.key_dim as u32);
            }
        } else if mr.dim_ctx.kdim >= 0 {
            return false;
        }
        if !sift_agg_map_dim_bind_cube(
            m,
            o,
            cd,
            ptr::addr_of_mut!(pbr.db).cast(),
            &mut bound_mask,
            dim_score,
        ) {
            return false;
        }
        for d in 0..(cdr.ndims as usize) {
            if ((bound_mask >> d) & 1) != 0 {
                continue;
            }
            let dk = cdr.dim_kind[d];
            if dk == SIFT_PDIM_NULLFLAG && nf_dim < 0 && (is_map || pbr.is_per_fact) {
                nf_dim = d as c_int;
            } else {
                let is_mon = dk == SIFT_PDIM_MONTH || dk == SIFT_PDIM_DATE_MONTH;
                let is_dict = dk == SIFT_PDIM_DICT32 || dk == SIFT_PDIM_IMAGE32;
                let is_tr = DimKind::from_u8(dk).is_some_and(|k| trunc_stride(k) != 0);
                let row_leaf = sift_agg_preagg_row_dim_leaf(o, cdr.dim_leaf[d]);
                if (dk == SIFT_PDIM_INT64 || is_mon || is_tr || is_dict)
                    && (((is_map || pbr.is_per_fact) && row_leaf)
                        || (!is_map && !mr.has_count_rows && !row_leaf))
                {
                    continue;
                }
                return false;
            }
        }
        sift_agg_preagg_bind_nullflag_preds(
            o,
            cd,
            (*mr.u).ps.pred.cast(),
            (*mr.u).ps.npred,
            nf_dim,
            ptr::addr_of_mut!(pbr.pbind).cast(),
            nf_covered,
        );
        pbr.pbind.nf_dim < 0 || pbr.pbind.nf_want != 2
    }
}

/// Rust implementation of `bind_bins` (`map_preagg_bind.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn bind_bins_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
    err: *mut SiftErrBuf,
) -> bool {
    if m.is_null() || o.is_null() || cd.is_null() || pb.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        let cdr = &*cd;
        let pbr = &mut *pb;
        let spec = &*mr.spec;
        pbr.bcol = -1;
        pbr.bin_direct = false;
        pbr.where_bin_mask = 0x3F;
        pbr.bin_mask = ptr::null_mut();
        if pbr.enum_direct {
            return true;
        }
        let nel = (*mr.u).nel.max(0) as usize;
        for c in 0..nel {
            if ((mr.dims >> c) & 1) == 0 || pbr.cdim[c] >= 0 {
                continue;
            }
            let want = if cdr.bin_meas != 0
                && cdr.meas_kind[(cdr.bin_meas - 1) as usize] >= SIFT_PMEAS_F4
            {
                SVEC_F64
            } else {
                SVEC_I64
            };
            if pbr.bcol >= 0
                || cdr.bin_meas == 0
                || c_int::from(cdr.meas_leaf[(cdr.bin_meas - 1) as usize])
                    != (*o).offer_leaf((*spec.ext).elem.col_leaf[c])
                || mr.ev[c].r#type != want
            {
                return false;
            }
            pbr.bcol = c as c_int;
        }
        if pbr.bcol < 0 {
            return true;
        }
        let mut where_mask = 0x3Fu8;
        let mut has_where = false;
        let naggs = spec.naggs.max(0) as usize;
        if !mr.eev.is_null() && ((sift_agg_elem_eval_cols(mr.eev) >> (pbr.bcol as u32)) & 1) != 0 {
            if !sift_pg_map_where_bin_mask(
                mr.eev,
                pbr.bcol,
                bin_pred_mask_cb,
                cd,
                &mut where_mask,
                err,
            ) || err_failed(err)
            {
                return false;
            }
            for j in 0..naggs {
                let k = (*spec.agg.add(j)).kind;
                let mj = *pbr.meas.add(j);
                if k != SAGG_COUNT_STAR
                    && k != SAGG_COUNT_ROWS
                    && k != SAGG_GROUPING
                    && !(k == SAGG_COUNT && mj < MAP_ROWS_ONLY)
                    && mj != MAP_BIN_COUNT
                {
                    return false;
                }
            }
            has_where = true;
        }
        let mut read = 0u64;
        let mut clause_mask = [0u8; 64];
        let mut pure_bin = spec.nfilters > 0 && spec.nfilters <= 64;
        let mut cl: CSiftClause = core::mem::zeroed();
        for (f, slot) in clause_mask
            .iter_mut()
            .enumerate()
            .take(spec.nfilters.max(0) as usize)
        {
            sift_pg_map_bind_filter_clause(mr.spec.cast(), f as c_int, &mut cl, err);
            if err_failed(err) {
                return false;
            }
            let mut cmask = 0x3Fu8;
            let mut p = 0usize;
            let np = cl.npred.max(0) as usize;
            while p < np {
                let grp = cl.pred[p].group;
                let mut gmask = 0u8;
                loop {
                    let col = &spec.fcol[cl.pred[p].vec as usize];
                    if col.src != SAGG_SRC_ELEM || col.derive > 0 || col.slot != pbr.bcol {
                        pure_bin = false;
                        p += 1;
                    } else {
                        let mut pmask = 0u8;
                        let pred_ptr = ptr::addr_of!(cl.pred[p]).cast::<u8>();
                        if !bin_pred_mask_cb(pred_ptr, cd.cast::<c_void>(), &mut pmask) {
                            return false;
                        }
                        gmask |= pmask;
                        read |= 1u64 << f;
                        p += 1;
                    }
                    if grp == 0 || p >= np || cl.pred[p].group != grp {
                        break;
                    }
                }
                cmask &= gmask;
            }
            if f < 64 {
                *slot = cmask;
            }
        }
        let kinds: Vec<u32> = (0..naggs).map(|j| (*spec.agg.add(j)).kind).collect();
        let fcls: Vec<i32> = (0..naggs).map(|j| (*spec.agg.add(j)).fclause).collect();
        if !validate_bin_aggs(
            &kinds,
            &fcls,
            c_int::from(cdr.bin_meas) - 1,
            MAP_BIN_COUNT,
            read,
            opt_slice_mut(pbr.meas, naggs),
        ) {
            return false;
        }
        if has_where && spec.nfilters > 0 && !pure_bin {
            return false;
        }
        if pure_bin || has_where {
            pbr.bin_direct = true;
            pbr.where_bin_mask = where_mask;
            let bm =
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), naggs.max(1), 1, false).cast::<u8>();
            pbr.bin_mask = bm;
            compute_bin_direct_masks(
                &fcls,
                &clause_mask,
                where_mask,
                opt_slice_mut(pbr.meas, naggs),
                MAP_BIN_COUNT,
                pbr.nn_meas >= 0,
                opt_slice_mut(bm, naggs),
            );
            return true;
        }
        let mid = cdr.bin_cut[0] + (cdr.bin_cut[1] - cdr.bin_cut[0]) * 0.5;
        cdr.meas_kind[(cdr.bin_meas - 1) as usize] < SIFT_PMEAS_F4
            || (cdr.bin_cut[0] < mid && mid < cdr.bin_cut[1])
    }
}

/// Looks up a cached map-preagg index spec in the 16-slot ring buffer.
/// Returns `0` on miss, `1` on hit-ok, `-1` on hit-not-ok.
///
/// # Safety
/// Out pointers are writable when returning `1`.
pub(crate) unsafe fn spec_ring_get_rs(
    oid: u32,
    base_oid: u32,
    inval: u64,
    cid: u32,
    group_leaf_out: *mut c_int,
    gran_out: *mut u32,
    layout_out: *mut u8,
) -> c_int {
    if let Ok(guard) = SPEC_RING.lock()
        && let Some(cache) = guard.as_ref()
        && let Some(e) = cache.lookup(oid, base_oid, inval, cid)
    {
        if !e.ok {
            return -1;
        }
        // SAFETY: caller provides valid writable out pointers.
        unsafe {
            if !group_leaf_out.is_null() {
                *group_leaf_out = e.group_leaf;
            }
            if !gran_out.is_null() {
                *gran_out = e.gran;
            }
            if !layout_out.is_null() {
                ptr::copy_nonoverlapping(e.layout.as_ptr(), layout_out, BIND_LAYOUT_BYTES);
            }
        }
        return 1;
    }
    0
}

/// Inserts a non-predicated map-preagg index spec into the 16-slot ring buffer.
///
/// # Safety
/// `layout` must be valid for `BIND_LAYOUT_BYTES` bytes.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn spec_ring_put_rs(
    oid: u32,
    base_oid: u32,
    inval: u64,
    cid: u32,
    ok: bool,
    group_leaf: c_int,
    gran: u32,
    layout: *const u8,
) {
    let mut buf = [0u8; BIND_LAYOUT_BYTES];
    if !layout.is_null() {
        // SAFETY: `layout` covers `SiftPreaggBindLayout` (`7304` bytes).
        unsafe {
            ptr::copy_nonoverlapping(
                layout,
                buf.as_mut_ptr(),
                size_of::<[u8; BIND_LAYOUT_BYTES]>(),
            )
        };
    }
    if let Ok(mut guard) = SPEC_RING.lock() {
        let cache = guard.get_or_insert_with(|| MapSpecRingCache::new(MAP_SPEC_CACHE_SIZE));
        cache.insert(MapSpecRingEntry {
            oid,
            base_oid,
            inval,
            cid,
            ok,
            group_leaf,
            gran,
            layout: buf,
        });
    }
}

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{sift_pg_map_list_append, sift_pg_map_stored_open};
