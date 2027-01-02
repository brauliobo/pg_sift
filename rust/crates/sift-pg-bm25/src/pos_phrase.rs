use super::{active_kernels, swar_pc64};
use core::ffi::c_int;
crate::pg_safe_fns! {
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_posctx_rank(
    group: &sift_pg_core::bm25::simd::SiftGrp,
    page: c_int,
    off: c_int,
    wpage_io: &mut c_int,
    widx_io: &mut u32,
    wrank_io: &mut u32,
) -> u32 {
        let off_bytes = crate::seg_abi::grp_offsets(group);
        let (pages, w, base) = (&group.pages, group.w as usize, group.base);
        if page < *wpage_io {
            *wpage_io = 0;
            *widx_io = 0;
            *wrank_io = 0;
        }
        let page_u = page as usize;
        let idx = sift_bm25::segment::masks::pages_before(pages, page_u) as u32;
        let widx = *widx_io;
        let pop = active_kernels().popcount;
        if idx > widx {
            let span = &off_bytes[(widx as usize) * w..(idx as usize) * w];
            *wrank_io += pop(span.as_ptr(), span.len()) as u32;
        }
        *widx_io = idx;
        *wpage_io = page;
        let m = &off_bytes[(idx as usize) * w..][..w];
        let off_u = off as usize;
        let full_bytes = pop(m.as_ptr(), off_u >> 3) as u32;
        let rem_bits = swar_pc64(u64::from(m[off_u >> 3] & ((1u8 << (off_u & 7)) - 1)));
        base + *wrank_io + full_bytes + rem_bits
    }
}
