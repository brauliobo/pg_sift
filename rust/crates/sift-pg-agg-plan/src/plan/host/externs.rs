//! Shared single-definition PG/C externs used by multiple `ap_host_*`/`pb_ap`/`s1_ap` modules.
#![cfg(feature = "host-pg")]
#![allow(dead_code)]

pub use crate::hooks::group_int_datum;
pub use crate::hooks::sift_col_rel;
use core::ffi::{c_int, c_void};

pub use crate::pg::externs::IndexGetRelation;
pub use sift_pg_agg_abi::externs::CreateExecutorState;
pub use sift_pg_agg_abi::externs::GetActiveSnapshot;
pub use sift_pg_agg_abi::externs::InitMaterializedSRF;
pub use sift_pg_agg_abi::externs::RelationGetNumberOfBlocksInFork;
pub use sift_pg_agg_abi::externs::compute_parallel_worker;
pub use sift_pg_agg_abi::externs::index_endscan;
pub use sift_pg_agg_abi::externs::pnstrdup;
pub use sift_pg_agg_abi::externs::sift_vis_nblocks;
pub use sift_pg_agg_abi::externs::try_index_open;
pub use sift_pg_agg_abi::externs::tuplestore_end;

pub use crate::plan::node::direct::tuplestore_gettupleslot;
pub use sift_pg_agg_abi::externs::ExecIndexEvalRuntimeKeys;

unsafe extern "C" {
    pub fn CreateStandaloneExprContext() -> *mut sift_abi::PgExprContext;
    pub fn ExecIndexBuildScanKeys(
        ps: *mut c_void,
        ix: *mut c_void,
        qs: *mut c_void,
        is_ob: bool,
        sk: *mut *mut c_void,
        nk: *mut c_int,
        rt: *mut *mut c_void,
        nrt: *mut c_int,
        ak: *mut *mut c_void,
        nak: *mut c_int,
    );
    pub fn ExecInitQual(qs: *mut c_void, ps: *mut c_void) -> *mut c_void;
    pub fn ExecPrepareExpr(expr: *mut c_void, es: *mut c_void) -> *mut c_void;
    pub fn ScanKeyInit(sk: *mut c_void, att: i16, strat: u16, proc: u32, arg: u64);
    pub fn deparse_expression(n: *mut c_void, ctx: *mut c_void, fp: bool, si: bool) -> *mut c_void;
    pub fn getTypeInputInfo(ty: u32, ti: *mut u32, iop: *mut u32);
    pub fn index_getnext_slot(sc: *mut c_void, dir: c_int, sl: *mut sift_abi::HostSlot) -> bool;
    pub fn index_rescan(sc: *mut c_void, sk: *mut c_void, nk: c_int, ob: *mut c_void, nob: c_int);
    pub fn sift_ap_s1_cb(idx: u32) -> *mut c_void;
    pub fn tuplestore_tuple_count(ts: *mut c_void) -> i64;
}
