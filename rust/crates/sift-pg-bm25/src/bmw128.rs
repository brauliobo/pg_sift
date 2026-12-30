use crate::SiftBmw128;
#[cfg(not(feature = "sb-shift-3"))]
use sift_bm25::segment::live::{Live2BoundEntry, live2_bounds_checksum};
use sift_bm25::varint::fnv1a_32;
use sift_simd::bm25::{Bmw128, bmw128_ub};
const _: () = {
    assert!(core::mem::size_of::<SiftBmw128>() == core::mem::size_of::<Bmw128>());
    assert!(core::mem::align_of::<SiftBmw128>() == core::mem::align_of::<Bmw128>());
};
pub fn rebind_bmw128_simd() {}
pub fn sift_post_init() {}
pub unsafe fn sift_post_bmw128_ub_scan(
    arr: *const SiftBmw128,
    n: u32,
    k1_1mb: f32,
    k1_b_inv: f32,
    w_scale: f32,
) -> f32 {
    if n == 0 || arr.is_null() {
        return 0.0f32;
    }
    let slice = unsafe {
        {
            let ptr: *const Bmw128 = arr.cast();
            sift_pg_base::guard::opt_slice(ptr, n as usize)
        }
    };
    bmw128_ub(slice, k1_1mb, k1_b_inv, w_scale)
}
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
pub unsafe extern "C" fn sift_live2_bounds_checksum(
    entries: *const SiftLive2BoundEntryC,
    nentries: u32,
) -> u32 {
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
                owned.push(Live2BoundEntry {
                    post_off: e.post_off,
                    sb: e.sb,
                    pad: e.pad,
                    blk: e.blk,
                });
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
pub unsafe fn sift_rs_live2_apply_bounds(
    entries: *const SiftLive2BoundEntryC,
    nentries: u32,
    post_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    unsafe {
        if nentries == 0 || entries.is_null() || disk.is_null() || out.is_null() {
            return false;
        }
        let n = nentries as usize;
        let slice = sift_pg_base::guard::opt_slice(entries, n);
        let Ok(idx) =
            slice.binary_search_by(|e| e.post_off.cmp(&post_off).then_with(|| e.sb.cmp(&sb)))
        else {
            return false;
        };
        let mut bounds = disk.cast::<[u8; LIVE2_BLKS_PER_SB]>().read();
        for (value, limit) in bounds.iter_mut().zip(slice[idx].blk) {
            *value = (*value).min(limit);
        }
        sift_pg_base::guard::write_slice(out, &bounds);
        true
    }
}
