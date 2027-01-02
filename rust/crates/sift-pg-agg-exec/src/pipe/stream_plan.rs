use crate::abi::misc::sift_agg_forced;
use sift_pg_base::pg::borrow::PgRefOpt;

use crate::common::{pg_alloc_in, pg_run_void};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{
    agg_index_col, sift_agg_base_rel_ok, sift_agg_rel_card_view, sift_agg_rel_ordered, sift_agg_rel_owned,
    sift_agg_rel_sorted_by, sift_agg_source_usable, sift_shape_datebin,
};
use crate::pipe::stream_exec::{CSiftAggStreamSpec, PRIV_AGGS, PRIV_INTS, PRIV_KEYS};
use crate::pipe::stream_host::{
    PgNodeRef, stream_add_path, stream_aggregate_fields, stream_bin_fields, stream_group_clauses,
    stream_paths_stageable, stream_plan_path, stream_relation_owned, stream_relation_sources, stream_sort_expression,
    stream_source_cost, stream_source_targets, stream_variable,
};
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::ir_shape_refuse::{SiftDateBin, SiftDateBinShape, SiftInterval16};
use crate::shared::plan::node_stream::{CStreamAggSpec, CStreamBinSpec, CStreamValSpec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_agg_vexpr::stream::{
    StreamAggSpec, StreamSpecState, StreamValSpec, classify_stream_agg, compute_stream_costs, date_trunc_fixed_bin,
    stream_is_parallel_safe,
};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::guard::write_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner;
use sift_pg_base::pg::{McxtOps, McxtRef, build::PgListBuf};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg as sys;
struct StreamPathContext<'a> {
    root: PgRef<'a, sift_abi::HostPlannerInfo>,
    rel: PgRef<'a, sift_abi::HostRelOptInfo>,
    out: PgRef<'a, sift_abi::HostRelOptInfo>,
    extra: *mut c_void,
}
fn sgc_expr<'a>(
    root: PgRef<'a, sift_abi::HostPlannerInfo>,
    sgc: PgRef<'a, sys::SortGroupClause>,
) -> Result<(PgRef<'a, sys::Node>, u32, bool, bool), SiftError> {
    unsafe {
        let (node, eq, desc, nulls) = stream_sort_expression(root, planner::live(sgc.as_ptr())?)?;
        let node = node.ok_or_else(|| SiftError::invariant("missing sort expression"))?;
        Ok((planner::live(node.as_ptr())?, eq, desc, nulls))
    }
}
fn stream_bin_of_rs(in_data: &mut CSiftAggInput, expr: PgNodeRef<'_>) -> Result<Option<(c_int, i64, i64)>, SiftError> {
    let b = stream_bin_fields(in_data, expr)?;
    unsafe {
        match b.kind {
            1 => {
                let shape = SiftDateBinShape {
                    stride_const: true,
                    origin_const: true,
                    stride_null: b.stride_null,
                    origin_null: b.origin_null,
                    source_ok: b.detail.is_some(),
                    stride: SiftInterval16 { time: b.time, day: b.day, month: b.month },
                    origin: b.origin,
                };
                let mut bin = SiftDateBin::default();
                if sift_shape_datebin(&shape, &mut bin) != 0 {
                    return Ok(None);
                }
                Ok(Some((b.slot, bin.stride_us, bin.origin)))
            }
            2 => {
                let unit_s = b.detail.map_or("", |d| cstr_or_empty(d.as_ptr().cast::<c_char>()));
                Ok(date_trunc_fixed_bin(unit_s).map(|(st, orig)| (b.slot, st, orig)))
            }
            _ => Ok(None),
        }
    }
}
pub(super) fn build_stream_spec(
    private: PgListRef<'_, sys::Node>,
    input: &mut CSiftAggInput,
    spec: &mut CSiftAggStreamSpec,
) -> Result<bool, SiftError> {
    let Some(ints) = private.get(PRIV_INTS).and_then(|n| n.cells::<c_int>()) else {
        return Ok(false);
    };
    *spec = CSiftAggStreamSpec {
        indexoid: ints.get(0).unwrap_or_default() as u32,
        rti: ints.get(1).unwrap_or_default() as u32,
        ..Default::default()
    };
    let Some(keys) = private.get(PRIV_KEYS).and_then(PgRef::list) else { return Ok(false) };
    let Some(aggs) = private.get(PRIV_AGGS).and_then(PgRef::list) else { return Ok(false) };
    if keys.is_empty() || aggs.is_empty() {
        return Ok(false);
    }
    let mut state = StreamSpecState::default();
    unsafe {
        let (nk, na) = (keys.len(), aggs.len());
        spec.key_slot = pg_alloc_in(ptr::null_mut(), nk, 0, false)?;
        spec.key_typid = pg_alloc_in(ptr::null_mut(), nk, 0, false)?;
        spec.bin = pg_alloc_in(ptr::null_mut(), nk, 0, false)?;
        spec.filter = pg_alloc_in(ptr::null_mut(), na, 0, false)?;
        spec.val = pg_alloc_in(ptr::null_mut(), na, core::mem::align_of::<CStreamValSpec>(), false)?;
        spec.agg = pg_alloc_in(ptr::null_mut(), na, 0, false)?;
        for key in keys.iter() {
            let Some(key) = key else { return Ok(false) };
            let (is_var, slot) = stream_variable(input, planner::live(key.as_ptr())?)?;
            let (slot, bin) = if is_var {
                (slot, None)
            } else if let Some((slot, stride, origin)) = stream_bin_of_rs(input, planner::live(key.as_ptr())?)? {
                (slot, Some((stride, origin)))
            } else {
                return Ok(false);
            };
            if slot < 0 || !state.add_key(slot, input.col[slot as usize].r#type, key.expr_type()?, bin) {
                return Ok(false);
            }
        }
        if !state.bins_valid() {
            return Ok(false);
        }
        for agg in aggs.iter() {
            let Some(agg) = agg.and_then(|n| n.cast::<sys::Aggref>()) else { return Ok(false) };
            let ai = stream_aggregate_fields(planner::live(agg.as_ptr())?, input)?;
            let Some(name) = ai.name.filter(|_| ai.valid) else { return Ok(false) };
            let Some(kind) = classify_stream_agg(name.to_str().unwrap_or(""), ai.star) else { return Ok(false) };
            let mut filter = -1;
            if let Some(expr) = ai.filter {
                let existing = opt_slice(spec.filter, spec.nfilters as usize);
                for (idx, &prior) in existing.iter().enumerate() {
                    if crate::abi::pg_leaves::c_try(|| {
                        sift_pg_base::pg::server::equal(prior.cast(), expr.as_ptr().cast())
                    })? {
                        filter = idx as i32;
                        break;
                    }
                }
                if filter < 0 {
                    filter = spec.nfilters;
                    opt_slice_mut(spec.filter, na)[filter as usize] = expr.as_ptr();
                    spec.nfilters += 1;
                }
            }
            let ok = if kind as u32 == SAGG_COUNT_STAR {
                state.add_agg_count_star(ai.typid, ai.count, filter)
            } else {
                let slot = ai.slot;
                if slot < 0 {
                    return Ok(false);
                }
                let col = input.col[slot as usize];
                state.add_agg_unary(kind, ai.typid, slot, col.r#type, col.typid, i32::from(col.scale), filter)
            };
            if !ok {
                return Ok(false);
            }
        }
        spec.nkeys = state.key_slots.len() as i32;
        spec.nbins = state.bins.len() as i32;
        spec.nvals = state.vals.len() as i32;
        spec.naggs = state.aggs.len() as i32;
        write_slice(spec.key_slot, &state.key_slots);
        write_slice(spec.key_typid, &state.key_typids);
        for (dst, bin) in
            opt_slice_mut(spec.bin.cast::<core::mem::MaybeUninit<_>>(), state.bins.len()).iter_mut().zip(&state.bins)
        {
            dst.write(CStreamBinSpec::from(bin));
        }
        for (dst, val) in
            opt_slice_mut(spec.val.cast::<core::mem::MaybeUninit<_>>(), state.vals.len()).iter_mut().zip(&state.vals)
        {
            dst.write(CStreamValSpec::from(val));
        }
        for (dst, agg) in
            opt_slice_mut(spec.agg.cast::<core::mem::MaybeUninit<_>>(), state.aggs.len()).iter_mut().zip(&state.aggs)
        {
            dst.write(CStreamAggSpec::from(agg));
        }
    }
    Ok(true)
}

fn stream_try_source_rs<'a>(
    p: &StreamPathContext<'a>,
    src: &CSiftAggRelSource,
    groups: PgListRef<'a, sys::SortGroupClause>,
) -> Result<(), SiftError> {
    unsafe {
        let mut keys = PgListBuf::<PgRef<'_, sys::Node>>::new_in(McxtRef::from_raw(ptr::null_mut()));
        let mut var_atts = [0i32; 16];
        let mut all_vars = groups.len() <= var_atts.len();
        for (idx, sgc) in groups.iter().enumerate() {
            let Some(sgc) = sgc else { return Ok(()) };
            let (e, eqop, desc, nulls_first) = sgc_expr(p.root, sgc)?;
            let var = e.cast::<sys::Var>();
            if (var.is_none() && e.tag() != sys::NodeTag::T_FuncExpr) || eqop == 0 || desc || nulls_first {
                return Ok(());
            }
            keys.push(Some(e))?;
            if all_vars {
                let Some(var) = var.filter(|v| v.varno() as u32 == src.scan_relid && v.varattno() > 0) else {
                    all_vars = false;
                    continue;
                };
                let att = var.varattno();
                if src.is_table {
                    var_atts[idx] = i32::from(att);
                } else {
                    let col = agg_index_col(src.ix, att);
                    all_vars = col >= 0;
                    var_atts[idx] = col + 1;
                }
            }
        }
        let keys = keys.into_list();
        if all_vars && !sift_agg_rel_sorted_by(src.reloid, src.is_table, var_atts.as_ptr(), groups.len() as i32) {
            return Ok(());
        }
        let extra = PgRef::from_raw(p.extra);
        let keys_ref = PgListRef::from_raw(keys.as_ptr().cast());
        let Some((priv_list, quals, scan_tlist)) =
            stream_source_targets(p.rel, p.out, extra, keys_ref, src.reloid, src.is_table)?
        else {
            return Ok(());
        };
        let mut in_data = src.input;
        let mut spec = CSiftAggStreamSpec::default();
        // Both input records mirror SiftAggInput. The vector type is signed in the relation source.
        let (private, input) =
            (PgListRef::from_raw(priv_list.as_ptr().cast()), &mut *ptr::from_mut(&mut in_data).cast::<CSiftAggInput>());
        if !build_stream_spec(private, input, &mut spec)? {
            return Ok(());
        }
        let nkeys = spec.nkeys.max(0) as usize;
        let mut atts = vec![0i32; nkeys.max(1)];
        let key_slots = opt_slice(spec.key_slot, nkeys);
        for (slot, &kslot) in atts.iter_mut().zip(key_slots) {
            *slot = c_int::from(in_data.col[kslot as usize].attno);
        }
        if !sift_agg_rel_sorted_by(src.reloid, src.is_table, atts.as_ptr(), spec.nkeys) {
            return Ok(());
        }
        let view = if src.is_table { None } else { PgRef::from_raw(sift_agg_rel_card_view(src.reloid, false).cast()) };
        let mut costs = [0.0f64; 8];
        let Some((parallel, exact)) = stream_source_cost(
            p.root,
            p.rel,
            src,
            &mut spec,
            &mut in_data,
            quals,
            scan_tlist,
            &mut costs,
            view,
            extra,
            keys_ref,
        )?
        else {
            return Ok(());
        };
        let (startup, total) = compute_stream_costs(costs[0], costs[1], costs[2], costs[3], costs[4], costs[5]);
        let naggs = spec.naggs.max(0) as usize;
        let nvals = spec.nvals.max(0) as usize;
        let aggs: Vec<StreamAggSpec> = opt_slice(spec.agg, naggs).iter().map(StreamAggSpec::from).collect();
        let vals: Vec<StreamValSpec> = opt_slice(spec.val, nvals).iter().map(StreamValSpec::from).collect();
        let par_safe = stream_is_parallel_safe(parallel, exact, &aggs, &vals);
        stream_add_path(p.root, p.out, priv_list, sift_agg_forced(startup), sift_agg_forced(total), costs[3], par_safe)
    }
}
pub extern "C" fn sift_agg_stream_upper_paths(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    stage: c_int,
    input_rel: Option<PgRef<'_, sift_abi::HostRelOptInfo>>,
    output_rel: Option<PgRef<'_, sift_abi::HostRelOptInfo>>,
    extra: Option<PgRef<'_, c_void>>,
) {
    let (root, input_rel, output_rel, extra) = (root.as_ptr(), input_rel.as_ptr(), output_rel.as_ptr(), extra.as_ptr());
    pg_run_void(|| unsafe {
        if stage != pg_layout().upperrel_group_agg {
            return Ok(());
        }
        let plan_root = planner::live(root)?;
        let (groups, enabled) = stream_group_clauses(plan_root)?;
        if !enabled || !sift_agg_base_rel_ok(root, input_rel) {
            return Ok(());
        }
        let groups = PgListRef::<sys::SortGroupClause>::from_raw(groups.as_ptr().cast());
        let input = planner::live::<sys::RelOptInfo, _>(input_rel)?;
        if input.reloptkind() == sys::RelOptKind::RELOPT_BASEREL {
            let relid = input.relid();
            let entry = planner::live::<sys::PlannerInfo, _>(root)?.rte(relid);
            let table = entry.filter(|entry| entry.rtekind() == sys::RTEKind::RTE_RELATION).map(|entry| entry.relid());
            if let Some(table) = table.filter(|&table| sift_agg_rel_owned(table, true)) {
                if !stream_relation_owned(planner::live(input_rel)?)? {
                    if !sift_agg_rel_ordered(table, true) {
                        return Ok(());
                    }
                    if groups.len() <= 16 {
                        let mut va = [0i32; 16];
                        let mut nv = 0usize;
                        let mut av = true;
                        for sgc in groups.iter() {
                            let Some(sgc) = sgc else { return Ok(()) };
                            let (e, _, _, _) = sgc_expr(plan_root, sgc)?;
                            if let Some(var) = e.cast::<sys::Var>()
                                && var.varno() as u32 == relid
                                && var.varattno() > 0
                            {
                                va[nv] = i32::from(var.varattno());
                                nv += 1;
                                continue;
                            }
                            av = false;
                            break;
                        }
                        if av && !sift_agg_rel_sorted_by(table, true, va.as_ptr(), nv as i32) {
                            return Ok(());
                        }
                    }
                }
            }
        }
        if !stream_paths_stageable(plan_root, stage, planner::live(output_rel)?)? {
            return Ok(());
        }
        let sources = stream_relation_sources(plan_root, planner::live(input_rel)?)?;
        let plan = StreamPathContext {
            root: plan_root,
            rel: planner::live(input_rel)?,
            out: planner::live(output_rel)?,
            extra,
        };
        for src in sources {
            if sift_agg_source_usable(src)? && sift_agg_rel_ordered(src.reloid, src.is_table) {
                stream_try_source_rs(&plan, src, groups)?;
            }
        }
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_stream_plan_path_rs(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    _rel: Option<PgRef<'_, c_void>>,
    best: Option<PgRef<'_, c_void>>,
    tlist: Option<PgRef<'_, sift_abi::PgList>>,
    _clauses: Option<PgRef<'_, c_void>>,
    _custom_plans: Option<PgRef<'_, c_void>>,
) -> *mut c_void {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        let (Some(root_ref), Some(best_ref)) = (root, best) else {
            return Ok(ptr::null_mut());
        };
        stream_plan_path(root_ref, best_ref, PgListRef::from_raw(tlist.as_ptr().cast()))
            .map(|plan| plan.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
    })
}
