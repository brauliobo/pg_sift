use crate::hooks::{
    SiftRsUnPairsCostArgs, SiftRsUnRereadCostArgs, agg_col_same, sift_agg_unnest_group_of, sift_rs_un_key_leaf,
    sift_rs_un_native_map_cost, sift_rs_un_pairs_cost, sift_rs_un_reread_cost,
};
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    AGG_REFUSE_COST, JOIN_INNER, RELOPT_BASEREL, RTE_FUNCTION, SAGG_SRC_ATTR, SIFT_CSTAT_HAS_NDV, SIFT_FUSED_MAX_ARMS,
    distinct_fusable, kind_distinct,
};
use crate::plan::common::pg_call;
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT, SIFT_OPEN_OPS};
use crate::plan::cost::model::sift_card_mean;
use crate::plan::unnest::exists::plan::unnest_tests_beside_inner;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{UNNEST_TAG_SAOP as TAG_SAOP, lappend, list_member_ptr, node_inspect, pg_globals};
use crate::plan::unnest::host_plan::{
    extra_having, fact_ok, for_each_source_plan, plan_add_path, rel_card_view, safety_flag, simple_rel,
};
use crate::plan::unnest::jsonb::unnest_rte_joined_inner;
use crate::plan::unnest::jsonb_seed::unnest_seed_inner;
use crate::plan::unnest::plan::{SIFT_COL_ARRLEN_LANES, UNNEST_FLOOR_ROWS, join_kind, unnest_ready_inner};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_OSA;
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLT_VARLENA};
use sift_abi::{HostPlannerInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{borrow::PgSet, planner::live};
fn quals_of(quals: NodeOpt<'_>, params: bool) -> Result<*mut PgNode, SiftError> {
    let mut out = ptr::null_mut();
    for ri_ptr in crate::plan::unnest::host::list_ptrs(quals.as_ptr()) {
        let ri = node_inspect(ri_ptr)?;
        if safety_flag(3, ri.ptrs[0].cast_const().cast(), ptr::null(), 0)? == params {
            out = lappend(out, ri_ptr)?;
        }
    }
    Ok(out)
}
unsafe fn lengths_leaf(p: &CAggPlan) -> Result<c_int, SiftError> {
    unsafe {
        let e = &(*p.xseed).elem;
        if e.image != 0 {
            let d = &(&*p.leaves.schema).cols()[e.group_leaf as usize];
            let is_head =
                d.col_type == SIFT_COLT_VARLENA && d.lanes == SIFT_COL_ARRLEN_LANES && (d.flags & SIFT_COLD_SHAPE) == 0;
            return Ok(if is_head { e.group_leaf + 1 } else { -1 });
        }
        if e.group_leaf >= 0 || p.leaves.schema.is_null() {
            Ok(e.group_leaf)
        } else {
            Ok(sift_agg_unnest_group_of(&p.leaves, e.attno, ptr::null()))
        }
    }
}
pub(crate) unsafe fn elems_per_row(p: &CAggPlan) -> Result<f64, SiftError> {
    unsafe {
        let v = rel_card_view(p.relid, p.is_table)?;
        let gl = lengths_leaf(p)?;
        if v.is_null() || gl < 0 || (gl as u32) >= (*v).ncols {
            return Ok(-1.0);
        }
        if let Some(ensure) = (*v).ensure_col {
            ensure(v, gl as u32);
        }
        let view = &*v;
        let cs = &crate::guard::opt_slice(view.cols, view.ncols as usize)[gl as usize];
        if cs.total_rows > 0 {
            Ok(sift_card_mean(cs) * (1.0 - (cs.null_rows as f64) / (cs.total_rows as f64)))
        } else {
            Ok(-1.0)
        }
    }
}
pub unsafe fn unnest_rows_inner(p: &CAggPlan, input_rows: f64) -> Result<f64, SiftError> {
    unsafe {
        let per_row = if !p.elem_rel.is_null() && p.series_rel.is_null() { elems_per_row(p)? } else { -1.0 };
        if per_row < 0.0 {
            return Ok(input_rows);
        }
        let etuples = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.f64s[1];
        if etuples <= 0.0 {
            return Ok(input_rows);
        }
        let semi = p.xseed.as_ref().is_some_and(|x| x.elem.semi);
        let raw = (if semi { input_rows } else { input_rows / etuples }) * per_row;
        crate::plan::host::pg::clamp_rows(raw)
    }
}
pub(crate) unsafe fn unnest_floor_groups_impl(p: &CAggPlan, input_rows: f64) -> Result<f64, SiftError> {
    // SAFETY: caller provides a live `CAggPlan` with valid `xseed` and `spec.key`.
    unsafe {
        let v = rel_card_view(p.relid, p.is_table)?;
        let per_row = if !p.xseed.is_null() && !p.elem_rel.is_null() { elems_per_row(p)? } else { -1.0 };
        let rel_rows = crate::plan::unnest::host::rel_paths(p.rel.cast())?.f64s[0];
        let scan = rel_rows * per_row;
        if v.is_null()
            || per_row < 0.0
            || p.spec.sets.count() > 0
            || input_rows > UNNEST_FLOOR_ROWS
            || scan <= input_rows
        {
            return Ok(-1.0);
        }
        let ix_oid = if !p.index.is_null() {
            let mut ir = requests::PathInfo::default();
            ir.arg0 = p.index.cast();
            ir.execute()?.u32s[0]
        } else {
            0
        };
        let mut nd = 1.0f64;
        let spec = &p.spec;
        let view = &*v;
        let stats = crate::guard::opt_slice(view.cols, view.ncols as usize);
        for k in &*spec.keys {
            let idx_leaf = if k.src == SAGG_SRC_ATTR && ix_oid != 0 {
                let mut lr = requests::PlanOutput::default();
                lr.i32s[0] = 10;
                lr.u32s[0] = ix_oid;
                lr.i32s[1] = k.attno - 1;
                lr.execute()?.u64s[0] as i32
            } else {
                -1
            };
            let leaf = sift_rs_un_key_leaf(k, &(*p.xseed).elem, idx_leaf);
            let Some(cs) = stats.get(leaf as usize) else {
                return Ok(-1.0);
            };
            if (cs.flags & SIFT_CSTAT_HAS_NDV) == 0 {
                return Ok(-1.0);
            }
            nd *= cs.ndv_est.max(1.0);
        }
        Ok((input_rows * scan).sqrt().min(nd).max(1.0))
    }
}
unsafe fn unheld_rows(p: &CAggPlan) -> Result<f64, SiftError> {
    unsafe {
        let v = rel_card_view(p.relid, p.is_table)?;
        let e = &(*p.xseed).elem;
        let mut rows = 0.0f64;
        if let Some(view) = v.as_ref() {
            let stats = crate::guard::opt_slice(view.cols, view.ncols as usize);
            for c in -1..e.ncols {
                let leaf = if c < 0 { e.group_leaf } else { e.col_leaf[c as usize] };
                if let Some(stat) = stats.get(leaf as usize) {
                    rows = rows.max(stat.unheld_rows as f64);
                }
            }
        }
        Ok(rows.min(super::host::rel_paths(p.rel.cast())?.f64s[0]))
    }
}
pub unsafe fn unnest_read_share_inner(p: &mut CAggPlan, join_rows: f64) -> Result<f64, SiftError> {
    let tuples = crate::plan::unnest::host::rel_paths(p.rel.cast())?.f64s[1];
    let mut gr = requests::PlanOutput::default();
    gr.i32s[0] = 8;
    gr.arg0 = ptr::from_mut(p).cast();
    gr.f64s[2] = join_rows;
    let go = gr.execute()?;
    Ok((go.f64s[0] / tuples.max(1.0)).min(1.0).min(go.f64s[1]))
}
pub unsafe fn unnest_pairs_cost_inner(p: &mut CAggPlan, in_rows: f64) -> Result<f64, SiftError> {
    unsafe {
        let rel_i = crate::plan::unnest::host::rel_paths(p.rel.cast())?;

        let guess = crate::plan::host::pg::clauselist_selectivity(
            p.root.cast(),
            quals_of(PgRef::from_raw(rel_i.arg3), true)?,
            0,
            i64::from(JOIN_INNER),
            ptr::null_mut(),
        )?;
        let unnest_rows = unnest_rows_inner(p, in_rows)?;
        let read = unnest_read_share_inner(p, in_rows)?;
        let mut res_qual = 0.0f64;
        for ri_ptr in crate::plan::unnest::host::list_ptrs(rel_i.arg3) {
            if !list_member_ptr(PgRef::from_raw(p.key_quals.cast()), PgRef::from_raw(ri_ptr))? {
                let cl = node_inspect(ri_ptr)?.ptrs[0];
                let cn = node_inspect(cl.cast_const().cast())?;
                if cn.tag == TAG_SAOP && cn.i32s[0] == 0 {
                    res_qual += crate::plan::host::pg::qual_cost(cl.cast(), p.root.cast(), 0)?.per_tuple;
                }
            }
        }
        let spec = &p.spec;
        let mut heavy = 0i32;
        let mut fused_cols = 0i32;
        if spec.keys.count() > 0 {
            let aggs = &*spec.calls;
            for (j, a) in aggs.iter().enumerate() {
                if distinct_fusable(a) {
                    let mut same = 0i32;
                    for pa in &aggs[..j] {
                        if distinct_fusable(pa) && agg_col_same(&pa.arg, &a.arg) {
                            same += 1;
                        }
                    }
                    if same % SIFT_FUSED_MAX_ARMS == 0 {
                        fused_cols += 1;
                    }
                } else if kind_distinct(a.kind) || a.kind == SAGG_OSA {
                    heavy += 1;
                }
            }
        }
        let (cpu_op, cpu_tup, _, _, _) = pg_globals()?;
        let has_elem = !p.elem_rel.is_null();
        let (elem_tuples, elem_rows, fn_total) = if has_elem {
            let ei = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?;
            let mut pr = requests::PathRows::default();
            pr.arg0 = ei.arg6;
            let fc = pr.execute()?.f64s[0];
            (ei.f64s[1], ei.f64s[0], fc)
        } else {
            (0.0, 0.0, 0.0)
        };
        let gl = if has_elem { (*p.xseed).elem.group_leaf } else { -1 };
        let uh = if gl >= 0 { unheld_rows(p)? } else { 0.0 };
        let mut fcr = requests::PlanOutput::default();
        fcr.i32s[0] = 6;
        fcr.i32s[1] = i32::from(p.is_table);
        let fetch_c = fcr.execute()?.f64s[0];
        let reread = if has_elem {
            sift_rs_un_reread_cost(SiftRsUnRereadCostArgs {
                group_leaf: gl,
                unheld_rows: uh,
                heap_rows: p.heap_rows,
                rel_tuples: rel_i.f64s[1],
                rel_rows: rel_i.f64s[0],
                fetch_cost: fetch_c,
                fn_total_cost: fn_total,
                elem_rows,
                cpu_tuple_cost: cpu_tup,
            })
        } else {
            0.0
        };
        Ok(sift_rs_un_pairs_cost(SiftRsUnPairsCostArgs {
            has_elem_rel: has_elem,
            elem_tuples,
            input_rows: in_rows,
            has_dims: p.xseed.as_ref().is_some_and(|x| x.ndims > 0),
            rel_rows: rel_i.f64s[0],
            rel_tuples: rel_i.f64s[1],
            guess,
            unnest_rows,
            read_share: read,
            res_qual,
            heavy: heavy + fused_cols,
            cpu_operator_cost: cpu_op,
            reread_cost_val: reread,
        }))
    }
}
pub(crate) unsafe fn unnest_native_wins_impl(p: &CAggPlan, startup_cost: f64) -> Result<bool, SiftError> {
    // SAFETY: caller provides a live `CAggPlan` with valid PG planner handles.
    unsafe {
        let map = p.xseed.as_ref().is_some_and(|x| matches!(x.elem.r#fn, SAGG_E_EACH | SAGG_E_EACH_TEXT));
        let per_row = if map { elems_per_row(p)? } else { -1.0 };
        if per_row < 0.0 {
            return Ok(false);
        }
        let all_base = crate::plan::unnest::host::planner_info(PgRef::from_raw(p.root.cast()))?.arg3;
        if PgSet::from_raw(all_base.cast()).iter().take(3).count() != 2 {
            return Ok(false);
        }
        let rel_i = crate::plan::unnest::host::rel_paths(p.rel.cast())?;
        if rel_i.arg6.is_null() {
            return Ok(false);
        }
        let mut cpr = requests::PathRows::default();
        cpr.arg0 = rel_i.arg6;
        if cpr.execute()?.u64s[0] != 0 {
            return Ok(false);
        }
        let v = rel_card_view(p.relid, p.is_table)?;
        let open_pages = 1.0 + if !v.is_null() { ((*v).nfiles as f64).max(1.0) } else { 1.0 };
        let spc_random = crate::plan::host::pg::page_costs(u64::from(rel_i.u32s[0]))?.random;
        let mut nrr = requests::PlanOutput::default();
        nrr.i32s[0] = 7;
        nrr.arg0 = p.root.cast();
        nrr.arg1 = p.rel.cast();
        let native_read = nrr.execute()?.f64s[0];
        let ecp = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.arg6;
        let mut epr = requests::PathRows::default();
        epr.arg0 = ecp;
        let elem_total = epr.execute()?.f64s[0];
        let (cpu_op, cpu_tup, _, _, _) = pg_globals()?;
        let cost = sift_rs_un_native_map_cost(native_read, rel_i.f64s[0], elem_total, per_row, cpu_tup, cpu_op);
        if cost < startup_cost + open_pages * spc_random {
            let mut ref_r = requests::PricePlan::default();
            ref_r.i32s[0] = 3;
            ref_r.u32s[0] = AGG_REFUSE_COST;
            ref_r.arg0 = c"single".as_ptr() as *mut PgNode;
            ref_r.arg1 =
                c"a btree read of the few cached fact rows and the pairs of their maps costs less than opening the scan"
                    .as_ptr() as *mut PgNode;
            ref_r.f64s[0] = 0.0;
            ref_r.f64s[1] = -1.0;
            ref_r.execute()?;
            return Ok(true);
        }
        Ok(false)
    }
}
unsafe fn try_fact(
    root: PlanRootOpt<'_>,
    input_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    fact: NodeOpt<'_>,
    elem_rel: NodeOpt<'_>,
    extra: NodeOpt<'_>,
    group_exprs: NodeOpt<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if !fact_ok(root, fact)? {
            return Ok(());
        }
        let mut rte = CSiftAggElemRte::default();
        let planner = live::<sift_pg_sys::pg::PlannerInfo, _>(root.as_ptr())?;
        let elem = live::<sift_pg_sys::pg::RelOptInfo, _>(elem_rel.as_ptr())?;
        if !elem.joininfo().is_empty()
            || !unnest_rte_joined_inner(planner.node(), live(fact.as_ptr())?, elem.node(), &mut rte)?
        {
            return Ok(());
        }

        let Some(left) = join_kind(planner, elem.relid()) else { return Ok(()) };
        let having = extra_having(extra)?;
        let in_rows = crate::plan::unnest::host::rel_paths(input_rel.as_ptr().cast())?.f64s[0];
        for_each_source_plan(
            root,
            fact.as_ptr(),
            PgRef::from_raw(input_rel.as_ptr().cast()),
            PgRef::from_raw(output_rel.as_ptr().cast()),
            |_| Ok(true),
            |p, _s_i, _rel| {
                if unnest_seed_inner(p, elem_rel, &rte, left)? {
                    p.check_path_avg = p.has_float8_paths_bounded();
                    unnest_tests_beside_inner(p, &rte, PgRef::from_raw(output_rel.as_ptr().cast()), extra, None)?;
                    let cr = requests::PlanAction {
                        arg0: ptr::from_mut(p).cast(),
                        arg1: extra.as_ptr(),
                        arg2: group_exprs.as_ptr(),
                        ..Default::default()
                    };
                    if cr.execute(18)?.u64s[0] != 0 && unnest_ready_inner(p)? {
                        let pc = unnest_pairs_cost_inner(p, in_rows)?;
                        plan_add_path(p, group_exprs, PgRef::from_raw(having), 0.0, pc, in_rows)?;
                    }
                }
                Ok(true)
            },
        )
    }
}
pub unsafe fn sift_agg_unnest_apply_rel(
    root: *mut HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte_ptr: *mut sift_pg_sys::pg::RangeTblEntry,
) {
    unsafe {
        pg_call(|| {
            let rte = node_inspect(rte_ptr.cast())?;
            let ri = crate::plan::unnest::host::rel_paths(rel.cast())?;
            let pi = crate::plan::unnest::host::planner_info(PgRef::from_raw(root.cast()))?;
            if rte.i32s[0] != RTE_FUNCTION
                || rte.i32s[5] == 0
                || ri.i32s[1] != RELOPT_BASEREL
                || !ri.arg3.is_null()
                || PgSet::from_raw(pi.arg3.cast()).iter().take(3).count() != 2
            {
                return Ok(());
            }
            let mut lateral = PgSet::from_raw(ri.arg1.cast()).iter();
            let (Some(fact), None) = (lateral.next(), lateral.next()) else { return Ok(()) };
            let fact_rti = fact as i32;
            if fact_rti <= 0 || fact_rti >= pi.i32s[0] {
                return Ok(());
            }
            let fact = crate::plan::unnest::host::planner_rel(PgRef::from_raw(root.cast()), 0, fact_rti)?.arg0;
            if fact.is_null() {
                return Ok(());
            }
            let fi = crate::plan::unnest::host::rel_paths(fact)?;
            if fi.i32s[1] != RELOPT_BASEREL || fi.arg3.is_null() || fi.arg6.is_null() {
                return Ok(());
            }
            let mut cpr = requests::PathRows::default();
            cpr.arg0 = fi.arg6;
            if cpr.execute()?.u64s[0] != 0 {
                return Ok(());
            }
            let (cpu_op, _, _, _, _) = pg_globals()?;
            let mut nrr = requests::PlanOutput::default();
            nrr.i32s[0] = 7;
            nrr.arg0 = root.cast();
            nrr.arg1 = fact;
            if nrr.execute()?.f64s[0] >= SIFT_OPEN_OPS * cpu_op
                || !fact_ok(PgRef::from_raw(root), PgRef::from_raw(fact))?
            {
                return Ok(());
            }
            let mut erte = CSiftAggElemRte::default();
            if !unnest_rte_joined_inner(live(root)?, live(fact)?, live(rel)?, &mut erte)?
                || (erte.r#fn != SAGG_E_EACH && erte.r#fn != SAGG_E_EACH_TEXT)
            {
                return Ok(());
            }
            for_each_source_plan(
                PgRef::from_raw(root),
                fact,
                None,
                None,
                |_| Ok(true),
                |p, _s_i, _srel| {
                    let per_row = if unnest_seed_inner(p, PgRef::from_raw(rel.cast()), &erte, false)? {
                        elems_per_row(p)?
                    } else {
                        -1.0
                    };
                    if per_row > 0.0 && per_row < ri.f64s[0] {
                        let clamped = crate::plan::host::pg::clamp_rows(per_row)?;
                        let mut wr = requests::SetRows::default();
                        wr.arg0 = rel.cast();
                        wr.f64s[0] = clamped;
                        wr.execute()?;
                        for item in crate::plan::unnest::host::list_ptrs(ri.arg7) {
                            let mut pwr = requests::PathRows::default();
                            pwr.arg0 = item;
                            pwr.i32s[0] = 1;
                            pwr.f64s[0] = clamped;
                            pwr.execute()?;
                        }
                        return Ok(false);
                    }
                    Ok(true)
                },
            )
        });
    }
}
pub(crate) unsafe fn unnest_upper_paths_impl(
    root: PlanRootOpt<'_>,
    input_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    extra: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let qr =
        requests::PlanAction { arg0: root.as_ptr().cast(), arg1: output_rel.as_ptr().cast(), ..Default::default() };
    if qr.execute(21)?.u64s[0] == 0 {
        return Ok(());
    }
    let base =
        requests::PlanAction { arg0: root.as_ptr().cast(), arg1: input_rel.as_ptr().cast(), ..Default::default() }
            .execute(22)?
            .arg0;
    // SAFETY: Action 22 returns the base relation set of the live planner.
    let mut it = unsafe { PgSet::from_raw(base.cast()) }.iter();
    let (Some(a), Some(b), None) = (it.next(), it.next(), it.next()) else { return Ok(()) };
    let mut gr = requests::PlanAction::default();
    gr.arg0 = root.as_ptr().cast();
    let group_exprs = gr.execute(23)?.arg0;
    let rel_a = simple_rel(root, a as i32)?;
    let rel_b = simple_rel(root, b as i32)?;
    unsafe {
        try_fact(
            root,
            input_rel,
            output_rel,
            PgRef::from_raw(rel_a),
            PgRef::from_raw(rel_b),
            extra,
            PgRef::from_raw(group_exprs),
        )?;
        try_fact(
            root,
            input_rel,
            output_rel,
            PgRef::from_raw(rel_b),
            PgRef::from_raw(rel_a),
            extra,
            PgRef::from_raw(group_exprs),
        )?;
    }
    Ok(())
}
