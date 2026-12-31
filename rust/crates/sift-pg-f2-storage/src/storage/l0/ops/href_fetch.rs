use crate::f2::storage::l0::uniq::CL0HeapRef;
use core::ffi::c_int;
use sift_abi::xid::xid_precedes;
pub(crate) const SIFT_XSTAT_NOT_SEEN: c_int = 2;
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
/// The blocks of `refs`, which are in the order of the heap.
pub(crate) fn blocks_of(refs: &[CL0HeapRef]) -> Vec<u32> {
    let mut blocks: Vec<_> = refs.iter().map(ref_blk).collect();
    blocks.dedup();
    blocks
}
