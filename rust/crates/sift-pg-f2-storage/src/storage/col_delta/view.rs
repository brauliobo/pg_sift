use crate::f2::manifest::col_delta::cd_att_bit;
use crate::f2::manifest::col_delta_idx::patch_next;
use crate::f2::manifest::col_delta_overlay::iter::{sift_col_delta_gran_map, sift_col_delta_patches_all};
use crate::f2::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter};
use crate::f2::storage::col_delta::CD_ATT_TID_REMAP;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::cd::fold_idx::sift_col_delta_patch_bits;
const PHASE_PATCH_NEXT: i32 = 54;
const PHASE_PATCH_CHANGES: i32 = 55;
/// The changed cells of one part that a snapshot or a horizon sees.
#[derive(Copy, Clone, Debug)]
pub struct PartDeltas<'a>(&'a CSiftColDeltaPartMap);
impl<'a> PartDeltas<'a> {
    /// # Safety
    /// All patches of the finished map stay allocated and unchanged for `'a`.
    pub unsafe fn new(map: &'a CSiftColDeltaPartMap) -> Self {
        Self(map)
    }
    pub fn npatches(self) -> u64 {
        self.0.npatches
    }
    pub fn granules(self) -> impl Iterator<Item = GranuleDeltas<'a>> {
        // SAFETY: a finished map has `ndirty_granules` granules at `grans`.
        unsafe { opt_slice(self.0.grans.cast_const(), self.0.ndirty_granules as usize) }.iter().map(|granule| {
            (crate::host::bindings().preagg.f2c_phase_visit)(PHASE_PATCH_NEXT);
            GranuleDeltas(granule)
        })
    }
    pub fn granule(self, g: u32) -> Option<GranuleDeltas<'a>> {
        unsafe { granule_changes(Some(self.0), g) }.map(GranuleDeltas)
    }
}
/// # Safety
/// The map and its granules stay allocated and unchanged through the borrow.
pub unsafe fn granule_changes(map: Option<&CSiftColDeltaPartMap>, g: u32) -> Option<&CSiftColDeltaGranMap> {
    (crate::host::bindings().preagg.f2c_phase_visit)(PHASE_PATCH_CHANGES);
    unsafe { sift_col_delta_gran_map(map?, g).as_ref() }
}
/// The changed cells of one granule, by column and row.
#[derive(Copy, Clone, Debug)]
pub struct GranuleDeltas<'a>(pub(super) &'a CSiftColDeltaGranMap);
impl<'a> GranuleDeltas<'a> {
    pub fn id(self) -> u32 {
        self.0.granule_id
    }
    pub fn as_ptr(self) -> *const CSiftColDeltaGranMap {
        self.0
    }
    pub fn moves_rows(self) -> bool {
        self.0.attnum_bloom & cd_att_bit(CD_ATT_TID_REMAP) != 0
    }
    pub fn patches(self) -> impl Iterator<Item = Patch<'a>> {
        let mut it = CSiftColDeltaPatchIter::new_zeroed();
        // SAFETY: a granule of a finished map, and those under it, hold their patches as long as the map.
        unsafe { sift_col_delta_patches_all(&mut it, self.0) };
        core::iter::from_fn(move || unsafe { patch_next(&mut it).as_ref() }.map(Patch))
    }
    pub fn cells(self) -> impl Iterator<Item = Patch<'a>> {
        self.patches().filter(|patch| patch.attnum() != CD_ATT_TID_REMAP)
    }
}
/// One changed cell.
#[derive(Copy, Clone, Debug)]
pub struct Patch<'a>(&'a CSiftColDeltaPatch);
impl Patch<'_> {
    pub fn row(self) -> u16 {
        self.0.row_ordinal
    }
    pub fn attnum(self) -> i16 {
        self.0.attnum
    }
    pub fn flags(self) -> u8 {
        self.0.flags
    }
    pub fn bits(self) -> i64 {
        // SAFETY: a string patch of a finished map points into the string pool of the map.
        unsafe { sift_col_delta_patch_bits(self.0) }
    }
}
