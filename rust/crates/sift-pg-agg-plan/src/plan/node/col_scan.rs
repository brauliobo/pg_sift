use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::common::write_opt;
use core::ffi::c_void;
use sift_abi::{HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::col_scan::{ColScanHost, is_index_opfamily_clause};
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
        let v = unsafe { sift_col_position(ix as _, attno) };
        Ok((v >= 0).then_some(v as usize))
    }
    fn ix_op_in_opfamily(&mut self, ix: PgPtr, k: usize, opno: u32) -> Result<bool, Self::Err> {
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_member(ix as _, k, opno, output, eb)
        })
    }
    fn ix_has_eq_member(&mut self, ix: PgPtr, k: usize, typid: u32) -> Result<bool, Self::Err> {
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_equality(ix as _, k, typid, output, eb)
        })
    }
    fn commutator(&mut self, opno: u32) -> Result<u32, Self::Err> {
        sift_pg_base::guard::host_out(0, |output, eb| unsafe {
            sift_col_commute(opno, output, eb)
        })
    }
    fn expr_refs_rel(&mut self, root: PgPtr, expr: PgPtr, relid: u32) -> Result<bool, Self::Err> {
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_col_references(root as _, expr as _, relid, output, eb)
        })
    }
    fn rowcompare_parts(&mut self, rc: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let mut ops = 0;
        let args = unsafe { sift_col_row_args(rc as _, &mut ops) };
        Ok((args, ops))
    }
    fn scalar_array_info(&mut self, sa: PgPtr) -> Result<(bool, u32, PgPtr), Self::Err> {
        let (mut use_or, mut oid) = (false, 0);
        let args = unsafe { sift_col_array_args(sa as _, &mut use_or, &mut oid) };
        Ok((use_or, oid, args))
    }
}
pub unsafe fn sift_rs_col_scan_opfamily_clause(
    root: *mut HostPlannerInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    clause: *const c_void,
    relid: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut h = ColScanBridge(PgAstBridge);
    let ok = is_index_opfamily_clause(&mut h, root as u64, ix as u64, clause as u64, relid)?;
    unsafe { write_opt(out, ok) };
    Ok(())
}
