//! Live C-ABI cutover for `src/table/f2/vac_runs.c` (deleted).

use core::cmp::Ordering;
use core::mem::size_of;
use sift_abi::format::SIFT_BOUND_BYTES;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacKey {
    pub xid: u64,
    pub generation: u64,
    pub part_xid: u64,
    pub part_gen: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(size_of::<CVacKey>() == 72);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrayRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub live: bool,
}

#[inline]
fn ord_to_i32(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Compares two `SiftVacKey`s by key or `(xid, gen, part_gen != gen, part_xid, part_gen)`.
///
/// # Safety
/// `x` and `y` must point to valid `CVacKey` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_vac_key_cmp(
    by_key: bool,
    x: *const CVacKey,
    y: *const CVacKey,
) -> i32 {
    // SAFETY: caller passes valid `CVacKey` pointers.
    unsafe {
        let a = &*x;
        let b = &*y;
        if by_key {
            return ord_to_i32(a.lo.cmp(&b.lo));
        }
        let ord = a
            .xid
            .cmp(&b.xid)
            .then_with(|| a.generation.cmp(&b.generation))
            .then_with(|| (a.part_gen != a.generation).cmp(&(b.part_gen != b.generation)))
            .then_with(|| a.part_xid.cmp(&b.part_xid))
            .then_with(|| a.part_gen.cmp(&b.part_gen));
        ord_to_i32(ord)
    }
}
