use super::abi::{
    AGG_REFUSE_COST, AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_NONE, AGG_REFUSE_SERIALIZABLE,
    CSiftDerivedPreaggCost, CSiftMapCubeCoverage, CSiftPreaggCostInput, CSiftPreaggCubeStats,
    CSiftPreaggIndexSpec, CSiftRefusalCandidate, SIFT_PAG_SOA_BLK_MIN, SIFT_PREAGG_GLOBAL,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_RAW_ROW_ELEMS,
};
pub(crate) use super::cost_memo::{
    PreaggCostMemo, catalog_def_inner, cost_facts, lookup_ready_inner, scan_preds_inner,
};
use super::cost_memo::{
    SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI, SAGG_SRC_ATTR, bindable_quals,
    catalog_definition,
};
use super::host::{
    has_err, pg_env, pg_list_len, pg_list_nth, pg_node_view, pg_rel_info, refuse_preagg_cand,
    sift_agg_preagg_star_ok, sift_pg_pp_call_c, sift_pg_pp_rel_schema,
    sift_preagg_elem_cube_per_cell, sift_preagg_elem_raw_budget, sift_preagg_physical_cost,
    sift_preagg_plan_is_month_only, sift_preagg_stored_read_work, spec_range_days_inner,
    store_open_inner,
};
use crate::preagg::elem::dicts::sift_agg_preagg_find_dim;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::source_preds::SIFT_PREAGG_MAX_CUBES;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_SUM_DISTINCT};
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST};
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::preagg::cost_model::{
    MapCostShareIn, PriceCubeBaseIn, ScaledCubeStats, compute_map_cost_shares,
    price_matched_cube_base, scale_preagg_cube_stats, stored_equiv_rows_calc,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_f2_scope::preagg::meta::{
    SiftPreaggCubeMeta, SiftPreaggRouteInput, sift_preagg_cube_route_cost,
};
fn scale_cube_stats(
    facts: &PreaggCostMemo,
    def: &CSiftPreaggIndexSpec,
    selectivity: f64,
    can_prune: bool,
    out: &mut [CSiftPreaggCubeStats; SIFT_PREAGG_MAX_CUBES],
) {
    let ncubes = def.plan.ncubes.clamp(0, SIFT_PREAGG_MAX_CUBES as c_int) as usize;
    let have = facts.cube_stats.valid
        && facts.cube_stats.ncubes as usize == ncubes
        && facts.cube_stats.total_cube_bytes > 0;
    let mut cell_sizes = [0u32; SIFT_PREAGG_MAX_CUBES];
    let mut ndims = [0u8; SIFT_PREAGG_MAX_CUBES];
    for k in 0..ncubes {
        cell_sizes[k] = def.plan.cube[k].cell_size() as u32;
        ndims[k] = def.plan.cube[k].ndims;
    }
    let mut scaled = [ScaledCubeStats::default(); SIFT_PREAGG_MAX_CUBES];
    scale_preagg_cube_stats(sift_f2_agg::preagg::cost_model::ScalePreaggCubeStatsArgs {
        have_stats: have,
        total_bytes: facts.bytes,
        sample_part_bytes: facts.cube_stats.sample_part_bytes,
        total_cube_bytes: facts.cube_stats.total_cube_bytes,
        cube_bytes: &facts.cube_stats.cube_bytes[..ncubes],
        cube_cells: &facts.cube_stats.cube_cells[..ncubes],
        cell_sizes: &cell_sizes[..ncubes],
        ndims: &ndims[..ncubes],
        selectivity,
        can_prune,
        out: &mut scaled[..ncubes],
    });
    for (k, s) in scaled[..ncubes].iter().enumerate() {
        out[k] = CSiftPreaggCubeStats {
            bytes: s.bytes,
            est_cells: s.est_cells,
            cell_size: s.cell_size,
            ndims: s.ndims,
            _pad0: [0; 3],
        };
    }
}
struct StoredEquivArgs<'a0, 'a1> {
    spec: &'a0 CSiftAggSpec,
    cube: &'a1 CSiftPreaggCubeDesc,
    cells: f64,
    bytes: f64,
    uncovered: f64,
    boundary: f64,
    match_frac: f64,
    row_elems: f64,
}
fn stored_equiv(
    StoredEquivArgs {
        spec,
        cube,
        cells,
        bytes,
        uncovered,
        boundary,
        match_frac,
        row_elems,
    }: StoredEquivArgs<'_, '_>,
) -> f64 {
    unsafe {
        let row_work = sift_preagg_elem_raw_budget(1, match_frac, row_elems);
        let mut has_dist = false;
        for j in 0..(spec.naggs.max(0) as usize) {
            let k = (*spec.agg.add(j)).kind;
            if k == SAGG_COUNT_DISTINCT || k == SAGG_SUM_DISTINCT {
                has_dist = true;
            }
        }
        let per_cell = sift_preagg_elem_cube_per_cell(cube, has_dist);
        stored_equiv_rows_calc(
            cells,
            bytes,
            uncovered,
            boundary,
            per_cell,
            row_work,
            BLCKSZ as f64,
        )
    }
}
#[inline]
fn cm_row_elems(cm: &SiftPreaggCubeMeta) -> f64 {
    if cm.elem_count > 0 && cm.member_row_count > 0 {
        (cm.elem_count as f64) / (cm.member_row_count as f64)
    } else {
        0.0
    }
}
unsafe fn refuse_cand(
    cand: &CSiftRefusalCandidate,
    why: u32,
    relname: *const core::ffi::c_char,
    of_shape: bool,
    err: &mut SiftErrBuf,
) {
    unsafe { refuse_preagg_cand(cand, why, relname, of_shape, err) };
}
struct PriceMatchedCubeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    index: *mut HostRel,
    facts: &'a0 PreaggCostMemo,
    def: &'a1 CSiftPreaggIndexSpec,
    scaled: &'a2 [CSiftPreaggCubeStats; SIFT_PREAGG_MAX_CUBES],
    spec: &'a3 CSiftAggSpec,
    groups: f64,
    rows: f64,
    selectivity: f64,
    prune_share: f64,
    hybrid_used: bool,
    matched_cube: c_int,
    residual_frac: f64,
    cand: &'a4 mut CSiftRefusalCandidate,
    cost: &'a5 mut CSiftDerivedPreaggCost,
    err: *mut SiftErrBuf,
}
unsafe fn price_matched_cube(
    PriceMatchedCubeArgs {
        index,
        facts,
        def,
        scaled,
        spec,
        groups,
        rows,
        selectivity,
        prune_share,
        hybrid_used,
        matched_cube,
        residual_frac,
        cand,
        cost,
        err,
    }: PriceMatchedCubeArgs<'_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let ku = matched_cube as usize;
        let cube = &def.plan.cube[ku];
        let st = &scaled[ku];
        let env = pg_env();
        let pb = price_matched_cube_base(PriceCubeBaseIn {
            rows,
            linked_rows: facts.linked_rows,
            base_rows: facts.base_rows,
            manifest_lag: facts.manifest_lag,
            granule_rows: u64::from(env.gran_rows),
            selectivity,
            residual_frac,
            hybrid_used,
            st_bytes: st.bytes,
            st_est_cells: st.est_cells,
        });
        cand.cube_ordinal = matched_cube;
        cand.linked_ratio = pb.linked_ratio;
        cand.coverage = pb.coverage;
        cost.cube_ordinal = matched_cube;
        cost.linked_ratio = pb.linked_ratio;
        cost.coverage = pb.coverage;
        let ri = pg_rel_info(index, false, err);
        return_on_error!(err);
        if env.serializable && def.granularity != SIFT_PREAGG_GRANULE {
            refuse_cand(cand, AGG_REFUSE_SERIALIZABLE, ri.relname, false, &mut *err);
            return;
        }
        let bnd = if def.granularity == SIFT_PREAGG_GLOBAL as u32 {
            pb.stale_boundary
        } else {
            pb.boundary
        };
        if facts.has_family_meta && matched_cube < c_int::from(facts.family_meta.hdr.ncubes) {
            let cm = &facts.family_meta.cube[ku];
            let rin = SiftPreaggRouteInput {
                selectivity,
                groups,
                uncovered_rows: pb.uncovered + pb.boundary,
                granule_grain: sift_f2_agg::preagg::is_per_granule(def.granularity, !def.lookup_decl.is_null()),
                has_scope: !spec.scope_weights.is_null(),
                has_lookup: !spec.ext.is_null(),
                uncovered_preds: 0,
            };
            let fm_bytes = (cm.stream_bytes as f64) * prune_share * pb.stored_scale;
            let fm_cells =
                ((cm.cell_count as f64) * prune_share * pb.stored_scale).max(pb.est_cells);
            let meta_re = if (cube.flags & SIFT_PCUBE_ELEMENTS) != 0 {
                cm_row_elems(cm)
            } else {
                0.0
            };
            cost.rows = stored_equiv(StoredEquivArgs {
                spec,
                cube,
                cells: if fm_cells > 0.0 { fm_cells } else { groups },
                bytes: fm_bytes,
                uncovered: pb.uncovered,
                boundary: bnd,
                match_frac: selectivity,
                row_elems: if meta_re > 0.0 {
                    meta_re
                } else {
                    SIFT_PREAGG_RAW_ROW_ELEMS
                },
            });
            cost.rank = sift_preagg_cube_route_cost(&*cm, &rin);
        } else {
            cost.rows = stored_equiv(StoredEquivArgs {
                spec,
                cube,
                cells: if pb.est_cells > 0.0 {
                    pb.est_cells
                } else {
                    groups
                },
                bytes: pb.est_bytes,
                uncovered: pb.uncovered,
                boundary: bnd,
                match_frac: selectivity,
                row_elems: SIFT_PREAGG_RAW_ROW_ELEMS,
            });
            cost.rank = sift_preagg_physical_cost(&CSiftPreaggCostInput {
                cube_bytes: pb.est_bytes,
                est_cells: pb.est_cells,
                uncovered_rows: pb.uncovered,
                boundary_rows: pb.boundary,
                fallback_work: 0.0,
                cell_size: st.cell_size,
                ndims: cube.ndims,
            });
        }
        cost.cube = matched_cube;
        if cost.rows >= rows {
            refuse_cand(cand, AGG_REFUSE_COST, ri.relname, false, &mut *err);
        }
    }
}
struct PreaggCostWork {
    local: PreaggCostMemo,
    cost: CSiftDerivedPreaggCost,
    scaled: [CSiftPreaggCubeStats; SIFT_PREAGG_MAX_CUBES],
    cand: CSiftRefusalCandidate,
    covered: bool,
    pre_matched: bool,
    can_prune: bool,
}
unsafe fn init_work(index: *mut HostRel, rows: f64, err: &mut SiftErrBuf) -> PreaggCostWork {
    let ri = unsafe { pg_rel_info(index, false, err) };
    PreaggCostWork {
        local: PreaggCostMemo::default(),
        cost: CSiftDerivedPreaggCost {
            rows,
            rank: 0.0,
            cube: -1,
            cube_ordinal: -1,
            coverage: -1.0,
            linked_ratio: -1.0,
            cost_veto: false,
            shape_veto: false,
            _pad0: [0; 6],
        },
        scaled: [CSiftPreaggCubeStats {
            bytes: 0,
            est_cells: 0.0,
            cell_size: 0,
            ndims: 0,
            _pad0: [0; 3],
        }; SIFT_PREAGG_MAX_CUBES],
        cand: CSiftRefusalCandidate {
            indexoid: ri.oid,
            amoid: ri.am,
            cube_ordinal: -1,
            _pad0: 0,
            coverage: -1.0,
            linked_ratio: -1.0,
        },
        covered: false,
        pre_matched: false,
        can_prune: false,
    }
}
unsafe fn load_ready_scaled(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
    w: &mut PreaggCostWork,
    selectivity: f64,
    route_part: bool,
    err: *mut SiftErrBuf,
) -> Option<PreaggCostMemo> {
    unsafe {
        let facts = cost_facts(heap, index, base, &mut w.local, err);
        if has_err(err) || !facts.ready || facts.definition == 0 {
            return None;
        }
        let def = &*(facts.definition as *const CSiftPreaggIndexSpec);
        w.can_prune = sift_f2_agg::preagg::is_per_granule(
            def.granularity,
            !def.lookup_decl.is_null(),
        )
            || facts.soa_pag2
            || (route_part && def.granularity == SIFT_PREAGG_PART);
        scale_cube_stats(&facts, def, selectivity, w.can_prune, &mut w.scaled);
        Some(facts)
    }
}
struct PrepareAndMatchArgs<'a0> {
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
    spec: *const CSiftAggSpec,
    selectivity: f64,
    is_map: bool,
    w: &'a0 mut PreaggCostWork,
    hybrid_used: *mut bool,
    matched_cube: *mut c_int,
    residual_frac: *mut f64,
    map_cov: *mut CSiftMapCubeCoverage,
    err: *mut SiftErrBuf,
}
unsafe fn prepare_and_match(
    PrepareAndMatchArgs {
        heap,
        index,
        base,
        spec,
        selectivity,
        is_map,
        w,
        hybrid_used,
        matched_cube,
        residual_frac,
        map_cov,
        err,
    }: PrepareAndMatchArgs<'_>,
) -> Option<PreaggCostMemo> {
    unsafe {
        let store = store_open_inner(base.cast(), &mut *err);
        return_on_error!(err, None);
        let def = catalog_definition(
            heap,
            index,
            base.cast(),
            store,
            &mut w.local,
            &mut w.covered,
            err,
        );
        return_on_error!(err, None);
        let ri = pg_rel_info(index, false, err);
        return_on_error!(err, None);
        let refuse_why = |mc: *mut CSiftMapCubeCoverage| -> u32 {
            if is_map && !mc.is_null() && (*mc).refuse != AGG_REFUSE_NONE {
                (*mc).refuse
            } else {
                AGG_REFUSE_DERIVED_SHAPE
            }
        };
        if w.covered && !def.is_null() {
            let ok = if is_map {
                sift_pg_pp_call_c(
                    25,
                    spec.cast_mut().cast(),
                    base.cast(),
                    def.cast_mut().cast(),
                    ptr::null_mut(),
                    (matched_cube.cast::<c_void>()) as usize as u64,
                    crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                        u1: (map_cov.cast::<c_void>()) as usize as u64,
                        err,
                    },
                )
            } else {
                let star_ok = (*spec).ext.is_null()
                    || ((*def).granularity != SIFT_PREAGG_GLOBAL as u32
                        && sift_agg_preagg_star_ok(spec.cast()));
                star_ok
                    && bindable_quals(crate::preagg::core::cost_memo::BindableQualsArgs {
                        heap,
                        index,
                        base: base.cast(),
                        store,
                        spec_in: spec,
                        definition: def,
                        cube_stats: ptr::null(),
                        family_meta: ptr::null(),
                        hybrid_used,
                        matched_cube,
                        residual_frac,
                        err,
                    })
            };
            return_on_error!(err, None);
            if !ok {
                refuse_cand(&w.cand, refuse_why(map_cov), ri.relname, true, &mut *err);
                return None;
            }
            w.pre_matched = true;
        }
        let facts = load_ready_scaled(
            heap,
            index,
            base,
            w,
            selectivity,
            !is_map && !(*spec).route.is_null(),
            err,
        )?;
        let def = &*(facts.definition as *const CSiftPreaggIndexSpec);
        if !is_map && !(*spec).ext.is_null() {
            let star_ok = def.granularity != SIFT_PREAGG_GLOBAL as u32
                && sift_agg_preagg_star_ok(spec.cast());
            if !star_ok {
                refuse_cand(
                    &w.cand,
                    AGG_REFUSE_DERIVED_SHAPE,
                    ri.relname,
                    true,
                    &mut *err,
                );
                return None;
            }
        }
        if w.pre_matched && def.plan.ncubes <= 1 {
            return Some(facts);
        }
        let ok = if is_map {
            sift_pg_pp_call_c(
                25,
                spec.cast_mut().cast(),
                base.cast(),
                ptr::from_ref(def).cast_mut().cast(),
                w.scaled.as_ptr().cast_mut().cast(),
                (matched_cube.cast::<c_void>()) as usize as u64,
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                    u1: (map_cov.cast::<c_void>()) as usize as u64,
                    err,
                },
            )
        } else {
            bindable_quals(crate::preagg::core::cost_memo::BindableQualsArgs {
                heap,
                index,
                base: base.cast(),
                store,
                spec_in: spec,
                definition: def,
                cube_stats: w.scaled.as_ptr(),
                family_meta: if facts.has_family_meta {
                    &facts.family_meta
                } else {
                    ptr::null()
                },
                hybrid_used,
                matched_cube,
                residual_frac,
                err,
            })
        };
        return_on_error!(err, None);
        if ok {
            return Some(facts);
        }
        refuse_cand(&w.cand, refuse_why(map_cov), ri.relname, true, &mut *err);
        None
    }
}
pub(crate) struct DerivedPreaggListCostInnerArgs {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut HostRel,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) spec: *const CSiftAggSpec,
    pub(crate) groups: f64,
    pub(crate) rows: f64,
    pub(crate) selectivity: f64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn derived_preagg_list_cost_inner(
    DerivedPreaggListCostInnerArgs {
        root,
        rel,
        heap,
        index,
        base,
        spec,
        groups,
        rows,
        selectivity,
        err,
    }: DerivedPreaggListCostInnerArgs,
) -> CSiftDerivedPreaggCost {
    unsafe {
        let mut w = init_work(index, rows, &mut *err);
        return_on_error!(err, w.cost);
        let Some(facts) = load_ready_scaled(heap, index, base, &mut w, selectivity, false, err)
        else {
            return w.cost;
        };
        let def = &*(facts.definition as *const CSiftPreaggIndexSpec);
        if def.plan.ncubes <= 0 {
            return w.cost;
        }
        let mut cal_uncov = 0.0;
        let is_mo = sift_preagg_plan_is_month_only(ptr::from_ref(def).cast());
        if is_mo {
            let (ok_d, days) =
                spec_range_days_inner(root.cast(), rel, heap, base.cast(), spec.cast(), &mut *err);
            return_on_error!(err, w.cost);
            if ok_d && days[1] > 0.0 {
                if days[0] <= 0.0 {
                    return w.cost;
                }
                cal_uncov = (1.0 - days[0] / days[1]).max(0.0);
            }
        }
        price_matched_cube(PriceMatchedCubeArgs {
            index,
            facts: &facts,
            def,
            scaled: &w.scaled,
            spec: &*spec,
            groups,
            rows,
            selectivity,
            prune_share: if w.can_prune { 1.0 } else { 0.0 },
            hybrid_used: false,
            matched_cube: 0,
            residual_frac: cal_uncov,
            cand: &mut w.cand,
            cost: &mut w.cost,
            err,
        });
        w.cost
    }
}
pub(crate) struct DerivedPreaggCostInnerArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) spec: &'a0 CSiftAggSpec,
    pub(crate) groups: f64,
    pub(crate) rows: f64,
    pub(crate) selectivity: f64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn derived_preagg_cost_inner(
    DerivedPreaggCostInnerArgs {
        heap,
        index,
        base,
        spec,
        groups,
        rows,
        selectivity,
        err,
    }: DerivedPreaggCostInnerArgs<'_>,
) -> CSiftDerivedPreaggCost {
    unsafe {
        let mut w = init_work(index, rows, &mut *err);
        return_on_error!(err, w.cost);
        let (mut hybrid_used, mut matched_cube, mut residual_frac) = (false, 0, 0.0);
        if let Some(facts) = prepare_and_match(PrepareAndMatchArgs {
            heap,
            index,
            base,
            spec,
            selectivity,
            is_map: false,
            w: &mut w,
            hybrid_used: &mut hybrid_used,
            matched_cube: &mut matched_cube,
            residual_frac: &mut residual_frac,
            map_cov: ptr::null_mut(),
            err,
        }) {
            let def = &*(facts.definition as *const CSiftPreaggIndexSpec);
            price_matched_cube(PriceMatchedCubeArgs {
                index,
                facts: &facts,
                def,
                scaled: &w.scaled,
                spec: &*spec,
                groups,
                rows,
                selectivity,
                prune_share: if w.can_prune { selectivity } else { 1.0 },
                hybrid_used,
                matched_cube,
                residual_frac,
                cand: &mut w.cand,
                cost: &mut w.cost,
                err,
            });
        }
        w.cost
    }
}
unsafe fn qual_node_constrains_leaf(
    q: *const c_void,
    first: *const c_int,
    natt: c_int,
    target_leaf: c_int,
) -> bool {
    if q.is_null() {
        return false;
    }
    unsafe {
        let qv = pg_node_view(q, false);
        if qv.kind == 4 {
            let n = pg_list_len(qv.args.cast());
            if qv.subkind == 0 {
                for i in 0..n {
                    if qual_node_constrains_leaf(
                        pg_list_nth(qv.args.cast(), i),
                        first,
                        natt,
                        target_leaf,
                    ) {
                        return true;
                    }
                }
                return false;
            }
            if qv.subkind == 1 && n > 0 {
                for i in 0..n {
                    if !qual_node_constrains_leaf(
                        pg_list_nth(qv.args.cast(), i),
                        first,
                        natt,
                        target_leaf,
                    ) {
                        return false;
                    }
                }
                return true;
            }
            return false;
        }
        let mut a: *const c_void = ptr::null();
        let mut b: *const c_void = ptr::null();
        if qv.kind == 1 && pg_list_len(qv.args.cast()) == 2 {
            a = pg_list_nth(qv.args.cast(), 0);
            b = pg_list_nth(qv.args.cast(), 1);
        } else if qv.kind == 2 && pg_list_len(qv.args.cast()) == 2 {
            a = pg_list_nth(qv.args.cast(), 0);
        }
        let av = pg_node_view(a, true);
        let bv = pg_node_view(b, true);
        let v = if av.kind == 5 {
            Some(av)
        } else if bv.kind == 5 {
            Some(bv)
        } else {
            None
        };
        v.is_some_and(|vr| {
            vr.subkind > 0 && vr.subkind <= natt && *first.add(vr.subkind as usize) == target_leaf
        })
    }
}
unsafe fn ext_has_lookup_dim(
    spec: *const CSiftAggSpec,
    include_range: bool,
    match_att: Option<(*const c_int, c_int, c_int)>,
) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let ext = (*spec).ext;
        if ext.is_null() {
            return false;
        }
        let er = &*ext;
        for d in 0..(er.ndims.max(0) as usize) {
            let xd = &er.dim[d];
            let mode_ok = matches!(xd.mode, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI)
                || (include_range && xd.mode == SAGG_J_RANGE_SMALL);
            if mode_ok && xd.nkeys > 0 && xd.fsrc[0] == SAGG_SRC_ATTR {
                match match_att {
                    None => return true,
                    Some((first, natt, target_leaf))
                        if xd.fatt[0] > 0
                            && xd.fatt[0] <= natt
                            && *first.add(xd.fatt[0] as usize) == target_leaf =>
                    {
                        return true;
                    }
                    Some(_) => {}
                }
            }
        }
        false
    }
}
unsafe fn map_qual_constrains_leaf(
    spec: *const CSiftAggSpec,
    first: *const c_int,
    natt: c_int,
    target_leaf: c_int,
) -> bool {
    if target_leaf < 0 || first.is_null() || spec.is_null() {
        return false;
    }
    unsafe {
        if ext_has_lookup_dim(spec, true, Some((first, natt, target_leaf))) {
            return true;
        }
        let ext = (*spec).ext;
        if ext.is_null() {
            return false;
        }
        for quals in [
            (*ext).r#where.cast_const(),
            (*spec).vqual.cast_const().cast(),
        ] {
            let n = pg_list_len(quals.cast());
            for i in 0..n {
                if qual_node_constrains_leaf(pg_list_nth(quals.cast(), i), first, natt, target_leaf)
                {
                    return true;
                }
            }
        }
        false
    }
}
unsafe fn map_has_lookup_dim(spec: *const CSiftAggSpec) -> bool {
    unsafe { ext_has_lookup_dim(spec, false, None) }
}
pub(crate) struct DerivedMapPreaggCostInnerArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) spec: &'a0 CSiftAggSpec,
    pub(crate) groups: f64,
    pub(crate) rows: f64,
    pub(crate) selectivity: f64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn derived_map_preagg_cost_inner(
    DerivedMapPreaggCostInnerArgs {
        heap,
        index,
        base,
        spec,
        groups,
        rows,
        selectivity,
        err,
    }: DerivedMapPreaggCostInnerArgs<'_>,
) -> CSiftDerivedPreaggCost {
    unsafe {
        let mut w = init_work(index, rows, &mut *err);
        return_on_error!(err, w.cost);
        let mut map_cov = CSiftMapCubeCoverage {
            dim_direct: true,
            cal_aligned: true,
            _pad0: [0; 2],
            refuse: AGG_REFUSE_NONE,
        };
        let mut matched_cube = -1;
        let Some(facts) = prepare_and_match(PrepareAndMatchArgs {
            heap,
            index,
            base,
            spec,
            selectivity,
            is_map: true,
            w: &mut w,
            hybrid_used: ptr::null_mut(),
            matched_cube: &mut matched_cube,
            residual_frac: ptr::null_mut(),
            map_cov: &mut map_cov,
            err,
        }) else {
            return w.cost;
        };
        let def = &*(facts.definition as *const CSiftPreaggIndexSpec);
        let cube = &def.plan.cube[matched_cube as usize];
        let (mut sc, mut first, mut base_nkey, mut base_keys) =
            (ptr::null(), ptr::null(), 0, ptr::null());
        sift_pg_pp_rel_schema(
            if (*spec).is_table {
                base.cast()
            } else {
                ptr::null_mut()
            },
            base.cast(),
            &mut sc,
            &mut first,
            &mut base_nkey,
            &mut base_keys,
            crate::preagg::core::host::SiftPgPpRelSchemaArgs {
                stale_out: ptr::null_mut(),
                err,
            },
        );
        let bi = pg_rel_info(base, false, err);
        let ri = pg_rel_info(index, false, err);
        return_on_error!(err, w.cost);
        let natt = bi.natts;
        let base_lead = if base_nkey > 0 {
            c_int::from(*base_keys)
        } else {
            -1
        };
        let base_key2 = if base_nkey > 1 {
            c_int::from(*base_keys.add(1))
        } else {
            -1
        };
        let cube_lead = if cube.ndims > 0 {
            c_int::from(cube.dim_leaf[0])
        } else {
            -1
        };
        let base_lead_c = map_qual_constrains_leaf(spec, first, natt, base_lead);
        let can_prune =
            w.can_prune && (base_lead_c || map_qual_constrains_leaf(spec, first, natt, cube_lead));
        let has_lookup = map_has_lookup_dim(spec);
        let has_resid = (cube.flags & SIFT_PCUBE_LIST) == 0
            && !(*spec).ext.is_null()
            && !(*(*spec).ext).resid.is_null();
        let can_prune_key2 = can_prune
            && facts.has_family_meta
            && has_lookup
            && base_lead_c
            && base_key2 >= 0
            && selectivity > 0.0
            && selectivity < 1.0
            && map_qual_constrains_leaf(spec, first, natt, base_key2)
            && sift_agg_preagg_find_dim(cube, base_key2) >= 0;
        let cm =
            if facts.has_family_meta && matched_cube < c_int::from(facts.family_meta.hdr.ncubes) {
                Some(&facts.family_meta.cube[matched_cube as usize])
            } else {
                None
            };
        let ms = compute_map_cost_shares(MapCostShareIn {
            rows,
            base_rows: facts.base_rows,
            base_bytes: facts.base_bytes,
            base_granules: facts.base_granules,
            linked_rows: facts.linked_rows,
            derived_bytes: facts.bytes,
            selectivity,
            key_share: (*spec).key_share,
            can_prune,
            has_lookup,
            can_prune_key2,
            is_granule_grain: sift_f2_agg::preagg::is_per_granule(
                def.granularity,
                !def.lookup_decl.is_null(),
            ),
            has_cm: cm.is_some(),
            cm_cell_count: cm.map_or(0, |c| c.cell_count),
            cm_avg_cells_per_gran: cm.map_or(0, |c| c.avg_cells_per_gran),
            cm_stream_bytes: cm.map_or(0, |c| c.stream_bytes),
            soa_blk_min: SIFT_PAG_SOA_BLK_MIN,
            blcksz: BLCKSZ as u32,
        });
        let cov_frac = if map_cov.dim_direct && map_cov.cal_aligned {
            ms.linked_ratio
        } else {
            0.0
        };
        scale_cube_stats(&facts, def, ms.eff_cell_share, can_prune, &mut w.scaled);
        if has_lookup || has_resid {
            let st_m = &w.scaled[matched_cube as usize];
            let kept_cells = (if let Some(c) = cm {
                (c.cell_count as f64) * ms.cell_prune_share
            } else {
                st_m.est_cells
            })
            .max(ms.min_blk_cells);
            let summary_pages = if cm.is_some() {
                ms.summary_pages
            } else if st_m.bytes > 0 {
                ((st_m.bytes as f64) / (BLCKSZ as f64)).ceil().max(1.0)
            } else {
                0.0
            };
            let meta_re = cm.map_or(0.0, cm_row_elems);
            let row_elems = if meta_re > 0.0 {
                meta_re
            } else {
                SIFT_PREAGG_RAW_ROW_ELEMS
            };
            let raw_row_elems = if has_resid {
                row_elems.min(1.0)
            } else {
                row_elems
            };
            let resid_io_blowup =
                has_resid && ms.raw_scan_pages > 0.0 && summary_pages > ms.raw_scan_pages + 1.0;
            let mut has_dist = false;
            for j in 0..((*spec).naggs.max(0) as usize) {
                if (*(*spec).agg.add(j)).kind == SAGG_COUNT_DISTINCT {
                    has_dist = true;
                }
            }
            let per_cell = sift_preagg_elem_cube_per_cell(cube, has_dist);
            let raw_budget =
                sift_preagg_elem_raw_budget(ms.matched_rows as u64, ms.match_frac, raw_row_elems);
            let cell_work = if !can_prune_key2 && (*spec).key_share > 0.0 && (*spec).key_share < 1.0
            {
                let matched = kept_cells.min(kept_cells * (*spec).key_share);
                matched * per_cell + (kept_cells - matched) * per_cell * 0.28
            } else {
                kept_cells * per_cell
            };
            let exceeds_raw = kept_cells >= 64.0 && raw_budget > 0.0 && cell_work >= raw_budget;
            let total_work = sift_preagg_stored_read_work(summary_pages, cell_work);
            if resid_io_blowup || exceeds_raw || (raw_budget > 0.0 && total_work >= raw_budget) {
                w.cost.cube_ordinal = matched_cube;
                w.cand.cube_ordinal = matched_cube;
                w.cost.cube = matched_cube;
                w.cost.linked_ratio = ms.linked_ratio;
                w.cand.linked_ratio = ms.linked_ratio;
                w.cost.coverage = cov_frac;
                w.cand.coverage = cov_frac;
                w.cost.cost_veto = true;
                refuse_cand(&w.cand, AGG_REFUSE_COST, ri.relname, false, &mut *err);
                return w.cost;
            }
        }
        if !map_cov.cal_aligned {
            w.cost.shape_veto = true;
            refuse_cand(
                &w.cand,
                AGG_REFUSE_DERIVED_SHAPE,
                ri.relname,
                true,
                &mut *err,
            );
            return w.cost;
        }
        price_matched_cube(PriceMatchedCubeArgs {
            index,
            facts: &facts,
            def,
            scaled: &w.scaled,
            spec: &*spec,
            groups,
            rows,
            selectivity,
            prune_share: ms.eff_cell_share,
            hybrid_used: false,
            matched_cube,
            residual_frac: 0.0,
            cand: &mut w.cand,
            cost: &mut w.cost,
            err,
        });
        w.cost.coverage = cov_frac;
        w.cand.coverage = cov_frac;
        w.cost
    }
}
