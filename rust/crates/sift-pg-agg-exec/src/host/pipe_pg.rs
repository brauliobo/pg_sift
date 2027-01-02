#[cfg(feature = "host-pg")]
use crate::abi::par::{CSiftAggParDsmHdr, CSiftAggParShape};
#[cfg(feature = "host-pg")]
use crate::shared::ile_keys_src::CSiftAggRelSource;
#[cfg(feature = "host-pg")]
use crate::shared::plan::expr_lower::CSiftAggInput;
#[cfg(feature = "host-pg")]
use crate::vexpr::eval::VexprExtReq;
#[cfg(feature = "host-pg")]
use crate::win::partsort::CSiftAggBatch;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use sift_abi::acc::Acc;
#[cfg(feature = "host-pg")]
use sift_abi::handles::{DsmSegment, SiftAggCall, SiftAggFoundStats, SiftAggGroup, SiftAggState};
#[cfg(feature = "host-pg")]
use sift_abi::{HostPlannerInfo, PgExecutorState, PgExplainState, PgList, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_pg_base::sys::pg::{PlanState, RangeTblEntry, RawVoid, RelOptInfo};

crate::agg_exec_hooks! {
    pipe_pg: PipePgHooks;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_par_dsm_init(raw: *mut u8, seg: *mut DsmSegment, sh: *const CSiftAggParShape, granules: *const u32) -> *mut CSiftAggParDsmHdr;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_par_dsm_reinit(hdr: *mut CSiftAggParDsmHdr, granules: *const u32);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pg_group_datum(ptr0: *const SiftAggGroup, ptr1: *const SiftAggCall, ptr2: *const Acc, value2: *mut u64, value3: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vector_arithmetic(req: *mut VexprExtReq);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vector_cast(req: *mut VexprExtReq);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vector_numeric(req: *mut VexprExtReq);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vector_string(req: *mut VexprExtReq);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vector_run(req: *mut VexprExtReq);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_explain_sources(node: *mut SiftAggState, es: *mut PgExplainState);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_explain_aggregates(node: *mut SiftAggState, ancestors: *mut PgList, es: *mut PgExplainState);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_explain_group_stats(node: *mut SiftAggState, es: *mut PgExplainState, spills: u64);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_explain_devices(node: *mut SiftAggState, es: *mut PgExplainState, found: *const SiftAggFoundStats);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_fallback(state: *mut SiftAggState);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_detach(ps: *mut PlanState);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_relation(root: *mut RawVoid, rel: *mut RelOptInfo, rte: *mut RangeTblEntry, id: *mut u32, quals: *mut *mut PgList) -> u64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_clause(root: *mut RawVoid, ri: *mut RawVoid, input: *mut CSiftAggInput, source: *const CSiftAggInput, id: u32, clause: *mut *mut RawVoid, batch: *mut *mut RawVoid) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_attrs(rel: *mut RelOptInfo, heapoid: u32, count: *mut c_int) -> *mut i16;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_price(root: *mut HostPlannerInfo, rel: *mut RelOptInfo, src: *const CSiftAggRelSource, quals: *mut PgList, pushed: *mut RawVoid, cover: bool, c: *mut f64);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_plan(root: *mut HostPlannerInfo, rel: *mut RawVoid, best: *mut RawVoid, tlist: *mut RawVoid, clauses: *mut RawVoid) -> *mut RawVoid;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_begin(cs: *mut RawVoid, estate: *mut PgExecutorState, priv_out: *mut *mut RawVoid, atts: *mut *mut i16, count: *mut c_int, values: *mut *mut u64, nulls: *mut *mut bool) -> *mut RawVoid;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_open(cs: *mut RawVoid, input: *mut CSiftAggInput, vector: *mut RawVoid, raw: *mut RawVoid, indexoid: u32, relid: u32, batch: *mut *mut RawVoid, expr: *mut *mut RawVoid, heapoid: *mut u32) -> *mut RawVoid;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_emit(cs: *mut RawVoid, req: *mut RawVoid, src: *mut RawVoid, batch: *mut CSiftAggBatch, pos: *mut u16) -> *mut RawVoid;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_scan_pg_release(src: *mut *mut RawVoid, ctx: *mut *mut RawVoid, node: *mut RawVoid, rescan: bool);
}
