pub(crate) use crate::abi::consts::SIFT_PF_MAX_GAP_PAGES;
pub(crate) use crate::f2::consts::COL_CMP_EQ;
pub use crate::f2::consts::COL_CMP_IN;
pub(crate) use crate::f2::consts::SIFT_NULL_SPARSE_MAX_DIV;
pub use crate::f2::consts::{V_MAYBE, V_NO, V_YES};
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::storage::abi::base::{CColPred, CVariantExcSummary};
pub use crate::f2::storage::abi::consts::SIFT_PF_WINDOW_GRANULES;
pub use crate::f2::storage::abi::consts::{SIFT_CFILT_WORDS, SIFT_COL_TID_IDX, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK};
pub(crate) use crate::f2::storage::abi::consts::{SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::proj_scan::CF2Bound;
use crate::f2::storage::col_delta::CPlanSnapshotPrefix;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::f2::storage::store::op_dispatch_scan::skip_kind_is_bloom;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::col::{
    SIFT_COL_CMP_KEY_EXISTS as ABI_COLOP_KEY_EXISTS, SIFT_COL_CMP_NOTNULL as ABI_COLOP_NOTNULL,
    SIFT_COL_CMP_PREFIX as ABI_COLOP_PREFIX, SIFT_COLS_INT, SIFT_COLS_STR,
};
pub(crate) use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, HostSnap};
pub use sift_f2_part::build_scan_consts::*;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanPgInfo {
    pub cx: *mut sift_abi::HostMemCtx,
    pub part_cx: *mut sift_abi::HostMemCtx,
    pub caller_cx: *mut sift_abi::HostMemCtx,
    pub preds: *const CColPred,
    pub psets: *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *const bool,
    pub ret_leaf: *const c_int,
    pub sink_leaves: *const c_int,
    pub sink_dict: *const bool,
    pub skip_gens: *const u64,
    pub part: *const CSiftPartDesc,
    pub pinned_plan: *const CPlanSnapshotPrefix,
    pub router: *const c_void,
    pub bridge: *const c_void,
    pub cands: *const CSiftPointCands,
    pub bound: *const CF2Bound,
    pub preloaded: *const CPinReplayGranule,
    pub zones: *const c_void,
    pub dyn_preds: *const c_void,
    pub grans: *mut c_void,
    pub bscores: *mut f32,
    pub bridge_seen: *mut u64,
    pub bridge_skipped: *mut u64,
    pub keys_lo: *const u8,
    pub keys_hi: *const u8,
    pub keys_ptr: *const c_void,
    pub time_ptr: *const c_void,
    pub keyplan_ptr: *const c_void,
    pub order: *mut SiftAdaptiveFilter,
    pub gran_sink: *const c_void,
    pub gran_arg: *mut c_void,
    pub npreds: c_int,
    pub nret: c_int,
    pub nsink_leaves: c_int,
    pub nskip_gens: c_int,
    pub nzones: c_int,
    pub ndyn_preds: c_int,
    pub bound_sink_leaf: c_int,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub rowwin_hi: u16,
    pub rowwin_fwd: bool,
    pub _pad0: u8,
    pub flags: u32,
}
sift_pg_base::from_zeros!(CScanPgInfo);
impl CScanPgInfo {
    pub(crate) unsafe fn predicates(&self) -> &[CColPred] {
        unsafe { sift_pg_base::guard::opt_slice(self.preds, self.npreds.max(0) as usize) }
    }
    #[inline]
    pub(crate) fn load(s: &HostF2Scan) -> Self {
        let mut out: Self = FromZeros::new_zeroed();
        unsafe { sift_scan_pg_info(s.as_ptr(), &mut out) };
        out
    }
    #[inline]
    pub(crate) const fn flag(&self, bit: u32) -> bool {
        (self.flags & bit) != 0
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanOp {
    pub rel: *mut HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub schema: *const CSiftColSchema,
    pub f: *const c_void,
    pub pin: *mut CSiftF2PartPin,
    pub part: *const CSiftPart,
    pub desc: *const CSiftPartDesc,
    pub e: *const CSiftPartitionEntry,
    pub tv: *const CSiftPartTailView,
    pub pp: *mut CPartPreds,
    pub lg: *mut CSiftLazyGranule,
    pub gv: *mut CGranuleView,
    pub dg: *const c_void,
    pub px: *const sift_abi::HostPendingIndex,
    pub snap: *mut sift_abi::HostSnap,
    pub cx: *mut sift_abi::HostMemCtx,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub p5: *mut c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub g: u32,
    pub g0: u32,
    pub k: c_int,
    pub n: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub _pad0: u8,
}
sift_pg_base::from_zeros!(CScanOp);
impl Default for CScanOp {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartPreds {
    pub skip: *mut c_void,
    pub sq: *mut *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cd_map: *const c_void,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub _pad0: u32,
    pub patch: *const CVariantExcSummary,
    pub npatch: c_int,
    pub stride_leaf: c_int,
    pub stride_lo: i64,
    pub stride_hi: i64,
    pub stride_zones: *const SiftZone,
    pub daymask: *const c_void,
    pub dm_use: bool,
    pub _pad1: [u8; 7],
    pub dm_lo: i64,
    pub dm_hi: i64,
    pub sub_km: *const c_void,
    pub sub_plan: *const c_void,
    pub sub_time_use: bool,
    pub sub_time_lo: i64,
    pub sub_time_hi: i64,
}
sift_pg_base::from_zeros!(CPartPreds);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPointCands {
    pub _head: [u8; 16],
    pub pred: *const CColPred,
    pub _mid: [u8; 12],
    pub pred_idx: c_int,
    pub _tail: [u8; 8],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartCx {
    pub pin: *mut CSiftF2PartPin,
    pub pp: CPartPreds,
    pub pc: CSiftPointCands,
}
sift_pg_base::from_zeros!(CPartCx);
pub use crate::f2::storage::abi::granule::CGranuleView;
pub use crate::f2::storage::part::pull_prune::abi::{CSiftCfiltPred, CSiftLazyGranule};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPinReplayGranule {
    pub granule: *const CSiftLazyGranule,
    pub decided: *const bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleWindow {
    pub skipped: [bool; SIFT_PF_WINDOW_GRANULES],
    pub decided: *mut bool,
    pub exceptions: *mut bool,
    pub base: u32,
    pub end: u32,
}
pub use crate::abi::sift_types::CSiftF2Spans;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DeferredLoadTail {
    pub load_leaves: Option<unsafe fn(*mut c_void, *const c_int, c_int, *const u64, c_int)>,
    pub load_elems: Option<unsafe fn(*mut c_void, c_int, *const u16, c_int)>,
    pub leaf_zone: Option<unsafe fn(*mut c_void, c_int, *mut SiftZone, *mut u32) -> bool>,
    pub load_ctx: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanBatchView {
    pub views: *mut CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const CSiftPartDesc,
    pub n: c_int,
    pub batch_flags: u32,
    pub deferred: DeferredLoadTail,
}
pub use crate::host::CSiftF2GranOffer;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Unit {
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const sift_abi::HostPendingIndex,
    pub tv: *const CSiftPartTailView,
    pub manifest_ver: u64,
}
const _: () = assert!(size_of::<CPartPreds>() == 160);
const _: () = assert!(size_of::<CPartCx>() == 216);
const _: () = assert!(size_of::<CSiftLazyGranule>() == 104);
const _: () = assert!(size_of::<CSiftPointCands>() == 48);
const _: () = assert!(size_of::<CSiftCfiltPred>() == 192);
const _: () = assert!(size_of::<CSiftF2Spans>() == 136);
const _: () = assert!(size_of::<CGranuleView>() == 64);
const _: () = assert!(size_of::<CScanBatchView>() == 88);
const _: () = assert!(size_of::<CSiftF2GranOffer>() == 168);
const _: () = assert!(size_of::<CGranuleWindow>() == 32);
unsafe extern "C" {
    pub(crate) fn sift_scan_pg_info(s: *mut sift_abi::HostF2Scan, out: *mut CScanPgInfo);
    pub(crate) fn sift_scan_pg_set(s: *mut sift_abi::HostF2Scan, field: c_int, val: usize);
    #[link_name = "sift_scan_pg_misc_cb"]
    pub(crate) fn sift_scan_pg_misc_cb_c(op: c_int, a: *mut CScanOp);
}
#[inline]
pub(crate) fn sift_scan_pg_gran_stat(s: &HostF2Scan, field: c_int, add: u64) {
    super::op_dispatch::scan_pg_gran_stat(s, field, add);
}
pub(crate) use super::op_dispatch::scan_pdel_has as sift_scan_pg_pdel_has;
pub(crate) use super::op_dispatch::scan_pg_stat as sift_scan_pg_stat;
pub(crate) fn scan_pg_set(s: &HostF2Scan, field: c_int, val: usize) {
    unsafe { sift_scan_pg_set(s.as_ptr(), field, val) }
}
pub(crate) struct ExactCxGuard(*mut HostMemCtx);
impl ExactCxGuard {
    pub(crate) fn new(parent: McxtRef<'_>, name: &'static CStr) -> Result<Self, SiftError> {
        let mut cx = ptr::null_mut();
        unsafe {
            sift_pg_base::host_result!(crate::f2::storage::col_delta::sift_r3_host_alloc_exact_cx(
                parent.as_ptr(),
                name.as_ptr(),
                &mut cx
            ))
        }?;
        Ok(Self(cx))
    }
    #[inline]
    pub(crate) fn as_mcxt(&self) -> McxtRef<'_> {
        // SAFETY: `self.0` is an allocated context owned by this guard.
        unsafe { &*self.0 }
    }
    #[inline]
    pub(crate) fn as_ptr(&self) -> *mut HostMemCtx {
        self.0
    }
    #[inline]
    pub(crate) fn reset(&self) {
        // SAFETY: `self.0` is a live context owned by this guard.
        unsafe { crate::f2::storage::common::pg_mcxt_reset(self.0) };
    }
    #[inline]
    pub(crate) fn into_raw(self) -> *mut HostMemCtx {
        let cx = self.0;
        core::mem::forget(self);
        cx
    }
}
impl Drop for ExactCxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::f2::storage::common::pg_mcxt_delete(self.0) };
        }
    }
}
pub(crate) struct PartCxResetGuard<'a>(Option<McxtRef<'a>>);
impl Drop for PartCxResetGuard<'_> {
    fn drop(&mut self) {
        if let Some(cx) = self.0 {
            unsafe { crate::f2::storage::common::pg_mcxt_reset(cx.as_ptr()) };
        }
    }
}
pub(crate) fn ensure_part_cx_guard<'a>(
    s: &'a HostF2Scan,
    always_use: bool,
) -> Result<(PartCxResetGuard<'a>, Option<McxtRef<'a>>), SiftError> {
    let info = CScanPgInfo::load(s);
    let mut part_cx = info.part_cx;
    let use_part_cx = always_use || !info.flag(FLG_HAS_PINWIN);
    if use_part_cx && part_cx.is_null() {
        let parent = unsafe { McxtRef::from_raw(info.cx) };
        part_cx = ExactCxGuard::new(parent, c"sift f2 scan part")?.into_raw();
        scan_pg_set(s, 6, part_cx as usize);
    }
    let cx = unsafe { part_cx.as_ref() };
    Ok((PartCxResetGuard(if use_part_cx { cx } else { None }), cx))
}
pub(crate) fn rel_key_sig(rel: &HostRel) -> u32 {
    let mut f_ptr = ptr::null();
    unsafe {
        crate::f2::storage::col_delta::sift_cd_pg_col_info(
            rel.as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut f_ptr,
            ptr::null_mut(),
        );
        crate::f2::storage::root::entry::sift_f2_spec_key_sig(
            &(*f_ptr).spec as *const crate::f2::storage::abi::structs::CSiftPartSpec,
        )
    }
}
pub(crate) fn load_chunks_and_stat(
    rel: &HostRel,
    s: &HostF2Scan,
    lg: &mut CSiftLazyGranule,
    chunks: &[c_int],
) -> Result<(), SiftError> {
    if !chunks.is_empty() {
        let bytes = super::op_dispatch_ops::scan_lazy_granule_load(rel, lg, chunks)?;
        sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, bytes);
    }
    Ok(())
}
pub(crate) fn skip_probe_one(
    rel: &HostRel,
    s: &HostF2Scan,
    part: &CSiftPart,
    skip: &mut CSkipReader,
    sqk: &mut CSkipQuery,
    g: u32,
    no_nulls: bool,
) -> Result<c_int, SiftError> {
    let (verdict, kind) = super::op_dispatch_ops::scan_skip_probe_kind(rel, part, skip, sqk, g, no_nulls)?;
    if verdict == SIFT_SKIP_PRUNE {
        sift_scan_pg_stat(STAT_SKIP_PRUNED, 1);
        sift_scan_pg_gran_stat(s, if skip_kind_is_bloom(kind) { GSTAT_PRUNED_BLOOM } else { GSTAT_PRUNED_SKIP }, 1);
    }
    Ok(verdict)
}
pub(crate) fn exc_blocks_pred_op(
    rel: &HostRel,
    pin: Option<&mut CSiftF2PartPin>,
    part: &CSiftPart,
    schema: &CSiftColSchema,
    p: &CColPred,
    exc: &[CVariantExcSummary],
    g: u32,
) -> Result<bool, SiftError> {
    super::op_dispatch_ops::scan_exc_blocks_pred(rel, pin, part, schema, p.col, p, exc, g, false)
}
pub(crate) fn row_mask_for_granule<'a>(
    s: &'a HostF2Scan,
    has_row_mask: bool,
    g: u32,
    nrows: usize,
) -> Option<&'a [u64]> {
    if !has_row_mask {
        return None;
    }
    let mut mop = CScanOp { s: s.as_ptr(), g, ..Default::default() };
    unsafe { sift_scan_pg_misc_cb_c(10, &mut mop) };
    let p = mop.p0.cast::<u64>();
    (!p.is_null()).then(|| unsafe { sift_pg_base::guard::opt_slice(p, nrows.div_ceil(64)) })
}
pub(crate) fn load_dead_mask(
    dg: Option<&CDvGran>,
    snap: Option<&HostSnap>,
    dead: &mut [u64],
) -> Result<bool, SiftError> {
    let Some(dg) = dg else {
        return Ok(false);
    };
    super::op_dispatch_ops::scan_dv_mask64(dg, snap, dead)
}
pub(crate) const MIN_PREFETCH_PAGES: usize = sift_pg_base::abi::consts_shared::SIFT_PF_MIN_PAGES as usize;
pub(crate) const COL_CMP_NOTNULL: c_int = ABI_COLOP_NOTNULL as i32;
pub(crate) const COL_CMP_PREFIX: c_int = ABI_COLOP_PREFIX as i32;
pub(crate) const COL_CMP_KEY_EXISTS: c_int = ABI_COLOP_KEY_EXISTS as i32;
