//! Thin C-ABI FFI shims for `src/bm25/pos.c`, `src/bm25/posting/keys.c`,
//! and `src/bm25/phrase.c`, delegating position coding and phrase matching to
//! `#![forbid(unsafe_code)]` `sift_bm25::posting::phrase`.

use core::ffi::c_int;
use core::ptr;
use core::slice;

use sift_bm25::posting::phrase::pos_next_record;
use sift_bm25::posting::posblk_stream::{
    PosStreamBits, PosblkStreamPlan, posblk_stream_plan, posblk_stream_put_gap,
    posblk_stream_write_preamble,
};

use super::{active_kernels, swar_pc64};

/// Scans one LEB128 position record at `p..end`, returning its end pointer (or NULL if truncated).
///
/// # Safety
/// `p..end` must be valid; `n_out` and `last_out` must be writable.
pub unsafe fn sift_rs_pos_next(
    p: *const u8,
    end: *const u8,
    n_out: *mut u32,
    last_out: *mut u32,
) -> *const u8 {
    if p.is_null() || end.is_null() || p >= end {
        return ptr::null();
    }
    // SAFETY: `p < end` within the same buffer.
    let data = unsafe { slice::from_raw_parts(p, end.offset_from(p) as usize) };
    let Some((consumed, cnt, last)) = pos_next_record(data) else {
        return ptr::null();
    };
    // SAFETY: outputs are writable and `consumed <= data.len()`.
    unsafe {
        *n_out = cnt;
        *last_out = last;
        p.add(consumed)
    }
}

/// Computes the posting rank inside a `sift_grp` for `(page, off)` using cached walk state.
///
/// # Safety
/// `pages` (4 `u64` words), `off_bytes`, and `wpage_io`/`widx_io`/`wrank_io` must be valid.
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
    // SAFETY: `pages[..4]` and walk state pointers are valid.
    unsafe {
        if page < *wpage_io {
            *wpage_io = 0;
            *widx_io = 0;
            *wrank_io = 0;
        }
        let page_u = page as usize;
        let wd = page_u / 64;
        let mut idx = 0u32;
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

/// Plans streaming Rice encoding for a large position block (`src/bm25/bridge/posblk.c`).
///
/// # Safety
/// `first[..k]` and `count[..k]` readable; output pointers writable when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_posblk_stream_plan(
    first: *const u32,
    count: *const u32,
    k: u32,
    ngaps: u32,
    sum: u64,
    raw_len: usize,
    header_out: *mut u8,
    width_out: *mut u32,
    multi_out: *mut u32,
    kr_out: *mut c_int,
) -> bool {
    // SAFETY: `first[..k]` and `count[..k]` are readable when non-null.
    let (fs, cs) = unsafe {
        (
            crate::guard::opt_slice(first, k as usize),
            crate::guard::opt_slice(count, k as usize),
        )
    };
    let Some(plan) = posblk_stream_plan(fs, cs, ngaps, sum, raw_len) else {
        return false;
    };
    // SAFETY: output pointers valid per caller contract.
    unsafe {
        if !header_out.is_null() {
            *header_out = plan.header;
        }
        if !width_out.is_null() {
            *width_out = plan.width;
        }
        if !multi_out.is_null() {
            *multi_out = plan.multi;
        }
        if !kr_out.is_null() {
            *kr_out = plan.kr as c_int;
        }
    }
    true
}

pub extern "C" fn sift_rs_posblk_bits_new() -> *mut PosStreamBits {
    Box::into_raw(Box::new(PosStreamBits::with_capacity(8192)))
}

/// # Safety
/// `w` must be null or a pointer returned by `sift_rs_posblk_bits_new`.
pub unsafe extern "C" fn sift_rs_posblk_bits_free(w: *mut PosStreamBits) {
    if !w.is_null() {
        // SAFETY: `w` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(w) });
    }
}

/// # Safety
/// `w`, `first[..k]`, and `count[..k]` must be valid.
pub unsafe extern "C" fn sift_rs_posblk_bits_preamble(
    w: *mut PosStreamBits,
    header: u8,
    width: u32,
    multi: u32,
    kr: c_int,
    first: *const u32,
    count: *const u32,
    k: u32,
) {
    if w.is_null() {
        return;
    }
    // SAFETY: `w`, `first[..k]`, and `count[..k]` are valid.
    let (wr, fs, cs) = unsafe {
        (
            &mut *w,
            crate::guard::opt_slice(first, k as usize),
            crate::guard::opt_slice(count, k as usize),
        )
    };
    let plan = PosblkStreamPlan {
        header,
        width,
        multi,
        kr: kr.max(0) as u32,
    };
    posblk_stream_write_preamble(wr, plan, fs, cs);
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_posblk_bits_gap(
    w: *mut PosStreamBits,
    gap: u32,
    kr: c_int,
    upper: bool,
) -> usize {
    if w.is_null() {
        return 0;
    }
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    posblk_stream_put_gap(wr, gap, kr.max(0) as u32, upper);
    wr.buffered_len()
}

/// # Safety
/// `w` and output pointers must be valid.
pub unsafe extern "C" fn sift_rs_posblk_bits_take(
    w: *mut PosStreamBits,
    flush_pad: bool,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
    cap_out: *mut usize,
) {
    if w.is_null() {
        return;
    }
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    if flush_pad {
        wr.flush_pad();
    }
    // SAFETY: output pointers valid per caller contract.
    unsafe { crate::guard::export_vec_parts(wr.take_bytes(), ptr_out, len_out, cap_out) };
}
