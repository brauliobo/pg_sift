use sift_abi::handles::{AggVisMap, SiftAggGroup, SiftAggStarRun, SiftAggVet};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_f2_storage::host::GranuleOffer;
pub mod abi;
pub(crate) mod cost;
pub mod cost_memo;
pub(crate) mod granule;
pub mod host;
pub mod misses;
pub(crate) mod plan;
pub(crate) mod plan_lookup;
pub mod pred;
pub mod pred_vqual;
pub mod source;
pub mod source_ledger;
pub(crate) mod source_live;
pub(crate) mod stored;
pub(crate) mod stored_live;
pub(crate) mod views;
use crate::common::host_free_ptr;
use crate::preagg::dist::bind::sift_agg_preagg_find_cal_dim;
use crate::preagg::elem::dicts::sift_agg_preagg_find_dist;
use crate::preagg::elem::range::whole_months;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::filter::{
    sift_agg_preagg_bind_agg_filter, sift_agg_preagg_bind_cond_agg, sift_agg_preagg_fcols_begin,
    sift_agg_preagg_fcols_cubeable,
};
use crate::preagg::map::sift_agg_preagg_bind_map;
use crate::preagg::scope::sift_agg_preagg_scope_bind;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::totals::{sift_agg_totals_begin, sift_agg_totals_end, sift_agg_totals_set_group};
pub use abi::{CPaAggBind, CSiftPreaggReads, CSiftPreaggSketchSpec};
use abi::{CPartBind, CSiftAggPreagg, SIFT_PAG_DIST_BM_BITS, SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use granule::preagg_matches_inner;
pub(crate) use granule::{preagg_bind_part_inner, preagg_granule_visible_inner};
use host::{
    alloc_aligned_rs, mcxt_create_exact_rs, pg_alloc_cur, pg_list_len, pp_agg_key_bin, pp_index_advice, pp_stat_add,
    run_pg_res, sift_agg_agg_linear, sift_agg_spec_cubeable, sift_agg_star_dim_try, sift_host_current_mcxt,
    sift_stats_rollup_miss,
};
use misses::Misses;
use pred::{compile_qual_inner, sift_agg_preagg_bind_preds};
use sift_abi::agg::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SVEC_DICT32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, SVEC_UUID,
};
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32, SIFT_PDIM_INT64};
use sift_abi::pg::{BYTEAOID, DATEOID, NUMERICOID, UUIDOID};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_F64, SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg::core_bind::{
    ASRC_DIM_DIST, ASRC_DIST, ASRC_MEAS, ColDefInfo, PreaggBindAggInput, SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR,
    SAGG_MAX, SAGG_MIN, SAGG_SUM, bind_preagg_agg_core, find_cube_dim, preagg_dict_gen, preagg_finish_slug,
    preagg_path_count, preagg_row_dim,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::misc::sift_agg_exact_float;
use sift_pg_agg_plan::plan::group::root::{sift_rs_stats_rollup_advice, sift_rs_stats_rollup_needs_advice};
use sift_pg_f2_scope::preagg::path::sift_preagg_dimension_kind;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use stored::close_stored_inner;
const SIFT_STAT_UNITS_NO_ROLLUP: c_int = 13;
pub(crate) use crate::consts::{ASRC_RESIDUAL, SIFT_GVIS_HEAP, SIFT_PREAGG_DEAD_MAX};
use crate::consts::{SAGG_SRC_DIM, SIFT_PDIM_DATE_MONTH};
use sift_pg_base::abi::consts::{SAGG_J_RANGE_SMALL, SIFT_AGG_SCALE_DATUM};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) use sift_pg_f2_storage::consts::{
    SIFT_GVIS_SETTLED, SLUG_L0_PART, SLUG_NO_MATCHING_CUBE, SLUG_NO_PREAGG, SLUG_PRED_NOT_IN_CUBE,
};
pub(crate) const SLUG_COL_DELTA_PATCH: &CStr = c"col_delta_patch";
pub(crate) use sift_pg_f2_storage::consts::SLUG_UNSETTLED_VIS;
pub(crate) const SLUG_TOO_MANY_DEAD: &CStr = c"too_many_dead_rows";
pub(crate) const SLUG_DEAD_UNSUB: &CStr = c"dead_rows_unsubtractable";
#[inline]
pub(crate) fn col_def_info(d: &SiftColDef) -> ColDefInfo {
    let has_path = !d.path_bytes().is_empty();
    ColDefInfo {
        parent: d.parent,
        kind: d.kind,
        store: d.store,
        flags: d.flags,
        col_type: d.col_type,
        scale: d.scale,
        lanes: d.lanes,
        lane: d.lane,
        has_path,
    }
}
#[inline]
pub(crate) const fn preagg_dict_dim(kind: u32) -> bool {
    kind == (SIFT_PDIM_DICT32 as u32) || kind == (SIFT_PDIM_IMAGE32 as u32)
}
#[inline]
pub(crate) const fn vec_cell_size(t: u32) -> usize {
    match t {
        SVEC_DICT32 => 4,
        SVEC_UUID | SVEC_STRVIEW => 16,
        _ => 8,
    }
}
pub fn sift_agg_preagg_row_dim(d: &SiftColDef) -> bool {
    preagg_row_dim(col_def_info(d))
}
pub(crate) fn sift_agg_preagg_path_count(a: &CSiftAggCol, d: &SiftColDef) -> bool {
    preagg_path_count(a.typid, a.jtype, a.jsonb_cast, a.jint, col_def_info(d))
}
pub fn sift_agg_dict_gen(host: Option<&sift_abi::HostRel>, part_gen: u64) -> u64 {
    let Some(host) = host.filter(|_| part_gen != 0) else { return 0 };
    preagg_dict_gen(host.oid(), part_gen)
}
pub(super) fn preagg_begin_inner(
    sr: &CSiftAggSpec,
    group: Option<ptr::NonNull<SiftAggGroup>>,
    first: Option<ptr::NonNull<c_int>>,
    vet: Option<ptr::NonNull<SiftAggVet>>,
    vis: Option<ptr::NonNull<AggVisMap>>,
    stats: Option<ptr::NonNull<CSiftAggScanStats>>,
) -> Result<Option<ptr::NonNull<CSiftAggPreagg>>, SiftError> {
    unsafe {
        let spec = ptr::from_ref(sr);
        let g = group.map_or(ptr::null_mut(), ptr::NonNull::as_ptr).cast();
        let vet = vet.map_or(ptr::null_mut(), ptr::NonNull::as_ptr).cast::<c_void>();
        let vis = vis.map_or(ptr::null_mut(), ptr::NonNull::as_ptr).cast();
        let stats = stats.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
        let first = first.map_or(ptr::null(), |f| f.as_ptr().cast_const());
        let cubeable = sift_agg_spec_cubeable(sr, sr.derived_preagg != 0, true, true);
        if !cubeable || !sift_agg_preagg_fcols_cubeable(sr) {
            return Ok(None);
        }
        let nquals =
            if sr.derived_quals_implied { 0 } else { pg_list_len(sr.vqual.cast::<sift_abi::PgList>().as_ref()) };
        let mut quals: *mut CSiftPreaggQual = ptr::null_mut();
        let (mut nqual_leaves, mut quals_unusable) = (0, false);
        if nquals > 0 {
            quals = pg_alloc_cur((nquals as usize) * size_of::<CSiftPreaggQual>(), true)?.cast();
            for (q_slot, vq) in opt_slice_mut(quals, nquals as usize)
                .iter_mut()
                .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sr.vqual.cast()))
            {
                let ok = match compile_qual_inner(vq.cast::<sift_abi::PgNode>().as_ref(), q_slot, &mut nqual_leaves) {
                    Ok(v) => v,
                    Err(e) => {
                        host_free_ptr(quals);
                        return Err(e);
                    }
                };
                if !ok {
                    host_free_ptr(quals);
                    quals = ptr::null_mut();
                    if sr.derived_preagg == 0 {
                        return Ok(None);
                    }
                    quals_unusable = true;
                    break;
                }
            }
        }
        let pa = pg_alloc_cur(size_of::<CSiftAggPreagg>(), true)?.cast::<CSiftAggPreagg>();
        let par = &mut *pa;
        (&raw mut par.misses).write(Misses::default());
        par.quals = quals;
        par.nquals = if !quals.is_null() { nquals } else { 0 };
        par.nqual_leaves = if !quals.is_null() { nqual_leaves } else { 0 };
        par.quals_unusable = quals_unusable;
        par.stored_quals = par.quals;
        par.stored_nquals = par.nquals;
        par.stored_nqual_leaves = par.nqual_leaves;
        par.stored_quals_unusable = par.quals_unusable;
        par.fc =
            sift_agg_preagg_fcols_begin(views::AggSpecView::new(sr))?.map_or(ptr::null_mut(), |f| f.as_ptr().cast());
        par.first = first;
        par.spec = spec;
        par.group = g;
        par.vet = vet.cast();
        par.vis = vis;
        par.stats = stats;
        par.agg_leaf = pg_alloc_cur(sr.calls.len().max(1) * size_of::<c_int>(), false)?.cast();
        for i in 0..sr.keys.len() {
            let k = &sr.keys[i];
            let ty = k.typid;
            if k.src == SAGG_SRC_DIM {
                par.key_leaf[i] = -1;
                par.key_type[i] = if agg_class_for_oid(ty) == SAGG_C_TEXT { SVEC_STRVIEW } else { SVEC_I64 };
                continue;
            }
            par.key_leaf[i] = if k.jleaf > 0 {
                k.jleaf - 1
            } else {
                let att = k.attno as usize;
                opt_slice(first, att + 1)[att]
            };
            par.key_type[i] = if agg_class_for_oid(ty) == SAGG_C_TEXT {
                SVEC_DICT32
            } else if ty == UUIDOID {
                SVEC_UUID
            } else if ty == BYTEAOID {
                SVEC_STRVIEW
            } else if ty == NUMERICOID {
                SVEC_NUM64
            } else {
                SVEC_I64
            };
        }
        let mut dist = false;
        let agg_leaves = opt_slice_mut(par.agg_leaf, sr.calls.len());
        for (j, a) in sr.calls.iter().enumerate() {
            agg_leaves[j] = if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_GROUPING {
                -1
            } else if a.arg.jleaf > 0 {
                a.arg.jleaf - 1
            } else {
                let att = a.arg.attno as usize;
                opt_slice(first, att + 1)[att]
            };
            dist |= a.kind == SAGG_COUNT_DISTINCT;
        }
        let cur_cx = sift_host_current_mcxt().as_ref();
        par.pcx = mcxt_create_exact_rs(cur_cx, c"sift agg preagg part")?.as_ptr();
        par.gcx = mcxt_create_exact_rs(cur_cx, c"sift agg preagg granule")?.as_ptr();
        let kb = &mut *pg_alloc_cur(size_of::<abi::CKeyBatch>(), true)?.cast::<abi::CKeyBatch>();
        par.kb = ptr::from_mut(kb).cast();
        for i in 0..sr.keys.len() {
            let sz = SIFT_VEC_LEN * vec_cell_size(par.key_type[i]) + SIFT_VEC_PAD;
            kb.data[i] = alloc_aligned_rs(sz, SIFT_VEC_ALIGN)?.as_ptr().cast();
            let bin = pp_agg_key_bin(sr, i as u64)?;
            if !bin.is_null() {
                par.bin_out[i] =
                    alloc_aligned_rs(SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD, SIFT_VEC_ALIGN)?.as_ptr().cast();
            }
        }
        if dist {
            par.ddata = alloc_aligned_rs(SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN)?.as_ptr();
            par.scratch = pg_alloc_cur(SIFT_PAG_DIST_BM_BITS * size_of::<i64>(), false)?.cast();
        }
        par.totals = sift_agg_totals_begin(par)?.cast();
        Ok(ptr::NonNull::new(pa))
    }
}
pub unsafe extern "C" fn sift_agg_preagg_begin(
    spec: *const CSiftAggSpec,
    g: *mut SiftAggGroup,
    first: *const c_int,
    vet: *mut SiftAggVet,
    vis: *mut AggVisMap,
    stats: *mut CSiftAggScanStats,
) -> *mut CSiftAggPreagg {
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            Ok(preagg_begin_inner(
                &*spec,
                ptr::NonNull::new(g),
                ptr::NonNull::new(first.cast_mut()),
                ptr::NonNull::new(vet),
                ptr::NonNull::new(vis),
                ptr::NonNull::new(stats),
            )?
            .map_or(ptr::null_mut(), ptr::NonNull::as_ptr))
        })
    }
}
pub extern "C" fn sift_agg_preagg_set_group(pa: Option<&mut CSiftAggPreagg>, g: Option<&mut SiftAggGroup>) {
    if let Some(par) = pa {
        let gp = g.map_or(ptr::null_mut(), ptr::from_mut);
        par.group = gp.cast();
        sift_agg_totals_set_group(
            unsafe { par.totals.cast::<crate::source::totals::SiftAggTotals>().as_mut() },
            gp.cast(),
        );
    }
}
pub extern "C" fn sift_agg_preagg_set_star(pa: Option<&mut CSiftAggPreagg>, star: Option<&SiftAggStarRun>) {
    if let Some(pa) = pa {
        pa.star = star.map_or(ptr::null(), ptr::from_ref).cast();
    }
}
fn report_and_advise(par: &CSiftAggPreagg) -> Result<(), SiftError> {
    par.misses.report()?;
    let rel = par.misses.relid();
    for miss in par.misses.seen() {
        unsafe {
            if miss.fixable
                && [SLUG_NO_PREAGG, SLUG_NO_MATCHING_CUBE].contains(&miss.slug)
                && let Some(slug) = sift_pg_base::guard::opt_cstr(miss.slug.as_ptr())
                && sift_rs_stats_rollup_needs_advice(rel, slug)
            {
                let (adv, tbl) = pp_index_advice(rel, &*par.spec)?;
                if let Some(advice) = sift_pg_base::guard::opt_cstr(adv.cast()) {
                    sift_rs_stats_rollup_advice(rel, slug, tbl, advice);
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn preagg_end_inner(par: &mut CSiftAggPreagg) -> Result<(), SiftError> {
    unsafe {
        let reported = report_and_advise(par);
        let totals = sift_agg_totals_end(par.totals.cast::<crate::source::totals::SiftAggTotals>().as_mut());
        par.totals = ptr::null_mut();
        let stored = close_stored_inner(par);
        let mut first_err = reported.and(totals).and(stored).err();
        for cx in [par.pcx_alt, par.pcx, par.gcx] {
            if !cx.is_null()
                && let Err(e) = host_mcxt_delete(cx)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
pub extern "C" fn sift_agg_preagg_finish(
    pa: Option<&mut CSiftAggPreagg>,
    spec: Option<&CSiftAggSpec>,
    index: Option<&sift_abi::HostRel>,
    elig: bool,
    scanned: u64,
) {
    run_pg_res((), || {
        if let Some(par) = pa {
            return preagg_end_inner(par);
        }
        let (Some(sr), Some(index)) = (spec, index) else {
            return Ok(());
        };
        if !elig || scanned == 0 {
            return Ok(());
        }
        let cubeable = sift_agg_spec_cubeable(sr, sr.derived_preagg != 0, true, true);
        let slug = preagg_finish_slug(sr.tid_range, sr.nfilters, cubeable);
        sift_stats_rollup_miss(index.oid(), Some(slug), false, 1, scanned as i64);
        pp_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, scanned)
    });
}
pub(crate) fn bind_cube(
    par: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    sketches: &[CSiftPreaggSketchSpec],
    allow_residual: bool,
    pbr: &mut CPartBind,
) -> Result<c_int, SiftError> {
    unsafe {
        let (sr, or) = (&*par.spec, o);
        let cols = or.columns();
        let ncols = cols.len();
        let (ndims, nmeas) = (usize::from(cd.ndims), usize::from(cd.nmeasures));
        let nsk = usize::from(cd.nsketches);
        pbr.map_dim = -1;
        pbr.eval_fclause_mask = 0;
        pbr.residual_fclause_mask = 0;
        pbr.has_cond_stream = false;
        opt_slice_mut(pbr.fcol_dim, sr.nfcols.max(0) as usize).fill(-1);
        let weights = sr.scope_weights.as_ref();
        let sleaf = if let Some(weights) = weights {
            let satt = weights.col.attno;
            if satt > 0 { opt_slice(par.first, satt as usize + 1)[satt as usize] } else { -1 }
        } else {
            -1
        };
        let Some(scope) = sift_agg_preagg_scope_bind(weights, o, cd, sleaf) else {
            return Ok(-1);
        };
        pbr.scope = scope;
        for i in 0..sr.keys.len() {
            let key = &sr.keys[i];
            if key.src == SAGG_SRC_DIM {
                pbr.key_dim[i] = -2;
                pbr.key_scale[i] = 0;
                continue;
            }
            let kl = par.key_leaf[i];
            let d = &cols[kl as usize];
            let dinfo = col_def_info(d);
            let kind = sift_preagg_dimension_kind(ptr::from_ref(d)) as u8;
            let leaf = or.leaf(kl);
            let mut kd = find_cube_dim(&cd.dim_leaf[..ndims], &cd.dim_kind[..ndims], leaf, kind);
            if kd < 0 {
                let b = pp_agg_key_bin(&*par.spec, i as u64)?;
                if !b.is_null() {
                    let bb = opt_slice(b, 32);
                    let status = c_int::from_ne_bytes(bb[28..32].try_into().unwrap());
                    if status == 0 {
                        let stride = i64::from_ne_bytes(bb[8..16].try_into().unwrap());
                        let origin = i64::from_ne_bytes(bb[16..24].try_into().unwrap());
                        let ds = bb[24] != 0;
                        kd = sift_agg_preagg_find_cal_dim(o, cd, kl, leaf, stride, origin, ds);
                    }
                }
            }
            let kt = par.key_type[i];
            let bad_num = key.typid == NUMERICOID
                && (d.col_type != SIFT_COLT_NUMERIC
                    || kind != SIFT_PDIM_INT64
                    || (key.scale != SIFT_AGG_SCALE_DATUM && key.scale != c_int::from(d.scale)));
            if kd < 0
                || !preagg_row_dim(dinfo)
                || bad_num
                || (kt == SVEC_DICT32 && kind != SIFT_PDIM_DICT32)
                || ((kt == SVEC_UUID || kt == SVEC_STRVIEW) && kind != SIFT_PDIM_IMAGE32)
            {
                return Ok(-1);
            }
            pbr.key_dim[i] = kd;
            pbr.key_scale[i] = if key.typid == NUMERICOID { c_int::from(d.scale) } else { 0 };
        }
        if !sr.ext.is_null() {
            let ext = &*sr.ext;
            for dim in 0..(ext.ndims.max(0) as usize) {
                let xd = &ext.dim[dim];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    let fatt = xd.fatt[k] as usize;
                    let fleaf = opt_slice(par.first, fatt + 1)[fatt];
                    if fleaf < 0 || (fleaf as usize) >= ncols {
                        return Ok(-1);
                    }
                    let d = &cols[fleaf as usize];
                    let dinfo = col_def_info(d);
                    let kind = sift_preagg_dimension_kind(ptr::from_ref(d)) as u8;
                    if !preagg_row_dim(dinfo) || kind == 0 {
                        return Ok(-1);
                    }
                    let leaf = or.leaf(fleaf);
                    let mut sd = find_cube_dim(&cd.dim_leaf[..ndims], &cd.dim_kind[..ndims], leaf, kind);
                    if sd < 0 && xd.mode == SAGG_J_RANGE_SMALL && xd.ftype[k] == DATEOID {
                        if !par.star.is_null() {
                            let sdim =
                                sift_agg_star_dim_try(par.star.cast(), dim as c_int).as_ref().map(StarDimView::new);
                            if !sdim.is_some_and(whole_months) {
                                return Ok(-1);
                            }
                        }
                        sd = find_cube_dim(&cd.dim_leaf[..ndims], &cd.dim_kind[..ndims], leaf, SIFT_PDIM_DATE_MONTH);
                    }
                    if sd < 0 {
                        return Ok(-1);
                    }
                    pbr.star_key_dim[dim][k] = sd;
                }
            }
        }
        pbr.reads = CSiftPreaggReads::default();
        pbr.has_dist = false;
        let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
        let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
        let mut sk_leaves = [0u16; 16];
        let mut sk_kinds = [0u8; 16];
        let nsk_c = nsk.min(16);
        for (k, sk) in sketches.iter().take(nsk_c).enumerate() {
            sk_leaves[k] = sk.leaf;
            sk_kinds[k] = sk.kind as u8;
        }
        let agg_leaves = opt_slice(par.agg_leaf, sr.calls.len());
        for j in 0..sr.calls.len() {
            let a = &sr.calls[j];
            let bound = if !elements && sift_agg_preagg_bind_cond_agg(par, o, pbr, j)? {
                true
            } else {
                let today = agg_leaves[j];
                let leaf = if today < 0 { today } else { or.leaf(today) };
                let (cinfo, dk) = if today >= 0 && (today as usize) < ncols {
                    let cd_col = &cols[today as usize];
                    (Some(col_def_info(cd_col)), sift_preagg_dimension_kind(ptr::from_ref(cd_col)) as u8)
                } else {
                    (None, 0)
                };
                let dist_idx = if leaf >= 0 { sift_agg_preagg_find_dist(cd, leaf) } else { -1 };
                let inp = PreaggBindAggInput {
                    agg_kind: a.kind,
                    arg_typid: a.arg.typid,
                    arg_scale: a.arg.scale,
                    arg_jleaf: a.arg.jleaf,
                    arg_jtype: a.arg.jtype,
                    arg_jsonb_cast: a.arg.jsonb_cast,
                    arg_jint: a.arg.jint,
                    arg_derive: a.arg.derive,
                    phys_leaf: leaf,
                    col_def: cinfo,
                    dim_kind_for_col: dk,
                    dist_idx,
                    cube_flags: cd.flags,
                    dim_leaf: &cd.dim_leaf[..ndims],
                    dim_kind: &cd.dim_kind[..ndims],
                    meas_leaf: &cd.meas_leaf[..nmeas],
                    meas_kind: &cd.meas_kind[..nmeas],
                    sketch_leaves: &sk_leaves[..nsk_c],
                    sketch_kinds: &sk_kinds[..nsk_c],
                    exact_float,
                };
                if let Some(dec) = bind_preagg_agg_core(&inp) {
                    let out = &mut opt_slice_mut(pbr.agg, sr.calls.len())[j];
                    *out = CPaAggBind::default();
                    out.src = dec.src;
                    out.idx = dec.idx;
                    out.leaf = dec.leaf;
                    out.dist_kind = u32::from(dec.dist_kind);
                    if dec.check_linear {
                        let linear = sift_agg_agg_linear(sr, a);
                        out.linear = linear.is_some();
                        if let Some(linear) = linear {
                            ptr::write_unaligned(out.lin.as_mut_ptr().cast(), linear);
                        }
                    }
                    true
                } else {
                    false
                }
            };
            if !sift_agg_preagg_bind_agg_filter(par, o, cd, pbr, j, bound, allow_residual)? {
                return Ok(-1);
            }
            let out = &opt_slice(pbr.agg, sr.calls.len())[j];
            if out.src == ASRC_DIST || out.src == ASRC_DIM_DIST {
                pbr.has_dist = true;
            }
            if out.src == ASRC_DIST {
                pbr.reads.dist |= 1u32 << (out.idx as u32);
            }
            if out.src == ASRC_MEAS {
                let bit = 1u32 << (out.idx as u32);
                let is_sum = a.kind == SAGG_SUM || a.kind == SAGG_AVG;
                pbr.reads.meas |= bit;
                if matches!(a.kind, SAGG_MIN | SAGG_MAX | SAGG_BOOL_OR | SAGG_BOOL_AND) || out.linear {
                    pbr.reads.minmax |= bit;
                }
                if is_sum && agg_class_for_oid(a.arg.typid) == SAGG_C_F64 {
                    pbr.reads.float_sum |= bit;
                }
            }
        }
        if elements && !sift_agg_preagg_bind_map(par.spec_view(), opt_slice(par.agg_leaf, sr.calls.len()), o, cd, pbr)?
        {
            return Ok(-1);
        }
        let preds = sift_agg_preagg_bind_preds(o, cd, pbr)?;
        Ok(if preds < 0 { -1 } else { c_int::from(cd.ndims) + preds })
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_preagg_core: sift_pg_base::FnTable<18> = sift_pg_base::FnTable([
    plan::sift_agg_preagg_base_scan_rows as *const (),
    plan::sift_agg_preagg_choose as *const (),
    pred_vqual::sift_agg_preagg_map_vqual_bind as *const (),
    pred_vqual::sift_agg_preagg_vqual_absence as *const (),
    source::sift_preagg_stored_can_open as *const (),
    source::sift_preagg_stored_candidates as *const (),
    source::sift_preagg_stored_open as *const (),
    source::sift_preagg_stored_open_shared as *const (),
    source_ledger::sift_preagg_stored_close as *const (),
    source_ledger::sift_preagg_stored_close_list as *const (),
    source_ledger::sift_preagg_stored_part as *const (),
    source_live::sift_preagg_elem_granule as *const (),
    source_live::sift_preagg_gran_live_dirty as *const (),
    source_live::sift_preagg_record_open as *const (),
    source_live::sift_preagg_stored_scan as *const (),
    stored::sift_agg_preagg_attach as *const (),
    stored::sift_agg_preagg_index_cover as *const (),
    stored::sift_agg_preagg_try_part as *const (),
]);
