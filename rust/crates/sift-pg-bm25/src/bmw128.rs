#[cfg(not(feature = "sb-shift-3"))]
use sift_bm25::segment::live::{Live2BoundEntry, live2_bounds_checksum};
use sift_bm25::varint::fnv1a_32;
pub use sift_simd::bm25::bmw128_ub as sift_post_bmw128_ub_scan;
pub fn rebind_bmw128_simd() {}
pub fn sift_post_init() {}
use crate::consts::SIFT_BLKS_PER_SB as LIVE2_BLKS_PER_SB;
/// C-ABI mirror of `SiftLive2BoundEntry` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLive2BoundEntryC {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; LIVE2_BLKS_PER_SB],
}
pub unsafe extern "C" fn sift_live2_bounds_checksum(entries: *const SiftLive2BoundEntryC, nentries: u32) -> u32 {
    unsafe {
        if nentries == 0 || entries.is_null() {
            return fnv1a_32(&[]);
        }
        let n = nentries as usize;
        #[cfg(not(feature = "sb-shift-3"))]
        {
            let slice = sift_pg_base::guard::opt_slice(entries, n);
            let mut owned = Vec::with_capacity(n);
            for e in slice {
                owned.push(Live2BoundEntry { post_off: e.post_off, sb: e.sb, pad: e.pad, blk: e.blk });
            }
            live2_bounds_checksum(&owned)
        }
        #[cfg(feature = "sb-shift-3")]
        {
            let nbytes = n * core::mem::size_of::<SiftLive2BoundEntryC>();
            let bytes = sift_pg_base::guard::opt_slice(entries.cast::<u8>(), nbytes);
            fnv1a_32(bytes)
        }
    }
}
pub fn sift_rs_live2_apply_bounds(
    entries: &[SiftLive2BoundEntryC],
    post_off: u64,
    sb: u32,
    bounds: &mut [u8; LIVE2_BLKS_PER_SB],
) -> bool {
    let Ok(idx) = entries.binary_search_by_key(&(post_off, sb), |e| (e.post_off, e.sb)) else {
        return false;
    };
    for (value, limit) in bounds.iter_mut().zip(entries[idx].blk) {
        *value = (*value).min(limit);
    }
    true
}
