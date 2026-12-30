//! Borrowed boundary views over `SiftScopeMetaC` and `SiftScopeCubeAccC`.
//!
//! These views validate FFI pointer+length pairs once at the boundary and expose
//! safe Rust slices so internal cube and scope-store logic avoids raw pointer
//! arithmetic and unnecessary `unsafe fn` contagion.

use crate::f2::consts::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_ROLLUPS_CAP};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDimC, SiftScopeDimDescC, SiftScopeL0SliceEntryC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMetaC, SiftScopeMetaHeaderC,
    SiftScopePartMapEntryC, SiftScopeRollupDefC, SiftScopeShapeC,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

/// Borrowed view over a `SiftScopeMetaC` header and its mapped tables.
#[derive(Copy, Clone)]
pub struct MetaView<'a>(&'a SiftScopeMetaC);

impl core::fmt::Debug for MetaView<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MetaView")
            .field("nparts", &self.0.hdr.nparts)
            .field("nkeys", &self.0.hdr.nkeys)
            .field("has_delta_overlay", &self.has_delta_overlay())
            .finish()
    }
}

impl<'a> MetaView<'a> {
    #[inline]
    pub const fn new(raw: &'a SiftScopeMetaC) -> Self {
        Self(raw)
    }

    /// Borrows `ptr` as a `MetaView` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, initialized `SiftScopeMetaC`
    /// that outlives `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const SiftScopeMetaC) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(unsafe { &*ptr }))
        }
    }

    #[inline]
    pub const fn raw(&self) -> &'a SiftScopeMetaC {
        self.0
    }

    #[inline]
    pub const fn hdr(&self) -> &'a SiftScopeMetaHeaderC {
        &self.0.hdr
    }

    #[inline]
    pub fn parts(&self) -> &'a [SiftScopePartMapEntryC] {
        unsafe { opt_slice(self.0.parts, self.0.hdr.nparts as usize) }
    }

    #[inline]
    pub fn delta_overlay(&self) -> Option<&'a SiftScopeMetaC> {
        if self.0.delta_overlay.is_null() {
            None
        } else {
            Some(unsafe { &*self.0.delta_overlay })
        }
    }

    #[inline]
    pub fn delta_overlay_view(&self) -> Option<MetaView<'a>> {
        self.delta_overlay().map(MetaView::new)
    }

    #[inline]
    pub const fn has_delta_overlay(&self) -> bool {
        !self.0.delta_overlay.is_null()
    }

    #[inline]
    pub fn roots(&self) -> &'a [SiftScopeL2RootC] {
        unsafe { opt_slice(self.0.roots, self.0.hdr.nkeys as usize) }
    }

    #[inline]
    pub fn nodes(&self) -> &'a [SiftScopeL1NodeC] {
        unsafe { opt_slice(self.0.nodes, self.0.hdr.nl1_nodes as usize) }
    }

    #[inline]
    pub fn slices(&self) -> &'a [SiftScopeL0SliceEntryC] {
        unsafe { opt_slice(self.0.slices, self.0.hdr.nl0_slices as usize) }
    }

    #[inline]
    pub fn dim_descs(&self) -> &'a [SiftScopeDimDescC] {
        let n = usize::from(self.0.ndims_meta).min(SIFT_SCOPE_DIMS_CAP);
        &self.0.dim_desc[..n]
    }

    #[inline]
    pub fn rollup_defs(&self) -> &'a [SiftScopeRollupDefC] {
        let n = usize::from(self.0.nrollups_meta).min(SIFT_SCOPE_ROLLUPS_CAP);
        &self.0.rollup_def[..n]
    }

    #[inline]
    pub const fn is_native_v3(&self) -> bool {
        self.0.hdr.version == crate::f2::cube::abi::SIFT_SCOPE_META_VER_V3
            && (self.0.hdr.flags & crate::f2::cube::abi::SIFT_SMETA_NATIVE_V3) != 0
    }
}

/// Shared borrowed view over a `SiftScopeCubeAccC` accumulator.
#[derive(Copy, Clone, Debug)]
pub struct CubeAccView<'a>(&'a SiftScopeCubeAccC);

impl<'a> CubeAccView<'a> {
    #[inline]
    pub const fn new(raw: &'a SiftScopeCubeAccC) -> Self {
        Self(raw)
    }

    /// Borrows `ptr` as a `CubeAccView` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, initialized `SiftScopeCubeAccC`
    /// that outlives `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const SiftScopeCubeAccC) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(unsafe { &*ptr }))
        }
    }

    #[inline]
    pub const fn raw(&self) -> &'a SiftScopeCubeAccC {
        self.0
    }

    #[inline]
    pub const fn shape(&self) -> &'a SiftScopeShapeC {
        &self.0.shape
    }

    #[inline]
    pub fn dims(&self) -> &'a [SiftScopeDimC] {
        let n = usize::from(self.0.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        &self.0.dim[..n]
    }

    #[inline]
    pub fn rollups(&self) -> &'a [SiftScopeDimC] {
        let n = usize::from(self.0.shape.nrollups).min(SIFT_SCOPE_ROLLUPS_CAP);
        &self.0.rollup[..n]
    }

    #[inline]
    pub fn measures(&self) -> &'a [SiftScopeLeafAggC] {
        unsafe { opt_slice(self.0.leaf, usize::from(self.0.shape.nmeas)) }
    }

    #[inline]
    pub fn dset(&self, idx: usize) -> Option<&'a SiftScopeDSetC> {
        let limit = usize::from(self.0.shape.ndsets).min(SIFT_SCOPE_DSETS_CAP);
        if idx >= limit {
            return None;
        }
        let ptr = self.0.dset[idx];
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &*ptr })
        }
    }
}

/// Exclusive borrowed view over a `SiftScopeCubeAccC` accumulator.
#[derive(Debug)]
pub struct CubeAccViewMut<'a>(&'a mut SiftScopeCubeAccC);

impl<'a> CubeAccViewMut<'a> {
    #[inline]
    pub const fn new(raw: &'a mut SiftScopeCubeAccC) -> Self {
        Self(raw)
    }

    /// Mutably borrows `ptr` as a `CubeAccViewMut` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, exclusively-borrowed
    /// `SiftScopeCubeAccC` that outlives `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *mut SiftScopeCubeAccC) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(unsafe { &mut *ptr }))
        }
    }

    #[inline]
    pub const fn as_ref(&self) -> CubeAccView<'_> {
        CubeAccView(self.0)
    }

    #[inline]
    pub fn raw(&self) -> &SiftScopeCubeAccC {
        self.0
    }

    #[inline]
    pub fn raw_mut(&mut self) -> &mut SiftScopeCubeAccC {
        self.0
    }

    #[inline]
    pub const fn shape(&self) -> &SiftScopeShapeC {
        &self.0.shape
    }

    #[inline]
    pub fn dims(&self) -> &[SiftScopeDimC] {
        let n = usize::from(self.0.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        &self.0.dim[..n]
    }

    #[inline]
    pub fn dims_mut(&mut self) -> &mut [SiftScopeDimC] {
        let n = usize::from(self.0.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        &mut self.0.dim[..n]
    }

    #[inline]
    pub fn rollups(&self) -> &[SiftScopeDimC] {
        let n = usize::from(self.0.shape.nrollups).min(SIFT_SCOPE_ROLLUPS_CAP);
        &self.0.rollup[..n]
    }

    #[inline]
    pub fn rollups_mut(&mut self) -> &mut [SiftScopeDimC] {
        let n = usize::from(self.0.shape.nrollups).min(SIFT_SCOPE_ROLLUPS_CAP);
        &mut self.0.rollup[..n]
    }

    #[inline]
    pub fn measures(&self) -> &[SiftScopeLeafAggC] {
        unsafe { opt_slice(self.0.leaf, usize::from(self.0.shape.nmeas)) }
    }

    #[inline]
    pub fn measures_mut(&mut self) -> &mut [SiftScopeLeafAggC] {
        unsafe { opt_slice_mut(self.0.leaf, usize::from(self.0.shape.nmeas)) }
    }

    #[inline]
    pub fn for_each_measure_pair(
        &mut self,
        other: CubeAccView<'_>,
        mut f: impl FnMut(u32, &mut SiftScopeLeafAggC, &SiftScopeLeafAggC),
    ) {
        for (m, (dst, src)) in self
            .measures_mut()
            .iter_mut()
            .zip(other.measures().iter())
            .enumerate()
        {
            f(m as u32, dst, src);
        }
    }

    #[inline]
    pub fn dim_or_rollup_mut(&mut self, idx: usize) -> Option<&mut SiftScopeDimC> {
        let ndims = usize::from(self.0.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        if idx < ndims {
            Some(&mut self.0.dim[idx])
        } else {
            let r = idx - ndims;
            let nrollups = usize::from(self.0.shape.nrollups).min(SIFT_SCOPE_ROLLUPS_CAP);
            (r < nrollups).then(|| &mut self.0.rollup[r])
        }
    }

    #[inline]
    pub fn dset_mut(&mut self, idx: usize) -> Option<&mut SiftScopeDSetC> {
        let limit = usize::from(self.0.shape.ndsets).min(SIFT_SCOPE_DSETS_CAP);
        if idx >= limit {
            return None;
        }
        let ptr = self.0.dset[idx];
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &mut *ptr })
        }
    }
}
