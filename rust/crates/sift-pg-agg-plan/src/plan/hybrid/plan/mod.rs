use crate::pg::{node_ptr, u64_ptr};
use crate::plan::host::pg::RelationPaths;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::hybrid::custom_scan;
use core::ptr;
#[cfg(feature = "host-pg")]
pub mod host;
use crate::guard::opt_slice;
use crate::hooks::{pg_fields, pg_node_list};
use crate::plan::consts::{
    PVC_RECURSE_AGGREGATES_LONG as PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, SHQ_EXISTS_LONG as SHQ_EXISTS,
    SHQ_RESIDUAL_LONG as SHQ_RESIDUAL, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
use crate::plan::hybrid::semi::{
    S1HybQualsHost, S1SemiHost, build_agg_plan, build_scan_plan, has_param_tree, hybrid_key_set, is_exists_clause,
    is_hybrid_plan_tree, score_outside,
};
use crate::plan::s1::host::{S1Io, pg_make_const};
use core::ffi::c_int;
use sift_abi::PgNode;
use sift_abi::pg::{FLOAT8OID, NUMERICOID};
use sift_col_am::hybrid_quals::run_hybrid_qual_pushable;
use sift_col_am::hybrid_semi::run_exists_as_arrays;
use sift_cost::hybrid_cost::{
    HybridDir, HybridEst, HybridHost, hybrid_both_apply, hybrid_choose, hybrid_granule_hit, hybrid_or_agg_cost,
    hybrid_or_cost,
};
use sift_host::SiftError;
use sift_ht::hybrid_plan::{
    HYB_DIR_ADAPTIVE, HYB_DIR_BM25_TO_COL, HYB_DIR_COL_TO_BM25, HYB_DIR_NONE, HYB_DIR_OR, HYB_HOST_TABLE,
    HybAggChoiceOut, HybAggCompiled, HybCostEval, HybEstCalc, HybEstInput, HybIndexMeta, HybPlanHost, HybPtr,
    HybPushRes, HybRiInfo, HybScanChoiceOut, hyb_col_holds, hyb_key_set_cap, hyb_or_cols_readable, hyb_run_agg_paths,
    hyb_run_scan_pathlist,
};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
use sift_planner::hybrid_scan::{hybrid_par_choose_strategy, hybrid_par_nworkers, hybrid_par_total_cost};
const SIFT_HYB_PAR_MIN_ROWS: f64 = 2000.0;
#[inline]
const fn dir_to_i32(d: HybridDir) -> i32 {
    match d {
        HybridDir::None => HYB_DIR_NONE,
        HybridDir::ColToBm25 => HYB_DIR_COL_TO_BM25,
        HybridDir::Bm25ToCol => HYB_DIR_BM25_TO_COL,
        HybridDir::Adaptive => HYB_DIR_ADAPTIVE,
        HybridDir::Or => HYB_DIR_OR,
    }
}
fn ptrs_to_pg_list(s: &[HybPtr]) -> Result<u64, SiftError> {
    if s.is_empty() {
        return Ok(0);
    }
    let vals: Vec<u64> = s.iter().map(|p| p.0).collect();
    pg_node_list(&vals, false)
}
fn ints_to_pg_list(s: &[i32]) -> Result<u64, SiftError> {
    let mut l = 0u64;
    for &v in s {
        l = ast::ast_append_int(l, v as u32 as u64)?;
    }
    Ok(l)
}
fn f64s_to_pg_list(s: &[f64]) -> Result<u64, SiftError> {
    let mut vals = Vec::with_capacity(s.len());
    for &f in s {
        vals.push(pg_make_const(FLOAT8OID, f.to_bits(), -1, 8, false, true, 0, false)?);
    }
    pg_node_list(&vals, false)
}
fn initplan_info(root: PgRef<'_, sys::PlannerInfo>, param: Option<PgRef<'_, sys::Node>>) -> Option<(Option<i64>, f64)> {
    let plan = crate::ile::init_plan_of(root, param?.cast()?)?;
    let index = usize::try_from(plan.plan_id()).ok()?.checked_sub(1)?;
    let node = root.glob()?.subplans().get(index)?;
    let limit = node.cast::<sys::Limit>().and_then(|l| l.limit_count()).and_then(|n| n.cast::<sys::Const>());
    Some((limit.map(|c| c.constvalue() as i64), node.cast::<sys::Plan>()?.plan_rows()))
}
fn min_path_cost(rel: Option<PgRef<'_, sys::RelOptInfo>>) -> f64 {
    rel.map(RelationPaths::new)
        .iter()
        .flat_map(|r| r.paths().of::<sys::Path>())
        .map(|path| path.total_cost())
        .fold(f64::MAX, f64::min)
}
struct S1HybPlanHost<'a> {
    root: PgRef<'a, sys::PlannerInfo>,
    rel: PgRef<'a, sys::RelOptInfo>,
    out: Option<PgRef<'a, sys::RelOptInfo>>,
    rte: Option<PgRef<'a, sys::RangeTblEntry>>,
    extra: Option<PgRef<'a, PgNode>>,
    scratch: PgRef<'a, PgNode>,
    relid: u64,
    is_table: bool,
    numeric_keys: bool,
    tbl_relid: u32,
    scan_tlist: PgListRef<'a, sys::Node>,
}
impl S1HybPlanHost<'_> {
    fn having(&self) -> Option<PgRef<'_, sys::Node>> {
        self.extra.and_then(crate::plan::host::rewrite::group_having)
    }
    fn single_relation(&self) -> bool {
        self.root.all_baserels().iter().take(2).count() == 1
    }
    fn is_partition(&self) -> Result<bool, SiftError> {
        // SAFETY: the relation remains live for this hook.
        unsafe {
            sift_pg_base::pg::pg_try_call(|| crate::hooks::is_partition(crate::hooks::opt_ref(self.rel.as_ptr())))
        }
    }
    fn col_holds_var(&self, ix: u64, colrel: u64, v: PgRef<'_, PgNode>) -> Result<bool, SiftError> {
        let vp = pg_fields::var_info(planner_node(&v.as_ptr().cast()));
        let attno = ((vp >> 16) & 0xffff) as i16;
        let typid = pg_fields::var_type(planner_node(&v.as_ptr().cast())) as u32;
        if ix == 0 && self.is_table {
            let bits = crate::plan::s1::hybrid::index_column_facts(
                Some(self.scratch),
                0,
                u64::from(typid),
                attno as u16 as u64,
            )?;
            return Ok(hyb_col_holds(true, attno, typid, (bits & 1) != 0, (bits & 2) != 0, false, false));
        }
        let ixi = crate::plan::s1::hybrid::store_ops_may_own(crate::plan::join::pg::u64_node(ix))?;
        let nkey = (ixi.1 >> 32) as usize;
        let keys = unsafe { opt_slice(crate::pg::u64_const::<c_int>(ixi.2), nkey) };
        let Some(col) = keys.iter().position(|&k| k == c_int::from(attno)) else {
            return Ok(false);
        };
        let bits =
            crate::plan::s1::hybrid::index_column_facts(Some(self.scratch), colrel, u64::from(typid), col as u64)?;
        Ok(hyb_col_holds(false, attno, typid, true, false, (bits & 4) != 0, (bits & 8) != 0))
    }
}
fn prepare_hybrid(root: PgRef<'_, sys::PlannerInfo>, rel: PgRef<'_, sys::RelOptInfo>) -> Result<bool, SiftError> {
    if !crate::plan::bridge::pg::planner::pg_try(|| crate::plan::join::search::exports::sift_query_touches_sift(root))?
    {
        return Ok(false);
    }
    for ix in rel.indexlist().of::<sys::IndexOptInfo>() {
        if (crate::plan::s1::hybrid::store_ops_may_own(opt_abi(Some(ix)))?.1 & 1) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn run_hybrid_plan(r: &S1Io, for_agg: bool) -> Result<(), SiftError> {
    let (root, rel) = (node_ptr(r.subject), node_ptr(r.input));
    let (out, rte, extra, scratch) = if for_agg {
        (node_ptr(r.context), ptr::null_mut(), r.target, node_ptr(r.data))
    } else {
        (ptr::null_mut(), node_ptr(r.context), 0, node_ptr(r.target))
    };
    // SAFETY: S1 keeps the planner, relations, optional grouping data and scratch space live for this call.
    unsafe {
        sift_pg_base::pg::planning::planning(root.cast(), |query| {
            let root = query.root();
            let (Some(rel), Some(scratch)) = (query.given(rel.cast()), query.given(scratch)) else { return Ok(()) };
            if !prepare_hybrid(root, rel)? {
                return Ok(());
            }
            let rte = if for_agg { root.rte(rel.relid()) } else { query.given(rte.cast()) };
            let out = query.given(out.cast());
            let extra = query.given(node_ptr(extra));
            let mut host = S1HybPlanHost {
                root,
                rel,
                out,
                rte,
                extra,
                scratch,
                relid: u64::from(rel.relid()),
                is_table: false,
                numeric_keys: false,
                tbl_relid: 0,
                scan_tlist: PgListRef::NIL,
            };
            if for_agg { hyb_run_agg_paths(&mut host) } else { hyb_run_scan_pathlist(&mut host) }
        })
    }
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match entry {
            210 => run_hybrid_plan(r, false)?,
            211 => run_hybrid_plan(r, true)?,
            212 => {
                // SAFETY: PlanCustomPath keeps its planner, relation, path, targets and restrictions live for this call.
                r.out[0] = u64_p(sift_pg_base::pg::planning::planning(u64_ptr(r.subject), |query| {
                    sift_pg_base::pg::mcxt::with_current(|memory| {
                        build_scan_plan(
                            memory,
                            query.root(),
                            query.required(u64_ptr(r.input))?,
                            query.given(node_ptr(r.context)),
                            PgListRef::from_raw(u64_ptr(r.target)),
                            PgListRef::from_raw(u64_ptr(r.data)),
                        )
                        .map(|node| node.as_ptr())
                    })
                })?)
            }
            213 => {
                // SAFETY: PlanCustomPath supplies both arguments for this planning call.
                r.out[0] = u64_p(
                    (sift_pg_base::pg::planning::planning(u64_ptr(r.subject), |query| {
                        sift_pg_base::pg::mcxt::with_current(|memory| {
                            build_agg_plan(
                                memory,
                                opt_abi(Some(query.root())),
                                query.given(node_ptr(r.input)),
                                PgListRef::from_raw(u64_ptr(r.context)),
                            )
                            .map(|node| node.as_ptr())
                        })
                    }))?,
                )
            }
            214 => {
                let (parse, bound_params) = (r.subject, r.input);
                let st = custom_scan::query_has_extern_param(PgRef::from_raw(node_ptr(parse)))?;
                let alt = if st.0 != 0 { run_exists_as_arrays(&S1SemiHost, parse)? } else { 0 };
                r.out[0] = alt;
                r.out[1] = u64::from(alt != 0 && bound_params == 0 && st.1 != 0);
            }
            215 => {
                let (hyb_pt, std_pt) = (r.subject, r.input);
                let take_hyb = if is_hybrid_plan_tree(hyb_pt)? {
                    if std_pt == 0 {
                        true
                    } else {
                        let cost = |tree: u64| {
                            let plan = node_ptr(tree);
                            planner_node::<pg_type::Plan>(&plan).map_or(0.0, |v| v.total_cost())
                        };
                        cost(hyb_pt) <= cost(std_pt)
                    }
                } else {
                    false
                };
                r.out[0] = u64::from(take_hyb);
            }
            _ => {
                return Err(SiftError::invalid(format!("s1_hybrid_plan: unknown entry {entry}")));
            }
        }
        Ok(())
    }
}
use crate::pg::opt_abi;
use crate::pg::planner_node;

use sift_pg_sys::pg as pg_type;
