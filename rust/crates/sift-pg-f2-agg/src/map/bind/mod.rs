pub(crate) use crate::leaf::ops::{sift_pg_map_bind_filter_clause, sift_pg_map_where_bin_mask};
use crate::two::core::abi::CTwoUnRun;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) mod payload;
pub(crate) mod stored;
use crate::consts::{
    MAP_BIN_COUNT, MAP_DIST_ONLY, MAP_ROWS_COUNT, MAP_ROWS_ONLY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_MONTH,
};
use crate::map::abi::{CMapBind, CMapPreagg, SIFT_AGG_XELEM_COLS};
use crate::map::contract::{bind_enum_filters, bind_enum_group, bind_enum_where, sift_pg_map_dist_notnull_elem};
use crate::map::dim::sift_agg_map_dim_bind_cube;
use crate::preagg::dist::{bind_dist_source, sift_agg_preagg_row_dim_leaf};
use crate::preagg::elem::dicts::{
    sift_agg_preagg_bind_nullflag_preds, sift_agg_preagg_find_dim, sift_agg_preagg_find_meas, sift_agg_preagg_fn_map,
};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use payload::*;
use sift_abi::agg::{SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_f2_agg::bound_agg::{BoundAgg, DistSource, dist_vtype};
use sift_f2_agg::map_preagg::contract_emit::{
    SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SRC_ELEM,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PMEAS_F4,
    agg_class_for_oid, bin_pred_mask, compute_bin_direct_masks, validate_bin_aggs,
};
use sift_f2_agg::map_preagg::fold_cover::{MapSpecRingCache, MapSpecRingEntry};
use sift_f2_preagg::{DimKind, trunc_stride};
use sift_host::SiftError;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use std::sync::Mutex;
pub(crate) use stored::*;
const BIND_LAYOUT_BYTES: usize = 7304;
const MAP_SPEC_CACHE_SIZE: usize = 16;
static SPEC_RING: Mutex<Option<MapSpecRingCache<[u8; BIND_LAYOUT_BYTES]>>> = Mutex::new(None);
pub(crate) use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_elem_eval_cols;
#[inline]
fn col_dim_rs(m: &CMapPreagg<'_>, o: &GranuleOffer<'_>, cd: &CSiftPreaggCubeDesc, pb: &CMapBind, c: c_int) -> c_int {
    unsafe {
        let leaf = crate::two::fill::derived::sift_derived_list_elem_leaf(
            m.run.raw().cast::<CTwoUnRun>().as_ref(),
            m.list_ext.cast::<crate::two::core::abi::CSiftTwoExtPlan>().as_ref(),
            o,
            pb.derived.cast::<sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart>().as_ref(),
            c,
        );
        sift_agg_preagg_find_dim(cd, leaf)
    }
}
/// The measure that tells the cells with only NULL inputs of a filtered distinct count, or -1 when none has to. `None` when
/// the cube cannot tell them.
fn dist_nn_meas(
    m: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    fclause: c_int,
    dist: DistSource,
) -> Option<c_int> {
    let nn_slot = sift_pg_map_dist_notnull_elem(m.run.spec(), fclause);
    if nn_slot < 0 {
        return Some(-1);
    }
    let nn_leaf = o.leaf(m.run.ext().elem.col_leaf[nn_slot as usize]);
    if cd.bin_meas > 0 && c_int::from(cd.meas_leaf[(cd.bin_meas - 1) as usize]) == nn_leaf {
        return Some(-1);
    }
    let mi = sift_agg_preagg_find_meas(cd, nn_leaf);
    (matches!(dist, DistSource::Dim(_)) && mi >= 0).then_some(mi)
}
pub(crate) unsafe extern "C" fn bin_pred_mask_cb(pred: *const u8, ctx: *const c_void, mask_out: *mut u8) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        if pred.is_null() || ctx.is_null() || mask_out.is_null() {
            return false;
        }
        unsafe {
            let cd = &*ctx.cast::<CSiftPreaggCubeDesc>();
            let op = core::ptr::read_unaligned(pred.cast::<u32>());
            let kind = core::ptr::read_unaligned(pred.add(4).cast::<u32>());
            let pi = core::ptr::read_unaligned(pred.add(16).cast::<i64>());
            let pf = core::ptr::read_unaligned(pred.add(24).cast::<f64>());
            let is_f = cd.bin_meas > 0 && cd.meas_kind[(cd.bin_meas - 1) as usize] >= SIFT_PMEAS_F4;
            if let Some(m) = bin_pred_mask(op, kind, pi, pf, is_f, cd.bin_cut) {
                *mask_out = m;
                true
            } else {
                false
            }
        }
    })
}
pub(crate) fn bind_aggs_rs(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
    aggs: &mut [BoundAgg],
    dict: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let u = mr.run;
        let e = &u.ext().elem;
        pb.has_dist = false;
        for (j, (agg, a)) in aggs.iter_mut().zip(u.aggs()).enumerate() {
            let c = if a.kind == SAGG_COUNT { stored::lookup_elem_slot(mr.list_ext.as_ref(), &a.arg) } else { -1 };
            let d = if c >= 0 { col_dim_rs(mr, o, cd, pb, c) } else { -1 };
            (agg.dist, agg.nn_meas) = (DistSource::None, -1);
            agg.meas = if a.kind == SAGG_COUNT_STAR {
                MAP_ROWS_ONLY
            } else if a.kind == SAGG_GROUPING {
                MAP_DIST_ONLY
            } else if a.kind == SAGG_COUNT_ROWS {
                MAP_ROWS_COUNT
            } else if a.kind == SAGG_COUNT_DISTINCT {
                agg.vtype = dist_vtype(agg_class_for_oid(a.arg.typid));
                let (raw_leaf, zone_ok) = if a.arg.src == SAGG_SRC_ELEM {
                    (e.col_leaf[a.arg.slot as usize], false)
                } else {
                    let Some(uc) = u.arg_col(j) else {
                        return Ok(false);
                    };
                    (uc.leaf, !uc.month && !uc.json && !uc.member && uc.mask == 0 && !uc.jtype)
                };
                let leaf = o.leaf(raw_leaf);
                let Some(dist) =
                    bind_dist_source(dict, cd, raw_leaf, leaf, agg.is_text(), zone_ok, Some(&mut pb.ddict))?
                else {
                    return Ok(false);
                };
                agg.dist = dist;
                if a.fclause > 0 {
                    let Some(nn_meas) = dist_nn_meas(mr, o, cd, a.fclause, dist) else {
                        return Ok(false);
                    };
                    agg.nn_meas = nn_meas;
                }
                pb.has_dist = true;
                MAP_DIST_ONLY
            } else if d >= 0 {
                -2 - d
            } else {
                let mi = sift_agg_preagg_find_meas(&*cd, o.leaf(e.col_leaf[a.arg.slot as usize]));
                if mi < 0
                    || (a.kind != SAGG_COUNT
                        && (cd.meas_kind[mi as usize] >= SIFT_PMEAS_F4)
                            != (agg_class_for_oid(a.arg.typid) == SAGG_C_F64))
                {
                    return Ok(false);
                }
                mi
            };
        }
        Ok(true)
    }
}
pub(crate) fn bind_dims_rs(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cdr: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
    aggs: &mut [BoundAgg],
) -> Result<Option<(c_int, c_int)>, sift_host::SiftError> {
    unsafe {
        let spec = mr.run.spec();
        let kind = if sift_agg_preagg_fn_map((*spec.ext).elem.r#fn) { SIFT_PCUBE_ELEMENTS } else { SIFT_PCUBE_KIND };
        let is_map = kind == SIFT_PCUBE_ELEMENTS;
        let mut bound_mask = 0u32;
        let mut nf_dim: c_int = -1;
        let (mut nf_covered, mut dim_score) = (0, 0);
        pb.key_dim = -1;
        pb.enum_direct = false;
        pb.enum_where = false;
        pb.enum_nn = false;
        pb.enum_group_col = -1;
        pb.enum_dict = ptr::null();
        pb.enum_where_hash = 0;
        pb.is_per_fact = !is_map && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0;
        pb.cdim = [-1; SIFT_AGG_XELEM_COLS];
        if (cdr.flags & SIFT_PCUBE_KIND) != kind || (is_map && cdr.ndims < 1) {
            return Ok(None);
        }
        let nel = mr.run.nel().max(0) as usize;
        for c in 0..nel {
            if ((mr.dims >> c) & 1) == 0 {
                continue;
            }
            let ev_t = mr.ev[c].ty();
            let want = if ev_t == SVEC_STRVIEW { SIFT_PDIM_DICT32 } else { SIFT_PDIM_INT64 };
            let d = col_dim_rs(mr, o, cdr, pb, c as i32);
            pb.cdim[c] = d;
            if d < 0 && ((mr.fonly >> c) & 1) != 0 {
                continue;
            }
            if d < 0 && spec.nfilters > 0 && bind_enum_filters(mr, o, cdr, pb, aggs)? {
                continue;
            }
            if d < 0 && !mr.eev.is_null() && spec.nfilters == 0 && bind_enum_where(mr, o, cdr, pb, c as i32)? {
                continue;
            }
            if d < 0 && mr.eev.is_null() && spec.nfilters == 0 && bind_enum_group(mr, o, cdr, pb, c as i32)? {
                continue;
            }
            if d < 0
                && !mr.eev.is_null()
                && cdr.bin_meas != 0
                && c_int::from(cdr.meas_leaf[(cdr.bin_meas - 1) as usize]) == o.leaf((*spec.ext).elem.col_leaf[c])
                && ((sift_agg_elem_eval_cols(sift_pg_base::pg::borrow::PgRef::from_raw(mr.eev)) >> c) & 1) != 0
            {
                continue;
            }
            if d < 0 || cdr.dim_kind[d as usize] != want || (ev_t != SVEC_STRVIEW && ev_t != SVEC_I64) {
                return Ok(None);
            }
            bound_mask |= 1u32 << (d as u32);
        }
        if mr.dim_ctx.resid_uses_elem0 && pb.cdim[0] < 0 {
            return Ok(None);
        }
        if is_map {
            pb.key_dim = col_dim_rs(mr, o, cdr, pb, 0);
            if (mr.has_count_rows || mr.dim_ctx.kdim >= 0)
                && (pb.key_dim < 0 || cdr.dim_kind[pb.key_dim as usize] != SIFT_PDIM_DICT32)
            {
                return Ok(None);
            }
            if pb.key_dim >= 0 {
                bound_mask |= 1u32 << (pb.key_dim as u32);
            }
        } else if mr.dim_ctx.kdim >= 0 {
            return Ok(None);
        }
        if !sift_agg_map_dim_bind_cube(mr, o, cdr, ptr::addr_of_mut!(pb.db), &mut bound_mask, &mut dim_score) {
            return Ok(None);
        }
        for d in 0..(cdr.ndims as usize) {
            if ((bound_mask >> d) & 1) != 0 {
                continue;
            }
            let dk = cdr.dim_kind[d];
            if dk == SIFT_PDIM_NULLFLAG && nf_dim < 0 && (is_map || pb.is_per_fact) {
                nf_dim = d as i32;
            } else {
                let is_mon = dk == SIFT_PDIM_MONTH || dk == SIFT_PDIM_DATE_MONTH;
                let is_dict = dk == SIFT_PDIM_DICT32 || dk == SIFT_PDIM_IMAGE32;
                let is_tr = DimKind::from_u8(dk).is_some_and(|k| trunc_stride(k) != 0);
                let row_leaf = sift_agg_preagg_row_dim_leaf(o, cdr.dim_leaf[d]);
                if (dk == SIFT_PDIM_INT64 || is_mon || is_tr || is_dict)
                    && (((is_map || pb.is_per_fact) && row_leaf) || (!is_map && !mr.has_count_rows && !row_leaf))
                {
                    continue;
                }
                return Ok(None);
            }
        }
        sift_agg_preagg_bind_nullflag_preds(o, cdr, mr.run.preds(), nf_dim, &mut pb.pbind, &mut nf_covered);
        Ok((pb.pbind.nf_dim < 0 || pb.pbind.nf_want != 2).then_some((nf_covered, dim_score)))
    }
}
pub(crate) fn bind_bins_rs(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cdr: &CSiftPreaggCubeDesc,
    pbr: &mut CMapBind,
    aggs: &mut [BoundAgg],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let spec = mr.run.spec();
        pbr.bcol = -1;
        pbr.bin_direct = false;
        pbr.where_bin_mask = 0x3F;
        if pbr.enum_direct {
            return Ok(true);
        }
        let nel = mr.run.nel().max(0) as usize;
        for c in 0..nel {
            if ((mr.dims >> c) & 1) == 0 || pbr.cdim[c] >= 0 {
                continue;
            }
            let want = if cdr.bin_meas != 0 && cdr.meas_kind[(cdr.bin_meas - 1) as usize] >= SIFT_PMEAS_F4 {
                SVEC_F64
            } else {
                SVEC_I64
            };
            if pbr.bcol >= 0
                || cdr.bin_meas == 0
                || c_int::from(cdr.meas_leaf[(cdr.bin_meas - 1) as usize]) != o.leaf((*spec.ext).elem.col_leaf[c])
                || mr.ev[c].ty() != want
            {
                return Ok(false);
            }
            pbr.bcol = c as i32;
        }
        if pbr.bcol < 0 {
            return Ok(true);
        }
        let (mut where_mask, mut has_where) = (0x3Fu8, false);
        if !mr.eev.is_null()
            && ((sift_agg_elem_eval_cols(sift_pg_base::pg::borrow::PgRef::from_raw(mr.eev)) >> (pbr.bcol as u32)) & 1)
                != 0
        {
            if !sift_pg_map_where_bin_mask(mr.eev.as_ref(), pbr.bcol, bin_pred_mask_cb, cdr, &mut where_mask)? {
                return Ok(false);
            }
            for (agg, a) in aggs.iter().zip(mr.run.aggs()) {
                let (k, mj) = (a.kind, agg.meas);
                if k != SAGG_COUNT_STAR
                    && k != SAGG_COUNT_ROWS
                    && k != SAGG_GROUPING
                    && !(k == SAGG_COUNT && mj < MAP_ROWS_ONLY)
                    && mj != MAP_BIN_COUNT
                {
                    return Ok(false);
                }
            }
            has_where = true;
        }
        let mut read = 0u64;
        let mut clause_mask = [0u8; 64];
        let mut pure_bin = spec.nfilters > 0 && spec.nfilters <= 64;
        let mut cl: CSiftClause = FromZeros::new_zeroed();
        for (f, slot) in clause_mask.iter_mut().enumerate().take(spec.nfilters.max(0) as usize) {
            sift_pg_map_bind_filter_clause(mr.run.spec(), f as i32, &mut cl)?;
            let mut cmask = 0x3Fu8;
            let np = cl.npred.max(0) as usize;
            for group in cl.pred[..np].chunk_by(|a, b| a.group != 0 && a.group == b.group) {
                let mut gmask = 0u8;
                for pred in group {
                    let col = &spec.fcol[pred.vec as usize];
                    if col.src != SAGG_SRC_ELEM || col.derive > 0 || col.slot != pbr.bcol {
                        pure_bin = false;
                    } else {
                        let mut pmask = 0u8;
                        let pred_ptr = ptr::from_ref(pred).cast::<u8>();
                        if !bin_pred_mask_cb(pred_ptr, ptr::from_ref(cdr).cast(), &mut pmask) {
                            return Ok(false);
                        }
                        gmask |= pmask;
                        read |= 1u64 << f;
                    }
                }
                cmask &= gmask;
            }
            if f < 64 {
                *slot = cmask;
            }
        }
        let (kinds, fcls): (Vec<u32>, Vec<i32>) = mr.run.aggs().iter().map(|a| (a.kind, a.fclause)).unzip();
        if !validate_bin_aggs(&kinds, &fcls, c_int::from(cdr.bin_meas) - 1, MAP_BIN_COUNT, read, aggs) {
            return Ok(false);
        }
        if has_where && spec.nfilters > 0 && !pure_bin {
            return Ok(false);
        }
        if pure_bin || has_where {
            pbr.bin_direct = true;
            pbr.where_bin_mask = where_mask;
            compute_bin_direct_masks(&fcls, &clause_mask, where_mask, MAP_BIN_COUNT, pbr.nn_meas >= 0, aggs);
            return Ok(true);
        }
        let mid = cdr.bin_cut[0] + (cdr.bin_cut[1] - cdr.bin_cut[0]) * 0.5;
        Ok(cdr.meas_kind[(cdr.bin_meas - 1) as usize] < SIFT_PMEAS_F4 || (cdr.bin_cut[0] < mid && mid < cdr.bin_cut[1]))
    }
}
pub(crate) fn spec_ring_get_rs<L>(
    oid: u32,
    base_oid: u32,
    inval: u64,
    cid: u32,
    group_leaf_out: &mut c_int,
    gran_out: &mut u32,
    layout_out: Option<&mut L>,
) -> c_int {
    if let Ok(guard) = SPEC_RING.lock()
        && let Some(cache) = guard.as_ref()
        && let Some(e) = cache.lookup(oid, base_oid, inval, cid)
    {
        if !e.ok {
            return -1;
        }
        *group_leaf_out = e.group_leaf;
        *gran_out = e.gran;
        if let Some(out) = layout_out {
            unsafe {
                sift_pg_base::guard::copy_opt(e.layout.as_ptr(), ptr::from_mut(out).cast::<u8>(), BIND_LAYOUT_BYTES)
            };
        }
        return 1;
    }
    0
}
pub(crate) fn spec_ring_put_rs<L>(
    oid: u32,
    base_oid: u32,
    inval: u64,
    cid: u32,
    ok: bool,
    group_leaf: c_int,
    gran: u32,
    layout: Option<&L>,
) {
    let mut buf = [0u8; BIND_LAYOUT_BYTES];
    if let Some(lay) = layout {
        unsafe {
            sift_pg_base::guard::copy_opt(
                ptr::from_ref(lay).cast::<u8>(),
                buf.as_mut_ptr(),
                size_of::<[u8; BIND_LAYOUT_BYTES]>(),
            )
        };
    }
    if let Ok(mut guard) = SPEC_RING.lock() {
        let cache = guard.get_or_insert_with(|| MapSpecRingCache::new(MAP_SPEC_CACHE_SIZE));
        cache.insert(MapSpecRingEntry { oid, base_oid, inval, cid, ok, group_leaf, gran, layout: buf });
    }
}
pub(crate) use crate::leaf::ops::{sift_pg_map_list_append, sift_pg_map_stored_open};
