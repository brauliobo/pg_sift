pub(crate) struct ParAddAggPathArgs {
    pub(crate) e_rows: f64,
    pub(crate) e_sel_bm25: f64,
    pub(crate) e_reads_score: bool,
    pub(crate) e_heap_blocks: f64,
    pub(crate) dir: i32,
    pub(crate) cost: f64,
    pub(crate) groups: f64,
    pub(crate) priv_base: u64,
    pub(crate) exprs: u64,
    pub(crate) atlist: *mut c_void,
    pub(crate) having: u64,
    pub(crate) ngroup: i64,
}
use crate::plan::host::client;
use crate::plan::host::fields::FD_PLAN_TOTAL_COST;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::hybrid::custom_scan;
use core::ptr;
#[cfg(feature = "host-pg")]
pub mod host;
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::hooks::pg_node_list;
use crate::plan::consts::{
    PVC_RECURSE_AGGREGATES_LONG as PVC_RECURSE_AGGREGATES, SHQ_EXISTS_LONG as SHQ_EXISTS,
    SHQ_RESIDUAL_LONG as SHQ_RESIDUAL,
};
use crate::plan::consts::{PVC_RECURSE_PLACEHOLDERS, TAG_PARAM, TAG_VAR};
use crate::plan::consts::{TAG_OPEXPR, TAG_SAOP};
use crate::plan::hybrid::semi::{
    S1HybQualsHost, S1SemiHost, build_agg_plan, build_scan_plan, has_param_tree, hybrid_key_set,
    is_exists_clause, is_hybrid_plan_tree, score_outside,
};
use crate::plan::s1::host::{PgMakeConstArgs, S1Io, pg_make_const};
use core::ffi::c_int;
use core::ffi::c_void;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::{FLOAT8OID, NUMERICOID};
use sift_col_am::hybrid_quals::run_hybrid_qual_pushable;
use sift_col_am::hybrid_semi::run_exists_as_arrays;
use sift_cost::hybrid_cost::{
    HybridDir, HybridEst, HybridHost, hybrid_both_apply, hybrid_choose, hybrid_granule_hit,
    hybrid_or_agg_cost, hybrid_or_cost,
};
use sift_host::SiftError;
use sift_ht::hybrid_plan::{
    HYB_DIR_ADAPTIVE, HYB_DIR_BM25_TO_COL, HYB_DIR_COL_TO_BM25, HYB_DIR_NONE, HYB_DIR_OR,
    HYB_HOST_TABLE, HybAggChoiceOut, HybAggCompiled, HybCostEval, HybEstCalc, HybEstInput,
    HybIndexMeta, HybPlanHost, HybPtr, HybPushRes, HybRiInfo, HybScanChoiceOut, hyb_col_holds,
    hyb_key_set_cap, hyb_or_cols_readable, hyb_run_agg_paths, hyb_run_scan_pathlist,
};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::hybrid_scan::{
    hybrid_par_choose_strategy, hybrid_par_nworkers, hybrid_par_total_cost,
};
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
        vals.push(pg_make_const(PgMakeConstArgs {
            ty: FLOAT8OID,
            val: f.to_bits(),
            typmod: -1,
            len: 8,
            isnull: false,
            byval: true,
            collid: 0,
            num_from_i64: false,
        })?);
    }
    pg_node_list(&vals, false)
}
fn initplan_info(
    root: *mut sift_abi::PgNode,
    param: *mut PgNode,
) -> Result<(bool, i64, f64), SiftError> {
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
fn min_path_cost(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
) -> Result<f64, SiftError> {
    let pl = crate::plan::s1::hybrid::planner_rte(root, rel)?
        .0
        .cast::<PgList>();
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
struct S1HybPlanHost {
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    rte: *mut sift_abi::PgNode,
    extra: u64,
    scratch: *mut sift_abi::PgNode,
    relid: u64,
    is_table: bool,
    numeric_keys: bool,
    tbl_relid: u32,
    scan_tlist: *mut sift_abi::PgNode,
}
impl S1HybPlanHost {
    fn col_holds_var(&self, ix: u64, colrel: u64, v: *mut PgNode) -> Result<bool, SiftError> {
        let vp = pg_fields::var_info(v.cast_const());
        let attno = ((vp >> 16) & 0xffff) as i16;
        let typid = pg_fields::var_type(v.cast_const()) as u32;
        if ix == 0 && self.is_table {
            let bits = crate::plan::s1::hybrid::index_column_facts(
                self.scratch,
                0,
                u64::from(typid),
                attno as u16 as u64,
            )?;
            return Ok(hyb_col_holds(
                true,
                attno,
                typid,
                (bits & 1) != 0,
                (bits & 2) != 0,
                false,
                false,
            ));
        }
        let ixi = crate::plan::s1::hybrid::store_ops_may_own(ix as usize as *mut sift_abi::PgNode)?;
        let nkey = (ixi.1 >> 32) as usize;
        let keys = unsafe { opt_slice(ixi.2 as usize as *const c_int, nkey) };
        let Some(col) = keys.iter().position(|&k| k == c_int::from(attno)) else {
            return Ok(false);
        };
        let bits = crate::plan::s1::hybrid::index_column_facts(
            self.scratch,
            colrel,
            u64::from(typid),
            col as u64,
        )?;
        Ok(hyb_col_holds(
            false,
            attno,
            typid,
            true,
            false,
            (bits & 4) != 0,
            (bits & 8) != 0,
        ))
    }
    fn par_add_agg_path(
        &self,
        ParAddAggPathArgs {
            e_rows,
            e_sel_bm25,
            e_reads_score,
            e_heap_blocks,
            dir,
            cost,
            groups,
            priv_base,
            exprs,
            atlist,
            having,
            ngroup,
        }: ParAddAggPathArgs,
    ) -> Result<(), SiftError> {
        if dir == HYB_DIR_OR || e_reads_score {
            return Ok(());
        }
        let mut io_f: [f64; 4] = [0.0; 4];
        let io_out = custom_scan::planner_settings(
            self.root,
            self.rel,
            self.out,
            self.scratch,
            exprs,
            having,
            &mut io_f,
        )?;
        if (io_out.0 & 1) == 0 {
            return Ok(());
        }
        let force = (io_out.0 & 2) != 0;
        let max_par = (io_out.0 >> 32) as i32;
        let min_rows = io_out.1 as i64 as f64;
        if !force && e_rows * e_sel_bm25 < min_rows.max(SIFT_HYB_PAR_MIN_ROWS) {
            return Ok(());
        }
        let cand_nw = hybrid_par_nworkers(force, max_par, e_heap_blocks);
        let mut fio_f: [f64; 4] = [0.0; 4];
        let fio_out = custom_scan::hyb_plan_hyb_scratch_ptrs(
            self.scratch,
            cand_nw as u32 as u64,
            &mut fio_f,
        )?;
        let nworkers = fio_out.0 as i32;
        if nworkers == 0 {
            return Ok(());
        }
        let count_distinct = (io_out.2 & 0xffff) as i32;
        let nkeys = ((io_out.2 >> 16) & 0xffff) as i32;
        let nsets = (io_out.2 >> 32) as i32;
        let strategy = hybrid_par_choose_strategy(count_distinct, nkeys, nsets, groups, fio_out.1);
        let par_cost = hybrid_par_total_cost(io_f[0], cost, fio_f[0], io_f[1], io_f[2], groups);
        let pack = pg_node_list(&[priv_base, exprs, u64_p(atlist), having], false)? as usize
            as *mut sift_abi::PgNode;
        let packed = (nworkers as u16 as u64) | ((strategy as u64) << 16) | ((ngroup as u64) << 32);
        let mut eio_f: [f64; 4] = [par_cost, groups, fio_f[0], 0.0];
        custom_scan::add_parallel_path(
            self.root,
            self.out,
            self.scratch,
            pack,
            packed,
            &mut eio_f,
        )?;
        Ok(())
    }
}
unsafe extern "C" {
    fn sift_ap_hyb_init(scratch: *mut c_void);
}
fn prepare_hybrid(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
    scratch: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let sh = crate::plan::s1::hybrid::plan_shape(root, rel, ptr::null_mut(), ptr::null_mut(), 0)?;
    if (sh.2 >> 32) == 0 {
        return Ok(false);
    }
    let ixl = sh.3 as usize as *mut PgList;
    for i in 0..(pg_fields::length(ixl.cast_const()) as i64) {
        if (crate::plan::s1::hybrid::store_ops_may_own(pg_fields::nth(ixl.cast_const(), i))?.1 & 1)
            != 0
        {
            unsafe { sift_ap_hyb_init(scratch.cast()) };
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        210 => {
            let (root, rel, rte, scratch) = (
                r.subject as usize as *mut sift_abi::PgNode,
                r.input as usize as *mut sift_abi::PgNode,
                r.context as usize as *mut sift_abi::PgNode,
                r.target as usize as *mut sift_abi::PgNode,
            );
            if !prepare_hybrid(root, rel, scratch)? {
                return Ok(());
            }
            let mut host = S1HybPlanHost {
                root,
                rel,
                out: ptr::null_mut(),
                rte,
                extra: 0,
                scratch,
                relid: 0,
                is_table: false,
                numeric_keys: false,
                tbl_relid: 0,
                scan_tlist: ptr::null_mut(),
            };
            hyb_run_scan_pathlist(&mut host)?;
        }
        211 => {
            let (root, rel, out, extra, scratch) = (
                r.subject as usize as *mut sift_abi::PgNode,
                r.input as usize as *mut sift_abi::PgNode,
                r.context as usize as *mut sift_abi::PgNode,
                r.target,
                r.data as usize as *mut sift_abi::PgNode,
            );
            if !prepare_hybrid(root, rel, scratch)? {
                return Ok(());
            }
            let rte = crate::plan::s1::hybrid::planner_rte(root, rel)?.1;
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
                scan_tlist: ptr::null_mut(),
            };
            hyb_run_agg_paths(&mut host)?;
        }
        212 => {
            r.out[0] = u64_p(build_scan_plan(
                r.subject as usize as *mut sift_abi::PgNode,
                r.input as usize as *mut sift_abi::PgNode,
                r.context as usize as *mut sift_abi::PgNode,
                r.target as usize as *mut sift_abi::PgNode,
                r.data as usize as *mut PgList,
            )?)
        }
        213 => {
            r.out[0] = u64_p(build_agg_plan(
                r.subject as usize as *mut sift_abi::PgNode,
                r.input as usize as *mut sift_abi::PgNode,
                r.context,
            )?)
        }
        214 => {
            let (parse, bound_params) = (r.subject, r.input);
            let st = custom_scan::query_has_extern_param(parse as usize as *mut sift_abi::PgNode)?;
            let alt = if st.0 != 0 {
                run_exists_as_arrays(&S1SemiHost, parse)?
            } else {
                0
            };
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
                        let plan = tree as usize as *mut sift_abi::PgNode;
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
            return Err(SiftError::invalid(format!(
                "s1_hybrid_plan: unknown entry {entry}"
            )));
        }
    }
    Ok(())
}
