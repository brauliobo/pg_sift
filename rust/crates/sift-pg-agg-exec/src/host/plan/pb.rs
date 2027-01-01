//! Hooks into `sift-ffi`'s plan side.

#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::{
    pg::borrow::{PgListRef, PgRef},
    sys::pg::Node,
};
crate::agg_exec_hooks! {
    plan_pb: PlanPbHooks;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_topk_offset_cost(n: f64, k: f64, page: f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_arm_priced(ar: *mut core::ffi::c_void, sc: f64, nm: f64);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_arm_refused_by(ar: *mut core::ffi::c_void, w: u32, dt: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_arm_used(lv: core::ffi::c_int, ar: *mut core::ffi::c_char);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_group_exprs_of(r:Option<PgRef<'_,sift_abi::HostPlannerInfo>>) -> Result<PgListRef<'_,Node>,SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_group_spill_cost(s: *mut sift_abi::handles::SiftAggSpec, g: f64, r: f64, nb: *mut f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_kind_takes(k: u32, t: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_normal_cost(l: *mut sift_abi::HostRelOptInfo, k: f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_plan_base_relids(r: *mut sift_abi::HostPlannerInfo, l: *mut sift_abi::HostRelOptInfo) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_refuse(ar: *mut core::ffi::c_void, w: u32, dt: *mut core::ffi::c_void, sc: f64, nm: f64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_text_qual_of(cl: *mut sift_abi::PgNode, ri: u32, q: *mut sift_abi::handles::SiftTextQual, co: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_base_lead_att(ri:u32,tb:bool,ix:Option<PgRef<'_,sift_abi::HostIndexOptInfo>>) -> Result<i16,SiftError>;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_window_alloc(sp: *mut core::ffi::c_void, np: core::ffi::c_int, no: core::ffi::c_int, nf: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_window_datum(s: *mut core::ffi::c_void, f: core::ffi::c_int, v: *mut core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_window_step(r: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_datebin_raise(s: u32);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_numavg_datum(a: *mut core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_clause_prune(r:Option<PgRef<'_,sift_abi::HostPlannerInfo>>,cl:PgListRef<'_,Node>,ld:i16) -> Result<f64,SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_quals_sel(r:Option<PgRef<'_,sift_abi::HostPlannerInfo>>,q:PgListRef<'_,Node>,vr:i32) -> Result<f64,SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_star_scan_keys(r: *mut sift_abi::handles::SiftAggStarRun, ix: *mut sift_abi::HostRel, ks: *mut sift_pg_base::sys::pg::ScanKeyData, nk: core::ffi::c_int, im: u32, n: *mut i32) -> *mut sift_pg_base::sys::pg::ScanKeyData;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_table_prune(r: *mut sift_abi::HostPlannerInfo, ri: u32, cl: *mut sift_abi::PgList, ld: i16) -> f64;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_two_dim_cost(ap:PgListRef<'_,Node>) -> Result<f64,SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_two_shared_savings(ap:PgListRef<'_,Node>) -> f64;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_var_clustered(r:Option<PgRef<'_,sift_abi::HostPlannerInfo>>,v:Option<PgRef<'_,Node>>,ld:i16) -> Result<f64,SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_win_compatible_order(wcs:PgListRef<'_,Node>,te:PgListRef<'_,Node>) -> Result<Option<usize>,SiftError>;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_win_frame(wc: *mut sift_pg_base::sys::pg::WindowClause, rg: *mut core::ffi::c_void, hf: *mut core::ffi::c_void, fr: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_win_rolling_frame(wc: *mut sift_pg_base::sys::pg::WindowClause, o: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_window_open(cx: *mut sift_abi::HostMemCtx, sp: *mut core::ffi::c_void, sr: *mut sift_abi::handles::SiftAggSource, cy: *mut core::ffi::c_void, em: *mut core::ffi::c_void, ea: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [] safe fn sift_text_qual_holds(q: &sift_abi::handles::SiftTextQual, bytes: &[u8]) -> bool;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_fetch_cost(is_table: bool) -> f64;
}
