use crate::shared::sys::crt_expr_eval::CSiftAggPgExpr;
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CSiftAggExec {
    pub ps: *mut sift_abi::handles::PlanState,
    pub qual: *mut CSiftAggPgExpr,
    pub qual_uncast: *mut CSiftAggPgExpr,
    pub item: *mut *mut CSiftAggPgExpr,
    pub heap_qual: *mut sift_abi::handles::ExprState,
    pub joined: *mut *mut crate::pipe::direct::CSiftAggKeyExpr,
    pub map_joined: *mut *mut CSiftAggPgExpr,
    pub map_resid: *mut *mut CSiftAggPgExpr,
}
