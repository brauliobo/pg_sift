//! Thin C-ABI shim for `src/agg/col_scan.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_vexpr::col_scan_ops` and `PgAstBridge`.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::col_scan_ops::{
    ColScanHost, col_scan_fetch_cost, col_scan_path_costs, col_scan_rel_eligible,
    is_index_opfamily_clause,
};
use sift_host::SiftError;

use crate::agg::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::agg::plan::common::write_opt;
use crate::ffi_guard;
use crate::guard::host_try;

const CSOP_IX_KEY_POS: u32 = 1;
const CSOP_IX_OP_IN_OPF: u32 = 2;
const CSOP_IX_HAS_EQ: u32 = 3;
const CSOP_COMMUTATOR: u32 = 4;
const CSOP_EXPR_REFS_REL: u32 = 5;
const CSOP_ROWCMP_PARTS: u32 = 6;
const CSOP_SCALAR_ARRAY: u32 = 7;

unsafe extern "C" {
    fn sift_col_scan_pg_cb(
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

struct ColScanBridge(PgAstBridge);

impl ColScanBridge {
    #[inline]
    fn ccall(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        host_try(|eb| {
            // SAFETY: `sift_col_scan_pg_cb` wraps PG ops in `SIFT_HOST_TRY` and writes <= 4 words.
            unsafe { sift_col_scan_pg_cb(op, a, b, c, out.as_mut_ptr(), eb) }
        })?;
        Ok(out)
    }
}

impl_pg_ast_host_forward!(ColScanBridge);

impl ColScanHost for ColScanBridge {
    fn ix_key_pos(&mut self, ix: PgPtr, attno: i16) -> Result<Option<usize>, Self::Err> {
        let v = self.ccall(CSOP_IX_KEY_POS, ix, attno as i64 as u64, 0)?[0] as i64;
        Ok((v >= 0).then_some(v as usize))
    }

    fn ix_op_in_opfamily(&mut self, ix: PgPtr, k: usize, opno: u32) -> Result<bool, Self::Err> {
        Ok(self.ccall(CSOP_IX_OP_IN_OPF, ix, k as u64, u64::from(opno))?[0] != 0)
    }

    fn ix_has_eq_member(&mut self, ix: PgPtr, k: usize, typid: u32) -> Result<bool, Self::Err> {
        Ok(self.ccall(CSOP_IX_HAS_EQ, ix, k as u64, u64::from(typid))?[0] != 0)
    }

    fn commutator(&mut self, opno: u32) -> Result<u32, Self::Err> {
        Ok(self.ccall(CSOP_COMMUTATOR, u64::from(opno), 0, 0)?[0] as u32)
    }

    fn expr_refs_rel(&mut self, root: PgPtr, expr: PgPtr, relid: u32) -> Result<bool, Self::Err> {
        Ok(self.ccall(CSOP_EXPR_REFS_REL, root, expr, u64::from(relid))?[0] != 0)
    }

    fn rowcompare_parts(&mut self, rc: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let o = self.ccall(CSOP_ROWCMP_PARTS, rc, 0, 0)?;
        Ok((o[0], o[1]))
    }

    fn scalar_array_info(&mut self, sa: PgPtr) -> Result<(bool, u32, PgPtr), Self::Err> {
        let o = self.ccall(CSOP_SCALAR_ARRAY, sa, 0, 0)?;
        Ok((o[0] != 0, o[1] as u32, o[2]))
    }
}

/// Checks `sift_agg_col_scan_rel_paths` base relation eligibility.
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_col_scan_rel_eligible(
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
pub extern "C" fn sift_rs_col_scan_fetch_cost(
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
pub unsafe extern "C" fn sift_rs_col_scan_path_costs(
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
pub unsafe extern "C" fn sift_rs_col_scan_opfamily_clause(
    root: *mut c_void,
    ix: *const c_void,
    clause: *const c_void,
    relid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut h = ColScanBridge(PgAstBridge);
        let ok = is_index_opfamily_clause(&mut h, root as u64, ix as u64, clause as u64, relid)?;
        // SAFETY: `out` is valid when non-null.
        unsafe { write_opt(out, ok) };
        Ok(())
    })
}
