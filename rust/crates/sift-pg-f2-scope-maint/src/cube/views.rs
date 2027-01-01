//! Borrowed boundary views over `SiftScopeMetaC` and `SiftScopeCubeAccC`.
//!
//! These views validate FFI pointer+length pairs once at the boundary and expose
//! safe Rust slices so internal cube and scope-store logic avoids raw pointer
//! arithmetic and unnecessary `unsafe fn` contagion.

use crate::f2::consts::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_ROLLUPS_CAP};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDimC, SiftScopeDimDescC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePartMapEntryC, SiftScopeShapeC,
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
        if ptr.is_null() { None } else { Some(Self(unsafe { &*ptr })) }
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
        if self.0.delta_overlay.is_null() { None } else { Some(unsafe { &*self.0.delta_overlay }) }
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
        if ptr.is_null() { None } else { Some(Self(unsafe { &*ptr })) }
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
        if ptr.is_null() { None } else { Some(unsafe { &*ptr }) }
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
        if ptr.is_null() { None } else { Some(Self(unsafe { &mut *ptr })) }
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
        for (m, (dst, src)) in self.measures_mut().iter_mut().zip(other.measures().iter()).enumerate() {
            f(m as u32, dst, src);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PartMap<'a> {
    pub entries: &'a [SiftScopePartMapEntryC],
    pub owners: Option<&'a [u64]>,
}
impl<'a> PartMap<'a> {
    pub unsafe fn from_raw(parts: *const SiftScopePartMapEntryC, owners: *const u64, n: u32) -> Self {
        unsafe {
            Self {
                entries: opt_slice(parts, n as usize),
                owners: (!owners.is_null()).then(|| opt_slice(owners, n as usize)),
            }
        }
    }
    pub fn owner(self, i: usize) -> u64 {
        self.owners.map_or(0, |ids| ids[i])
    }
    pub fn ordered(self) -> Vec<u32> {
        let mut order: Vec<_> = (0..self.entries.len() as u32).collect();
        sift_host::sort::sort_unstable_by_key(&mut order, |&i| self.entries[i as usize].base_granule_idx);
        order
    }
    pub fn part_id(self, order: Option<&[u32]>, gidx: u32) -> u64 {
        let Some(ids) = self.owners else { return 0 };
        if self.entries.is_empty() {
            return 0;
        }
        crate::cube::abi::sift_f2a_phase_visit_pcontrib(0);
        let at = |i: usize| order.map_or(i, |o| o[i] as usize);
        let n = self.entries.len();
        let pos = sift_host::sort::partition_point_usize(0, n, |i| {
            let p = &self.entries[at(i)];
            p.base_granule_idx + p.ngranules <= gidx
        });
        if pos == n { 0 } else { ids[at(pos)] }
    }
}
pub(crate) struct PartBuffers<'a> {
    parts: sift_pg_base::pg::PgBytes<'a>,
    owners: Option<sift_pg_base::pg::PgBytes<'a>>,
    n: u32,
}
impl<'a> PartBuffers<'a> {
    pub unsafe fn read(src: &'a crate::cube::abi::SiftScopePartSourceC) -> Result<Self, sift_host::SiftError> {
        let source = unsafe { src.writer() }?;
        let n = src.nparts;
        let room = |size: usize| unsafe { crate::cube::common::pg_bytes(n.max(1) as usize * size + 1) };
        let mut parts = room(size_of::<SiftScopePartMapEntryC>())?;
        source.write_parts(&mut parts)?;
        let owners = if src.has_owners {
            let mut owners = room(size_of::<u64>())?;
            source.write_owners(&mut owners)?;
            Some(owners)
        } else {
            None
        };
        if parts.as_slice().len() != n as usize * size_of::<SiftScopePartMapEntryC>()
            || owners.as_ref().is_some_and(|o| o.as_slice().len() != n as usize * size_of::<u64>())
        {
            return Err(sift_host::SiftError::invariant("scope part source: inconsistent part count"));
        }
        Ok(Self { parts, owners, n })
    }
    pub fn view(&self) -> PartMap<'_> {
        unsafe {
            PartMap::from_raw(
                self.parts.as_slice().as_ptr().cast(),
                self.owners.as_ref().map_or(core::ptr::null(), |o| o.as_slice().as_ptr().cast()),
                self.n,
            )
        }
    }
}
