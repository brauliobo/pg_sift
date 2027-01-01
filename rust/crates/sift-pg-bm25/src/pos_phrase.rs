use super::{active_kernels, swar_pc64};
use core::ffi::c_int;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_posctx_rank(
    pages: *const u64,
    off_bytes: *const u8,
    w: u32,
    base: u32,
    page: c_int,
    off: c_int,
    wpage_io: *mut c_int,
    widx_io: *mut u32,
    wrank_io: *mut u32,
) -> u32 {
    unsafe {
        if page < *wpage_io {
            *wpage_io = 0;
            *widx_io = 0;
            *wrank_io = 0;
        }
        let page_u = page as usize;
        let (wd, mut idx) = (page_u / 64, 0u32);
        for j in 0..wd {
            idx += swar_pc64(*pages.add(j));
        }
        let mask = (1u64 << (page_u & 63)) - 1;
        idx += swar_pc64(*pages.add(wd) & mask);
        let widx = *widx_io;
        let pop = active_kernels().popcount;
        if idx > widx {
            let delta =
                pop(off_bytes.add((widx as usize) * (w as usize)), ((idx - widx) as usize) * (w as usize)) as u32;
            *wrank_io += delta;
        }
        *widx_io = idx;
        *wpage_io = page;
        let m = off_bytes.add((idx as usize) * (w as usize));
        let off_u = off as usize;
        let full_bytes = pop(m, off_u >> 3) as u32;
        let rem_bits = swar_pc64(u64::from(*m.add(off_u >> 3) & ((1u8 << (off_u & 7)) - 1)));
        base + *wrank_io + full_bytes + rem_bits
    }
}
