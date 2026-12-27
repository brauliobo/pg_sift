//! Thin C-ABI shim for `src/agg/col_scan.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_vexpr::col_scan_ops` and `PgAstBridge`.

use core::ffi::c_void;

use sift_abi::{HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::col_scan::ColScanHost;
use sift_agg_vexpr::col_scan::col_scan_fetch_cost;
use sift_agg_vexpr::col_scan::col_scan_path_costs;
use sift_agg_vexpr::col_scan::col_scan_rel_eligible;
use sift_agg_vexpr::col_scan::is_index_opfamily_clause;

use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::common::write_opt;

unsafe extern "C" {
    fn sift_col_position(ix: *const c_void, att: i16) -> i32;
    fn sift_col_member(
        ix: *const c_void,
        k: usize,
        oid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_col_equality(
        ix: *const c_void,
        k: usize,
        oid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_col_commute(oid: u32, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_col_references(
        root: *mut HostPlannerInfo,
        expr: *mut c_void,
        relid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_col_row_args(rc: *const c_void, ops: *mut u64) -> u64;
    fn sift_col_array_args(sa: *const c_void, use_or: *mut bool, oid: *mut u32) -> u64;
}
struct ColScanBridge(PgAstBridge);
impl_pg_ast_host_forward!(ColScanBridge);

impl ColScanHost for ColScanBridge {
    fn ix_key_pos(&mut self, ix: PgPtr, attno: i16) -> Result<Option<usize>, Self::Err> {
        // SAFETY: The planner owns this live index.
        let v = unsafe { sift_col_position(ix as _, attno) };
        Ok((v >= 0).then_some(v as usize))
    }

    fn ix_op_in_opfamily(&mut self, ix: PgPtr, k: usize, opno: u32) -> Result<bool, Self::Err> {
        // SAFETY: Planner inputs remain live through the guarded lookup.
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_member(ix as _, k, opno, output, eb)
        })
    }

    fn ix_has_eq_member(&mut self, ix: PgPtr, k: usize, typid: u32) -> Result<bool, Self::Err> {
        // SAFETY: Planner inputs remain live through the guarded lookup.
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_equality(ix as _, k, typid, output, eb)
        })
    }

    fn commutator(&mut self, opno: u32) -> Result<u32, Self::Err> {
        // SAFETY: Planner inputs remain live through the guarded lookup.
        sift_pg_base::guard::host_out(0, |output, eb| unsafe {
            sift_col_commute(opno, output, eb)
        })
    }

    fn expr_refs_rel(&mut self, root: PgPtr, expr: PgPtr, relid: u32) -> Result<bool, Self::Err> {
        // SAFETY: Planner inputs remain live through the guarded lookup.
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_references(root as _, expr as _, relid, output, eb)
        })
    }

    fn rowcompare_parts(&mut self, rc: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let mut ops = 0;
        // SAFETY: The planner owns the row expression.
        let args = unsafe { sift_col_row_args(rc as _, &mut ops) };
        Ok((args, ops))
    }

    fn scalar_array_info(&mut self, sa: PgPtr) -> Result<(bool, u32, PgPtr), Self::Err> {
        let (mut use_or, mut oid) = (false, 0);
        // SAFETY: The planner owns the scalar array expression.
        let args = unsafe { sift_col_array_args(sa as _, &mut use_or, &mut oid) };
        Ok((use_or, oid, args))
    }
}

/// Checks `sift_agg_col_scan_rel_paths` base relation eligibility.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_col_scan_rel_eligible(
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
    col_scan_rel_eligible(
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
    )
}

/// Computes `col_scan_fetch_cost`.
pub fn sift_rs_col_scan_fetch_cost(
    rows: f64,
    pages: f64,
    fetch_cost: f64,
    cold_share: f64,
    spc_random: f64,
    cpu_operator_cost: f64,
) -> f64 {
    col_scan_fetch_cost(
        rows,
        pages,
        fetch_cost,
        cold_share,
        spc_random,
        cpu_operator_cost,
    )
}

/// Computes covering or heap-fetching `(startup, total)` path costs.
///
/// # Safety
/// `startup_out` and `total_out` are valid writable pointers when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_scan_path_costs(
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
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    let (startup, total) = col_scan_path_costs(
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
    );
    // SAFETY: output pointers are valid when non-null.
    unsafe {
        write_opt(startup_out, startup);
        write_opt(total_out, total);
    }
}

/// Drives `is_index_opfamily_clause`.
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
pub unsafe fn sift_rs_col_scan_opfamily_clause(
    root: *mut HostPlannerInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    clause: *const c_void,
    relid: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut h = ColScanBridge(PgAstBridge);
    let ok = is_index_opfamily_clause(&mut h, root as u64, ix as u64, clause as u64, relid)?;
    // SAFETY: `out` is valid when non-null.
    unsafe { write_opt(out, ok) };
    Ok(())
}
