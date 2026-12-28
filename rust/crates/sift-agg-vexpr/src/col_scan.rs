//! Safe columnar scan (`Sift Scan`) opfamily clause classification, cost calculation,
//! and batch row-selection helpers moved out of `src/agg/col_scan.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast::EK_BOOL_AND;
use crate::ast::EK_BOOL_NOT;
use crate::ast::EK_BOOL_OR;
use crate::ast::EK_NULLTEST;
use crate::ast::EK_OP;
use crate::ast::EK_ROWCMP;
use crate::ast::EK_SCALAR_ARRAY;
use crate::ast::EK_VAR;
use crate::ast::OID_BOOL;
use crate::ast::PgAstHost;
use crate::ast::PgPtr;

pub(crate) const SIFT_HEAP_VISIT_OPS: f64 = 7.0;

#[derive(Debug)]
pub struct ColScanRelEligibleArgs {
    pub enable_agg: bool,
    pub enable_col_scan: bool,
    pub enable_indexscan: bool,
    pub planning_without: bool,
    pub is_rte_rel: bool,
    pub is_baserel: bool,
    pub has_quals: bool,
    pub has_rowmarks: bool,
    pub is_result_rel: bool,
    pub has_upper_ops: bool,
    pub base_rel_ok: bool,
    pub reads_sys_col: bool,
}
/// Checks whether a base relation is eligible for `Sift Scan` (`sift_agg_col_scan_rel_paths`).
#[inline]
pub fn col_scan_rel_eligible(
    ColScanRelEligibleArgs {
        enable_agg,
        enable_col_scan,
        enable_indexscan,
        planning_without,
        is_rte_rel,
        is_baserel,
        has_quals,
        has_rowmarks,
        is_result_rel,
        has_upper_ops,
        base_rel_ok,
        reads_sys_col,
    }: ColScanRelEligibleArgs,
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

#[derive(Debug)]
pub struct ColScanPathCostsArgs {
    pub cover: bool,
    pub open: f64,
    pub scan: f64,
    pub target_startup: f64,
    pub target_per_tuple: f64,
    pub qual_startup: f64,
    pub qual_per_tuple: f64,
    pub cpu_tuple_cost: f64,
    pub rows: f64,
    pub pushed_rows: f64,
    pub fetch_cost: f64,
}
/// Computes `(startup, total)` path costs for a covering or heap-fetching `Sift Scan`.
#[inline]
pub fn col_scan_path_costs(
    ColScanPathCostsArgs {
        cover,
        open,
        scan,
        target_startup,
        target_per_tuple,
        qual_startup,
        qual_per_tuple,
        cpu_tuple_cost,
        rows,
        pushed_rows,
        fetch_cost,
    }: ColScanPathCostsArgs,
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
