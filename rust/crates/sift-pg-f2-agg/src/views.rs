//! Zero-cost borrowed boundary views parsed once from raw C-ABI structs.
//!
//! Converting raw `*const` C pointers at the FFI boundary into `PlanView`,
//! `ParView`, `OfferView`, and `ScanBatchView` turns downstream pointer
//! arithmetic and null checks into safe Rust slice/option operations.

use crate::preagg::core::abi::{
    CSiftAggPreagg, CSiftPartTailView, CSiftPlanSnapshot, CSiftPreaggStored,
};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::live::CLiveGranMap;
use crate::preagg::time::CSiftPreaggQual;
use crate::scan::fill::{F2ScanBatch, SIFT_BATCH_HAS_COL_DELTA};
use crate::source::pred::CColView;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_base::abi::sift_types::SiftPlanPartList;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::host::{CF2Batch, CSiftPartDescHead};
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_table::col::api::SiftColSchema;

/// Borrowed boundary view of a `CSiftPlanSnapshot` with pre-validated slices.
#[derive(Copy, Clone, Debug)]
pub struct F2PlanView<'a> {
    raw: &'a CSiftPlanSnapshot,
    partitions: &'a [CSiftPartitionEntry],
    partlists: &'a [SiftPlanPartList],
    tails: &'a [CSiftPartTailView],
}

/// Alias for `F2PlanView` to avoid colliding with storage's private `PlanView` struct.
pub type PlanView<'a> = F2PlanView<'a>;

impl<'a> F2PlanView<'a> {
    /// Parses a nullable raw `CSiftPlanSnapshot` pointer into a borrowed `PlanView`.
    ///
    /// # Safety
    /// If non-null, `ptr` and its `partitions`, `partlists`, and `tails` arrays
    /// must remain valid and immutable for `'a` for `npartitions` elements (when non-null).
    #[inline]
    pub unsafe fn from_raw(ptr: *const CSiftPlanSnapshot) -> Option<Self> {
        unsafe { ptr.as_ref().map(|raw| Self::from_ref(raw)) }
    }

    /// Parses a `CSiftPlanSnapshot` reference into a borrowed `PlanView`.
    ///
    /// # Safety
    /// Non-null `partitions`, `partlists`, and `tails` pointers in `plan` must point
    /// to at least `plan.npartitions.max(0)` valid elements for `'a`.
    #[inline]
    pub unsafe fn from_ref(plan: &'a CSiftPlanSnapshot) -> Self {
        let n = plan.npartitions.max(0) as usize;
        // SAFETY: caller guarantees each non-null pointer has `n` valid elements for `'a`.
        let (partitions, partlists, tails) = unsafe {
            (
                opt_slice(plan.partitions.cast_const(), n),
                opt_slice(plan.partlists.cast_const(), n),
                opt_slice(plan.tails, n),
            )
        };
        Self {
            raw: plan,
            partitions,
            partlists,
            tails,
        }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftPlanSnapshot {
        self.raw
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const CSiftPlanSnapshot {
        ptr::from_ref(self.raw)
    }

    #[inline]
    pub const fn npartitions(&self) -> usize {
        self.partitions.len()
    }

    #[inline]
    pub const fn manifest_version(&self) -> u64 {
        self.raw.manifest_version
    }

    #[inline]
    pub const fn slabs_in_memory(&self) -> bool {
        self.raw.slabs_in_memory
    }

    #[inline]
    pub const fn partitions(&self) -> &'a [CSiftPartitionEntry] {
        self.partitions
    }

    #[inline]
    pub const fn partlists(&self) -> &'a [SiftPlanPartList] {
        self.partlists
    }

    #[inline]
    pub const fn tails(&self) -> &'a [CSiftPartTailView] {
        self.tails
    }

    #[inline]
    pub fn has_tails(&self) -> bool {
        !self.tails.is_empty()
    }

    #[inline]
    pub fn partition(&self, seg: usize) -> Option<&'a CSiftPartitionEntry> {
        self.partitions.get(seg)
    }

    #[inline]
    pub fn partlist(&self, seg: usize) -> Option<&'a SiftPlanPartList> {
        self.partlists.get(seg)
    }

    #[inline]
    pub fn tail(&self, seg: usize) -> Option<&'a CSiftPartTailView> {
        self.tails.get(seg)
    }

    /// Returns the slice of `SiftPartDesc` entries for partition `seg`, or `&[]` if absent.
    ///
    /// # Safety
    /// The `parts` pointer inside `partlists[seg]` must be valid for `nparts` elements for `'a`.
    #[inline]
    pub unsafe fn part_descs(&self, seg: usize) -> &'a [CSiftPartDesc] {
        let Some(pl) = self.partlists.get(seg) else {
            return &[];
        };
        unsafe { opt_slice(pl.parts.cast_const(), pl.nparts.max(0) as usize) }
    }
}

/// Borrowed boundary view of a `CSiftAggPreagg` state.
#[derive(Copy, Clone, Debug)]
pub struct ParView<'a> {
    raw: &'a CSiftAggPreagg,
    spec: Option<&'a CSiftAggSpec>,
    vet: Option<&'a CSiftAggVet>,
    agg_leaves: &'a [c_int],
    quals: &'a [CSiftPreaggQual],
    stored_quals: &'a [CSiftPreaggQual],
}

impl<'a> ParView<'a> {
    /// Parses a nullable raw `CSiftAggPreagg` pointer into a borrowed `ParView`.
    ///
    /// # Safety
    /// If non-null, `ptr` and its referenced `spec`, `vet`, `agg_leaf`, `quals`, and
    /// `stored_quals` allocations must remain valid for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: *const CSiftAggPreagg) -> Option<Self> {
        unsafe { ptr.as_ref().map(|raw| Self::from_ref(raw)) }
    }

    /// Parses a `CSiftAggPreagg` reference into a borrowed `ParView`.
    ///
    /// # Safety
    /// Non-null pointer fields in `par` must be valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(par: &'a CSiftAggPreagg) -> Self {
        // SAFETY: caller guarantees pointer validity for `'a`.
        let (spec, vet, agg_leaves, quals, stored_quals) = unsafe {
            let spec = par.spec.as_ref();
            let vet = par.vet.cast_const().as_ref();
            let naggs = spec.map_or(0, |s| s.naggs.max(0) as usize);
            (
                spec,
                vet,
                opt_slice(par.agg_leaf.cast_const(), naggs),
                opt_slice(par.quals.cast_const(), par.nquals.max(0) as usize),
                opt_slice(
                    par.stored_quals.cast_const(),
                    par.stored_nquals.max(0) as usize,
                ),
            )
        };
        Self {
            raw: par,
            spec,
            vet,
            agg_leaves,
            quals,
            stored_quals,
        }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftAggPreagg {
        self.raw
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const CSiftAggPreagg {
        ptr::from_ref(self.raw)
    }

    #[inline]
    pub const fn spec(&self) -> Option<&'a CSiftAggSpec> {
        self.spec
    }

    #[inline]
    pub const fn vet(&self) -> Option<&'a CSiftAggVet> {
        self.vet
    }

    #[inline]
    pub const fn stored(&self) -> &'a CSiftPreaggStored {
        &self.raw.stored
    }

    #[inline]
    pub const fn month_stored(&self) -> &'a CSiftPreaggStored {
        &self.raw.month_stored
    }

    /// Returns the heap relation from `vet` when present, falling back to `stored.heap`.
    #[inline]
    pub const fn heap_rel(&self) -> *mut HostRel {
        match self.vet {
            Some(v) => v.heap,
            None => self.raw.stored.heap,
        }
    }

    #[inline]
    pub fn key_leaves(&self) -> &'a [c_int] {
        let nkeys = self.spec.map_or(0, |s| {
            (s.nkeys.max(0) as usize).min(self.raw.key_leaf.len())
        });
        &self.raw.key_leaf[..nkeys]
    }

    #[inline]
    pub const fn agg_leaves(&self) -> &'a [c_int] {
        self.agg_leaves
    }

    #[inline]
    pub const fn quals(&self) -> &'a [CSiftPreaggQual] {
        self.quals
    }

    #[inline]
    pub const fn stored_quals(&self) -> &'a [CSiftPreaggQual] {
        self.stored_quals
    }

    #[inline]
    pub fn has_heard_xmin(&self) -> bool {
        self.vet.is_some_and(|v| v.heard_xmin != 0)
    }
}

/// Borrowed boundary view of a `CSiftF2GranOffer`.
#[derive(Copy, Clone, Debug)]
pub struct OfferView<'a> {
    raw: &'a CSiftF2GranOffer,
    desc: Option<&'a SiftPartDesc>,
    desc_head: Option<&'a CSiftPartDescHead>,
    patch: Option<&'a CLiveGranMap>,
    schema: Option<&'a SiftColSchema>,
    gd: Option<&'a CGranuleDesc>,
    preds: &'a [SiftColPred],
    decided: &'a [bool],
    zones: &'a [*const SiftZone],
    exceptions: &'a [bool],
}

impl<'a> OfferView<'a> {
    /// Parses a nullable raw `CSiftF2GranOffer` pointer into a borrowed `OfferView`.
    ///
    /// # Safety
    /// If non-null, `ptr` and its referenced `desc`, `patch`, `schema`, `gd`, `preds`,
    /// `decided`, `zones`, and `exceptions` pointers must remain valid for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: *const CSiftF2GranOffer) -> Option<Self> {
        unsafe { ptr.as_ref().map(|raw| Self::from_ref(raw)) }
    }

    /// Parses a `CSiftF2GranOffer` reference into a borrowed `OfferView`.
    ///
    /// # Safety
    /// Non-null pointer fields in `offer` must remain valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(offer: &'a CSiftF2GranOffer) -> Self {
        let np = offer.npreds.max(0) as usize;
        // SAFETY: caller guarantees pointer validity for `'a`.
        unsafe {
            Self {
                raw: offer,
                desc: offer.desc.cast::<SiftPartDesc>().as_ref(),
                desc_head: offer.desc.as_ref(),
                patch: offer.patch.cast::<CLiveGranMap>().as_ref(),
                schema: offer.schema.as_ref(),
                gd: offer.gd.as_ref(),
                preds: opt_slice(offer.preds, np),
                decided: opt_slice(offer.decided, np),
                zones: opt_slice(offer.zones, np),
                exceptions: opt_slice(offer.exceptions, np),
            }
        }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftF2GranOffer {
        self.raw
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const CSiftF2GranOffer {
        ptr::from_ref(self.raw)
    }

    #[inline]
    pub const fn desc(&self) -> Option<&'a SiftPartDesc> {
        self.desc
    }

    #[inline]
    pub const fn desc_head(&self) -> Option<&'a CSiftPartDescHead> {
        self.desc_head
    }

    #[inline]
    pub const fn patch(&self) -> Option<&'a CLiveGranMap> {
        self.patch
    }

    #[inline]
    pub const fn has_patch(&self) -> bool {
        self.patch.is_some()
    }

    #[inline]
    pub const fn patch_attnum_bloom(&self) -> u64 {
        match self.patch {
            Some(p) => p.attnum_bloom,
            None => 0,
        }
    }

    #[inline]
    pub const fn read_gen(&self) -> u64 {
        match self.desc {
            Some(d) => d.part_gen,
            None => 0,
        }
    }

    #[inline]
    pub const fn nrows(&self) -> u64 {
        match self.gd {
            Some(gd) => gd.nrows as u64,
            None => match self.desc {
                Some(d) => d.nrows,
                None => 0,
            },
        }
    }

    #[inline]
    pub const fn schema(&self) -> Option<&'a SiftColSchema> {
        self.schema
    }

    #[inline]
    pub const fn gd(&self) -> Option<&'a CGranuleDesc> {
        self.gd
    }

    #[inline]
    pub const fn preds(&self) -> &'a [SiftColPred] {
        self.preds
    }

    #[inline]
    pub const fn decided(&self) -> &'a [bool] {
        self.decided
    }

    #[inline]
    pub const fn zones(&self) -> &'a [*const SiftZone] {
        self.zones
    }

    #[inline]
    pub const fn exceptions(&self) -> &'a [bool] {
        self.exceptions
    }

    #[inline]
    pub const fn g(&self) -> u32 {
        self.raw.g
    }

    #[inline]
    pub const fn vis(&self) -> u32 {
        self.raw.vis
    }

    #[inline]
    pub const fn rel(&self) -> *mut HostRel {
        self.raw.rel
    }

    #[inline]
    pub const fn snap(&self) -> *mut HostSnap {
        self.raw.snap
    }

    #[inline]
    pub const fn part(&self) -> *const CSiftPart {
        self.raw.part
    }

    #[inline]
    pub const fn pend_hit(&self) -> bool {
        self.raw.pend_hit
    }

    #[inline]
    pub const fn rows_pass(&self) -> bool {
        self.raw.rows_pass
    }
}

/// Borrowed boundary view of an `F2ScanBatch` (or `CF2Batch`) with pre-validated slices.
#[derive(Copy, Clone, Debug)]
pub struct ScanBatchView<'a> {
    raw: Option<&'a F2ScanBatch>,
    views: &'a [CColView],
    views_ptr: *const CColView,
    tids: &'a [u64],
    live: &'a [u64],
    maybe: &'a [u64],
    scores: &'a [f32],
    part: Option<&'a CSiftPartDesc>,
    n: usize,
    batch_flags: u32,
}

impl<'a> ScanBatchView<'a> {
    /// Parses a nullable raw `F2ScanBatch` pointer into a borrowed `ScanBatchView`.
    ///
    /// # Safety
    /// If non-null, `ptr` and its `tid`, `live`, `maybe`, `scores`, and `part` pointers
    /// must remain valid for `'a` (`n` rows, `n.div_ceil(64)` bitmap words).
    #[inline]
    pub unsafe fn from_raw(ptr: *const F2ScanBatch) -> Option<Self> {
        unsafe { ptr.as_ref().map(|raw| Self::from_ref(raw)) }
    }

    /// Parses an `F2ScanBatch` reference into a borrowed `ScanBatchView`.
    ///
    /// # Safety
    /// Non-null pointer fields in `batch` must be valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(batch: &'a F2ScanBatch) -> Self {
        let n = batch.n.max(0) as usize;
        let words = n.div_ceil(64);
        // SAFETY: caller guarantees pointer validity for `'a`.
        unsafe {
            Self {
                raw: Some(batch),
                views: &[],
                views_ptr: batch.views,
                tids: opt_slice(batch.tid, n),
                live: opt_slice(batch.live, words),
                maybe: opt_slice(batch.maybe, words),
                scores: opt_slice(batch.scores, n),
                part: batch.part.cast::<CSiftPartDesc>().as_ref(),
                n,
                batch_flags: batch.batch_flags,
            }
        }
    }

    /// Parses a `CF2Batch` reference with a known column count `ncols` into a `ScanBatchView`.
    ///
    /// # Safety
    /// Non-null pointer fields in `batch` must be valid for `'a`, and `batch.views`
    /// must have at least `ncols` valid `CColView` elements when non-null.
    #[inline]
    pub unsafe fn from_cf2_with_cols(batch: &'a CF2Batch, ncols: usize) -> Self {
        let n = batch.n.max(0) as usize;
        let words = n.div_ceil(64);
        // SAFETY: caller guarantees pointer validity for `'a`.
        unsafe {
            Self {
                raw: None,
                views: {
                    let ptr: *const CColView = batch.views.cast();
                    opt_slice(ptr, ncols)
                },
                views_ptr: batch.views.cast::<CColView>(),
                tids: opt_slice(batch.tid, n),
                live: opt_slice(batch.live, words),
                maybe: opt_slice(batch.maybe, words),
                scores: opt_slice(batch.scores, n),
                part: batch.part.as_ref(),
                n,
                batch_flags: batch.batch_flags,
            }
        }
    }

    #[inline]
    pub const fn raw(&self) -> Option<&'a F2ScanBatch> {
        self.raw
    }

    #[inline]
    pub fn as_ptr(&self) -> *const F2ScanBatch {
        self.raw.map_or(ptr::null(), ptr::from_ref)
    }

    #[inline]
    pub const fn n(&self) -> usize {
        self.n
    }

    #[inline]
    pub const fn views(&self) -> &'a [CColView] {
        self.views
    }

    #[inline]
    pub const fn views_ptr(&self) -> *const CColView {
        self.views_ptr
    }

    #[inline]
    pub const fn tids(&self) -> &'a [u64] {
        self.tids
    }

    #[inline]
    pub const fn live(&self) -> &'a [u64] {
        self.live
    }

    #[inline]
    pub const fn maybe(&self) -> &'a [u64] {
        self.maybe
    }

    #[inline]
    pub const fn scores(&self) -> &'a [f32] {
        self.scores
    }

    #[inline]
    pub const fn part(&self) -> Option<&'a CSiftPartDesc> {
        self.part
    }

    #[inline]
    pub const fn part_gen(&self) -> u64 {
        match self.part {
            Some(p) => p.part_gen,
            None => 0,
        }
    }

    #[inline]
    pub const fn has_col_delta(&self) -> bool {
        (self.batch_flags & SIFT_BATCH_HAS_COL_DELTA) != 0
    }

    #[inline]
    pub fn is_live(&self, row: usize) -> bool {
        self.live
            .get(row >> 6)
            .is_some_and(|w| ((*w >> (row & 63)) & 1) != 0)
    }

    #[inline]
    pub fn is_maybe(&self, row: usize) -> bool {
        self.maybe
            .get(row >> 6)
            .is_some_and(|w| ((*w >> (row & 63)) & 1) != 0)
    }

    #[inline]
    pub fn tid(&self, row: usize) -> Option<u64> {
        self.tids.get(row).copied()
    }
}
