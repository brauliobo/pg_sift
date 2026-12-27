//! Full Rust implementation of Sift Hybrid Scan / Aggregate planning, semi-join
//! rewriting, structured qual pushdown, and parallel hybrid aggregate path emission.

#[cfg(feature = "host-pg")]
pub mod host;

use core::ffi::c_int;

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
use sift_planner::hybrid_scan::{
    hybrid_par_choose_strategy, hybrid_par_nworkers, hybrid_par_total_cost,
};

use crate::guard::opt_slice;
use crate::hooks::{pg_node_list, pg_op};
use crate::plan::s1::host::{S1Io, pg_list_op, pg_make_const, s1_ast, s1_ast_6, s1_bms, s1_exec_6};
use sift_pg_agg_abi::agg::CSiftAggSpec;

use crate::plan::hybrid::semi::{
    S1HybQualsHost, S1SemiHost, build_agg_plan, build_scan_plan, has_param_tree, hybrid_key_set,
    is_exists_clause, is_hybrid_plan_tree, score_outside,
};

use crate::plan::consts::{PVC_RECURSE_PLACEHOLDERS, TAG_PARAM, TAG_VAR};
use crate::plan::consts::{TAG_OPEXPR, TAG_SAOP};

use crate::plan::consts::PVC_RECURSE_AGGREGATES_LONG as PVC_RECURSE_AGGREGATES;
use crate::plan::consts::SHQ_EXISTS_LONG as SHQ_EXISTS;
use crate::plan::consts::SHQ_RESIDUAL_LONG as SHQ_RESIDUAL;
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
        l = pg_list_op(8, [l, v as u32 as u64, 0, 0, 0, 0])?;
    }
    Ok(l)
}

fn f64s_to_pg_list(s: &[f64]) -> Result<u64, SiftError> {
    let mut vals = Vec::with_capacity(s.len());
    for &f in s {
        vals.push(pg_make_const(
            FLOAT8OID,
            f.to_bits(),
            -1,
            8,
            false,
            true,
            0,
            false,
        )?);
    }
    pg_node_list(&vals, false)
}

fn initplan_info(root: u64, param: u64) -> Result<(bool, i64, f64), SiftError> {
    if param == 0 || pg_op(9, param, 0, 0)? != TAG_PARAM {
        return Ok((false, 0, 0.0));
    }
    let pid = ((pg_op(19, param, 0, 0)? >> 8) & 0xffff) as i16 as u64;
    let lists = s1_ast_6(50, [root, 0, 0, 0, 0, 0], 4, 1)?;
    let (init_plans, subplans) = (lists[1], lists[2]);
    let ni = pg_op(1, init_plans, 0, 0)? as i64;
    for i in 0..ni {
        let sp = pg_op(2, init_plans, 0, i)?;
        let r = s1_ast_6(50, [sp, pid, 0, 0, 0, 0], 7, 1)?;
        if r[0] != 0 {
            let pl = pg_op(2, subplans, 0, (r[1] as i64) - 1)?;
            let mut io = S1Io {
                a: [pl, 0, 0, 0, 0, 0],
                i: [7, 2, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_ast(50, &mut io)?;
            return Ok((io.out[0] != 0, io.out[1] as i64, io.f[0]));
        }
    }
    Ok((false, 0, 0.0))
}

fn min_path_cost(root: u64, rel: u64) -> Result<f64, SiftError> {
    let pl = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 4, 1)?[0];
    let n = pg_op(1, pl, 0, 0)? as i64;
    let mut best = f64::MAX;
    for i in 0..n {
        let mut io = S1Io {
            a: [pg_op(2, pl, 0, i)?, 0, 0, 0, 0, 0],
            i: [7, 4, 0, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        let _ = s1_ast(50, &mut io)?;
        if io.f[0] < best {
            best = io.f[0];
        }
    }
    Ok(best)
}

struct S1HybPlanHost {
    root: u64,
    rel: u64,
    out: u64,
    rte: u64,
    extra: u64,
    scratch: u64,
    relid: u64,
    is_table: bool,
    numeric_keys: bool,
    tbl_relid: u32,
    scan_tlist: u64,
}

impl S1HybPlanHost {
    fn col_holds_var(&self, ix: u64, colrel: u64, v: u64) -> Result<bool, SiftError> {
        let vp = pg_op(10, v, 0, 0)?;
        let attno = ((vp >> 16) & 0xffff) as i16;
        let typid = pg_op(10, v, 0, 1)? as u32;
        if ix == 0 && self.is_table {
            let bits = s1_ast_6(
                50,
                [self.scratch, 0, u64::from(typid), attno as u16 as u64, 0, 0],
                6,
                0,
            )?[0];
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
        let ixi = s1_ast_6(50, [ix, 0, 0, 0, 0, 0], 1, 0)?;
        let nkey = (ixi[1] >> 32) as usize;
        // SAFETY: `indexkeys` covers `nkey` `int` entries.
        let keys = unsafe { opt_slice(ixi[2] as usize as *const c_int, nkey) };
        let Some(col) = keys.iter().position(|&k| k == c_int::from(attno)) else {
            return Ok(false);
        };
        let bits = s1_ast_6(
            50,
            [self.scratch, colrel, u64::from(typid), col as u64, 0, 0],
            6,
            0,
        )?[0];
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
        e_rows: f64,
        e_sel_bm25: f64,
        e_reads_score: bool,
        e_heap_blocks: f64,
        dir: i32,
        cost: f64,
        groups: f64,
        priv_base: u64,
        exprs: u64,
        atlist: u64,
        having: u64,
        ngroup: i64,
    ) -> Result<(), SiftError> {
        if dir == HYB_DIR_OR || e_reads_score {
            return Ok(());
        }
        let mut io = S1Io {
            a: [self.root, self.rel, self.out, self.scratch, exprs, having],
            i: [14, 0, 0, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        let _ = s1_ast(50, &mut io)?;
        if (io.out[0] & 1) == 0 {
            return Ok(());
        }
        let force = (io.out[0] & 2) != 0;
        let max_par = (io.out[0] >> 32) as i32;
        let min_rows = io.out[1] as i64 as f64;
        if !force && e_rows * e_sel_bm25 < min_rows.max(SIFT_HYB_PAR_MIN_ROWS) {
            return Ok(());
        }
        let cand_nw = hybrid_par_nworkers(force, max_par, e_heap_blocks);
        let mut fio = S1Io {
            a: [
                self.root,
                self.rel,
                self.out,
                self.scratch,
                cand_nw as u32 as u64,
                0,
            ],
            i: [14, 1, 0, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        let _ = s1_ast(50, &mut fio)?;
        let nworkers = fio.out[0] as i32;
        if nworkers == 0 {
            return Ok(());
        }
        let count_distinct = (io.out[2] & 0xffff) as i32;
        let nkeys = ((io.out[2] >> 16) & 0xffff) as i32;
        let nsets = (io.out[2] >> 32) as i32;
        let strategy = hybrid_par_choose_strategy(count_distinct, nkeys, nsets, groups, fio.out[1]);
        let par_cost = hybrid_par_total_cost(io.f[0], cost, fio.f[0], io.f[1], io.f[2], groups);
        let pack = pg_node_list(&[priv_base, exprs, atlist, having], false)?;
        let packed = (nworkers as u16 as u64) | ((strategy as u64) << 16) | ((ngroup as u64) << 32);
        let mut eio = S1Io {
            a: [self.root, self.rel, self.out, self.scratch, pack, packed],
            i: [14, 2, 0, 0],
            f: [par_cost, groups, fio.f[0], 0.0],
            out: [0; 4],
        };
        let _ = s1_ast(50, &mut eio)?;
        Ok(())
    }
}

unsafe extern "C" {
    fn sift_ap_hyb_init(scratch: *mut core::ffi::c_void);
}

fn prepare_hybrid(root: u64, rel: u64, scratch: u64) -> Result<bool, SiftError> {
    let sh = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 0, 0)?;
    if (sh[2] >> 32) == 0 {
        return Ok(false);
    }
    let ixl = sh[3];
    for i in 0..(pg_op(1, ixl, 0, 0)? as i64) {
        if (s1_ast_6(50, [pg_op(2, ixl, 0, i)?, 0, 0, 0, 0, 0], 1, 0)?[1] & 1) != 0 {
            // SAFETY: both hybrid entries supply a writable ApHybPlanScratch for this call.
            unsafe { sift_ap_hyb_init(scratch as *mut _) };
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        210 => {
            let (root, rel, rte, scratch) = (r.a[0], r.a[1], r.a[2], r.a[3]);
            if !prepare_hybrid(root, rel, scratch)? {
                return Ok(());
            }
            let mut host = S1HybPlanHost {
                root,
                rel,
                out: 0,
                rte,
                extra: 0,
                scratch,
                relid: 0,
                is_table: false,
                numeric_keys: false,
                tbl_relid: 0,
                scan_tlist: 0,
            };
            hyb_run_scan_pathlist(&mut host)?;
        }
        211 => {
            let (root, rel, out, extra, scratch) = (r.a[0], r.a[1], r.a[2], r.a[3], r.a[4]);
            if !prepare_hybrid(root, rel, scratch)? {
                return Ok(());
            }
            let rte = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 4, 1)?[3];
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
                scan_tlist: 0,
            };
            hyb_run_agg_paths(&mut host)?;
        }
        212 => r.out[0] = build_scan_plan(r.a[0], r.a[1], r.a[2], r.a[3], r.a[4])?,
        213 => r.out[0] = build_agg_plan(r.a[0], r.a[1], r.a[2])?,
        214 => {
            let (parse, bound_params) = (r.a[0], r.a[1]);
            let st = s1_ast_6(50, [parse, 0, 0, 0, 0, 0], 16, 3)?;
            let alt = if st[0] != 0 {
                run_exists_as_arrays(&S1SemiHost, parse)?
            } else {
                0
            };
            r.out[0] = alt;
            r.out[1] = u64::from(alt != 0 && bound_params == 0 && st[1] != 0);
        }
        215 => {
            let (hyb_pt, std_pt) = (r.a[0], r.a[1]);
            let take_hyb = if is_hybrid_plan_tree(hyb_pt)? {
                if std_pt == 0 {
                    true
                } else {
                    let mut hio = S1Io {
                        a: [hyb_pt, 0, 0, 0, 0, 0],
                        i: [16, 2, 0, 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let mut sio = S1Io {
                        a: [std_pt, 0, 0, 0, 0, 0],
                        i: [16, 2, 0, 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = s1_ast(50, &mut hio)?;
                    let _ = s1_ast(50, &mut sio)?;
                    hio.f[0] <= sio.f[0]
                }
            } else {
                false
            };
            r.out[0] = u64::from(take_hyb);
        }
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_hybrid_plan: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
