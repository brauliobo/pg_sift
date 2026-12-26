//! Shared single-definition PG/C externs used by multiple `ap_host_*`/`pb_ap`/`s1_ap` modules.
#![cfg(feature = "host-pg")]
#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_void};

pub(crate) use crate::bm25::pg_a::host_a::sift_vis_nblocks;
pub(crate) use crate::bm25::pg_b::pg_syms::CreateExecutorState;
pub(crate) use crate::bm25::pg_b::pg_syms::GetActiveSnapshot;
pub(crate) use crate::bm25::pg_b::pg_syms::InitMaterializedSRF;
pub(crate) use crate::bm25::pg_b::pg_syms::RelationGetNumberOfBlocksInFork;
pub(crate) use crate::bm25::pg_b::pg_syms::compute_parallel_worker;
pub(crate) use crate::bm25::pg_b::pg_syms::try_index_open;
pub(crate) use crate::bm25::pg_b::pg_syms::tuplestore_end;
pub(crate) use crate::f2::preagg::api::exec_read::pnstrdup;
pub(crate) use crate::f2::preagg::lookup_cache_rs::index_endscan;
pub(crate) use crate::pg::externs::IndexGetRelation;

pub(crate) use crate::r3_aex_ffi::two_ops_exec::ExecIndexEvalRuntimeKeys;
pub(crate) use crate::r3_apv_ffi::core_a::direct::tuplestore_gettupleslot;

unsafe extern "C" {
    pub(crate) fn CreateStandaloneExprContext() -> *mut c_void;
    pub(crate) fn ExecIndexBuildScanKeys(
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
    pub(crate) fn ExecInitQual(qs: *mut c_void, ps: *mut c_void) -> *mut c_void;
    pub(crate) fn ExecPrepareExpr(expr: *mut c_void, es: *mut c_void) -> *mut c_void;
    pub(crate) fn ScanKeyInit(sk: *mut c_void, att: i16, strat: u16, proc: u32, arg: u64);
    pub(crate) fn deparse_expression(
        n: *mut c_void,
        ctx: *mut c_void,
        fp: bool,
        si: bool,
    ) -> *mut c_void;
    pub(crate) fn getTypeInputInfo(ty: u32, ti: *mut u32, iop: *mut u32);
    pub(crate) fn group_int_datum(ty: u32, x: i64) -> u64;
    pub(crate) fn index_getnext_slot(sc: *mut c_void, dir: c_int, sl: *mut c_void) -> bool;
    pub(crate) fn index_rescan(
        sc: *mut c_void,
        sk: *mut c_void,
        nk: c_int,
        ob: *mut c_void,
        nob: c_int,
    );
    pub(crate) fn sift_ap_s1_cb(idx: u32) -> *mut c_void;
    pub(crate) fn sift_col_rel(r: *mut c_void) -> *const c_void;
    pub(crate) fn tuplestore_tuple_count(ts: *mut c_void) -> i64;
}
