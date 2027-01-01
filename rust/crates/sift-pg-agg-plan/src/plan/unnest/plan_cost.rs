use crate::hooks::{
    SiftRsUnPairsCostArgs, SiftRsUnRereadCostArgs, agg_col_same, sift_agg_unnest_group_of, sift_rs_un_key_leaf,
    sift_rs_un_native_map_cost, sift_rs_un_pairs_cost, sift_rs_un_reread_cost,
};
use crate::ile::safety::node_has_extern_param_impl;
use crate::ile::util::rel_card_leaf_impl;
use crate::ile::util::with_card_view;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    AGG_REFUSE_COST, JOIN_INNER, SAGG_SRC_ATTR, SIFT_CSTAT_HAS_NDV, SIFT_FUSED_MAX_ARMS, distinct_fusable,
    kind_distinct,
};
use crate::plan::common::pg_call;
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT, SIFT_OPEN_OPS};
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::fields::*;
use crate::plan::host::inspect;
use crate::plan::host::pg::RelationPaths;
use crate::plan::ir::emit_cost::{plan_bound_scan, plan_read_share};
use crate::plan::pb::core::CardStatsExt;
use crate::plan::pb::core::{group_exprs_of_rs, plan_base_relids_rs, plan_query_ok_rs};
use crate::plan::pb::read::{native_read_cost_rs, sift_agg_fetch_cost};
use crate::plan::pb::refuse;
use crate::plan::rewrites::plan::compile_on;
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::exists::plan::unnest_tests_beside_inner;
use crate::plan::unnest::host::{TAG_SAOP, lappend, list_member_ptr, list_ptrs, node_inspect, pg_globals};
use crate::plan::unnest::host_plan::{extra_having, fact_ok, for_each_source_plan, plan_add_path};
use crate::plan::unnest::jsonb::unnest_rte_joined_inner;
use crate::plan::unnest::jsonb_seed::unnest_seed_inner;
use crate::plan::unnest::plan::{SIFT_COL_ARRLEN_LANES, UNNEST_FLOOR_ROWS, join_kind, unnest_ready_inner};
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::SAGG_OSA;
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLT_VARLENA};
use sift_cost::card_stats::card_mean;
use sift_host::SiftError;
use sift_pg_agg_exec::par::path::read_rows;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;
fn quals_of<'un>(quals: NodeOpt<'un>, params: bool) -> PlanResult<NodeOpt<'un>> {
    let mut out = ptr::null_mut();
    for ri_ptr in list_ptrs(quals.as_ptr()) {
        let ri = node_inspect(unsafe { PgRef::from_raw(ri_ptr) })?;
        if node_has_extern_param_impl(crate::pg::planner_node(&ri.ptrs[0].cast()))? == params {
            out = lappend(out, ri_ptr)?;
        }
    }
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(crate) struct UnnestStats<'a>(&'a CAggPlan);
impl<'a> UnnestStats<'a> {
    /// The plan's relations, seed and leaf schema must remain live during estimation.
    pub(crate) unsafe fn new(plan: &'a CAggPlan) -> Self {
        Self(plan)
    }
    fn lengths_leaf(&self) -> PlanResult<c_int> {
        let p = self.0;
        unsafe {
            let e = &p.seed().ok_or_else(|| SiftError::invariant("missing unnest seed"))?.elem;
            if e.image != 0 {
                let schema = p.leaves.schema.as_ref().ok_or_else(|| SiftError::invariant("missing unnest schema"))?;
                let d = &schema.cols()[e.group_leaf as usize];
                let is_head = d.col_type == SIFT_COLT_VARLENA
                    && d.lanes == SIFT_COL_ARRLEN_LANES
                    && (d.flags & SIFT_COLD_SHAPE) == 0;
                return Ok(if is_head { e.group_leaf + 1 } else { -1 });
            }
            if e.group_leaf >= 0 || p.leaves.schema.is_null() {
                Ok(e.group_leaf)
            } else {
                Ok(sift_agg_unnest_group_of(&p.leaves, e.attno, ptr::null()))
            }
        }
    }
    pub(crate) fn elems_per_row(&self) -> PlanResult<f64> {
        let p = self.0;
        unsafe {
            with_card_view(p.relid, p.is_table, |view| {
                let v = view.as_ptr();
                let gl = self.lengths_leaf()?;
                if v.is_null() || gl < 0 || (gl as u32) >= (*v).ncols {
                    return Ok(-1.0);
                }
                if let Some(ensure) = (*v).ensure_col {
                    ensure(v, gl as u32);
                }
                let view = &*v;
                let cs = &crate::guard::opt_slice(view.cols, view.ncols as usize)[gl as usize];
                if cs.total_rows > 0 {
                    Ok(card_mean(cs).unwrap_or(-1.0) * (1.0 - (cs.null_rows as f64) / (cs.total_rows as f64)))
                } else {
                    Ok(-1.0)
                }
            })
        }
    }
    pub(crate) fn rows(&self, input_rows: f64) -> PlanResult<f64> {
        let p = self.0;
        let inputs = p.inputs();
        let Some(element) = inputs.element.filter(|_| !inputs.series) else { return Ok(input_rows) };
        let per_row = self.elems_per_row()?;
        let tuples = element.tuples();
        if per_row < 0.0 || tuples <= 0.0 {
            return Ok(input_rows);
        }
        let semi = p.seed().is_some_and(|x| x.elem.semi);
        crate::plan::host::pg::clamp_rows((if semi { input_rows } else { input_rows / tuples }) * per_row)
    }
    pub(crate) fn floor_groups(&self, input_rows: f64) -> PlanResult<f64> {
        let p = self.0;
        let inputs = p.inputs();
        // Card stats open the store, so the first path of a session sees a cached open.
        with_card_view(p.relid, p.is_table, |view| {
            let Some(seed) = p.seed().filter(|_| inputs.element.is_some()) else { return Ok(-1.0) };
            let v = view.as_ptr();
            let per_row = self.elems_per_row()?;
            let rel_rows = inputs.base.ok_or_else(|| SiftError::invariant("missing unnest relation"))?.rows();
            let scan = rel_rows * per_row;
            if v.is_null()
                || per_row < 0.0
                || p.spec.sets.count() > 0
                || input_rows > UNNEST_FLOOR_ROWS
                || scan <= input_rows
            {
                return Ok(-1.0);
            }
            let ix_oid = inputs.source_index.map_or(0, |index| index.indexoid());
            let mut nd = 1.0f64;
            let spec = &p.spec;
            let stats = unsafe { crate::guard::opt_slice((*v).cols, (*v).ncols as usize) };
            for k in &*spec.keys {
                let idx_leaf =
                    if k.src == SAGG_SRC_ATTR && ix_oid != 0 { rel_card_leaf_impl(ix_oid, k.attno - 1)? } else { -1 };
                let leaf = sift_rs_un_key_leaf(k, &seed.elem, idx_leaf);
                let Some(cs) = stats.get(leaf as usize) else { return Ok(-1.0) };
                if (cs.flags & SIFT_CSTAT_HAS_NDV) == 0 {
                    return Ok(-1.0);
                }
                nd *= cs.ndv_est.max(1.0);
            }
            Ok((input_rows * scan).sqrt().min(nd).max(1.0))
        })
    }
    fn unheld_rows(&self) -> PlanResult<f64> {
        let p = self.0;
        unsafe {
            with_card_view(p.relid, p.is_table, |view| {
                let v = view.as_ptr();
                let e = &p.seed().ok_or_else(|| SiftError::invariant("missing unnest seed"))?.elem;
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
                Ok(rows.min(p.inputs().base.ok_or_else(|| SiftError::invariant("missing unnest relation"))?.rows()))
            })
        }
    }
}
pub unsafe fn unnest_read_share_inner(p: &mut CAggPlan, join_rows: f64) -> PlanResult<f64> {
    let tuples = p.inputs().base.ok_or_else(|| SiftError::invariant("missing unnest relation"))?.tuples();
    let scan = plan_bound_scan(p)?.map_or(ptr::null(), |price| price.as_ptr().cast_const());
    let mut pg_rows = 0.0;
    // SAFETY: the plan holds its live planner root and relation, and `scan` is its price.
    let rows = unsafe { read_rows(p.root, p.rel.cast(), &p.spec, scan, &mut pg_rows, false) }?;
    Ok((rows / tuples.max(1.0)).min(1.0).min(plan_read_share(p, join_rows)))
}
pub unsafe fn unnest_pairs_cost_inner(p: &mut CAggPlan, in_rows: f64) -> PlanResult<f64> {
    unsafe {
        let rel_i = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.rel.cast()))?;

        let guess = crate::plan::host::pg::clauselist_selectivity(
            p.root.cast(),
            quals_of(PgRef::from_raw(rel_i.arg3), true)?.as_ptr(),
            0,
            i64::from(JOIN_INNER),
            ptr::null_mut(),
        )?;
        let unnest_rows = UnnestStats::new(p).rows(in_rows)?;
        let read = unnest_read_share_inner(p, in_rows)?;
        let mut res_qual = 0.0f64;
        for ri_ptr in list_ptrs(rel_i.arg3) {
            if !list_member_ptr(PgRef::from_raw(p.key_quals.cast()), PgRef::from_raw(ri_ptr))? {
                let cl = node_inspect(PgRef::from_raw(ri_ptr))?.ptrs[0];
                let cn = node_inspect(PgRef::from_raw(cl.cast_const().cast()))?;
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
            let ei = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?;
            let fc = path_total_cost(PgRef::from_raw(ei.arg6));
            (ei.f64s[1], ei.f64s[0], fc)
        } else {
            (0.0, 0.0, 0.0)
        };
        let gl = if has_elem { (*p.xseed).elem.group_leaf } else { -1 };
        let uh = if gl >= 0 { UnnestStats::new(p).unheld_rows()? } else { 0.0 };
        let fetch_c = sift_agg_fetch_cost(p.is_table);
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
pub(crate) unsafe fn unnest_native_wins_impl(p: &CAggPlan, startup_cost: f64) -> PlanResult<bool> {
    // SAFETY: caller provides a live `CAggPlan` with valid PG planner handles.
    unsafe {
        let map = p.xseed.as_ref().is_some_and(|x| matches!(x.elem.r#fn, SAGG_E_EACH | SAGG_E_EACH_TEXT));
        let per_row = if map { UnnestStats::new(p).elems_per_row()? } else { -1.0 };
        if per_row < 0.0 {
            return Ok(false);
        }
        let all_base = crate::plan::unnest::host::planner_info(PgRef::from_raw(p.root.cast()))?.arg3;
        if PgSet::from_raw(all_base.cast()).iter().take(3).count() != 2 {
            return Ok(false);
        }
        let rel_i = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.rel.cast()))?;
        if rel_i.arg6.is_null() {
            return Ok(false);
        }
        if inspect::disabled(crate::pg::required_node(&rel_i.arg6)?) != 0 {
            return Ok(false);
        }
        let open_pages = with_card_view(p.relid, p.is_table, |view| {
            Ok(1.0 + view.map_or(0.0, |v| (v.get().nfiles as f64).max(1.0)))
        })?;

        let spc_random = crate::plan::host::pg::page_costs(u64::from(rel_i.u32s[0]))?.random;
        let native_read = native_read_cost_rs(p.inputs().planner, sift_pg_base::pg::planner::live(p.rel)?)?;
        let ecp = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.arg6;
        let elem_total = path_total_cost(PgRef::from_raw(ecp));
        let (cpu_op, cpu_tup, _, _, _) = pg_globals()?;
        let cost = sift_rs_un_native_map_cost(native_read, rel_i.f64s[0], elem_total, per_row, cpu_tup, cpu_op);
        if cost < startup_cost + open_pages * spc_random {
            let why =
                "a btree read of the few cached fact rows and the pairs of their maps costs less than opening the scan";
            refuse::agg_refuse_rs("single", AGG_REFUSE_COST, Some(why), 0.0, -1.0)?;
            return Ok(true);
        }
        Ok(false)
    }
}
fn path_total_cost(path: NodeOpt<'_>) -> f64 {
    f64::from_bits(fd_get(path.as_ptr(), FD_PATH_TOTAL_COST))
}
unsafe fn try_fact(
    planner: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    fact: PgRef<'_, sys::RelOptInfo>,
    elem: PgRef<'_, sys::RelOptInfo>,
    extra: NodeOpt<'_>,
    group_exprs: NodeOpt<'_>,
) -> PlanResult<()> {
    unsafe {
        let root = crate::plan::pb::host_ref(Some(planner));
        if !fact_ok(root, crate::pg::opt_abi(Some(fact)))? {
            return Ok(());
        }
        let mut rte = CSiftAggElemRte::default();
        if !elem.joininfo().is_empty() || !unnest_rte_joined_inner(planner.node(), fact.node(), elem.node(), &mut rte)?
        {
            return Ok(());
        }

        let Some(left) = join_kind(planner, elem.relid()) else { return Ok(()) };
        let having = extra_having(extra)?;
        let in_rows = input_rel.rows();
        for_each_source_plan(
            root,
            PgRef::from_raw(fact.as_ptr().cast()),
            crate::plan::pb::host_ref(Some(input_rel)),
            crate::pg::opt_abi(Some(output_rel)),
            |_| Ok(true),
            |p, _s_i, _rel| {
                if unnest_seed_inner(p, crate::pg::opt_abi(Some(elem)), &rte, left)? {
                    p.check_path_avg = p.has_float8_paths_bounded();
                    unnest_tests_beside_inner(p, &rte, crate::pg::opt_abi(Some(output_rel)), extra, None)?;
                    if compile_on(p, extra, group_exprs)? && unnest_ready_inner(p)? {
                        let pc = unnest_pairs_cost_inner(p, in_rows)?;
                        plan_add_path(p, group_exprs, having, 0.0, pc, in_rows)?;
                    }
                }
                Ok(true)
            },
        )
    }
}
pub fn sift_agg_unnest_apply_rel(
    planner: PgRef<'_, sys::PlannerInfo>,
    relation: PgRef<'_, sys::RelOptInfo>,
    rte: PgRef<'_, sys::RangeTblEntry>,
) {
    pg_call(|| {
        if rte.rtekind() != sys::RTEKind::RTE_FUNCTION
            || !rte.lateral()
            || relation.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
            || !relation.baserestrictinfo().is_empty()
            || planner.all_baserels().iter().take(3).count() != 2
        {
            return Ok(());
        }
        let mut lateral = relation.lateral_relids().iter();
        let (Some(rti), None) = (lateral.next(), lateral.next()) else { return Ok(()) };
        let Some(base) = planner.rel(rti) else { return Ok(()) };
        if base.reloptkind() != sys::RelOptKind::RELOPT_BASEREL || base.baserestrictinfo().is_empty() {
            return Ok(());
        }
        let Some(path) = base.cheapest_total_path() else { return Ok(()) };
        let fact = base.as_ptr().cast::<PgNode>();
        if inspect::disabled(path) != 0 {
            return Ok(());
        }
        let (cpu_op, _, _, _, _) = pg_globals()?;
        if native_read_cost_rs(Some(planner), base)? >= SIFT_OPEN_OPS * cpu_op
            || !fact_ok(crate::plan::pb::host_ref(Some(planner)), crate::pg::opt_abi(Some(base)))?
        {
            return Ok(());
        }
        let mut erte = CSiftAggElemRte::default();
        if !unnest_rte_joined_inner(planner.node(), base.node(), relation.node(), &mut erte)?
            || (erte.r#fn != SAGG_E_EACH && erte.r#fn != SAGG_E_EACH_TEXT)
        {
            return Ok(());
        }
        for_each_source_plan(
            crate::plan::pb::host_ref(Some(planner)),
            unsafe { PgRef::from_raw(fact) },
            None,
            None,
            |_| Ok(true),
            |p, _s_i, _srel| {
                // SAFETY: the source plan and its seed live throughout this callback.
                let per_row = unsafe {
                    if unnest_seed_inner(p, crate::pg::opt_abi(Some(relation)), &erte, false)? {
                        UnnestStats::new(p).elems_per_row()?
                    } else {
                        -1.0
                    }
                };
                if per_row > 0.0 && per_row < relation.rows() {
                    let clamped = crate::plan::host::pg::clamp_rows(per_row)?;
                    sift_pg_base::pg::planner::set_rows(relation, clamped);
                    fd_set(relation.as_ptr().cast(), FD_RELOPTINFO_TUPLES, clamped.to_bits());
                    for item in RelationPaths::new(relation).paths().of::<sys::Path>() {
                        sift_pg_base::pg::planner::set_path_rows(item, clamped);
                    }
                    return Ok(false);
                }
                Ok(true)
            },
        )
    });
}
pub(crate) unsafe fn unnest_upper_paths_impl(
    root: PlanRootOpt<'_>,
    input_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    extra: NodeOpt<'_>,
) -> PlanResult<()> {
    if !plan_query_ok_rs(root, crate::plan::pb::host_ref(Some(output_rel)))? {
        return Ok(());
    }
    let base = plan_base_relids_rs(root, crate::plan::pb::host_ref(Some(input_rel)))?;
    let mut it = base.iter();
    let (Some(a), Some(b), None) = (it.next(), it.next(), it.next()) else { return Ok(()) };
    let group_exprs = group_exprs_of_rs(root)?;
    let Some(planner) = crate::plan::pb::sys_ref(root) else { return Ok(()) };
    let (Some(left), Some(right)) = (planner.rel(a), planner.rel(b)) else { return Ok(()) };
    // SAFETY: the group expressions and both relations belong to the current hook.
    let expressions = unsafe { PgRef::from_raw(group_exprs.as_ptr().cast()) };
    for (fact, elem) in [(left, right), (right, left)] {
        unsafe { try_fact(planner, input_rel, output_rel, fact, elem, extra, expressions)? };
    }
    Ok(())
}
