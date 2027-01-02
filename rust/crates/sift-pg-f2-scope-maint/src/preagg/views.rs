//! Borrowed boundary views over `CColSchema` (`SiftColSchema`) and `CPlanSnapshot`.
//!
//! Centralizes FFI pointer+length slice construction so preagg and scope-store
//! callers use safe slice indexing/iterators instead of `.add(i)` pointer math.

use crate::shared::CPlanSnapshot;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::CColSchema;
use sift_pg_table::types::{CColDef, CSiftPartTailView, CSiftPartitionEntry};

/// Borrowed view over a `CColSchema` (`SiftColSchema`) column table.
#[derive(Copy, Clone, Debug)]
pub struct PreaggSchemaView<'a>(&'a CColSchema);

impl<'a> PreaggSchemaView<'a> {
    #[inline]
    pub const fn new(raw: &'a CColSchema) -> Self {
        Self(raw)
    }

    crate::scope::store::pg::pg_safe_methods! {
        /// Borrows `ptr` as a `PreaggSchemaView` if non-null.
        ///
        /// # Safety
        /// If non-null, `ptr` must point to a valid, initialized `CColSchema`
        /// whose `cols` array outlives `'a`.
        #[inline]
        pub from_ptr(ptr: *const CColSchema) -> Option<Self> => { if ptr.is_null() { None } else { Some(Self({ &*ptr })) } };
    }

    #[inline]
    pub const fn raw(&self) -> &'a CColSchema {
        self.0
    }

    #[inline]
    pub fn ncols(&self) -> usize {
        self.0.ncols.max(0) as usize
    }

    crate::scope::store::pg::pg_safe_methods! {
        #[inline]
        pub cols(&self) -> &'a [CColDef] => { { opt_slice(self.0.cols, self.ncols()) } };
    }

    #[inline]
    pub fn col(&self, idx: usize) -> Option<&'a CColDef> {
        self.cols().get(idx)
    }

    #[inline]
    pub fn col_i32(&self, idx: i32) -> Option<&'a CColDef> {
        usize::try_from(idx).ok().and_then(|i| self.col(i))
    }
}

/// Borrowed view over a `CPlanSnapshot` partition/partlist/tail table.
#[derive(Copy, Clone, Debug)]
pub struct PlanSnapshotView<'a>(&'a CPlanSnapshot);

impl<'a> PlanSnapshotView<'a> {
    #[inline]
    pub const fn new(raw: &'a CPlanSnapshot) -> Self {
        Self(raw)
    }

    crate::scope::store::pg::pg_safe_methods! {
        /// Borrows `ptr` as a `PlanSnapshotView` if non-null.
        ///
        /// # Safety
        /// If non-null, `ptr` must point to a valid, initialized `CPlanSnapshot`
        /// whose partition arrays outlive `'a`.
        #[inline]
        pub from_ptr(ptr: *const CPlanSnapshot) -> Option<Self> => { if ptr.is_null() { None } else { Some(Self({ &*ptr })) } };
    }

    #[inline]
    pub const fn raw(&self) -> &'a CPlanSnapshot {
        self.0
    }

    #[inline]
    pub fn npartitions(&self) -> usize {
        self.0.npartitions()
    }

    #[inline]
    pub fn partitions(&self) -> &'a [CSiftPartitionEntry] {
        self.0.partitions()
    }

    #[inline]
    pub fn partition_nparts(&self, pi: usize) -> usize {
        self.0.partition_nparts(pi)
    }

    #[inline]
    pub fn total_nparts(&self) -> usize {
        self.0.total_nparts()
    }

    #[inline]
    pub fn visit_parts<T>(
        &self,
        rel: &sift_abi::HostRel,
        pi: usize,
        f: impl FnMut(&CSiftPartDesc) -> core::ops::ControlFlow<T>,
    ) -> Result<core::ops::ControlFlow<T>, sift_host::SiftError> {
        self.0.visit_parts(rel, pi, f)
    }

    #[inline]
    pub fn part_at(
        &self,
        rel: &sift_abi::HostRel,
        pi: usize,
        pj: usize,
    ) -> Result<Option<CSiftPartDesc>, sift_host::SiftError> {
        self.0.part_at(rel, pi, pj)
    }

    #[inline]
    pub fn parts_vec(&self, rel: &sift_abi::HostRel, pi: usize) -> Result<Vec<CSiftPartDesc>, sift_host::SiftError> {
        self.0.parts_vec(rel, pi)
    }

    #[inline]
    pub fn tails(&self) -> &'a [CSiftPartTailView] {
        self.0.tails()
    }
}
