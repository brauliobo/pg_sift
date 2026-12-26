//! Shared verified C-ABI mirrors for `src/col/f2/agg/map_preagg*.c` (`map_preagg_int.h`).
//!
//! All struct sizes and key field offsets are checked at compile time and by `scripts/check/rust-abi.py`.

pub mod ext;
pub use ext::*;

use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

use sift_f2_agg::map_preagg::contract_emit::PlanCubeInfo;

use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::live::CLiveGran;
use sift_pg_agg_exec::compat::agg1_exec_ffi::CSiftAggBudget;
use sift_pg_agg_exec::{CSiftStrView, CSiftStrViewTail};

use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::derived_abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

pub use crate::consts::{SIFT_AGG_XELEM_COLS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_VQUAL_MAX_SPANS};
pub use sift_pg_base::abi::consts::SIFT_STAR_MAX_PAY;
pub use sift_pg_f2_scope::shared::MAP_REQ_CAP;
pub use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;

pub use sift_pg_f2_scope::shared::CMapReqLeaf;

pub use sift_pg_f2_scope::shared::CMapReqBind;

pub use sift_pg_f2_scope::shared::CMapAttrKey;

pub use sift_pg_f2_scope::shared::CMapDimBind;

pub use sift_pg_f2_scope::shared::CMapPreaggVqual;

pub use sift_pg_f2_scope::shared::CMapElemBind;

pub use sift_pg_f2_scope::shared::CMapPredBind;

pub use sift_pg_f2_scope::shared::CMapBind;

pub use sift_pg_f2_scope::shared::CMapStoredPartCache;

pub use sift_pg_f2_scope::shared::CMapJExpr;

pub use sift_pg_f2_scope::shared::CMapDimCtx;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCellPlan {
    pub cells: *mut u32,
    pub mult: *mut u32,
    pub ldim_first: *mut u32,
    pub moff: *mut u32,
    pub mrows: *mut u32,
    pub ncells: u32,
    pub reserved: u64,
}

pub use sift_pg_f2_scope::shared::CMapUnEmit;

pub use sift_pg_f2_scope::shared::CMapAggPipe;

pub use sift_pg_f2_scope::shared::CMapPullSpec;

pub use sift_pg_f2_scope::shared::CMapUnRun;

pub use sift_pg_f2_scope::shared::CMapPreagg;

/// C-ABI mirror of `MapCombineSpan` (`src/col/f2/agg/map_preagg_int.h`, size 3320).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCombineSpan {
    pub pb: CMapBind,
    pub record: SiftDerivedRecord,
    pub gran: CLiveGran,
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

const _: () = {
    assert!(size_of::<CMapReqLeaf>() == 8);
    assert!(size_of::<CMapReqBind>() == 12);
    assert!(size_of::<CMapDimBind>() == 800);
    assert!(size_of::<CMapPreaggVqual>() == 2600);
    assert!(offset_of!(CMapPreaggVqual, leaf) == 12);
    assert!(offset_of!(CMapPreaggVqual, excl) == 24);
    assert!(offset_of!(CMapPreaggVqual, nexcl) == 1048);
    assert!(offset_of!(CMapPreaggVqual, dpred) == 1056);
    assert!(offset_of!(CMapPreaggVqual, ndpred) == 2080);
    assert!(offset_of!(CMapPreaggVqual, nspans) == 2084);
    assert!(size_of::<CMapElemBind>() == 440);
    assert!(offset_of!(CMapElemBind, vq) == 280);
    assert!(offset_of!(CMapElemBind, range_day_only) == 316);
    assert!(offset_of!(CMapElemBind, month_key_dim) == 320);
    assert!(offset_of!(CMapElemBind, cal_stride) == 328);
    assert!(offset_of!(CMapElemBind, cal_typid) == 336);
    assert!(offset_of!(CMapElemBind, cal_date_source) == 340);
    assert!(offset_of!(CMapElemBind, nfdims) == 368);
    assert!(offset_of!(CMapElemBind, fdim_cube) == 372);
    assert!(size_of::<CMapPredBind>() == 88);
    assert!(offset_of!(CMapPredBind, implied) == 0);
    assert!(offset_of!(CMapPredBind, nf_dim) == 8);
    assert!(offset_of!(CMapPredBind, nf_want) == 12);
    assert!(offset_of!(CMapPredBind, pred_zones) == 40);
    assert!(offset_of!(CMapPredBind, pred_zones_done) == 48);
    assert!(offset_of!(CMapPredBind, exc) == 72);
    assert!(offset_of!(CMapPredBind, nexc) == 80);
    assert!(size_of::<CMapBind>() == 2752);
    assert!(offset_of!(CMapBind, bcol) == 1536);
    assert!(offset_of!(CMapBind, dict) == 1584);
    assert!(size_of::<CMapStoredPartCache>() == 3264);
    assert!(offset_of!(CMapStoredPartCache, pb) == 408);
    assert!(offset_of!(CMapStoredPartCache, rej_cube) == 3240);
    assert!(offset_of!(CMapStoredPartCache, row_elems_gen) == 3248);
    assert!(offset_of!(CMapStoredPartCache, row_elems) == 3256);
    assert!(size_of::<CMapJExpr>() == 1888);
    assert!(size_of::<CMapDimCtx>() == 105960);
    assert!(offset_of!(CMapDimCtx, nreq) == 2432);
    assert!(offset_of!(CMapDimCtx, jexpr) == 3608);
    assert!(offset_of!(CMapDimCtx, resid) == 64160);
    assert!(offset_of!(CMapDimCtx, resid_uses_elem0) == 105888);
    assert!(offset_of!(CMapDimCtx, has_ldim_derive) == 105889);
    assert!(size_of::<CMapCellPlan>() == 56);
    assert!(size_of::<CMapUnEmit>() == 216);
    assert!(offset_of!(CMapUnEmit, pgslot) == 120);
    assert!(size_of::<CMapAggPipe>() == 2720);
    assert!(offset_of!(CMapAggPipe, sink) == 16);
    assert!(offset_of!(CMapAggPipe, rows) == 32);
    assert!(offset_of!(CMapAggPipe, dim) == 56);
    assert!(offset_of!(CMapAggPipe, found) == 184);
    assert!(offset_of!(CMapAggPipe, nparts) == 376);
    assert!(offset_of!(CMapAggPipe, fslot) == 508);
    assert!(offset_of!(CMapAggPipe, r#type) == 2176);
    assert!(offset_of!(CMapAggPipe, typlen) == 2184);
    assert!(offset_of!(CMapAggPipe, typbyval) == 2192);
    assert!(offset_of!(CMapAggPipe, rslot) == 2208);
    assert!(offset_of!(CMapAggPipe, key_slot) == 2336);
    assert!(offset_of!(CMapAggPipe, arg_slot) == 2344);
    assert!(size_of::<CMapPullSpec>() == 168);
    assert!(offset_of!(CMapPullSpec, npred) == 48);
    assert!(offset_of!(CMapPullSpec, pred) == 56);
    assert!(offset_of!(CMapPullSpec, router) == 128);
    assert!(size_of::<CMapUnRun>() == 49280);
    assert!(offset_of!(CMapUnRun, spec) == 8);
    assert!(offset_of!(CMapUnRun, x) == 16);
    assert!(offset_of!(CMapUnRun, host) == 24);
    assert!(offset_of!(CMapUnRun, table) == 32);
    assert!(offset_of!(CMapUnRun, stats) == 40);
    assert!(offset_of!(CMapUnRun, vet_heap) == 48);
    assert!(offset_of!(CMapUnRun, vis) == 128);
    assert!(offset_of!(CMapUnRun, star) == 296);
    assert!(offset_of!(CMapUnRun, pipe) == 384);
    assert!(offset_of!(CMapUnRun, ncols) == 9280);
    assert!(offset_of!(CMapUnRun, cols) == 9288);
    assert!(offset_of!(CMapUnRun, nel) == 9300);
    assert!(offset_of!(CMapUnRun, st) == 9328);
    assert!(offset_of!(CMapUnRun, where_preds) == 12370);
    assert!(offset_of!(CMapUnRun, where_empty) == 12371);
    assert!(offset_of!(CMapUnRun, vqual_exact) == 12376);
    assert!(offset_of!(CMapUnRun, eev) == 14528);
    assert!(offset_of!(CMapUnRun, em) == 43064);
    assert!(offset_of!(CMapUnRun, ps) == 43320);
    assert!(offset_of!(CMapUnRun, budget) == 46816);
    assert!(offset_of!(CMapUnRun, scope_col) == 49144);
    assert!(size_of::<CMapPreagg>() == 122560);
    assert!(offset_of!(CMapPreagg, list_bind) == 72);
    assert!(offset_of!(CMapPreagg, validation_mem) == 144);
    assert!(offset_of!(CMapPreagg, cur_derived) == 256);
    assert!(offset_of!(CMapPreagg, layout_mapped) == 264);
    assert!(offset_of!(CMapPreagg, layout_outputs) == 266);
    assert!(offset_of!(CMapPreagg, nn_col) == 272);
    assert!(offset_of!(CMapPreagg, fdims) == 304);
    assert!(offset_of!(CMapPreagg, nfdims) == 560);
    assert!(offset_of!(CMapPreagg, cal_stride) == 568);
    assert!(offset_of!(CMapPreagg, cal_typid) == 576);
    assert!(offset_of!(CMapPreagg, cal_date_source) == 580);
    assert!(offset_of!(CMapPreagg, use_vq_cells) == 581);
    assert!(offset_of!(CMapPreagg, part_gen) == 4632);
    assert!(offset_of!(CMapPreagg, bound) == 4674);
    assert!(offset_of!(CMapPreagg, emb_checked) == 4675);
    assert!(offset_of!(CMapPreagg, emb_unusable) == 4676);
    assert!(offset_of!(CMapPreagg, preds_checked) == 4677);
    assert!(offset_of!(CMapPreagg, dict_gen) == 4680);
    assert!(offset_of!(CMapPreagg, bound_record) == 4688);
    assert!(offset_of!(CMapPreagg, layout) == 5072);
    assert!(offset_of!(CMapPreagg, part_preds) == 12376);
    assert!(offset_of!(CMapPreagg, pb) == 12464);
    assert!(offset_of!(CMapPreagg, members_read) == 15240);
    assert!(offset_of!(CMapPreagg, member_rows_read) == 15248);
    assert!(offset_of!(CMapPreagg, dim_ctx) == 15296);
    assert!(offset_of!(CMapPreagg, span_lo) == 121848);
    assert!(offset_of!(CMapPreagg, misses) == 122360);
    assert!(size_of::<CMapCombineSpan>() == 3320);
    assert!(offset_of!(CMapCombineSpan, record) == 2752);
    assert!(offset_of!(CMapCombineSpan, gran) == 3136);
    assert!(offset_of!(CMapCombineSpan, plan) == 3232);
    assert!(offset_of!(CMapCombineSpan, match_rows) == 3288);
    assert!(offset_of!(CMapCombineSpan, const_month) == 3312);
};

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

/// Builds a `CSiftStrView` referencing `p[..len]` (inline when `len <= 12`).
///
/// # Safety
/// When `len > 0` and `!p.is_null()`, `p` must point to at least `len` readable bytes
/// that outlive the returned view if `len > 12`.
#[inline]
pub(crate) unsafe fn make_str_view(p: *const u8, len: u32) -> CSiftStrView {
    let mut prefix = [0u8; 4];
    let n = len as usize;
    if n > 0 && !p.is_null() {
        // SAFETY: `p` covers `n` readable bytes.
        let s = unsafe { opt_slice(p, n) };
        let k = n.min(4);
        prefix[..k].copy_from_slice(&s[..k]);
        if n <= 12 {
            let mut tail = [0u8; 8];
            if n > 4 {
                tail[..n - 4].copy_from_slice(&s[4..n]);
            }
            return CSiftStrView {
                len,
                prefix,
                u: CSiftStrViewTail { tail },
            };
        }
        return CSiftStrView {
            len,
            prefix,
            u: CSiftStrViewTail {
                ptr: p.cast::<c_char>(),
            },
        };
    }
    CSiftStrView::empty()
}

/// Pure Rust equivalent of `sift_agg_budget_try_reserve` (`src/agg/budget.h`).
///
/// # Safety
/// `b` is null or points to a valid mutable `CSiftAggBudget`.
#[inline]
pub(crate) unsafe fn budget_try_reserve(b: *mut c_void, comp: usize, bytes: u64) -> bool {
    if b.is_null() || bytes == 0 {
        return true;
    }
    // SAFETY: `b` checked non-null; caller guarantees valid `CSiftAggBudget`.
    let br = unsafe { &mut *b.cast::<CSiftAggBudget>() };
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

/// Pure Rust equivalent of `sift_agg_budget_release` (`src/agg/budget.h`).
///
/// # Safety
/// `b` is null or points to a valid mutable `CSiftAggBudget`.
#[inline]
pub(crate) unsafe fn budget_release(b: *mut c_void, comp: usize, bytes: u64) {
    if b.is_null() || bytes == 0 {
        return;
    }
    // SAFETY: `b` checked non-null; caller guarantees valid `CSiftAggBudget`.
    let br = unsafe { &mut *b.cast::<CSiftAggBudget>() };
    let drop = bytes.min(br.comp_cur[comp]);
    br.comp_cur[comp] -= drop;
    br.reserved = br.reserved.saturating_sub(drop);
}

/// Pure Rust equivalent of `sift_agg_preagg_zone_const` (`src/col/f2/agg/preagg_dist.h`).
#[inline]
pub(crate) const fn zone_const(z: &SiftZone, nrows: u32) -> Option<i64> {
    if z.nnull == nrows {
        None
    } else {
        Some(z.min_bits as i64)
    }
}
