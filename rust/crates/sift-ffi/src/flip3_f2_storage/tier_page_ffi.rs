//! C-ABI FFI exports for Format 2 tier directory page formatting & validation
//! (`src/core/f2/tier.c`), backed by `sift_f2_wire`.

use core::ffi::c_int;
use core::ptr;
use core::slice;

// "TRDR"
// SizeOfPageHeaderData

/// Exact 96-byte C-ABI mirror of `SiftTierPartRef` in `src/core/f2/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierPartRef {
    pub part_gen: u64,
    pub part_id: u32,
    pub flags: u32,
    pub byte_len: u64,
    pub header_len: u32,
    pub stream_crc32c: u32,
    pub obj_hash: [u64; 2],
    pub policy_id: u32,
    pub rel_number: u32,
    pub tiered_at: i64,
    pub expires_at: i64,
    pub tail: [u8; 24],
}

/// Binary-searches `refs[0..n)` sorted by `part_gen` (`sift_tier_refs_find`).
///
/// # Safety
/// `refs` holds `n` readable `CTierPartRef` entries when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_refs_find(
    refs: *const CTierPartRef,
    n: c_int,
    part_gen: u64,
) -> *const CTierPartRef {
    if n <= 0 || refs.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees `refs` holds `n` readable entries.
    let s = unsafe { slice::from_raw_parts(refs, n as usize) };
    match s.binary_search_by_key(&part_gen, |r| r.part_gen) {
        // SAFETY: `idx < n`.
        Ok(idx) => unsafe { refs.add(idx) },
        Err(_) => ptr::null(),
    }
}
