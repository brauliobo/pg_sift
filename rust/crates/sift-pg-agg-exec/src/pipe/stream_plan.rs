use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::misc::sift_agg_forced;
use crate::abi::pg_leaves::void_ptr;
use crate::common::{pg_alloc_in, pg_run_void};
use crate::guard::opt_slice;
use crate::host::{
    agg_index_col, sift_agg_base_rel_ok, sift_agg_rel_card_view, sift_agg_rel_ordered, sift_agg_rel_owned,
    sift_agg_rel_sorted_by, sift_agg_source_usable, sift_shape_datebin,
};
use crate::pipe::sql_host::{
    sift_sql_pg_cost, stream_add_path, stream_aggregate_fields, stream_bin_fields, stream_group_clauses,
    stream_paths_stageable, stream_plan_path, stream_relation_owned, stream_sort_expression, stream_source_targets,
    stream_variable,
};
use crate::pipe::stream_exec::{CSiftAggStreamSpec, PRIV_AGGS, PRIV_INTS, PRIV_KEYS};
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
    let mut a = SiftCoreBArgs { p0: root.as_ptr().cast(), p1: sgc.as_ptr().cast(), u0: 1, ..Default::default() };
    stream_sort_expression(&mut a)?;
    Ok((unsafe { planner::live(a.p0)? }, a.u0 as u32, a.b0, a.b1))
}
fn stream_bin_of_rs(
    input: &mut CSiftAggInput,
    expr: PgRef<'_, sys::Node>,
) -> Result<Option<(c_int, i64, i64)>, SiftError> {
    let mut a = SiftCoreBArgs { p0: ptr::from_mut(input).cast(), p1: expr.as_ptr().cast(), ..Default::default() };
    stream_bin_fields(&mut a)?;
    match a.i0 {
        1 => {
            let slot = a.i1 as i32;
            let shape = SiftDateBinShape {
                stride_const: true,
                origin_const: true,
                stride_null: a.b0,
                origin_null: a.b1,
                source_ok: !a.p2.is_null(),
                stride: SiftInterval16 { time: a.u0 as i64, day: (a.u1 >> 32) as i32, month: a.u1 as i32 },
                origin: a.u2 as i64,
            };
            let mut bin: SiftDateBin = SiftDateBin::default();
            if unsafe { sift_shape_datebin(&shape, &mut bin) } != 0 {
                return Ok(None);
            }
            Ok(Some((slot, bin.stride_us, bin.origin)))
        }
        2 => {
            let slot = a.i1 as i32;
            let unit_s = unsafe { cstr_or_empty(a.p2.cast::<c_char>()) };
            Ok(date_trunc_fixed_bin(unit_s).map(|(st, orig)| (slot, st, orig)))
        }
        _ => Ok(None),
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
            let mut va =
                SiftCoreBArgs { p0: ptr::from_mut(input).cast(), p1: key.as_ptr().cast(), u0: 1, ..Default::default() };
            stream_variable(&mut va)?;
            let (slot, bin) = if va.b0 {
                (va.i0 as i32, None)
            } else if let Some((slot, stride, origin)) = stream_bin_of_rs(input, key)? {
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
            let mut ai =
                SiftCoreBArgs { p0: agg.as_ptr().cast(), p1: ptr::from_mut(input).cast(), u0: 2, ..Default::default() };
            stream_aggregate_fields(&mut ai)?;
            if !ai.b0 || ai.p0.is_null() {
                return Ok(false);
            }
            let Some(kind) = classify_stream_agg(cstr_or_empty(ai.p0.cast()), ai.b1) else { return Ok(false) };
            let mut filter = -1;
            if !ai.p1.is_null() {
                let existing = opt_slice(spec.filter, spec.nfilters as usize);
                for (idx, &prior) in existing.iter().enumerate() {
                    if crate::abi::pg_leaves::c_try(|| sift_pg_base::pg::server::equal(prior.cast(), ai.p1.cast()))? {
                        filter = idx as i32;
                        break;
                    }
                }
                if filter < 0 {
                    filter = spec.nfilters;
                    *spec.filter.add(filter as usize) = ai.p1;
                    spec.nfilters += 1;
                }
            }
            let ok = if kind as u32 == SAGG_COUNT_STAR {
                state.add_agg_count_star(ai.u0 as u32, ai.i0 as i32, filter)
            } else {
                let slot = ai.i1 as i32;
                if slot < 0 {
                    return Ok(false);
                }
                let col = input.col[slot as usize];
                state.add_agg_unary(kind, ai.u0 as u32, slot, col.r#type, col.typid, i32::from(col.scale), filter)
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
        for (i, bin) in state.bins.iter().enumerate() {
            spec.bin.add(i).write(CStreamBinSpec::from(bin));
        }
        for (i, val) in state.vals.iter().enumerate() {
            spec.val.add(i).write(CStreamValSpec::from(val));
        }
        for (i, agg) in state.aggs.iter().enumerate() {
            spec.agg.add(i).write(CStreamAggSpec::from(agg));
        }
    }
    Ok(true)
}

fn stream_try_source_rs<'a>(
    p: &StreamPathContext<'a>,
    src: &CSiftAggRelSource,
    groups: PgListRef<'a, sys::SortGroupClause>,
) -> Result<(), SiftError> {
    let mut keys = PgListBuf::<PgRef<'_, sys::Node>>::new_in(unsafe { McxtRef::from_raw(ptr::null_mut()) });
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
                let col = unsafe { agg_index_col(src.ix, att) };
                all_vars = col >= 0;
                var_atts[idx] = col + 1;
            }
        }
    }
    let keys = keys.into_list();
    if all_vars && !unsafe { sift_agg_rel_sorted_by(src.reloid, src.is_table, var_atts.as_ptr(), groups.len() as i32) }
    {
        return Ok(());
    }
    let mut tq = SiftCoreBArgs {
        p0: p.rel.as_ptr().cast(),
        p1: p.out.as_ptr().cast(),
        p2: p.extra,
        p3: keys.as_ptr().cast(),
        u0: u64::from(src.reloid),
        b0: src.is_table,
        ..SiftCoreBArgs::default()
    };
    stream_source_targets(&mut tq)?;
    if !tq.b0 {
        return Ok(());
    }
    let priv_list = tq.p0;
    let quals = tq.p1;
    let scan_tlist = tq.p2;
    let mut in_data = src.input;
    let mut spec = CSiftAggStreamSpec::default();
    // Both input records mirror SiftAggInput. The vector type is signed in the relation source.
    let (private, input) =
        unsafe { (PgListRef::from_raw(priv_list.cast()), &mut *ptr::from_mut(&mut in_data).cast::<CSiftAggInput>()) };
    if !build_stream_spec(private, input, &mut spec)? {
        return Ok(());
    }
    let nkeys = spec.nkeys.max(0) as usize;
    let mut atts = vec![0i32; nkeys.max(1)];
    for (i, slot) in atts.iter_mut().enumerate().take(nkeys) {
        let kslot = unsafe { *spec.key_slot.add(i) } as usize;
        *slot = c_int::from(in_data.col[kslot].attno);
    }
    if !unsafe { sift_agg_rel_sorted_by(src.reloid, src.is_table, atts.as_ptr(), spec.nkeys) } {
        return Ok(());
    }
    let view = if src.is_table { ptr::null() } else { unsafe { sift_agg_rel_card_view(src.reloid, false) } };
    let mut costs = [0.0f64; 8];
    let (mut valid, mut parallel, mut exact) = (false, false, 0.0);
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            sift_sql_pg_cost(
                p.root.as_ptr().cast(),
                p.rel.as_ptr().cast(),
                void_ptr(src as *const CSiftAggRelSource),
                (&raw mut spec).cast(),
                (&raw mut in_data).cast(),
                quals,
                scan_tlist,
                costs.as_mut_ptr(),
                view.cast_mut().cast(),
                p.extra,
                keys.as_ptr().cast(),
                &mut valid,
                &mut parallel,
                &mut exact,
            )
        })?;
    }
    if !valid {
        return Ok(());
    }
    let (startup, total) = compute_stream_costs(costs[0], costs[1], costs[2], costs[3], costs[4], costs[5]);
    let naggs = spec.naggs.max(0) as usize;
    let nvals = spec.nvals.max(0) as usize;
    let aggs: Vec<StreamAggSpec> = unsafe { opt_slice(spec.agg, naggs) }.iter().map(StreamAggSpec::from).collect();
    let vals: Vec<StreamValSpec> = unsafe { opt_slice(spec.val, nvals) }.iter().map(StreamValSpec::from).collect();
    let par_safe = stream_is_parallel_safe(parallel, exact != 0.0, &aggs, &vals);
    let mut add = SiftCoreBArgs {
        p0: p.root.as_ptr().cast(),
        p1: p.out.as_ptr().cast(),
        p2: priv_list,
        d0: sift_agg_forced(startup),
        d1: sift_agg_forced(total),
        u0: costs[3].to_bits(),
        b1: par_safe,
        ..SiftCoreBArgs::default()
    };
    stream_add_path(&mut add)
}
pub unsafe extern "C" fn sift_agg_stream_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_run_void(|| unsafe {
        if stage != pg_layout().upperrel_group_agg {
            return Ok(());
        }
        let mut a = SiftCoreBArgs { p0: root.cast(), p1: input_rel.cast(), u0: 2, ..Default::default() };
        stream_group_clauses(&mut a)?;
        if !a.b0 || !sift_agg_base_rel_ok(root, input_rel) {
            return Ok(());
        }
        let groups = PgListRef::<sys::SortGroupClause>::from_raw(a.p0.cast());
        let plan_root = planner::live(root)?;
        let input = planner::live::<sys::RelOptInfo, _>(input_rel)?;
        if input.reloptkind() == sys::RelOptKind::RELOPT_BASEREL {
            let relid = input.relid();
            let entry = planner::live::<sys::PlannerInfo, _>(root)?.rte(relid);
            let table = entry.filter(|entry| entry.rtekind() == sys::RTEKind::RTE_RELATION).map(|entry| entry.relid());
            if let Some(table) = table.filter(|&table| sift_agg_rel_owned(table, true)) {
                let mut chk = SiftCoreBArgs { p0: input_rel.cast(), u0: 5, ..SiftCoreBArgs::default() };
                stream_relation_owned(&mut chk)?;
                if !chk.b0 {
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
        let mut chk =
            SiftCoreBArgs { p0: root.cast(), p1: output_rel.cast(), i0: i64::from(stage), u0: 3, ..Default::default() };
        stream_paths_stageable(&mut chk)?;
        if !chk.b0 {
            return Ok(());
        }
        let mut count = 0;
        let sources =
            crate::abi::pg_leaves::c_try(|| crate::host::sift_agg_rel_sources_alloc(root, input_rel, &mut count))?;
        let plan = StreamPathContext {
            root: plan_root,
            rel: planner::live(input_rel)?,
            out: planner::live(output_rel)?,
            extra,
        };
        for src in opt_slice(sources, count.max(0) as usize) {
            if sift_agg_source_usable(src) && sift_agg_rel_ordered(src.reloid, src.is_table) {
                stream_try_source_rs(&plan, src, groups)?;
            }
        }
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_stream_plan_path_rs(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        let mut a = SiftCoreBArgs { p0: root.cast(), p1: best, p2: tlist.cast(), ..SiftCoreBArgs::default() };
        stream_plan_path(&mut a)?;
        out = a.p0;
        Ok(())
    });
    out
}
