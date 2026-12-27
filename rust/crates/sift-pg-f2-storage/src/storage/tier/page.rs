use core::ffi::c_int;
use core::{ptr, slice};
/// Exact 96-byte C-ABI mirror of `SiftTierPartRef` in `src/core/f2/meta.h`.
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
pub(crate) unsafe fn sift_tier_refs_find(
    refs: *const CTierPartRef,
    n: c_int,
    part_gen: u64,
) -> *const CTierPartRef {
    unsafe {
        if n <= 0 || refs.is_null() {
            return ptr::null();
        }
        let s = slice::from_raw_parts(refs, n as usize);
        match s.binary_search_by_key(&part_gen, |r| r.part_gen) {
            Ok(idx) => refs.add(idx),
            Err(_) => ptr::null(),
        }
    }
}
