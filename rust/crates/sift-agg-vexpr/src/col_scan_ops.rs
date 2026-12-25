//! Safe columnar scan (`Sift Scan`) opfamily clause classification, cost calculation,
//! and batch row-selection helpers moved out of `src/agg/col_scan.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast_host::{
    EK_BOOL_AND, EK_BOOL_NOT, EK_BOOL_OR, EK_NULLTEST, EK_OP, EK_ROWCMP, EK_SCALAR_ARRAY, EK_VAR,
    OID_BOOL, PgAstHost, PgPtr,
};

pub const SIFT_HEAP_VISIT_OPS: f64 = 7.0;

/// Checks whether a base relation is eligible for `Sift Scan` (`sift_agg_col_scan_rel_paths`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn col_scan_rel_eligible(
    enable_agg: bool,
    enable_col_scan: bool,
    enable_indexscan: bool,
    planning_without: bool,
    is_rte_rel: bool,
    is_baserel: bool,
    has_quals: bool,
    has_rowmarks: bool,
    is_result_rel: bool,
    has_upper_ops: bool,
    base_rel_ok: bool,
    reads_sys_col: bool,
) -> bool {
    enable_agg
        && enable_col_scan
        && enable_indexscan
        && !planning_without
        && is_rte_rel
        && is_baserel
        && has_quals
        && !has_rowmarks
        && !is_result_rel
        && !has_upper_ops
        && base_rel_ok
        && !reads_sys_col
}

/// Computes heap fetch cost for non-covering `Sift Scan` (`col_scan_fetch_cost`).
#[inline]
pub fn col_scan_fetch_cost(
    rows: f64,
    pages: f64,
    fetch_cost: f64,
    cold_share: f64,
    spc_random: f64,
    cpu_operator_cost: f64,
) -> f64 {
    rows * (fetch_cost + SIFT_HEAP_VISIT_OPS * cpu_operator_cost)
        + cold_share * rows.min(pages.max(1.0)) * spc_random
}

/// Computes `(startup, total)` path costs for a covering or heap-fetching `Sift Scan`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn col_scan_path_costs(
    cover: bool,
    open: f64,
    scan: f64,
    target_startup: f64,
    target_per_tuple: f64,
    qual_startup: f64,
    qual_per_tuple: f64,
    cpu_tuple_cost: f64,
    rows: f64,
    pushed_rows: f64,
    fetch_cost: f64,
) -> (f64, f64) {
    let startup = open + target_startup + qual_startup;
    let total = if cover {
        scan + target_startup
            + qual_startup
            + (cpu_tuple_cost + target_per_tuple + qual_per_tuple) * rows
    } else {
        scan + fetch_cost
            + target_startup
            + qual_startup
            + (cpu_tuple_cost + target_per_tuple) * rows
            + qual_per_tuple * pushed_rows
    };
    (startup, total)
}

/// Finds key column position `0..nkeycolumns` for `attno` (`index_key_pos`).
#[inline]
pub fn index_key_pos(indexkeys: &[i16], attno: i16) -> Option<usize> {
    if attno <= 0 {
        return None;
    }
    indexkeys.iter().position(|&k| k == attno)
}

/// Host callbacks for `is_index_opfamily_clause` on top of `PgAstHost`.
pub trait ColScanHost: PgAstHost {
    fn ix_key_pos(&mut self, ix: PgPtr, attno: i16) -> Result<Option<usize>, Self::Err>;
    fn ix_op_in_opfamily(&mut self, ix: PgPtr, k: usize, opno: u32) -> Result<bool, Self::Err>;
    fn ix_has_eq_member(&mut self, ix: PgPtr, k: usize, typid: u32) -> Result<bool, Self::Err>;
    fn commutator(&mut self, opno: u32) -> Result<u32, Self::Err>;
    fn expr_refs_rel(&mut self, root: PgPtr, expr: PgPtr, relid: u32) -> Result<bool, Self::Err>;
    fn rowcompare_parts(&mut self, rc: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn scalar_array_info(&mut self, sa: PgPtr) -> Result<(bool, u32, PgPtr), Self::Err>;
}

/// Checks whether standard PG `indxpath` can push `clause` to `ix` as a ScanKey (`is_index_opfamily_clause`).
pub fn is_index_opfamily_clause<H: ColScanHost>(
    h: &mut H,
    root: PgPtr,
    ix: PgPtr,
    clause: PgPtr,
    relid: u32,
) -> Result<bool, H::Err> {
    if clause == 0 {
        return Ok(false);
    }
    match h.expr_kind(clause)? {
        EK_VAR => {
            let vi = h.var_info(clause)?;
            Ok(vi.vartype == OID_BOOL
                && vi.varno == relid
                && vi.varlevelsup == 0
                && h.ix_key_pos(ix, vi.varattno)?.is_some())
        }
        EK_BOOL_NOT => {
            let args = h.bool_args(clause)?;
            if h.list_len(args)? != 1 {
                return Ok(false);
            }
            let raw = h.list_nth(args, 0)?;
            let arg = h.strip_relabel(raw)?;
            if arg == 0 || h.expr_kind(arg)? != EK_VAR {
                return Ok(false);
            }
            let vi = h.var_info(arg)?;
            Ok(vi.vartype == OID_BOOL
                && vi.varno == relid
                && vi.varlevelsup == 0
                && h.ix_key_pos(ix, vi.varattno)?.is_some())
        }
        EK_BOOL_AND | EK_BOOL_OR => {
            let args = h.bool_args(clause)?;
            let n = h.list_len(args)?;
            if n == 0 {
                return Ok(false);
            }
            for i in 0..n {
                let sub = h.list_nth(args, i)?;
                if !is_index_opfamily_clause(h, root, ix, sub, relid)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        EK_ROWCMP => {
            let (largs, opnos) = h.rowcompare_parts(clause)?;
            let nl = h.list_len(largs)?;
            if nl == 0 || nl != h.list_len(opnos)? {
                return Ok(false);
            }
            for i in 0..nl {
                let raw = h.list_nth(largs, i)?;
                let arg = h.strip_relabel(raw)?;
                let opno = h.list_nth_oid(opnos, i)?;
                if arg == 0 || h.expr_kind(arg)? != EK_VAR {
                    return Ok(false);
                }
                let vi = h.var_info(arg)?;
                if vi.varno != relid || vi.varlevelsup != 0 {
                    return Ok(false);
                }
                let Some(k) = h.ix_key_pos(ix, vi.varattno)? else {
                    return Ok(false);
                };
                if !h.ix_op_in_opfamily(ix, k, opno)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        EK_NULLTEST => {
            let (_, argisrow, raw) = h.nulltest_info(clause)?;
            let arg = h.strip_relabel(raw)?;
            if argisrow || arg == 0 || h.expr_kind(arg)? != EK_VAR {
                return Ok(false);
            }
            let vi = h.var_info(arg)?;
            Ok(
                vi.varno == relid
                    && vi.varlevelsup == 0
                    && h.ix_key_pos(ix, vi.varattno)?.is_some(),
            )
        }
        EK_OP => {
            let oi = h.op_or_func_info(clause)?;
            if oi.nargs != 2 {
                return Ok(false);
            }
            let raw_l = h.list_nth(oi.args, 0)?;
            let raw_r = h.list_nth(oi.args, 1)?;
            let l = h.strip_relabel(raw_l)?;
            let r = h.strip_relabel(raw_r)?;
            if l != 0 && h.expr_kind(l)? == EK_VAR {
                let vi = h.var_info(l)?;
                if vi.varno == relid
                    && vi.varlevelsup == 0
                    && !h.expr_refs_rel(root, r, relid)?
                    && let Some(k) = h.ix_key_pos(ix, vi.varattno)?
                    && (h.ix_op_in_opfamily(ix, k, oi.opno)?
                        || !h.ix_has_eq_member(ix, k, vi.vartype)?)
                {
                    return Ok(true);
                }
            }
            if r != 0 && h.expr_kind(r)? == EK_VAR {
                let vi = h.var_info(r)?;
                if vi.varno == relid
                    && vi.varlevelsup == 0
                    && !h.expr_refs_rel(root, l, relid)?
                    && let Some(k) = h.ix_key_pos(ix, vi.varattno)?
                {
                    let comm = h.commutator(oi.opno)?;
                    if (comm != 0 && h.ix_op_in_opfamily(ix, k, comm)?)
                        || !h.ix_has_eq_member(ix, k, vi.vartype)?
                    {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        EK_SCALAR_ARRAY => {
            let (use_or, opno, args) = h.scalar_array_info(clause)?;
            if !use_or || h.list_len(args)? != 2 {
                return Ok(false);
            }
            let raw_l = h.list_nth(args, 0)?;
            let l = h.strip_relabel(raw_l)?;
            let r = h.list_nth(args, 1)?;
            if l == 0 || h.expr_kind(l)? != EK_VAR {
                return Ok(false);
            }
            let vi = h.var_info(l)?;
            if vi.varno != relid || vi.varlevelsup != 0 || h.expr_refs_rel(root, r, relid)? {
                return Ok(false);
            }
            let Some(k) = h.ix_key_pos(ix, vi.varattno)? else {
                return Ok(false);
            };
            h.ix_op_in_opfamily(ix, k, opno)
        }
        _ => Ok(false),
    }
}
