use super::{active_kernels, swar_pc64};
use core::ffi::c_int;
use core::{ptr, slice};
use sift_bm25::posting::phrase::pos_next_record;
use sift_bm25::posting::posblk_stream::{
    PosStreamBits, PosblkStreamPlan, posblk_stream_plan, posblk_stream_put_gap,
    posblk_stream_write_preamble,
};
pub unsafe fn sift_rs_pos_next(
    p: *const u8,
    end: *const u8,
    n_out: &mut u32,
    last_out: &mut u32,
) -> *const u8 {
    unsafe {
        if p.is_null() || end.is_null() || p >= end {
            return ptr::null();
        }
        let data = slice::from_raw_parts(p, end.offset_from(p) as usize);
        let Some((consumed, cnt, last)) = pos_next_record(data) else {
            return ptr::null();
        };
        *n_out = cnt;
        *last_out = last;
        p.add(consumed)
    }
}
#[derive(Debug)]
pub struct SiftRsPosctxRankArgs {
    pub pages: *const u64,
    pub off_bytes: *const u8,
    pub w: u32,
    pub base: u32,
    pub page: c_int,
    pub off: c_int,
    pub wpage_io: *mut c_int,
    pub widx_io: *mut u32,
    pub wrank_io: *mut u32,
}
pub unsafe fn sift_rs_posctx_rank(
    SiftRsPosctxRankArgs {
        pages,
        off_bytes,
        w,
        base,
        page,
        off,
        wpage_io,
        widx_io,
        wrank_io,
    }: SiftRsPosctxRankArgs,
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
            let delta = pop(
                off_bytes.add((widx as usize) * (w as usize)),
                ((idx - widx) as usize) * (w as usize),
            ) as u32;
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
#[derive(Debug)]
pub struct SiftRsPosblkStreamPlanArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub fs: &'a0 [u32],
    pub cs: &'a1 [u32],
    pub ngaps: u32,
    pub sum: u64,
    pub raw_len: usize,
    pub header_out: *mut u8,
    pub width_out: &'a2 mut u32,
    pub multi_out: &'a3 mut u32,
    pub kr_out: &'a4 mut c_int,
}
pub unsafe fn sift_rs_posblk_stream_plan(
    SiftRsPosblkStreamPlanArgs {
        fs,
        cs,
        ngaps,
        sum,
        raw_len,
        header_out,
        width_out,
        multi_out,
        kr_out,
    }: SiftRsPosblkStreamPlanArgs<'_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let Some(plan) = posblk_stream_plan(fs, cs, ngaps, sum, raw_len) else {
            return false;
        };
        sift_pg_base::guard::write_opt(header_out, plan.header);
        *width_out = plan.width;
        *multi_out = plan.multi;
        *kr_out = plan.kr as i32;
        true
    }
}
pub fn sift_rs_posblk_bits_new() -> *mut PosStreamBits {
    Box::into_raw(Box::new(PosStreamBits::with_capacity(8192)))
}
pub unsafe fn sift_rs_posblk_bits_free(w: *mut PosStreamBits) {
    if !w.is_null() {
        drop(unsafe { Box::from_raw(w) });
    }
}
pub unsafe fn sift_rs_posblk_bits_preamble(
    w: *mut PosStreamBits,
    header: u8,
    width: u32,
    multi: u32,
    kr: c_int,
    first: &[u32],
    count: &[u32],
) {
    if w.is_null() {
        return;
    }
    let (wr, fs, cs) = unsafe { (&mut *w, first, count) };
    let plan = PosblkStreamPlan {
        header,
        width,
        multi,
        kr: kr.max(0) as u32,
    };
    posblk_stream_write_preamble(wr, plan, fs, cs);
}
pub unsafe fn sift_rs_posblk_bits_gap(
    w: *mut PosStreamBits,
    gap: u32,
    kr: c_int,
    upper: bool,
) -> usize {
    if w.is_null() {
        return 0;
    }
    let wr = unsafe { &mut *w };
    posblk_stream_put_gap(wr, gap, kr.max(0) as u32, upper);
    wr.buffered_len()
}
pub unsafe fn sift_rs_posblk_bits_take(
    w: *mut PosStreamBits,
    flush_pad: bool,
    ptr_out: &mut *mut u8,
    len_out: &mut usize,
    cap_out: &mut usize,
) {
    unsafe {
        if w.is_null() {
            return;
        }
        let wr = &mut *w;
        if flush_pad {
            wr.flush_pad();
        }
        crate::guard::export_vec_parts(wr.take_bytes(), ptr_out, len_out, cap_out);
    }
}
