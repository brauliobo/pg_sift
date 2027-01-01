use super::{SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, active_kernels};
use crate::seg_abi::GroupPages;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::bitmap::{ContainerType, chunk_encode_with_scan, pages_count};
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) const fn ctype_from_c(ctype: c_int) -> ContainerType {
    match ctype {
        SIFT_CT_AUTO => ContainerType::Auto,
        SIFT_CT_ARRAY => ContainerType::Array,
        SIFT_CT_PACKED => ContainerType::Packed,
        _ => ContainerType::Bitmap,
    }
}
pub unsafe fn sift_grp_count(g: &SiftGrp) -> u64 {
    if g.n != 0 { u64::from(g.n) } else { unsafe { (active_kernels().count_mask)(g, ptr::null()) } }
}
pub unsafe fn sift_grp_count_mask(g: &SiftGrp, mask: &GroupPages) -> u64 {
    unsafe { (active_kernels().count_mask)(g, mask.as_ptr()) }
}
pub unsafe fn sift_grp_tids(g: &SiftGrp, mask: Option<&GroupPages>, tids: &mut [core::mem::MaybeUninit<u64>]) -> u32 {
    let pages = mask.unwrap_or(&g.pages).as_ptr();
    unsafe { (active_kernels().tids)(g, pages, tids.as_mut_ptr().cast()) }
}
pub unsafe fn sift_grp_and_count(a: &SiftGrp, b: &SiftGrp) -> u64 {
    unsafe { (active_kernels().and_count)(a, b) }
}
/// The chunk of the pages in `pm`, whose offset masks are `om`, in the smallest container.
pub fn encode_chunk(pm: &GroupPages, om: &[u64]) -> Vec<u8> {
    let om = &om[..pages_count(pm) as usize * SIFT_OFFMASK_WORDS];
    let (mut count, mut maxbit) = (0u32, 0u32);
    // SAFETY: the kernel reads the words of `om`.
    unsafe { (active_kernels().om_scan)(om.as_ptr(), om.len() as u32, &mut count, &mut maxbit) };
    let mut chunk = vec![0u8; chunk_encode_with_scan(pm, om, count, maxbit, ContainerType::Auto, None)];
    chunk_encode_with_scan(pm, om, count, maxbit, ContainerType::Auto, Some(&mut chunk));
    chunk
}
pub(crate) fn mask_writer(buf: &mut [core::mem::MaybeUninit<u8>]) -> impl FnMut(&[u8]) + '_ {
    let mut written = 0;
    move |mask| {
        copy_row(&mut buf[written..written + mask.len()], mask);
        written += mask.len();
    }
}
/// Copies a row of a group. The narrow widths are single stores instead of calls to `memcpy`.
#[inline]
fn copy_row(dst: &mut [core::mem::MaybeUninit<u8>], src: &[u8]) {
    #[inline]
    fn fixed<const N: usize>(dst: &mut [core::mem::MaybeUninit<u8>], src: &[u8]) {
        dst[..N].write_copy_of_slice(&src[..N]);
    }
    match src.len() {
        1 => fixed::<1>(dst, src),
        2 => fixed::<2>(dst, src),
        4 => fixed::<4>(dst, src),
        8 => fixed::<8>(dst, src),
        _ => _ = dst.write_copy_of_slice(src),
    }
}
