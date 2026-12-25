//! Thin C-ABI FFI shims for `src/agg/unnest/unnest.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_planner::unnest_exec`.

use core::ffi::{c_int, c_void};

use sift_planner::agg2_core::unnest_float_to_int;
pub use sift_planner::unnest_exec::CSiftUnnestCursor;
use sift_planner::unnest_exec::{
    unnest_any, unnest_count_bits, unnest_count_codes, unnest_elem_mask, unnest_expand,
    unnest_int_cells, unnest_semi, unnest_weights,
};

use super::{CSiftArrayLayout, c_slice, c_slice_mut, opt_slice, opt_slice_mut};

/// C-ABI mirror of `SiftUnnestIn` (`src/agg/unnest/unnest.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnnestIn {
    pub lay: *const CSiftArrayLayout,
    pub parent_mask: *const u64,
    pub elem_mask: *const u64,
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub left: bool,
}

#[derive(Copy, Clone)]
struct UnnestSlices<'a> {
    n_parents: u32,
    pwords: usize,
    left: bool,
    offsets: &'a [u32],
    pmask: Option<&'a [u64]>,
    emask: Option<&'a [u64]>,
    poison: Option<&'a [u64]>,
    dvalid: Option<&'a [u64]>,
}

/// Borrows the read-only layout and bitmap slices of `input`.
///
/// # Safety
/// `input` and `input.lay` and all non-null bitmaps must be valid for the layout dimensions.
unsafe fn borrow_unnest_in<'a>(input: *const CSiftUnnestIn) -> UnnestSlices<'a> {
    // SAFETY: caller guarantees `input`, `input.lay`, and bitmaps match layout dimensions.
    unsafe {
        let inp = &*input;
        let lay = &*inp.lay;
        let np = lay.n_parents as usize;
        let pwords = lay.n_parents.div_ceil(64) as usize;
        let ewords = lay.n_elems.div_ceil(64) as usize;
        UnnestSlices {
            n_parents: lay.n_parents,
            pwords,
            left: inp.left,
            offsets: c_slice(lay.offsets, np + 1),
            pmask: opt_slice(inp.parent_mask, pwords),
            emask: opt_slice(inp.elem_mask, ewords),
            poison: opt_slice(inp.poison, pwords),
            dvalid: opt_slice(inp.doc_valid, pwords),
        }
    }
}

/// Returns true when the unnest cursor has consumed all parents (`sift_unnest_done`).
///
/// # Safety
/// `input` (and `input.lay`) and `cur` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_done(
    input: *const CSiftUnnestIn,
    cur: *const CSiftUnnestCursor,
) -> bool {
    // SAFETY: caller guarantees `input`, `input.lay`, and `cur` are valid.
    unsafe { (*cur).parent >= (*(*input).lay).n_parents }
}

/// Expands at most `cap` `(parent_idx, elem_idx)` pairs (`sift_unnest_expand`).
///
/// # Safety
/// All non-null pointers in `input`, `cur`, `parent_idx`, `elem_idx`, and `fallback` must be valid
/// for their respective lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_expand(
    input: *const CSiftUnnestIn,
    cur: *mut CSiftUnnestCursor,
    parent_idx: *mut u32,
    elem_idx: *mut u32,
    cap: u32,
    fallback: *mut u64,
) -> u32 {
    // SAFETY: caller guarantees `input`, `cur`, and output buffers are valid.
    let (u, c, pidx, eidx, fb) = unsafe {
        let u = borrow_unnest_in(input);
        (
            u,
            &mut *cur,
            c_slice_mut(parent_idx, cap as usize),
            c_slice_mut(elem_idx, cap as usize),
            opt_slice_mut(fallback, u.pwords),
        )
    };
    unnest_expand(
        u.n_parents,
        u.offsets,
        u.pmask,
        u.emask,
        u.poison,
        u.dvalid,
        u.left,
        c,
        pidx,
        eidx,
        fb,
    )
}

/// Sets `true_out[p]` if parent `p` has any hit in `hits` and `known_out[p]` if valid (`sift_unnest_any`).
///
/// # Safety
/// All non-null pointers must be valid for `lay.n_parents` / `lay.n_elems` bits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_any(
    lay_ptr: *const CSiftArrayLayout,
    hits: *const u64,
    parent_mask: *const u64,
    doc_valid: *const u64,
    true_out: *mut u64,
    known_out: *mut u64,
) {
    // SAFETY: caller guarantees `lay_ptr` and buffers match layout dimensions.
    let lay = unsafe { &*lay_ptr };
    let np = lay.n_parents as usize;
    let pwords = lay.n_parents.div_ceil(64) as usize;
    let ewords = lay.n_elems.div_ceil(64) as usize;
    // SAFETY: slice lengths match `lay.n_parents` and `lay.n_elems`.
    let (offsets, hits_s, pmask, dvalid, tout, kout) = unsafe {
        (
            c_slice(lay.offsets, np + 1),
            opt_slice(hits, ewords),
            opt_slice(parent_mask, pwords),
            opt_slice(doc_valid, pwords),
            c_slice_mut(true_out, pwords),
            c_slice_mut(known_out, pwords),
        )
    };
    unnest_any(lay.n_parents, offsets, hits_s, pmask, dvalid, tout, kout);
}

/// Counts set bits of `bits` in `[lo, hi)` (`sift_unnest_count_bits`).
///
/// # Safety
/// If `bits` is non-null, it must cover `[lo, hi)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_count_bits(bits: *const u64, lo: u32, hi: u32) -> u32 {
    if lo >= hi {
        return 0;
    }
    let words = hi.div_ceil(64) as usize;
    // SAFETY: `bits` covers `[0, hi)` when non-null.
    let b = unsafe { opt_slice(bits, words) };
    unnest_count_bits(b, lo, hi)
}

/// Computes per-parent pair counts into `weight` and returns their sum (`sift_unnest_weights`).
///
/// # Safety
/// `input`, `weight`, and `fallback` must be valid for `n_parents` entries/bits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_weights(
    input: *const CSiftUnnestIn,
    weight: *mut u32,
    fallback: *mut u64,
) -> u64 {
    // SAFETY: caller guarantees `input`, `weight`, and `fallback` are valid.
    let (u, wt, fb) = unsafe {
        let u = borrow_unnest_in(input);
        (
            u,
            c_slice_mut(weight, u.n_parents as usize),
            opt_slice_mut(fallback, u.pwords),
        )
    };
    unnest_weights(
        u.n_parents,
        u.offsets,
        u.pmask,
        u.emask,
        u.poison,
        u.dvalid,
        u.left,
        wt,
        fb,
    )
}

/// Builds the surviving element bitmap across live non-poison parents (`sift_unnest_elem_mask`).
///
/// # Safety
/// `input`, `out`, `lo`, and `hi` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_elem_mask(
    input: *const CSiftUnnestIn,
    out: *mut u64,
    lo: *mut u32,
    hi: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees `input`, `input.lay`, `lo`, `hi`, and `out` are valid.
    let (inp, lay) = unsafe { (&*input, &*(*input).lay) };
    let np = lay.n_parents as usize;
    let pwords = lay.n_parents.div_ceil(64) as usize;
    // SAFETY: `offsets` has `n_parents + 1` elements.
    let offsets = unsafe { c_slice(lay.offsets, np + 1) };
    let hi_v = offsets[np];
    let ewords = lay.n_elems.max(hi_v).div_ceil(64) as usize;
    // SAFETY: bitmaps cover `pwords` / `ewords`.
    let (pmask, emask, poison, dvalid, out_s) = unsafe {
        (
            opt_slice(inp.parent_mask, pwords),
            opt_slice(inp.elem_mask, ewords),
            opt_slice(inp.poison, pwords),
            opt_slice(inp.doc_valid, pwords),
            c_slice_mut(out, ewords),
        )
    };
    let (cnt, lo_v, hi_out) =
        unnest_elem_mask(lay.n_parents, offsets, pmask, emask, poison, dvalid, out_s);
    // SAFETY: `lo` and `hi` are writable.
    unsafe {
        *lo = lo_v;
        *hi = hi_out;
    }
    cnt
}

/// Counts selected elements in `[lo, hi)` directly into a 1D or 2D dictionary-code cell table
/// (`sift_unnest_count_codes`).
///
/// # Safety
/// All non-null pointers must be valid for elements in `[lo, hi)` and `cells` must be sized for
/// the dictionary code ranges.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_unnest_count_codes(
    code0: *const u32,
    valid0: *const u64,
    code1: *const u32,
    valid1: *const u64,
    ncodes1: u32,
    sel: *const u64,
    lo: u32,
    hi: u32,
    cells: *mut u64,
) {
    if lo >= hi || code0.is_null() || cells.is_null() {
        return;
    }
    let len = hi as usize;
    let words = hi.div_ceil(64) as usize;
    let stride = if !code1.is_null() {
        (ncodes1 as usize) + 1
    } else {
        1
    };
    // SAFETY: caller guarantees `code0`/`code1` cover `[0, hi)`, bitmaps cover `words`, and
    // `cells` covers every computed `(code0[e] + 1) * stride + (code1[e] + 1)` slot.
    let (c0, v0, c1, v1, sel_s) = unsafe {
        (
            c_slice(code0, len),
            opt_slice(valid0, words),
            opt_slice(code1, len),
            opt_slice(valid1, words),
            opt_slice(sel, words),
        )
    };
    let max_c0 = c0[lo as usize..len].iter().copied().max().unwrap_or(0) as usize;
    let cell_len = (max_c0 + 2).saturating_mul(stride);
    // SAFETY: `cells` is sized for `(ncodes0 + 1) * stride >= (max_c0 + 2) * stride` when all
    // active codes satisfy `code0[e] < ncodes0`.
    let cells_s = unsafe { c_slice_mut(cells, cell_len) };
    unnest_count_codes(c0, v0, c1, v1, ncodes1, sel_s, lo, hi, cells_s);
}

/// Evaluates EXISTS / semi-hit over elements for each live parent (`sift_unnest_semi`).
///
/// # Safety
/// `input`, `hit_out`, and `fallback` must be valid for `n_parents` bits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_semi(
    input: *const CSiftUnnestIn,
    hit_out: *mut u64,
    fallback: *mut u64,
) -> u32 {
    // SAFETY: caller guarantees `input`, `hit_out`, and `fallback` are valid.
    let (u, hout, fb) = unsafe {
        let u = borrow_unnest_in(input);
        (
            u,
            c_slice_mut(hit_out, u.pwords),
            opt_slice_mut(fallback, u.pwords),
        )
    };
    unnest_semi(
        u.n_parents,
        u.offsets,
        u.pmask,
        u.emask,
        u.poison,
        u.dvalid,
        hout,
        fb,
    )
}

/// Converts a JSONB float8 value to a signed integer of width `bits` (`sift_unnest_float_int`).
///
/// # Safety
/// `out` must be writable when returning true.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_float_int(bits: c_int, f: f64, out: *mut i64) -> bool {
    let Some(v) = unnest_float_to_int(bits, f) else {
        return false;
    };
    // SAFETY: `out` is writable.
    unsafe {
        *out = v;
    }
    true
}

/// Converts float8 cells in place to `bits`-wide signed integers, marking failing parents in `poison`
/// (`sift_unnest_int_cells`).
///
/// # Safety
/// `lay_ptr`, `cells`, `valid`, and `poison` must be valid for `lay.n_elems` / `lay.n_parents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_unnest_int_cells(
    lay_ptr: *const CSiftArrayLayout,
    bits: c_int,
    null_raises: bool,
    cells: *mut c_void,
    valid: *const u64,
    poison: *mut u64,
) {
    // SAFETY: caller guarantees `lay_ptr` and buffers match layout dimensions.
    let lay = unsafe { &*lay_ptr };
    let np = lay.n_parents as usize;
    let ne = lay.n_elems as usize;
    let pwords = lay.n_parents.div_ceil(64) as usize;
    let ewords = lay.n_elems.div_ceil(64) as usize;
    // SAFETY: `cells` holds `n_elems` 8-byte slots; `offsets`, `valid`, `poison` match layout.
    let (offsets, cells_s, valid_s, poison_s) = unsafe {
        (
            c_slice(lay.offsets, np + 1),
            c_slice_mut(cells.cast::<u64>(), ne),
            opt_slice(valid, ewords),
            c_slice_mut(poison, pwords),
        )
    };
    unnest_int_cells(offsets, bits, null_raises, cells_s, valid_s, poison_s);
}
