//! Exact C-ABI mirror of `SiftAggState` fields following `CustomScanState css`
//! (`src/agg/exec/int.h`), verified against C `offsetof` by `StaticAssertDecl`
//! in `src/host_pg/agg_exec_pg_a.c`.

use core::ffi::{c_int, c_void};
use sift_abi::HostMemCtx;

use crate::agg::exec::abi::agg::CSiftAggBudget;
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::abi::win_topn::CSiftAggScanSrc;
use crate::agg::exec::gpu::scan_api::CSiftAggGpu;
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::plan_pg_ffi::plan_fuse_scope::CSiftAggFuseArm;

#[repr(C)]
pub(crate) struct CSiftAggStateTail {
    pub spec: *mut CSiftAggSpec,
    pub skip: *mut c_void,
    pub fallback: *mut c_void,
    pub pg_fallback: *mut c_void,
    pub eflags: c_int,
    pub path_avgs: c_int,
    pub path_avgs_checked: bool,
    pub path_avgs_unsafe: bool,
    _pad0: [u8; 2],
    pub nsources: c_int,
    pub sources: *mut CSiftAggScanSrc,
    pub gcx: *mut HostMemCtx,
    pub rcx: *mut HostMemCtx,
    pub pcx: *mut HostMemCtx,
    pub rtkeys_cx: *mut HostMemCtx,
    pub part_at: c_int,
    _pad1: c_int,
    pub group: *mut CSiftAggGroup,
    pub budget: CSiftAggBudget,
    pub exec_budget: *mut CSiftAggBudget,
    pub stats: CSiftAggScanStats,
    pub gpu: CSiftAggGpu,
    pub star: *mut c_void,
    pub star_passes: u32,
    pub star_shared: u32,
    pub star_multipass: bool,
    pub star_preopened: bool,
    _pad2: [u8; 6],
    pub topk: *mut c_void,
    pub order: *mut c_void,
    pub sweep: *mut c_void,
    pub rows: *mut c_void,
    pub row_batch: *mut c_void,
    pub totals: *mut u64,
    pub totals_null: *mut bool,
    pub ran: bool,
    pub explain_only: bool,
    pub source_entered: bool,
    pub route_deferred: bool,
    _pad3: [u8; 4],
    pub arm: CSiftAggFuseArm,
    pub par: *mut c_void,
    pub dict_shared0: [i64; 2],
}

unsafe extern "C" {
    pub(crate) fn sift_agg_state_tail(st: *mut c_void) -> *mut c_void;
}

#[inline]
pub(crate) unsafe fn agg_state_tail<'a>(st: *mut c_void) -> &'a mut CSiftAggStateTail {
    // SAFETY: `sift_agg_state_tail` returns `&((SiftAggState *) st)->spec`.
    unsafe { &mut *sift_agg_state_tail(st).cast::<CSiftAggStateTail>() }
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(CSiftAggStateTail, budget) == 104);
    assert!(offset_of!(CSiftAggStateTail, exec_budget) == 224);
    assert!(offset_of!(CSiftAggStateTail, stats) == 232);
    assert!(offset_of!(CSiftAggStateTail, gpu) == 864);
    assert!(offset_of!(CSiftAggStateTail, star) == 896);
    assert!(offset_of!(CSiftAggStateTail, topk) == 920);
    assert!(offset_of!(CSiftAggStateTail, rows) == 944);
    assert!(offset_of!(CSiftAggStateTail, ran) == 976);
    assert!(offset_of!(CSiftAggStateTail, arm) == 984);
    assert!(offset_of!(CSiftAggStateTail, par) == 1664);
    assert!(size_of::<CSiftAggStateTail>() == 1688);
    assert!(size_of::<crate::plan_pg_ffi::plan_fuse_scope::CSiftAggFuseCohort>() == 720);
};
