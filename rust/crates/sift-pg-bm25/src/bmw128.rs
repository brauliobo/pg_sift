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
    let slice = unsafe { sift_pg_base::guard::opt_slice(entries, nentries as usize) };
    let pad = (16 + LIVE2_BLKS_PER_SB).next_multiple_of(8) - (16 + LIVE2_BLKS_PER_SB);
    slice.iter().fold(2_166_136_261u32, |h, e| {
        let mut h = [e.post_off.to_le_bytes().as_slice(), &e.sb.to_le_bytes(), &e.pad.to_le_bytes(), &e.blk]
            .into_iter()
            .flatten()
            .fold(h, |h, &b| (h ^ u32::from(b)).wrapping_mul(16_777_619));
        for _ in 0..pad {
            h = h.wrapping_mul(16_777_619);
        }
        h
    })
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
