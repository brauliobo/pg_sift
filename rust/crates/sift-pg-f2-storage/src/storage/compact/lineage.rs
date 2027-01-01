pub use crate::f2::storage::abi::structs::{CSiftCompactLineageGran, CSiftCompactLineageSrc};
use crate::guard::opt_slice;
use core::ffi::c_void;
use core::mem::size_of;
pub use sift_abi::ffi::CSiftCompactLineageHdr;
use sift_f2_compact::digest::{CompactLineageDict, CompactLineageGran, CompactLineageSrc};
use sift_f2_compact::lineage_codec::{DictMapLookup, lineage_dict_map_lookup, lineage_gmap_is_concat};
const _: () = assert!(size_of::<CSiftCompactLineageHdr>() == 56);
pub use sift_f2_compact::compact_lineage_abi_types::CSiftCompactLineageDict;
/// C-ABI mirror of `SiftCompactLineageView` (`src/col/f2/f2.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactLineageView {
    pub hdr: CSiftCompactLineageHdr,
    pub sources: *const CSiftCompactLineageSrc,
    pub grans: *const CSiftCompactLineageGran,
    pub dicts: *const CSiftCompactLineageDict,
    pub codes: *const u32,
    pub gran_att_bloom: *const u64,
    pub event_folded_gs: *mut c_void,
    pub backing: *mut c_void,
    pub legacy_join: bool,
    pub _pad: [u8; 7],
}
sift_pg_base::from_zeros!(CSiftCompactLineageView);
const _: () = assert!(size_of::<CSiftCompactLineageView>() == 120);
#[inline]
pub(crate) fn to_src_rs(s: &CSiftCompactLineageSrc) -> CompactLineageSrc {
    CompactLineageSrc {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        live_rows: s.live_rows,
        ndead: s.ndead,
        ngranules: s.ngranules,
        flags: s.flags,
        reserved: s.reserved,
    }
}
#[inline]
fn to_gran_rs(g: &CSiftCompactLineageGran) -> CompactLineageGran {
    CompactLineageGran { src_idx: g.src_idx, src_granule: g.src_granule, flags: g.flags, reserved: g.reserved }
}
#[inline]
fn to_dict_rs(d: &CSiftCompactLineageDict) -> CompactLineageDict {
    CompactLineageDict { src_idx: d.src_idx, leaf: d.leaf, ncodes: d.ncodes, off: d.off, flags: d.flags }
}
impl CSiftCompactLineageView {
    pub(crate) unsafe fn mark_concat(&mut self) {
        let (srcs, grans) = unsafe {
            (opt_slice(self.sources, self.hdr.nsources as usize), opt_slice(self.grans, self.hdr.ngranules as usize))
        };
        let srcs: Vec<_> = srcs.iter().map(to_src_rs).collect();
        let grans: Vec<_> = grans.iter().map(to_gran_rs).collect();
        if lineage_gmap_is_concat(self.hdr.flags, &srcs, &grans) {
            self.hdr.flags |= u32::from(crate::f2::consts::SIFT_CLNG_GRANULE_CONCAT);
        }
    }
    pub(crate) unsafe fn dict_map(&self, src_idx: u32, leaf: u16) -> DictMapLookup {
        let (srcs, dicts) = unsafe {
            (opt_slice(self.sources, self.hdr.nsources as usize), opt_slice(self.dicts, self.hdr.ndicts as usize))
        };
        let srcs: Vec<_> = srcs.iter().map(to_src_rs).collect();
        let dicts: Vec<_> = dicts.iter().map(to_dict_rs).collect();
        lineage_dict_map_lookup(self.hdr.flags, &srcs, &dicts, src_idx, leaf, self.legacy_join)
    }
}
