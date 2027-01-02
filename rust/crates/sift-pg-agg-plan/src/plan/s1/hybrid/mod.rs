#[cfg(feature = "host-pg")]
pub mod custom_scan;
#[cfg(feature = "host-pg")]
pub mod exec;
use super::{op_d, op_e, u2p};
use crate::hooks::{
    scan_limit, score_exprs, sift_agg_par_distinct_why, sift_agg_par_fit_workers, sift_agg_par_participants,
    sift_col_rel, sift_is_score_expr, sift_iter_end, sift_iter_next, sift_par_estimate, sift_plan_bind,
    sift_plan_bind_bridge, sift_plan_dir_version, sift_plan_docs, sift_plan_est_postings, sift_query_estimate,
    sift_rank_end, sift_state_close, sift_state_query, sift_store_ops_may_own, sorted_by_score, store_ops_for_oid,
    vis_begin, vis_end,
};
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::pg::{NodeOpt, planner_node};
use crate::plan::fields::{child, field, set_fields};
use crate::plan::host::client::{list_ptr, node_tags, read};
use crate::plan::host::externs::sift_ap_s1_cb;
use crate::plan::host::inlines::pack;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{invoke, pg, snapshot};
use crate::plan::par::coord::sift_agg_par_count_distinct;
use crate::plan::pb::exports::card::sift_agg_index_prune;
use crate::plan::pb::exports::sift_hybrid_par_can_parallel;
use crate::plan::rewrites::path_build::sift_agg_add_path;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{create_gather_path, sift_vis_nblocks};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
fn s1_cb_node(id: u32) -> NodeOpt<'static> {
    super::opt_nodes!(unsafe { sift_ap_s1_cb(id) })[0]
}
fn par_count_distinct(sp: NodeOpt<'_>) -> bool {
    unsafe { sift_agg_par_count_distinct(sp.as_ptr().cast()) != 0 }
}
fn scratch_node<'a>(slot: NodeOpt<'a>) -> NodeOpt<'a> {
    super::opt_nodes!(unsafe { *slot?.as_ptr().cast::<*mut PgNode>() })[0]
}
pub fn hyb_scratch_ptrs<'pg>(sc: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 5], SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p[3] = [sc.as_ptr()], i = [9]);
    let r = op_d(11, ap)?;
    Ok(super::opt_nodes!(r.plan.cast(), r.input.cast(), r.expression.cast(), r.target.cast(), r.relation.cast()))
}
fn agg_spec<'a, T>(sp: Option<PgRef<'a, T>>) -> &'a sift_pg_base::abi::agg_types::CSiftAggSpec {
    unsafe { &*sp.as_ptr().cast() }
}
fn store_hybrid_ops<'a>(
    ops: NodeOpt<'a>,
) -> Option<(&'a sift_pg_agg_exec::abi::win_topn::CSiftStoreOps, &'a sift_pg_agg_exec::abi::spec::CSiftHybridOps)> {
    unsafe {
        ops.as_ptr()
            .cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
            .as_ref()
            .and_then(|ops| Some((ops, ops.hybrid.as_ref()?)))
    }
}
fn hyb_serves(oid: u32) -> Result<bool, SiftError> {
    let ops = super::opt_nodes!(store_ops_for_oid(oid, false)?.cast_mut().cast())[0];
    Ok(store_hybrid_ops(ops).is_some_and(|(_, hy)| hy.scan.is_some() && hy.fold_begin.is_some()))
}
pub fn store_ops_may_own(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let index = crate::plan::fields::required::<pg_type::IndexOptInfo>(a0)?;
    let pred = !index.indpred().is_empty();
    let usable = !pred || index.pred_ok();
    let hyp = index.hypothetical();
    let am = index.relam();
    let oid = index.indexoid();
    let nc = index.ncolumns();
    let nkc = index.nkeycolumns();
    let ik = index.indexkeys() as u64;
    let opf = index.opfamily() as u64;
    let cand = usable && !hyp && sift_store_ops_may_own(am, false) && hyb_serves(oid)?;
    let ti = u64::from(crate::ile::periodic_text::text_index_ok(am, hyp, usable)?);
    Ok((
        u64::from(oid) | ((nc as u32 as u64) << 32),
        ti | (u64::from(cand) << 1)
            | (u64::from(am == 403 && !pred) << 2)
            | (u64::from(pred) << 3)
            | ((nkc as u32 as u64) << 32),
        ik,
        opf,
    ))
}
pub fn volatile(a0: NodeOpt<'_>, a1: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    let value: Result<*mut PgNode, SiftError> = {
        let cl = child!(a0, RestrictInfo, clause).as_ptr();
        let pc = u64::from(field!(a0, RestrictInfo, pseudoconstant));
        let vol = pg::ast_volatile(cl)?;
        let is_or = pg::ast_is_or(cl);
        ap.plan = cl.cast();
        ap.value = a1;
        ap.kind = 0;
        let has_sc = op_d(11, ap)?.action;
        out[1] = pc | (vol << 1) | (is_or << 2) | (has_sc << 3);
        out[2] = if is_or != 0 {
            crate::plan::host::client::list_length(child!(&cl, BoolExpr, args).as_ptr().cast())
        } else {
            0
        };
        Ok(cl)
    };
    out[0] = (value?) as usize as u64;
    Ok((out[0], out[1], out[2]))
}
pub fn const_isnull(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    if a2.is_none() {
        return Ok(0);
    }
    if node_tags(a2.as_ptr(), false).1 == 7 && read::const_isnull(planner_node(&a2.as_ptr())) != 0 {
        return Ok(0);
    }
    Ok(u64::from(
        pg::ast_has_vars(a2.as_ptr())? == 0
            && pg::ast_volatile(a2.as_ptr())? == 0
            && pg::ast_subplans(a2.as_ptr())? == 0,
    ))
}
pub fn mutable(a2: NodeOpt<'_>, a3: u64) -> Result<u64, SiftError> {
    if pg::ast_mutable(a2)? != 0 {
        return Ok(1);
    }
    Ok(super::star_plan_op(11, [a2, None, None, None, None], [a3, 0], 0)?.action)
}
pub fn rte_relid(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let rid = read::rte_relid(planner_node(&a0.as_ptr()));
    let ops = if crate::plan::host::inlines::sift_relid_is_sift_table(rid)? {
        super::opt_nodes!(store_ops_for_oid(rid as u32, true)?.cast_mut().cast())[0]
    } else {
        None
    };
    let Some((ops, hy)) = store_hybrid_ops(ops) else {
        return Ok((0, rid));
    };
    let tbl = hy.scan.is_some() && hy.fold_begin.is_some() && !ops.zone.is_null() && {
        let schema = invoke::need(ops.schema, "store has no schema")?;
        invoke::caught!(schema, rid as u32, true, a1.as_ptr().cast())?
    };
    let nk = tbl && hy.numeric_keys;
    Ok((u64::from(tbl) | (u64::from(nk) << 1), rid))
}
pub fn planner_settings(f: &mut [f64; 4]) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
    let g7 = snapshot::store_settings();
    let en_nl_ix = ((g6.flags >> 2) & 1) != 0 && ((g6.flags >> 3) & 1) != 0;
    out[1] = g0.cache_pages as u64;
    out[2] = (g0.max_workers as u32 as u64) | (u64::from(en_nl_ix) << 32) | ((g7.block_limits & 0xFFFF) << 40);
    *f = [g6.granule_rows, g0.operator_cost, g0.random_cost, g0.tuple_cost];
    out[0] = g0.work_mem as u64;
    Ok((out[0], out[1], out[2]))
}
pub fn hyb_plan_hyb_scratch_ptrs(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
    let (ok, limit, se) = unsafe {
        (
            u64::from(pg_try_call(|| {
                sorted_by_score(
                    crate::hooks::opt_ref(a0.as_ptr()),
                    crate::hooks::opt_ref(a1.as_ptr()),
                    &mut *pk_ptr.as_ptr().cast(),
                )
            })?),
            pg_try_call(|| scan_limit(crate::hooks::opt_ref(a0.as_ptr()), true))? as i64 as u64,
            pg_try_call(|| score_exprs(crate::hooks::opt_ref(a0.as_ptr()), crate::hooks::opt_ref(a1.as_ptr())))?
                .cast::<PgNode>(),
        )
    };
    Ok((ok | (u64::from(!se.is_null()) << 1), limit))
}
pub fn clause_selectivity(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    let select = pg::clause_selectivity;
    f[0] = select(a0.as_ptr(), a1.as_ptr(), a2 as i64, 0, ptr::null_mut())?;
    Ok(())
}
pub fn clause_list_selectivity(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    let select = pg::clauselist_selectivity;
    f[0] = select(a0.as_ptr(), a1.as_ptr(), a2 as i64, 0, ptr::null_mut())?;
    Ok(())
}
pub fn hybrid_par_can_parallel(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    sub: i64,
) -> Result<u64, SiftError> {
    let ls = a2.as_ptr();
    let l = |i| list_ptr(ls.cast(), i);
    unsafe {
        sift_hybrid_par_can_parallel(
            PgRef::from_raw((a0.as_ptr()).cast()),
            PgRef::from_raw((a1.as_ptr()).cast()),
            (u64::from((a3 & 1) != 0)) != 0,
            (u64::from((a3 & 2) != 0)) != 0,
            sub as i64,
            PgRef::from_raw((l(0)).cast()),
            PgRef::from_raw((l(1)).cast()),
            PgRef::from_raw((l(2)).cast()),
            PgRef::from_raw((l(3)).cast()),
        )
    }
    .map(u64::from)
}
fn make_hyb_path<'pg>(
    rel: NodeOpt<'pg>,
    cb_id: u32,
    costs: [f64; 3],
    pathkeys: NodeOpt<'_>,
    private: NodeOpt<'_>,
) -> Result<crate::plan::host::pg::PathCandidate<'pg>, SiftError> {
    let meth = s1_cb_node(cb_id).as_ptr();
    unsafe {
        crate::plan::rewrites::path_build::make_path_impl(
            PgRef::from_raw(rel.as_ptr().cast()),
            PgRef::from_raw(meth.cast()),
            costs[0],
            costs[1],
            costs[2],
            PgListRef::from_raw(pathkeys.as_ptr().cast()),
            PgListRef::from_raw(private.as_ptr().cast()),
            PgListRef::from_raw(ptr::null()),
        )
    }
}
pub fn add_scan_path(
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    sub: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
    let pk = if (sub & 1) != 0 { super::opt_nodes!(pg::list1(scratch_node(pk_ptr).as_ptr())?)[0] } else { None };
    let candidate = make_hyb_path(a1, 0, [f[0], f[1], f[2]], pk, a4)?;
    let cp = candidate.path().as_ptr().cast::<PgNode>();
    set_fields!(cp, Path, parallel_safe = (sub & 2) != 0);
    let mut lists = RelationPaths::new(candidate.owner());
    if (sub & 4) != 0 {
        crate::plan::pb::misc::hybrid_par_add_partial_rs(
            &mut lists,
            super::opt_nodes!(a3.as_ptr().cast())[0],
            candidate.path(),
            f[1],
            candidate.path().rows(),
        )?;
    }
    candidate.publish(&mut lists)
}
pub fn compile_grouped_aggregate<'pg>(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'pg>,
    a4: NodeOpt<'_>,
    sub: i64,
) -> Result<(u64, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let r = super::star_plan_op_i(11, [a0, a1, a2, a3, a4], [0, 0], [6, sub])?;
    let [p, i] = super::opt_nodes!(r.plan.cast(), r.input.cast());
    Ok((r.action, p, i))
}
pub fn index_column_facts(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    Ok(super::star_plan_op(11, [a0, super::ast::node_u64(a1), None, None, None], [a2, a3], 3)?.action)
}
pub fn integer_operator_strategy(a2: u64) -> Result<u64, SiftError> {
    Ok(super::star_plan_op_i(11, [None; 5], [a2, 0], [3, 3])?.action)
}
pub fn operator_strategy(a0: NodeOpt<'_>, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let opf = crate::plan::host::client::arr_rw(a0.as_ptr(), 4, a3, false, 0);
    pg::operator_strategy(a2, opf)
}
pub fn numeric_const_fits(a1: NodeOpt<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<u64, SiftError> {
    Ok(super::star_plan_op_i(11, [None, a1, a2, None, None], [0, a3], [3, 2])?.action)
}
pub fn widen(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    let ct = field!(a2, Const, consttype) as u64;
    let cv = field!(a2, Const, constvalue) as u64;
    let f = if ct == 700 { pg::widen(cv)? } else { f64::from_bits(cv) };
    Ok(u64::from(!f.is_nan()))
}
pub fn query_estimate(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64), SiftError> {
    let avf = crate::plan::fields::typed::<pg_type::RelOptInfo>(a0).map_or(0, |v| v.allvisfrac().to_bits() as u64);
    let pgs = field!(a0, RelOptInfo, pages) as u64;
    let tups = crate::plan::fields::typed::<pg_type::RelOptInfo>(a0).map_or(0, |v| v.tuples().to_bits() as u64);
    let mut docs = f64::from_bits(tups).max(1.0) * f[0];
    let mut posts = docs;
    let mut dict = 0.0f64;
    let ok = u64::from(unsafe {
        pg_try_call(|| {
            sift_query_estimate(
                crate::hooks::opt_ref(a1.as_ptr()),
                crate::hooks::opt_ref(a2.as_ptr()),
                &mut docs,
                &mut posts,
                &mut dict,
            )
        })
    }?);
    *f = [docs, posts, dict, f64::from_bits(avf)];
    Ok((ok, pgs, tups))
}
pub fn pushdown_estimate(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    table: Option<u32>,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let s = if let Some(relid) = table {
        let ld = crate::ile::keys_src::table_lead_impl(a3 as u32)?;
        // SAFETY: the caller passes the planner state and a list of restrictions.
        let (root, clauses) = unsafe { (PgRef::from_raw(a0.as_ptr().cast()), PgListRef::from_raw(a2.as_ptr().cast())) };
        crate::plan::pb::price::table_prune_rs(root, relid, clauses, ld)?.to_bits()
    } else {
        unsafe {
            sift_agg_index_prune(
                PgRef::from_raw((a0.as_ptr()).cast()),
                PgRef::from_raw((a1.as_ptr()).cast()),
                PgRef::from_raw(crate::pg::node_ptr(a3).cast()),
                PgRef::from_raw((a2.as_ptr()).cast()),
            )
        }?
        .to_bits()
    };
    f[0] = f64::from_bits(s);
    Ok(())
}
pub fn aggregate_groups(root: NodeOpt<'_>, scratch: NodeOpt<'_>, rows: f64, nkeys: i32) -> Result<f64, SiftError> {
    if nkeys == 0 {
        return Ok(1.0);
    }
    let [_, _, _, _, exprs] = hyb_scratch_ptrs(scratch)?;
    pg::estimate_groups(root.as_ptr(), scratch_node(exprs).as_ptr(), rows)
}
pub fn refuse() -> Result<(), SiftError> {
    crate::plan::pb::refuse::agg_refuse_rs(
        "search",
        11,
        Some("a scan of a btree on the other conditions reads fewer rows than the scan walks postings"),
        0.0,
        -1.0,
    )?;
    Ok(())
}
pub fn collate_is_c(a2: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(a2)?))
}
pub fn search_key_first(root: NodeOpt<'_>, rel: NodeOpt<'_>, rows: f64) -> Result<bool, SiftError> {
    Ok(sift_agg_search_key_first(super::opt_nodes!(root.as_ptr().cast())[0], super::live_node!(rel.as_ptr()), rows)
        .map(u64::from)?
        != 0)
}
