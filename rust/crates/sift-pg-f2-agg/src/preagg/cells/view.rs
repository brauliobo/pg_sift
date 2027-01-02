use super::CSiftPreaggMeasure;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ops::Deref;
use sift_abi::format::{SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

#[inline]
pub(crate) fn cell_at_mut<T>(cell: &mut [u8], offset: usize) -> &mut T {
    let ptr = cell[offset..][..size_of::<T>()].as_mut_ptr();
    assert!((ptr as usize).is_multiple_of(align_of::<T>()), "cell alignment");
    // SAFETY: `offset..offset+size_of::<T>()` is in-bounds of the mutable cell slice and aligned for `T`.
    unsafe { &mut *ptr.cast::<T>() }
}

/// The cells of one cube in one granule.
#[derive(Copy, Clone, Debug)]
pub struct PreaggCells<'a> {
    gran: &'a CPreaggGran,
    cube: &'a CSiftPreaggCubeDesc,
    size: usize,
}
impl<'a> PreaggCells<'a> {
    /// # Safety
    /// `gran.cells` holds `gran.ncells` initialized cells, aligned to 8 bytes and laid out by `cube`; nobody writes them for `'a`.
    pub fn new(gran: &'a CPreaggGran, cube: &'a CSiftPreaggCubeDesc) -> Self {
        Self { gran, cube, size: cube.cell_size() }
    }
    pub fn cube(self) -> &'a CSiftPreaggCubeDesc {
        self.cube
    }
    pub fn gran(self) -> &'a CPreaggGran {
        self.gran
    }
    pub fn len(self) -> u32 {
        self.gran.ncells
    }
    #[inline]
    pub fn get(self, i: u32) -> StoredCell<'a> {
        assert!(i < self.gran.ncells, "a cell past the cells of its granule");
        let start = i as usize * self.size;
        // SAFETY: `new` promises `ncells` cells of `size` bytes, and `i` is one of them.
        let bytes = unsafe { opt_slice(self.gran.cells.cast::<u8>(), self.gran.ncells as usize * self.size) };
        StoredCell { header: bytes[start..start + self.size].as_ptr().cast(), cube: self.cube, cells: PhantomData }
    }
    pub fn iter(self) -> impl Iterator<Item = StoredCell<'a>> {
        (0..self.len()).map(move |i| self.get(i))
    }
}

/// One stored cell: the header, then the measures, bins, fact values and distinct sets that its cube describes.
#[derive(Copy, Clone, Debug)]
pub struct StoredCell<'a> {
    pub(crate) header: *const CSiftPreaggGroupHdr,
    cube: &'a CSiftPreaggCubeDesc,
    cells: PhantomData<&'a CSiftPreaggGroupHdr>,
}
impl Deref for StoredCell<'_> {
    type Target = CSiftPreaggGroupHdr;
    #[inline]
    fn deref(&self) -> &CSiftPreaggGroupHdr {
        self.header()
    }
}
impl<'a> StoredCell<'a> {
    pub fn cube(self) -> &'a CSiftPreaggCubeDesc {
        self.cube
    }
    #[inline]
    fn bytes(self) -> &'a [u8] {
        // SAFETY: `PreaggCells::new` promises an initialized cell of `cube.cell_size()` bytes.
        unsafe { opt_slice(self.header.cast::<u8>(), self.cube.cell_size()) }
    }
    #[inline]
    fn at<T>(self, offset: usize) -> &'a T {
        let ptr = self.bytes()[offset..][..size_of::<T>()].as_ptr();
        assert!((ptr as usize).is_multiple_of(align_of::<T>()), "cell alignment");
        // SAFETY: `offset..offset+size_of::<T>()` is in-bounds of the initialized cell and aligned for `T`.
        unsafe { &*ptr.cast::<T>() }
    }
    /// The address of the whole cell, for the readers that take the cube beside it.
    #[inline]
    pub fn header(self) -> &'a CSiftPreaggGroupHdr {
        self.at(0)
    }
    pub(crate) fn sketch(self, slot: usize) -> &'a super::SiftPreaggSketchRef {
        assert!(slot < usize::from(self.cube.nsketches));
        self.at(self.cube.refs_offset() + slot * size_of::<super::SiftPreaggSketchRef>())
    }
    #[inline]
    pub fn is_null(self, dim: c_int) -> bool {
        ((self.dim_null_mask >> (dim as u32)) & 1) != 0
    }
    #[inline]
    pub fn measure(self, m: c_int) -> &'a CSiftPreaggMeasure {
        assert!((m as usize) < usize::from(self.cube.nmeasures), "a measure past the measures of its cube");
        self.at(size_of::<CSiftPreaggGroupHdr>() + (m as usize) * size_of::<CSiftPreaggMeasure>())
    }
    #[inline]
    pub fn aggregate_measure(self, m: c_int, per_fact: bool) -> &'a CSiftPreaggMeasure {
        if !per_fact {
            return self.measure(m);
        }
        assert!(self.stores(0) && (m as usize) < usize::from(self.cube.nmeasures));
        self.at(self.cube.fact_offset() + size_of::<u64>() + (m as usize) * size_of::<CSiftPreaggMeasure>())
    }
    #[inline]
    pub fn fact_count(self) -> u64 {
        self.read(self.stores(0), self.cube.fact_offset())
    }
    #[inline]
    pub fn bins(self) -> [u32; 5] {
        let offset =
            size_of::<CSiftPreaggGroupHdr>() + usize::from(self.cube.nmeasures) * size_of::<CSiftPreaggMeasure>();
        self.read(self.cube.bin_meas != 0, offset)
    }
    #[inline]
    pub fn aggregate_bins(self, per_fact: bool) -> [u32; 5] {
        if !per_fact {
            return self.bins();
        }
        self.read(self.stores(0) && self.cube.bin_meas != 0, self.values_offset() - self.cube.bins_size())
    }
    #[inline]
    pub fn dist_for_dim(self, dim: c_int, bin: c_int) -> &'a SiftPreaggDistRef {
        self.dist(if self.cube.bin_meas != 0 { dim as usize * 6 + bin as usize } else { dim as usize })
    }
    #[inline]
    pub fn values(self) -> StoredValues {
        self.read(self.stores(SIFT_PCUBE_ELEM_ENUM), self.values_offset())
    }
    #[inline]
    pub fn values_with_measure(self) -> [u32; 4] {
        let stored = self.stores(SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN);
        self.read(stored, self.values_offset() + size_of::<StoredValues>())
    }
    fn stores(self, per_fact: u8) -> bool {
        let flags = SIFT_PCUBE_PER_FACT | per_fact;
        (self.cube.flags & flags) == flags
    }
    fn values_offset(self) -> usize {
        let fact = usize::from(self.cube.nmeasures) * size_of::<CSiftPreaggMeasure>() + self.cube.bins_size();
        self.cube.fact_offset() + size_of::<u64>() + fact
    }
    #[inline]
    pub fn dist(self, slot: usize) -> &'a SiftPreaggDistRef {
        assert!(slot < self.cube.cell_ndist(), "a distinct set past the sets of its cube");
        self.at(self.cube.dist_offset(slot))
    }
    #[inline]
    fn read<T: Plain>(self, stored: bool, offset: usize) -> T {
        assert!(stored && offset + size_of::<T>() <= self.cube.cell_size(), "a field that its cube does not store");
        let ptr = self.bytes()[offset..][..size_of::<T>()].as_ptr();
        // SAFETY: the bytes are inside the cell and initialized, and `T` takes any bytes.
        unsafe { ptr.cast::<T>().read_unaligned() }
    }
}

/// The hashes and row counts of the few values that a cell stores.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StoredValues {
    pub hash: [u64; 4],
    pub rows: [u32; 4],
}

/// # Safety
/// Any bytes are a value of the type.
unsafe trait Plain: Copy {}
// SAFETY: integers without padding.
unsafe impl Plain for u64 {}
unsafe impl Plain for [u32; 4] {}
// SAFETY: integers without padding.
unsafe impl Plain for [u32; 5] {}
// SAFETY: 48 bytes of integers without padding.
unsafe impl Plain for StoredValues {}
