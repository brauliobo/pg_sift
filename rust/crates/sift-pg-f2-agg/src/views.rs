//! Zero-cost borrowed boundary views parsed once from raw C-ABI structs.
//!
//! Converting raw `*const` C pointers at the FFI boundary into `PlanView`,
//! `ParView`, and `ScanBatchView` turns downstream pointer
//! arithmetic and null checks into safe Rust slice/option operations.

use crate::preagg::core::abi::{CSiftAggPreagg, CSiftPartTailView, CSiftPlanSnapshot, CSiftPreaggStored};
use crate::preagg::time::CSiftPreaggQual;
use crate::scan::fill::{F2ScanBatch, SIFT_BATCH_HAS_COL_DELTA};
use crate::source::pred::CColView;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::CF2Batch;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};

/// Borrowed boundary view of a `CSiftPlanSnapshot` with pre-validated slices.
#[derive(Copy, Clone, Debug)]
pub struct F2PlanView<'a> {
    raw: &'a CSiftPlanSnapshot,
    partitions: &'a [CSiftPartitionEntry],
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
    /// Non-null `partitions` and `tails` pointers in `plan` must point
    /// to at least `plan.npartitions.max(0)` valid elements for `'a`.
    #[inline]
    pub unsafe fn from_ref(plan: &'a CSiftPlanSnapshot) -> Self {
        let n = plan.npartitions();
        // SAFETY: caller guarantees each non-null pointer has `n` valid elements for `'a`.
        let (partitions, tails) = unsafe { (opt_slice(plan.partitions.cast_const(), n), opt_slice(plan.tails, n)) };
        Self { raw: plan, partitions, tails }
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
    pub fn partition_nparts(&self, seg: usize) -> usize {
        self.raw.partition_nparts(seg)
    }

    #[inline]
    pub fn total_nparts(&self) -> usize {
        self.raw.total_nparts()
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
    pub fn tail(&self, seg: usize) -> Option<&'a CSiftPartTailView> {
        self.tails.get(seg)
    }

    #[inline]
    pub fn visit_parts<T>(
        &self,
        rel: &HostRel,
        seg: usize,
        f: impl FnMut(&CSiftPartDesc) -> core::ops::ControlFlow<T>,
    ) -> Result<core::ops::ControlFlow<T>, sift_host::SiftError> {
        self.raw.visit_parts(rel, seg, f)
    }

    #[inline]
    pub fn try_visit_parts<T>(
        &self,
        rel: &HostRel,
        seg: usize,
        f: impl FnMut(&CSiftPartDesc) -> Result<core::ops::ControlFlow<T>, sift_host::SiftError>,
    ) -> Result<core::ops::ControlFlow<T>, sift_host::SiftError> {
        self.raw.try_visit_parts(rel, seg, f)
    }

    #[inline]
    pub fn part_at(&self, rel: &HostRel, seg: usize, pj: usize) -> Result<Option<CSiftPartDesc>, sift_host::SiftError> {
        self.raw.part_at(rel, seg, pj)
    }

    #[inline]
    pub fn parts_vec(&self, rel: &HostRel, seg: usize) -> Result<Vec<CSiftPartDesc>, sift_host::SiftError> {
        self.raw.parts_vec(rel, seg)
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
            let naggs = spec.map_or(0, |s| s.calls.len());
            (
                spec,
                vet,
                opt_slice(par.agg_leaf.cast_const(), naggs),
                opt_slice(par.quals.cast_const(), par.nquals.max(0) as usize),
                opt_slice(par.stored_quals.cast_const(), par.stored_nquals.max(0) as usize),
            )
        };
        Self { raw: par, spec, vet, agg_leaves, quals, stored_quals }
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
        let nkeys = self.spec.map_or(0, |s| s.keys.len().min(self.raw.key_leaf.len()));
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
        self.live.get(row >> 6).is_some_and(|w| ((*w >> (row & 63)) & 1) != 0)
    }

    #[inline]
    pub fn is_maybe(&self, row: usize) -> bool {
        self.maybe.get(row >> 6).is_some_and(|w| ((*w >> (row & 63)) & 1) != 0)
    }

    #[inline]
    pub fn tid(&self, row: usize) -> Option<u64> {
        self.tids.get(row).copied()
    }
}
