use crate::f2::storage::l0::uniq::CL0HeapRef;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_abi::xid::xid_precedes;
use sift_host::SiftError;
pub(crate) const SIFT_XSTAT_NOT_SEEN: c_int = 2;
use super::href::sift_r3_l0h_request_flush_try;
pub use crate::f2::storage::l0::ops::pg::slab::{sift_r3_l0h_href_io_init, sift_r3_l0h_rel_has_index};
#[inline]
fn ref_addr(r: &CL0HeapRef) -> u64 {
    r.ctid.to_u64()
}
#[inline]
fn ref_blk(r: &CL0HeapRef) -> u32 {
    ((r.ctid.bi_hi as u32) << 16) | (r.ctid.bi_lo as u32)
}
pub fn sift_href_sort_dedup(refs: &mut [CL0HeapRef]) -> u32 {
    let slice = refs;
    sift_host::sort::sort_unstable_by(&mut slice[..], &mut |a, b| {
        let ax = ref_addr(a);
        let ay = ref_addr(b);
        if ax != ay {
            ax.cmp(&ay)
        } else if a.xmin == b.xmin {
            core::cmp::Ordering::Equal
        } else if xid_precedes(a.xmin, b.xmin) {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    });
    let mut k = 0usize;
    for i in 0..slice.len() {
        if k == 0 || ref_addr(&slice[k - 1]) != ref_addr(&slice[i]) {
            slice[k] = slice[i];
            k += 1;
        }
    }
    k as u32
}
pub unsafe fn sift_href_unique_blocks(refs: *const CL0HeapRef, n: u32, out: *mut u32) -> u32 {
    unsafe {
        let mut k = 0usize;
        for i in 0..n as usize {
            let b = ref_blk(&*refs.add(i));
            if k == 0 || *out.add(k - 1) != b {
                *out.add(k) = b;
                k += 1;
            }
        }
        k as u32
    }
}
pub unsafe fn sift_r3_l0_slab_request_flush_ex(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
) -> Result<(), SiftError> {
    unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, wake_backoff) }
}
