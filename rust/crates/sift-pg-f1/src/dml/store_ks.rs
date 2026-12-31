use core::mem::{offset_of, size_of};
use sift_f1_store::dir_substrate::wire::SIFT_BOUND_BYTES;
use sift_f1_store::dirchain::ChainRef;
/// C-ABI `SiftDirPart` matching `src/core/f1/dirchain/dirchain.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirPart {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; SIFT_BOUND_BYTES],
}
const _: () = assert!(size_of::<CSiftDirPart>() == 56);
const _: () = assert!(offset_of!(CSiftDirPart, lineage) == 0);
const _: () = assert!(offset_of!(CSiftDirPart, first) == 8);
const _: () = assert!(offset_of!(CSiftDirPart, n) == 12);
const _: () = assert!(offset_of!(CSiftDirPart, lo) == 16);
/// C-ABI `SiftFreeExtent` matching `src/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    pub safexid: u64,
}
const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);
pub fn sift_rs_f1_dirchain_parts(leaves: &[ChainRef]) -> Vec<CSiftDirPart> {
    let mut parts = Vec::new();
    let mut first = 0u32;
    for r in leaves {
        let count = u32::from(r.n);
        if r.lineage != 0 {
            parts.push(CSiftDirPart { lineage: r.lineage, first, n: count, lo: r.lo });
        }
        first = first.saturating_add(count);
    }
    parts
}
