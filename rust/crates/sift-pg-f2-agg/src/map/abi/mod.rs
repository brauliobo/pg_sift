mod bind;
pub mod ext;
pub use crate::consts::{SIFT_AGG_XELEM_COLS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_VQUAL_MAX_SPANS};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
pub use bind::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
pub use ext::*;
use sift_f2_agg::map_preagg::contract_emit::PlanCubeInfo;
pub use sift_f2_agg::shared_f2_agg_abi_types::{CMapAttrKey, CMapReqBind, CMapReqLeaf};
use sift_pg_agg_exec::compat::agg1_exec_ffi::CSiftAggBudget;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
pub use sift_pg_base::abi::consts::SIFT_STAR_MAX_PAY;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::CSiftF2PullSpec;
use sift_pg_f2_scope::shared::F2_XELEM_COLS;
pub use sift_pg_f2_scope::shared::MAP_REQ_CAP;
pub use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapCellPlan {
    pub cells: *mut u32,
    pub mult: *mut u32,
    pub ldim_first: *mut u32,
    pub moff: *mut u32,
    pub mrows: *mut u32,
    pub ncells: u32,
    pub reserved: u64,
}
#[derive(Debug)]
pub struct CMapPreagg<'r> {
    pub run: &'r crate::map::run::MapRun<'r>,
    pub stored_granules: bool,
    pub dims: u64,
    pub fonly: u64,
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
    pub mapped_eev: *mut sift_abi::handles::SiftAggElemEval,
    pub mapped_eev_cols: u64,
    pub list_ext: *mut CSiftTwoExtPlan,
    pub list_bind: CMapListBindCtx,
    pub validation_mem: sift_pg_base::abi::engine::CMemTracker,
    pub cur_derived: *mut SiftDerivedListPart,
    pub layout_mapped: bool,
    pub layout_outputs: [i16; 2],
    pub nn_col: c_int,
    pub has_count_rows: bool,
    pub rows_tag: u64,
    pub range_dim: c_int,
    pub range_leaf: c_int,
    pub month_key_idx: c_int,
    pub month_leaf: c_int,
    pub fdims: [crate::preagg::dist::CSiftPreaggFilterDim; 16],
    pub nfdims: c_int,
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub has_period_row: bool,
    pub period_row: u32,
    pub scope_mult: u32,
    pub rpay: [c_int; SIFT_AGG_MAX_KEYS],
    pub dist_rpay: [c_int; SIFT_AGG_MAX_KEYS],
    pub rvec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    pub rvalid: [*mut u64; SIFT_AGG_MAX_KEYS],
    pub keyvec: *mut *mut CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub psets: *mut c_void,
    pub match_rows: crate::preagg::elem::range::MatchRows,
    pub ev: [CSiftVec; F2_XELEM_COLS],
    pub dv: CSiftVec,
    pub dvals: *mut i64,
    pub dist_aggs: *mut c_int,
    pub dist_seen: *mut bool,
    pub dvals_cap: u32,
    pub keep: [u64; sift_vec::VEC_WORDS + 1],
    pub acc: *mut sift_abi::acc::Acc,
    pub pcx: *mut c_void,
    pub bcx: *mut sift_abi::HostMemCtx,
    pub payload_cx: *mut sift_abi::HostMemCtx,
    pub gcx: *mut c_void,
    pub part_gen: u64,
    pub part_bound: bool,
    pub part_exc_loaded: bool,
    pub zones: crate::map::zones::ZoneCache,
    pub bound: bool,
    pub emb_checked: bool,
    pub emb_unusable: bool,
    pub preds_checked: bool,
    pub dict_gen: u64,
    pub bound_record: SiftDerivedRecord,
    pub layout: CSiftPreaggBindLayout,
    pub part_preds: CSiftPreaggPredBind,
    pub pb: CMapBind,
    pub part_cache: *mut CMapStoredPartCache,
    pub part_cache_n: c_int,
    pub cur_cache: *mut CMapStoredPartCache,
    pub members_read: u64,
    pub member_rows_read: u64,
    pub stored: *mut c_void,
    pub lazy_stored: *mut c_void,
    pub stored_rejected_mask: u64,
    pub part_rejected_mask: u64,
    pub permanent_no_cube: bool,
    pub part_no_cube: bool,
    pub dim_ctx: CMapDimCtx,
    pub req_const_null: [bool; MAP_REQ_CAP],
    pub req_const_val: [i64; MAP_REQ_CAP],
    pub span_lo: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub span_hi: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub misses: crate::preagg::core::misses::Misses,
}
/// C-ABI mirror of `MapCombineSpan` (`src/col/f2/agg/scan_int.h`, size 3320).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCombineSpan {
    pub pb: CMapBind,
    pub record: SiftDerivedRecord,
    pub gran: CPreaggGran,
    pub plan: CMapCellPlan,
    pub match_rows: *mut u32,
    pub nmatch: u32,
    pub has_record: bool,
    pub pruned: bool,
    pub need_live: bool,
    pub whole: bool,
    pub done: bool,
    pub has_plan: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub _pad0: [u8; 3],
    pub const_month: i64,
}
sift_pg_base::from_zeros!(CMapCombineSpan);
const _: () = {
    assert!(size_of::<CMapReqLeaf>() == 8);
    assert!(size_of::<CMapReqBind>() == 12);
};
/// The predicates of a pull, in the form that the pruning code reads.
#[inline]
pub(crate) const fn pull_preds(ps: &CSiftF2PullSpec) -> *const SiftColPred {
    ps.pred.cast()
}
#[inline]
pub(crate) fn cube_info(cd: &CSiftPreaggCubeDesc) -> PlanCubeInfo<'_> {
    PlanCubeInfo {
        flags: cd.flags,
        ndims: cd.ndims as usize,
        nmeasures: cd.nmeasures as usize,
        ndistinct: cd.ndistinct as usize,
        bin_meas: cd.bin_meas,
        dim_leaf: &cd.dim_leaf,
        dim_kind: &cd.dim_kind,
        meas_leaf: &cd.meas_leaf,
        meas_kind: &cd.meas_kind,
        dist_leaf: &cd.dist_leaf,
    }
}
#[inline]
pub(crate) fn make_str_view(p: *const u8, len: u32) -> CSiftStrView {
    if p.is_null() {
        return CSiftStrView::empty();
    }
    sift_pg_f2_scope::shared::make_str_view(p, len)
}
#[inline]
pub(crate) unsafe fn budget_try_reserve(b: *mut CSiftAggBudget, comp: usize, bytes: u64) -> bool {
    if b.is_null() || bytes == 0 {
        return true;
    }
    let br = unsafe { &mut *b };
    if br.total != u64::MAX && (bytes > br.total || br.reserved > br.total - bytes) {
        return false;
    }
    br.comp_cur[comp] += bytes;
    br.reserved += bytes;
    if br.comp_cur[comp] > br.comp_peak[comp] {
        br.comp_peak[comp] = br.comp_cur[comp];
    }
    if br.reserved > br.peak_total {
        br.peak_total = br.reserved;
    }
    true
}
#[inline]
pub(crate) unsafe fn budget_release(b: *mut CSiftAggBudget, comp: usize, bytes: u64) {
    if b.is_null() || bytes == 0 {
        return;
    }
    let br = unsafe { &mut *b };
    let drop = bytes.min(br.comp_cur[comp]);
    br.comp_cur[comp] -= drop;
    br.reserved = br.reserved.saturating_sub(drop);
}
#[inline]
pub(crate) const fn zone_const(z: &SiftZone, nrows: u32) -> Option<i64> {
    if z.nnull == nrows { None } else { Some(z.min_bits as i64) }
}
