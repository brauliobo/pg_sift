//! Full Rust implementation of Sift Hybrid Scan / Aggregate planning, semi-join
//! rewriting, structured qual pushdown, and parallel hybrid aggregate path emission.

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
use sift_planner::r3_hybrid::{
    hybrid_par_choose_strategy, hybrid_par_nworkers, hybrid_par_total_cost,
};

use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_apv_ffi::s1_host::{
    S1Io, pg_list_op, pg_make_const, s1_ast, s1_ast_6, s1_bms, s1_exec_6,
};
use crate::r3_core_ffi::host_cb::{pg_op, pg_slice};

use super::s1_hybrid_semi::{
    S1HybQualsHost, S1SemiHost, build_agg_plan, build_scan_plan, has_param_tree, hybrid_key_set,
    is_exists_clause, is_hybrid_plan_tree, score_outside,
};

const TAG_VAR: u64 = 1;
const TAG_PARAM: u64 = 3;
const TAG_OPEXPR: u64 = 4;
const TAG_SAOP: u64 = 9;

const PVC_RECURSE_AGGREGATES: i64 = 0x0001;
const PVC_RECURSE_PLACEHOLDERS: i64 = 0x0010;
const SHQ_RESIDUAL: i64 = 9;
const SHQ_EXISTS: i64 = 10;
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
    pg_slice(1, 0, 0, 0, &vals, &[])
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
        vals.push(pg_make_const(FLOAT8OID, f.to_bits(), -1, 8, false, true, 0, false)?);
    }
    pg_slice(1, 0, 0, 0, &vals, &[])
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
            let mut io = S1Io { a: [pl, 0, 0, 0, 0, 0], i: [7, 2, 0, 0], f: [0.0; 4], out: [0; 4] };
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
        let mut io = S1Io { a: [pg_op(2, pl, 0, i)?, 0, 0, 0, 0, 0], i: [7, 4, 0, 0], f: [0.0; 4], out: [0; 4] };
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
            let bits = s1_ast_6(50, [self.scratch, 0, u64::from(typid), attno as u16 as u64, 0, 0], 6, 0)?[0];
            return Ok(hyb_col_holds(true, attno, typid, (bits & 1) != 0, (bits & 2) != 0, false, false));
        }
        let ixi = s1_ast_6(50, [ix, 0, 0, 0, 0, 0], 1, 0)?;
        let nkey = (ixi[1] >> 32) as usize;
        // SAFETY: `indexkeys` covers `nkey` `int` entries.
        let keys = unsafe { opt_slice(ixi[2] as usize as *const c_int, nkey) };
        let Some(col) = keys.iter().position(|&k| k == c_int::from(attno)) else {
            return Ok(false);
        };
        let bits = s1_ast_6(50, [self.scratch, colrel, u64::from(typid), col as u64, 0, 0], 6, 0)?[0];
        Ok(hyb_col_holds(false, attno, typid, true, false, (bits & 4) != 0, (bits & 8) != 0))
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
            a: [self.root, self.rel, self.out, self.scratch, cand_nw as u32 as u64, 0],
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
        let pack = pg_slice(1, 0, 0, 0, &[priv_base, exprs, atlist, having], &[])?;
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

impl HybPlanHost for S1HybPlanHost {
    fn shape_ok(&mut self, for_agg: bool) -> Result<(bool, i32, bool, bool), SiftError> {
        let out = s1_ast_6(50, [self.root, self.rel, self.out, self.rte, 0, 0], 0, i64::from(for_agg))?;
        self.relid = out[2] & 0xffff_ffff;
        let mut ok = (out[0] & 1) != 0;
        if ok {
            let ses = out[1];
            for i in 0..(pg_op(1, ses, 0, 0)? as i64) {
                let sc = s1_ast_6(50, [pg_op(2, ses, 0, i)?, self.relid, 0, 0, 0, 0], 16, 5)?[0];
                ok &= (sc & 1) != 0 && (sc & 2) == 0;
            }
        }
        Ok((ok, (out[0] >> 32) as i32, (out[0] & 2) != 0, (out[0] & 4) != 0))
    }

    fn rel_indexes(&mut self) -> Result<Vec<HybIndexMeta>, SiftError> {
        let ixl = s1_ast_6(50, [self.root, self.rel, self.out, self.rte, 0, 0], 0, 0)?[3];
        let n = pg_op(1, ixl, 0, 0)? as usize;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let ix = pg_op(2, ixl, 0, k as i64)?;
            let r = s1_ast_6(50, [ix, 0, 0, 0, 0, 0], 1, 0)?;
            out.push(HybIndexMeta {
                ix: HybPtr(ix),
                indexoid: (r[0] & 0xffff_ffff) as u32,
                ncols: (r[0] >> 32) as i32,
                is_text: (r[1] & 1) != 0,
                is_col_cand: (r[1] & 2) != 0,
            });
        }
        Ok(out)
    }

    fn rel_restrictions(&mut self) -> Result<Vec<HybRiInfo>, SiftError> {
        let brl = s1_ast_6(50, [self.root, self.rel, 0, 0, 0, 0], 4, 0)?[3];
        let n = pg_op(1, brl, 0, 0)? as usize;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let ri = pg_op(2, brl, 0, k as i64)?;
            let r = s1_ast_6(50, [ri, self.relid, 0, 0, 0, 0], 2, 0)?;
            let cl = r[0];
            let (is_ks, ks_arg) = hybrid_key_set(cl)?;
            let is_ex = is_exists_clause(cl)?;
            out.push(HybRiInfo {
                ri: HybPtr(ri),
                clause: HybPtr(cl),
                keyset_arg: HybPtr(ks_arg),
                or_len: r[2] as usize,
                pseudoconstant: (r[1] & 1) != 0,
                volatile: (r[1] & 2) != 0,
                is_or: (r[1] & 4) != 0,
                is_keyset: is_ks,
                has_score: (r[1] & 8) != 0,
                is_exists: is_ex,
            });
        }
        Ok(out)
    }

    fn match_clause(&mut self, clause: HybPtr, text_ix: HybPtr) -> Result<Option<(HybPtr, bool, bool, bool)>, SiftError> {
        let r = s1_ast_6(50, [clause.0, text_ix.0, 0, 0, 0, 0], 3, 0)?;
        if r[0] == 0 {
            return Ok(None);
        }
        let q = r[1];
        let rt = s1_ast_6(50, [0, 0, q, 0, 0, 0], 6, 10)?[0] != 0;
        let is_const_nn = pg_op(9, q, 0, 0)? == 2 && (pg_op(11, q, 0, 0)? >> 32) == 0;
        let hp = has_param_tree(q)?;
        Ok(Some((HybPtr(q), rt, is_const_nn, hp)))
    }

    fn or_args(&mut self, clause: HybPtr) -> Result<Vec<HybPtr>, SiftError> {
        let args = pg_op(14, clause.0, 0, 1)?;
        let n = pg_op(1, args, 0, 0)? as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(HybPtr(pg_op(2, args, 0, i as i64)?));
        }
        Ok(out)
    }

    fn and_conjuncts(&mut self, expr: HybPtr) -> Result<(Vec<HybPtr>, bool), SiftError> {
        let ls = if pg_op(9, expr.0, 0, 0)? == 6 && pg_op(14, expr.0, 0, 0)? == 0 {
            pg_op(14, expr.0, 0, 1)?
        } else {
            pg_list_op(5, [expr.0, 0, 0, 0, 0, 0])?
        };
        let n = pg_op(1, ls, 0, 0)? as usize;
        let mut out = Vec::with_capacity(n);
        let mut any_bad = false;
        for i in 0..n {
            let c = pg_op(2, ls, 0, i as i64)?;
            out.push(HybPtr(c));
            any_bad |= s1_ast_6(50, [0, 0, c, self.relid, 0, 0], 6, 11)?[0] != 0;
        }
        Ok((out, any_bad))
    }

    fn open_table_store(&mut self) -> Result<(bool, u32), SiftError> {
        let r = s1_ast_6(50, [self.rte, self.scratch, 0, 0, 0, 0], 5, 0)?;
        self.is_table = (r[0] & 1) != 0;
        self.numeric_keys = (r[0] & 2) != 0;
        self.tbl_relid = r[1] as u32;
        Ok((self.is_table, self.tbl_relid))
    }

    fn open_col_index(&mut self, ix: HybPtr) -> Result<HybPtr, SiftError> {
        let oid = s1_ast_6(50, [ix.0, 0, 0, 0, 0, 0], 1, 0)?[0] & 0xffff_ffff;
        Ok(HybPtr(s1_exec_6(20, [oid, 0, 0, 0, 0, 0], 4, 1)?[0]))
    }

    fn close_col_index(&mut self, rel: HybPtr) -> Result<(), SiftError> {
        let _ = s1_exec_6(20, [0, 0, rel.0, 0, 0, 0], 4, 4)?;
        Ok(())
    }

    fn count_held_vars(&mut self, col_ix: HybPtr, colrel: HybPtr, match_ris: &[HybPtr], include_agg_tlist: bool) -> Result<(i32, i32), SiftError> {
        let info = s1_ast_6(50, [self.root, self.rel, self.extra, 0, 0, 0], 4, 0)?;
        let mut exprs = pg_list_op(7, [info[0], 0, 0, 0, 0, 0])?;
        let brl = info[3];
        for k in 0..(pg_op(1, brl, 0, 0)? as i64) {
            let ri = pg_op(2, brl, 0, k)?;
            let cl = s1_ast_6(50, [ri, 0, 0, 0, 0, 0], 16, 10)?[0];
            if !match_ris.iter().any(|m| m.0 == ri) && !hybrid_key_set(cl)?.0 {
                exprs = pg_list_op(3, [exprs, cl, 0, 0, 0, 0])?;
            }
        }
        if include_agg_tlist {
            let extra_l = pg_list_op(6, [pg_list_op(7, [info[1], 0, 0, 0, 0, 0])?, info[2], 0, 0, 0, 0])?;
            exprs = pg_list_op(6, [exprs, extra_l, 0, 0, 0, 0])?;
        }
        let vars = s1_bms(12, exprs, 0, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?;
        let mut needed = 0u64;
        for i in 0..(pg_op(1, vars, 0, 0)? as i64) {
            let v = pg_op(2, vars, 0, i)?;
            if (pg_op(10, v, 0, 0)? & 0xffff) == self.relid {
                needed = s1_ast_6(50, [needed, v, 2, 0, 0, 0], 16, 11)?[0];
            }
        }
        let n_need = pg_op(1, needed, 0, 0)? as i32;
        let mut held = 0i32;
        for i in 0..n_need {
            if self.col_holds_var(col_ix.0, colrel.0, pg_op(2, needed, 0, i64::from(i))?)? {
                held += 1;
            }
        }
        Ok((held, n_need))
    }

    fn push_qual(&mut self, is_table: bool, col_ix: HybPtr, colrel: HybPtr, clause: HybPtr) -> Result<HybPushRes, SiftError> {
        if is_table {
            let q = s1_ast_6(50, [self.scratch, clause.0, 0, 0, 0, 0], 6, 5)?[0];
            if q == 0 {
                return Ok(HybPushRes::default());
            }
            if !self.numeric_keys {
                let tag = pg_op(9, q, 0, 0)?;
                let args = if tag == TAG_OPEXPR { pg_op(12, q, 0, 1)? } else if tag == TAG_SAOP { pg_op(27, q, 0, 1)? } else { 0 };
                if args != 0 && (pg_op(6, pg_op(2, args, 0, 0)?, 0, 0)? as u32) == NUMERICOID {
                    return Ok(HybPushRes::default());
                }
            }
            return Ok(HybPushRes { ok: true, kind: 0, col: 0, fold: false, norm: HybPtr(q), has_param: false });
        }
        let host = S1HybQualsHost { ix: col_ix.0, indexrel: colrel.0 };
        if let Some((kind, col, fold, norm)) = run_hybrid_qual_pushable(&host, clause.0)? {
            let hp = has_param_tree(norm)?;
            Ok(HybPushRes { ok: true, kind, col, fold, norm: HybPtr(norm), has_param: hp })
        } else {
            Ok(HybPushRes::default())
        }
    }

    fn key_set_cap(&mut self, saop: HybPtr) -> Result<i32, SiftError> {
        let param = if saop.0 != 0 { pg_op(2, pg_op(27, saop.0, 0, 1)?, 0, 1)? } else { 0 };
        let (has_lim, lim, _) = initplan_info(self.root, param)?;
        let wm = s1_ast_6(50, [0; 6], 7, 0)?[0] as i64;
        Ok(hyb_key_set_cap(has_lim, lim, wm))
    }

    fn has_score_exprs(&mut self) -> Result<bool, SiftError> {
        Ok((s1_ast_6(50, [self.root, self.rel, self.scratch, 0, 0, 0], 7, 3)?[0] & 2) != 0)
    }

    fn scan_order_and_limit(&mut self, has_quals: bool, has_residual: bool) -> Result<(bool, bool, i64, bool), SiftError> {
        let r = s1_ast_6(50, [self.root, self.rel, self.scratch, 0, 0, 0], 7, 3)?;
        let sbs = (r[0] & 1) != 0;
        let single = (s1_ast_6(50, [self.root, self.rel, self.out, self.rte, 0, 0], 0, 0)?[0] & 4) != 0;
        let rk = single && sbs;
        let lim = r[1] as i64;
        let k = if rk && !has_residual { lim } else { 0 };
        let skip = !has_quals && !rk && sbs && lim > 0;
        Ok((rk, sbs, k, skip))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_est_input(
        &mut self,
        is_table: bool,
        disjunct: bool,
        agg_mode: bool,
        ranked: bool,
        limit_k: i64,
        params: bool,
        reads_score: bool,
        text_ix: HybPtr,
        col_ix: HybPtr,
        colrel: HybPtr,
        keyset_clause: HybPtr,
        first_keyset_saop: HybPtr,
        match_ris: &[HybPtr],
        match_exprs: &[HybPtr],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
        residuals: &[HybPtr],
    ) -> Result<HybEstInput, SiftError> {
        let has_quals = !quals.is_empty();
        let has_key_set = first_keyset_saop.0 != 0;
        let key_set_cap = if has_key_set { self.key_set_cap(first_keyset_saop)? } else { 0 };
        let mut cov = agg_mode;
        if !cov {
            cov = true;
            let rel_tlist = s1_ast_6(50, [self.root, self.rel, 0, 0, 0, 0], 4, 0)?[0];
            let cls_l = ptrs_to_pg_list(clauses)?;
            let combined = pg_list_op(6, [pg_list_op(7, [rel_tlist, 0, 0, 0, 0, 0])?, cls_l, 0, 0, 0, 0])?;
            let vars = s1_bms(12, combined, 0, PVC_RECURSE_PLACEHOLDERS)?;
            for i in 0..(pg_op(1, vars, 0, 0)? as i64) {
                let v = pg_op(2, vars, 0, i)?;
                if (pg_op(10, v, 0, 0)? & 0xffff) == self.relid && !self.col_holds_var(col_ix.0, colrel.0, v)? {
                    cov = false;
                    break;
                }
            }
        }
        let (mut r_ex, mut r_non) = (false, false);
        for &rc in residuals {
            let ex = is_exists_clause(rc.0)?;
            r_ex |= ex;
            r_non |= !ex;
        }
        let mut pushed_vec = Vec::new();
        if !disjunct {
            let brl = s1_ast_6(50, [self.root, self.rel, 0, 0, 0, 0], 4, 0)?[3];
            for k in 0..(pg_op(1, brl, 0, 0)? as i64) {
                let ri = pg_op(2, brl, 0, k)?;
                let cl = s1_ast_6(50, [ri, 0, 0, 0, 0, 0], 16, 10)?[0];
                if !match_ris.iter().any(|m| m.0 == ri) && !residuals.iter().any(|rc| rc.0 == cl) {
                    pushed_vec.push(HybPtr(ri));
                }
            }
        }
        let kinit = if first_keyset_saop.0 != 0 {
            let sp_arg = pg_op(2, pg_op(27, first_keyset_saop.0, 0, 1)?, 0, 1)?;
            initplan_info(self.root, sp_arg)?.2
        } else {
            0.0
        };
        let mut gio = S1Io { a: [0; 6], i: [7, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
        let _ = s1_ast(50, &mut gio)?;
        let nl_ix = (gio.out[2] & (1 << 32)) != 0;
        let mut prows = 0.0f64;
        if keyset_clause.0 != 0 && !params && !ranked && !self.has_score_exprs()? && nl_ix {
            let sa = s1_ast_6(7, [keyset_clause.0, 0, 0, 0, 0, 0], 0, 0)?[1];
            let sa_args = pg_op(27, sa, 0, 1)?;
            let col = pg_op(5, pg_op(2, sa_args, 0, 0)?, 0, 0)?;
            let set = pg_op(2, sa_args, 0, 1)?;
            if pg_op(9, col, 0, 0)? == TAG_VAR && pg_op(9, set, 0, 0)? == TAG_PARAM {
                let catt = ((pg_op(10, col, 0, 0)? >> 16) & 0xffff) as c_int;
                let ixl = s1_ast_6(50, [self.root, self.rel, self.out, self.rte, 0, 0], 0, 0)?[3];
                for k in 0..(pg_op(1, ixl, 0, 0)? as i64) {
                    let ir = s1_ast_6(50, [pg_op(2, ixl, 0, k)?, 0, 0, 0, 0, 0], 1, 0)?;
                    if (ir[1] & 4) != 0 && (ir[1] >> 32) > 0 && unsafe { *(ir[2] as usize as *const c_int) } == catt {
                        prows = initplan_info(self.root, set)?.2;
                        break;
                    }
                }
            }
        }
        let sh = s1_ast_6(50, [self.root, self.rel, self.out, self.rte, 0, 0], 0, 0)?;
        let tx_meta = s1_ast_6(50, [text_ix.0, 0, 0, 0, 0, 0], 1, 0)?;
        let mut sel_bm25 = 1.0f64;
        for &me in match_exprs {
            let mut sio = S1Io { a: [self.root, me.0, self.relid, 0, 0, 0], i: [8, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
            let _ = s1_ast(50, &mut sio)?;
            sel_bm25 *= sio.f[0];
        }
        let quals_sel = if !quals.is_empty() {
            let mut sio = S1Io { a: [self.root, ptrs_to_pg_list(quals)?, self.relid, 0, 0, 0], i: [8, 1, 0, 0], f: [0.0; 4], out: [0; 4] };
            let _ = s1_ast(50, &mut sio)?;
            sio.f[0]
        } else {
            1.0
        };
        let mut qio = S1Io { a: [self.rel, text_ix.0, ptrs_to_pg_list(queries)?, 0, 0, 0], i: [8, 2, 0, 0], f: [sel_bm25, 0.0, 0.0, 0.0], out: [0; 4] };
        let has_qest = s1_ast(50, &mut qio)? != 0;
        let rel_tuples = f64::from_bits(qio.out[2]);
        let mut pio = S1Io {
            a: [
                self.root,
                if is_table { self.relid } else { self.rel },
                ptrs_to_pg_list(&pushed_vec)?,
                if is_table { u64::from(self.tbl_relid) } else { col_ix.0 },
                u64::from(is_table),
                0,
            ],
            i: [8, 3, 0, 0],
            f: [1.0, 0.0, 0.0, 0.0],
            out: [0; 4],
        };
        if !disjunct {
            let _ = s1_ast(50, &mut pio)?;
        }
        Ok(HybEstInput {
            is_table,
            disjunct,
            ranked,
            has_quals,
            covered: cov,
            has_key_set,
            params,
            has_residual_non_exists: r_non,
            has_residual_exists: r_ex,
            reads_score,
            is_partition: (sh[0] & 2) != 0,
            is_singleton_rel: (sh[0] & 4) != 0,
            has_query_est: has_qest,
            text_has_pred: (tx_meta[1] & 8) != 0,
            nqueries: queries.len() as i32,
            format_version: (sh[0] >> 32) as i32,
            key_set_cap,
            blk_pages: ((gio.out[2] >> 40) & 0xffff) as i32,
            limit_k,
            work_mem_kb: gio.out[0] as i64,
            effective_cache_pages: gio.out[1] as i64,
            granule_rows: gio.f[0],
            rel_tuples,
            rel_pages: qio.out[1] as f64,
            rel_allvisfrac: qio.f[3],
            quals_sel,
            sel_bm25_raw: sel_bm25,
            est_docs: qio.f[0],
            est_postings: qio.f[1],
            bm25_dict_cost: qio.f[2],
            store_prune: pio.f[0],
            granule_hit: hybrid_granule_hit(quals_sel, gio.f[0]),
            key_init_rows: kinit,
            probe_rows: prows,
            cpu_operator_cost: gio.f[1],
            random_page_cost: gio.f[2],
        })
    }

    fn eval_costs(&mut self, c: &HybEstCalc, agg_mode: bool, disjunct: bool) -> Result<HybCostEval, SiftError> {
        let est = HybridEst {
            host: if c.host == HYB_HOST_TABLE { HybridHost::Table } else { HybridHost::Col },
            rows: c.rows, granules: c.granules, col_granules: c.col_granules,
            heap_fetch: c.heap_fetch, row_fetch: c.row_fetch, sel_col: c.sel_col,
            sel_bm25: c.sel_bm25, postings: c.postings, limit: c.limit, hit_budget: c.hit_budget,
            ranked: c.ranked, has_col_quals: c.has_col_quals, covered: c.covered,
            sel_acl: c.sel_acl, has_residual: c.has_residual, agg_mode, reads_score: c.reads_score,
            probeable: c.probeable, probe_rows: c.probe_rows, bm25_dict_cost: c.bm25_dict_cost,
            allvisfrac: c.allvisfrac, heap_blocks: c.heap_blocks, wide_scan: c.wide_scan,
        };
        let dec = hybrid_choose(&est);
        let cost_or = if disjunct {
            if agg_mode { hybrid_or_agg_cost(&est) } else { hybrid_or_cost(&est) }
        } else { 0.0 };
        Ok(HybCostEval {
            dir: dir_to_i32(dec.dir),
            cost_col_to_bm25: dec.costs.col_to_bm25,
            cost_bm25_to_col: dec.costs.bm25_to_col,
            cost_or,
            both_apply: hybrid_both_apply(&est),
        })
    }

    fn can_parallel_scan(
        &mut self,
        disjunct: bool,
        ranked: bool,
        k: i64,
        keyset_clause: HybPtr,
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(bool, f64), SiftError> {
        let args = pg_slice(1, 0, 0, 0, &[keyset_clause.0, ptrs_to_pg_list(queries)?, ptrs_to_pg_list(quals)?, ptrs_to_pg_list(clauses)?], &[])?;
        let fl = u64::from(disjunct) | (u64::from(ranked) << 1);
        let ok = s1_ast_6(50, [self.root, self.rel, args, fl, 0, 0], 9, k)?[0] != 0;
        let cheapest = min_path_cost(self.root, self.rel)?;
        Ok((ok, cheapest))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_scan_path(
        &mut self,
        ch: &HybScanChoiceOut,
        est_consts: &[f64; 8],
        text_ix: HybPtr,
        ranked: bool,
        par_safe: bool,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(), SiftError> {
        let exprs = pg_list_op(6, [ptrs_to_pg_list(queries)?, ptrs_to_pg_list(quals)?, 0, 0, 0, 0])?;
        let priv_l = pg_slice(1, 0, 0, 0, &[ints_to_pg_list(&ch.ints)?, ints_to_pg_list(qinfo)?, exprs, ptrs_to_pg_list(clauses)?, f64s_to_pg_list(est_consts)?], &[])?;
        let fl = i64::from(ranked) | (i64::from(par_safe) << 1) | (i64::from(ch.add_partial) << 2);
        let mut io = S1Io {
            a: [self.root, self.rel, self.scratch, text_ix.0, priv_l, 0],
            i: [10, fl, 0, 0],
            f: [ch.startup_cost, ch.total_cost, ch.path_rows, 0.0],
            out: [0; 4],
        };
        let _ = s1_ast(50, &mut io)?;
        Ok(())
    }

    fn compile_agg(&mut self, is_table: bool, col_ix: HybPtr, colrel: HybPtr, disjunct: bool) -> Result<HybAggCompiled, SiftError> {
        let args = pg_slice(1, 0, 0, 0, &[col_ix.0, colrel.0, self.extra], &[])?;
        let r = s1_ast_6(50, [self.root, self.rel, self.out, self.scratch, args, 0], 11, i64::from(is_table))?;
        let ok = (r[0] & 1) != 0;
        let reads_score = (r[0] & 2) != 0;
        self.scan_tlist = r[2];
        if !ok {
            return Ok(HybAggCompiled { ok: false, reads_score: false, score_outside: false, or_cols_ok: true, nkeys: 0, nsets: 0 });
        }
        // SAFETY: `r[1]` is valid `CSiftAggSpec*` inside `scratch`.
        let sp = unsafe { &*(r[1] as usize as *const CSiftAggSpec) };
        let info = s1_ast_6(50, [self.root, self.rel, self.extra, 0, 0, 0], 4, 0)?;
        let sc_out = score_outside(info[1], self.relid)? || (!disjunct && score_outside(info[2], self.relid)?);
        let mut or_ok = true;
        if disjunct && !reads_score {
            let vars = s1_bms(12, self.scan_tlist, 0, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?;
            let nv = pg_op(1, vars, 0, 0)? as usize;
            let (mut atts, mut tys) = (Vec::with_capacity(nv), Vec::with_capacity(nv));
            for i in 0..nv {
                let v = pg_op(2, vars, 0, i as i64)?;
                let vp = pg_op(10, v, 0, 0)?;
                if (vp & 0xffff) == self.relid {
                    atts.push(((vp >> 16) & 0xffff) as i16);
                    tys.push(pg_op(10, v, 0, 1)? as u32);
                }
            }
            or_ok = hyb_or_cols_readable(&atts, &tys);
        }
        Ok(HybAggCompiled { ok: true, reads_score, score_outside: sc_out, or_cols_ok: or_ok, nkeys: sp.nkeys, nsets: sp.nsets })
    }

    fn agg_cost_inputs(&mut self, rows_bm25: f64, rows_both: f64, check_sk: bool, nkeys: i32) -> Result<(bool, f64, f64, f64, i32), SiftError> {
        let mut io = S1Io {
            a: [self.root, self.rel, self.scratch, u64::from(check_sk), 0, 0],
            i: [12, i64::from(nkeys), 0, 0],
            f: [rows_bm25, rows_both, rows_bm25, 0.0],
            out: [0; 4],
        };
        let sk_first = s1_ast(50, &mut io)? != 0;
        let groups = io.f[0];
        let mut gio = S1Io { a: [0; 6], i: [7, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
        let _ = s1_ast(50, &mut gio)?;
        let cheapest = min_path_cost(self.root, self.out)?;
        Ok((sk_first, groups, gio.f[3], cheapest, (gio.out[2] & 0xffff_ffff) as i32))
    }

    fn refuse_search(&mut self) -> Result<(), SiftError> {
        let _ = s1_ast_6(50, [0; 6], 12, -1)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_agg_path(
        &mut self,
        ch: &HybAggChoiceOut,
        calc: &HybEstCalc,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        residuals: &[HybPtr],
        res_is_exists: &[bool],
    ) -> Result<(), SiftError> {
        let mut qi = ints_to_pg_list(qinfo)?;
        let mut exprs = pg_list_op(6, [ptrs_to_pg_list(queries)?, ptrs_to_pg_list(quals)?, 0, 0, 0, 0])?;
        for (&rc, &is_ex) in residuals.iter().zip(res_is_exists.iter()) {
            exprs = pg_list_op(3, [exprs, rc.0, 0, 0, 0, 0])?;
            let kind = if is_ex { SHQ_EXISTS } else { SHQ_RESIDUAL };
            qi = pg_list_op(8, [qi, kind as u64, 0, 0, 0, 0])?;
            qi = pg_list_op(8, [qi, 0, 0, 0, 0, 0])?;
            qi = pg_list_op(8, [qi, 0, 0, 0, 0, 0])?;
        }
        let mut atlist = pg_list_op(7, [self.scan_tlist, 0, 0, 0, 0, 0])?;
        let vars = s1_bms(12, exprs, 0, PVC_RECURSE_PLACEHOLDERS)?;
        for i in 0..(pg_op(1, vars, 0, 0)? as i64) {
            let v = pg_op(2, vars, 0, i)?;
            if (pg_op(10, v, 0, 0)? & 0xffff) == self.relid && s1_ast_6(50, [atlist, v, 0, 0, 0, 0], 16, 11)?[0] == 0 {
                atlist = s1_ast_6(50, [atlist, v, 0, 0, 0, 0], 16, 4)?[0];
            }
        }
        let hv = s1_ast_6(50, [self.root, self.rel, self.extra, 0, 0, 0], 4, 0)?[2];
        let priv_base = pg_slice(1, 0, 0, 0, &[ints_to_pg_list(&ch.ints)?, qi, f64s_to_pg_list(&calc.est_consts)?], &[])?;
        let pack = pg_slice(1, 0, 0, 0, &[priv_base, exprs, atlist, hv], &[])?;
        let mut io = S1Io {
            a: [self.out, self.scratch, pack, 0, 0, 0],
            i: [13, i64::from(ch.emit_serial), 0, 0],
            f: [ch.total_cost, ch.groups, 0.0, 0.0],
            out: [0; 4],
        };
        let ngroup = s1_ast(50, &mut io)? as i64;
        self.par_add_agg_path(calc.rows, calc.sel_bm25, calc.reads_score, calc.heap_blocks, ch.par_dir, ch.par_base_cost, ch.groups, priv_base, exprs, atlist, hv, ngroup)
    }
}

fn has_text_index(root: u64, rel: u64) -> Result<bool, SiftError> {
    let sh = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 0, 0)?;
    if (sh[2] >> 32) == 0 {
        return Ok(false);
    }
    let ixl = sh[3];
    for i in 0..(pg_op(1, ixl, 0, 0)? as i64) {
        if (s1_ast_6(50, [pg_op(2, ixl, 0, i)?, 0, 0, 0, 0, 0], 1, 0)?[1] & 1) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        210 => {
            let (root, rel, rte, scratch) = (r.a[0], r.a[1], r.a[2], r.a[3]);
            if !has_text_index(root, rel)? {
                return Ok(());
            }
            let mut host = S1HybPlanHost { root, rel, out: 0, rte, extra: 0, scratch, relid: 0, is_table: false, numeric_keys: false, tbl_relid: 0, scan_tlist: 0 };
            hyb_run_scan_pathlist(&mut host)?;
        }
        211 => {
            let (root, rel, out, extra, scratch) = (r.a[0], r.a[1], r.a[2], r.a[3], r.a[4]);
            if !has_text_index(root, rel)? {
                return Ok(());
            }
            let rte = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 4, 1)?[3];
            let mut host = S1HybPlanHost { root, rel, out, rte, extra, scratch, relid: 0, is_table: false, numeric_keys: false, tbl_relid: 0, scan_tlist: 0 };
            hyb_run_agg_paths(&mut host)?;
        }
        212 => r.out[0] = build_scan_plan(r.a[0], r.a[1], r.a[2], r.a[3], r.a[4])?,
        213 => r.out[0] = build_agg_plan(r.a[0], r.a[1], r.a[2])?,
        214 => {
            let (parse, bound_params) = (r.a[0], r.a[1]);
            let st = s1_ast_6(50, [parse, 0, 0, 0, 0, 0], 16, 3)?;
            let alt = if st[0] != 0 { run_exists_as_arrays(&S1SemiHost, parse)? } else { 0 };
            r.out[0] = alt;
            r.out[1] = u64::from(alt != 0 && bound_params == 0 && st[1] != 0);
        }
        215 => {
            let (hyb_pt, std_pt) = (r.a[0], r.a[1]);
            let take_hyb = if is_hybrid_plan_tree(hyb_pt)? {
                if std_pt == 0 {
                    true
                } else {
                    let mut hio = S1Io { a: [hyb_pt, 0, 0, 0, 0, 0], i: [16, 2, 0, 0], f: [0.0; 4], out: [0; 4] };
                    let mut sio = S1Io { a: [std_pt, 0, 0, 0, 0, 0], i: [16, 2, 0, 0], f: [0.0; 4], out: [0; 4] };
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
            return Err(SiftError::InvalidParam { msg: format!("s1_hybrid_plan: unknown entry {entry}") });
        }
    }
    Ok(())
}
