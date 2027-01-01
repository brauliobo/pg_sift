use crate::plan::host::client;
use crate::plan::host::fields::FD_PLAN_TOTAL_COST;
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
use sift_abi::pg::{FLOAT8OID, NUMERICOID};
use sift_abi::{PgList, PgNode};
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
use sift_pg_core::sys::crt::host_cb as native_ast;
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
fn initplan_info(root: *mut PgNode, param: *mut PgNode) -> Result<(bool, i64, f64), SiftError> {
    if param.is_null() || pg_fields::tag(param.cast_const()) != TAG_PARAM {
        return Ok((false, 0, 0.0));
    }
    let pid = ((native_ast::param(param.cast_const()) >> 8) & 0xffff) as i16 as u64;
    let lists = crate::plan::s1::hybrid::plannerinfo_init_plans_fields(root)?;
    let (init_plans, subplans) = (lists.0.cast::<PgList>(), lists.1.cast::<PgList>());
    let ni = pg_fields::length(init_plans.cast_const()) as i64;
    for i in 0..ni {
        let sp = pg_fields::nth(init_plans.cast_const(), i);
        let r = crate::plan::s1::hybrid::contains_int(sp, pid)?;
        if r.0 != 0 {
            let pl = pg_fields::nth(subplans.cast_const(), (r.1 as i64) - 1);
            let mut io_f: [f64; 4] = [0.0; 4];
            let io_out = crate::plan::s1::hybrid::const_value(pl, &mut io_f)?;
            return Ok((io_out.0 != 0, io_out.1 as i64, io_f[0]));
        }
    }
    Ok((false, 0, 0.0))
}
fn min_path_cost(root: *mut PgNode, rel: *mut PgNode) -> Result<f64, SiftError> {
    let pl = crate::plan::s1::hybrid::planner_rte(root, rel)?.0.cast::<PgList>();
    let n = pg_fields::length(pl.cast_const()) as i64;
    let mut best = f64::MAX;
    for i in 0..n {
        let mut io_f: [f64; 4] = [0.0; 4];
        crate::plan::s1::hybrid::path_total(pg_fields::nth(pl.cast_const(), i), &mut io_f)?;
        if io_f[0] < best {
            best = io_f[0];
        }
    }
    Ok(best)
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
fn raw<T>(node: PgRef<'_, T>) -> *mut PgNode {
    node.as_ptr().cast()
}
fn node_ptr<T>(node: Option<PgRef<'_, T>>) -> *mut PgNode {
    node.map_or(ptr::null_mut(), raw)
}
impl S1HybPlanHost<'_> {
    fn shape(&self, for_agg: bool) -> Result<(u64, u64, u64, u64), SiftError> {
        crate::plan::s1::hybrid::plan_shape(
            raw(self.root),
            raw(self.rel),
            node_ptr(self.out),
            node_ptr(self.rte),
            i64::from(for_agg),
        )
    }
    fn col_holds_var(&self, ix: u64, colrel: u64, v: *mut PgNode) -> Result<bool, SiftError> {
        let vp = pg_fields::var_info(v.cast_const());
        let attno = ((vp >> 16) & 0xffff) as i16;
        let typid = pg_fields::var_type(v.cast_const()) as u32;
        if ix == 0 && self.is_table {
            let bits = crate::plan::s1::hybrid::index_column_facts(
                self.scratch.as_ptr(),
                0,
                u64::from(typid),
                attno as u16 as u64,
            )?;
            return Ok(hyb_col_holds(true, attno, typid, (bits & 1) != 0, (bits & 2) != 0, false, false));
        }
        let ixi = crate::plan::s1::hybrid::store_ops_may_own(crate::pg::node_ptr(ix))?;
        let nkey = (ixi.1 >> 32) as usize;
        let keys = unsafe { opt_slice(crate::pg::u64_const::<c_int>(ixi.2), nkey) };
        let Some(col) = keys.iter().position(|&k| k == c_int::from(attno)) else {
            return Ok(false);
        };
        let bits =
            crate::plan::s1::hybrid::index_column_facts(self.scratch.as_ptr(), colrel, u64::from(typid), col as u64)?;
        Ok(hyb_col_holds(false, attno, typid, true, false, (bits & 4) != 0, (bits & 8) != 0))
    }
}
fn prepare_hybrid(root: PgRef<'_, sys::PlannerInfo>, rel: PgRef<'_, sys::RelOptInfo>) -> Result<bool, SiftError> {
    let sh = crate::plan::s1::hybrid::plan_shape(raw(root), raw(rel), ptr::null_mut(), ptr::null_mut(), 0)?;
    if (sh.2 >> 32) == 0 {
        return Ok(false);
    }
    for ix in rel.indexlist().of::<sys::IndexOptInfo>() {
        if (crate::plan::s1::hybrid::store_ops_may_own(raw(ix))?.1 & 1) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn run_hybrid_plan(r: &S1Io, for_agg: bool) -> Result<(), SiftError> {
    let (root, rel) = (crate::pg::node_ptr(r.subject), crate::pg::node_ptr(r.input));
    let (out, rte, extra, scratch) = if for_agg {
        (crate::pg::node_ptr(r.context), ptr::null_mut(), r.target, crate::pg::node_ptr(r.data))
    } else {
        (ptr::null_mut(), crate::pg::node_ptr(r.context), 0, crate::pg::node_ptr(r.target))
    };
    // SAFETY: S1 keeps the planner, relations, optional grouping data and scratch space live for this call.
    let (Some(root), Some(rel), Some(scratch), out, extra) = (unsafe {
        (
            PgRef::from_raw(root.cast()),
            PgRef::from_raw(rel.cast()),
            PgRef::from_raw(scratch),
            PgRef::from_raw(out.cast()),
            PgRef::from_raw(crate::pg::node_ptr(extra)),
        )
    }) else {
        return Ok(());
    };
    if !prepare_hybrid(root, rel)? {
        return Ok(());
    }
    let rte = if for_agg {
        root.rte(rel.relid())
    } else {
        // SAFETY: the scan hook passes the entry for this relation.
        unsafe { PgRef::from_raw(rte.cast()) }
    };
    let mut host = S1HybPlanHost {
        root,
        rel,
        out,
        rte,
        extra,
        scratch,
        relid: 0,
        is_table: false,
        numeric_keys: false,
        tbl_relid: 0,
        scan_tlist: PgListRef::NIL,
    };
    if for_agg { hyb_run_agg_paths(&mut host) } else { hyb_run_scan_pathlist(&mut host) }
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        210 => run_hybrid_plan(r, false)?,
        211 => run_hybrid_plan(r, true)?,
        212 => {
            r.out[0] = u64_p(build_scan_plan(
                unsafe { PgRef::from_raw(crate::pg::node_ptr(r.subject)) },
                crate::pg::node_ptr(r.input),
                unsafe { PgRef::from_raw(crate::pg::node_ptr(r.context)) },
                crate::pg::node_ptr(r.target),
                crate::pg::u64_ptr::<PgList>(r.data),
            )?)
        }
        213 => {
            r.out[0] = u64_p(unsafe {
                build_agg_plan(
                    PgRef::from_raw(crate::pg::node_ptr(r.subject)),
                    PgRef::from_raw(crate::pg::node_ptr(r.input)),
                    r.context,
                )
            }?)
        }
        214 => {
            let (parse, bound_params) = (r.subject, r.input);
            let st = custom_scan::query_has_extern_param(crate::pg::node_ptr(parse))?;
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
                        let plan = crate::pg::node_ptr(tree);
                        f64::from_bits(client::fd_get(plan, FD_PLAN_TOTAL_COST))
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
