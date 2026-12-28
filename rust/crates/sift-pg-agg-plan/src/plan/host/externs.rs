#![cfg(feature = "host-pg")]
pub use crate::hooks::group_int_datum;
pub use crate::hooks::sift_col_rel;
pub use crate::pg::externs::IndexGetRelation;
pub use crate::plan::node::direct::tuplestore_gettupleslot;
use core::ffi::c_int;
pub use sift_pg_agg_abi::externs::{
    CreateExecutorState, ExecIndexEvalRuntimeKeys, GetActiveSnapshot, InitMaterializedSRF,
    RelationGetNumberOfBlocksInFork, compute_parallel_worker, index_endscan, pnstrdup,
    sift_vis_nblocks, try_index_open, tuplestore_end,
};
sift_pg_base::pg_extern! {
    pub fn CreateStandaloneExprContext() -> *mut sift_abi::PgExprContext;
    pub fn ExecIndexBuildScanKeys(ps: *mut sift_abi::handles::PlanState, ix: *mut sift_abi::HostRel, qs: *mut sift_abi::PgList, is_ob: bool, sk: *mut *mut sift_abi::handles::ScanKeyData, nk: *mut c_int, rt: *mut *mut sift_abi::handles::IndexRuntimeKeyInfo, nrt: *mut c_int, ak: *mut *mut sift_abi::PgNode, nak: *mut c_int);
    pub fn ExecInitQual(qs: *mut sift_abi::PgList, ps: *mut sift_abi::handles::PlanState) -> *mut sift_abi::handles::ExprState;
    pub fn ExecPrepareExpr(expr: *mut sift_abi::handles::Expr, es: *mut sift_abi::PgExecutorState) -> *mut sift_abi::handles::ExprState;
    pub fn ScanKeyInit(sk: *mut sift_abi::handles::ScanKeyData, att: i16, strat: u16, proc: u32, arg: u64);
    pub fn deparse_expression(n: *mut sift_abi::PgNode, ctx: *mut sift_abi::PgList, fp: bool, si: bool) -> *mut sift_abi::PgNode;
    pub fn getTypeInputInfo(ty: u32, ti: *mut u32, iop: *mut u32);
    pub fn index_getnext_slot(sc: *mut sift_abi::HostIndexScan, dir: c_int, sl: *mut sift_abi::HostSlot) -> bool;
    pub fn index_rescan(sc: *mut sift_abi::HostIndexScan, sk: *mut sift_abi::handles::ScanKeyData, nk: c_int, ob: *mut sift_abi::handles::ScanKeyData, nob: c_int);
    pub fn sift_ap_s1_cb(idx: u32) -> *mut sift_abi::PgNode;
    pub fn tuplestore_tuple_count(ts: *mut sift_abi::handles::Tuplestorestate) -> i64;
}
