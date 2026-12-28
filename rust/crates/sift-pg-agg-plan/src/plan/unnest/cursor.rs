use crate::plan::bridge::support::{CSiftArrayLayout, opt_slice, opt_slice_mut};
use crate::plan::common::{c_slice, c_slice_mut};
use core::ffi::c_int;
pub use sift_pg_agg_exec::shared::plan::unnest_cursor::CSiftUnnestIn;
use sift_planner::agg2::unnest_float_to_int;
pub use sift_planner::unnest_exec::CSiftUnnestCursor;
use sift_planner::unnest_exec::{
    UnnestCountCodesArgs, UnnestExpandArgs, UnnestSemiArgs, UnnestWeightsArgs, unnest_any,
    unnest_count_bits, unnest_count_codes, unnest_elem_mask, unnest_expand, unnest_int_cells,
    unnest_semi, unnest_weights,
};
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
unsafe fn borrow_unnest_in(inp: &CSiftUnnestIn) -> UnnestSlices<'_> {
    unsafe {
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
pub unsafe fn sift_unnest_done(input: *const CSiftUnnestIn, cur: *const CSiftUnnestCursor) -> bool {
    unsafe { (*cur).parent >= (*(*input).lay).n_parents }
}
pub unsafe fn sift_unnest_expand(
    input: *const CSiftUnnestIn,
    cur: *mut CSiftUnnestCursor,
    parent_idx: *mut u32,
    elem_idx: *mut u32,
    cap: u32,
    fallback: *mut u64,
) -> u32 {
    let (u, c, pidx, eidx, fb) = unsafe {
        let u = borrow_unnest_in(&*input);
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
        UnnestExpandArgs {
            left: u.left,
            cur: c,
            parent_idx: pidx,
            elem_idx: eidx,
            fallback: fb,
        },
    )
}
pub unsafe fn sift_unnest_any(
    lay_ptr: *const CSiftArrayLayout,
    hits: *const u64,
    parent_mask: *const u64,
    doc_valid: *const u64,
    true_out: *mut u64,
    known_out: *mut u64,
) {
    unsafe {
        let lay = &*lay_ptr;
        let np = lay.n_parents as usize;
        let pwords = lay.n_parents.div_ceil(64) as usize;
        let ewords = lay.n_elems.div_ceil(64) as usize;
        let (offsets, hits_s, pmask, dvalid, tout, kout) = (
            c_slice(lay.offsets, np + 1),
            opt_slice(hits, ewords),
            opt_slice(parent_mask, pwords),
            opt_slice(doc_valid, pwords),
            c_slice_mut(true_out, pwords),
            c_slice_mut(known_out, pwords),
        );
        unnest_any(lay.n_parents, offsets, hits_s, pmask, dvalid, tout, kout);
    }
}
pub unsafe fn sift_unnest_count_bits(bits: *const u64, lo: u32, hi: u32) -> u32 {
    if lo >= hi {
        return 0;
    }
    let words = hi.div_ceil(64) as usize;
    let b = unsafe { opt_slice(bits, words) };
    unnest_count_bits(b, lo, hi)
}
pub unsafe fn sift_unnest_weights(
    input: *const CSiftUnnestIn,
    weight: *mut u32,
    fallback: *mut u64,
) -> u64 {
    let (u, wt, fb) = unsafe {
        let u = borrow_unnest_in(&*input);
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
        UnnestWeightsArgs {
            left: u.left,
            weight: wt,
            fallback: fb,
        },
    )
}
pub unsafe fn sift_unnest_elem_mask(
    input: *const CSiftUnnestIn,
    out: *mut u64,
    lo: *mut u32,
    hi: *mut u32,
) -> u32 {
    unsafe {
        let (inp, lay) = (&*input, &*(*input).lay);
        let np = lay.n_parents as usize;
        let pwords = lay.n_parents.div_ceil(64) as usize;
        let offsets = c_slice(lay.offsets, np + 1);
        let hi_v = offsets[np];
        let ewords = lay.n_elems.max(hi_v).div_ceil(64) as usize;
        let (pmask, emask, poison, dvalid, out_s) = (
            opt_slice(inp.parent_mask, pwords),
            opt_slice(inp.elem_mask, ewords),
            opt_slice(inp.poison, pwords),
            opt_slice(inp.doc_valid, pwords),
            c_slice_mut(out, ewords),
        );
        let (cnt, lo_v, hi_out) =
            unnest_elem_mask(lay.n_parents, offsets, pmask, emask, poison, dvalid, out_s);
        *lo = lo_v;
        *hi = hi_out;
        cnt
    }
}
#[derive(Debug)]
pub struct SiftUnnestCountCodesArgs {
    pub code0: *const u32,
    pub valid0: *const u64,
    pub code1: *const u32,
    pub valid1: *const u64,
    pub ncodes1: u32,
    pub sel: *const u64,
    pub lo: u32,
    pub hi: u32,
    pub cells: *mut u64,
}
pub unsafe fn sift_unnest_count_codes(
    SiftUnnestCountCodesArgs {
        code0,
        valid0,
        code1,
        valid1,
        ncodes1,
        sel,
        lo,
        hi,
        cells,
    }: SiftUnnestCountCodesArgs,
) {
    unsafe {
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
        let (c0, v0, c1, v1, sel_s) = (
            c_slice(code0, len),
            opt_slice(valid0, words),
            opt_slice(code1, len),
            opt_slice(valid1, words),
            opt_slice(sel, words),
        );
        let max_c0 = c0[lo as usize..len].iter().copied().max().unwrap_or(0) as usize;
        let cell_len = (max_c0 + 2).saturating_mul(stride);
        let cells_s = c_slice_mut(cells, cell_len);
        unnest_count_codes(UnnestCountCodesArgs {
            code0: c0,
            valid0: v0,
            code1: c1,
            valid1: v1,
            ncodes1,
            sel: sel_s,
            lo,
            hi,
            cells: cells_s,
        });
    }
}
pub unsafe fn sift_unnest_semi(
    input: *const CSiftUnnestIn,
    hit_out: *mut u64,
    fallback: *mut u64,
) -> u32 {
    let (u, hout, fb) = unsafe {
        let u = borrow_unnest_in(&*input);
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
        UnnestSemiArgs {
            hit_out: hout,
            fallback: fb,
        },
    )
}
pub unsafe fn sift_unnest_float_int(bits: c_int, f: f64, out: *mut i64) -> bool {
    let Some(v) = unnest_float_to_int(bits, f) else {
        return false;
    };
    unsafe { *out = v };
    true
}
pub unsafe fn sift_unnest_int_cells(
    lay_ptr: *const CSiftArrayLayout,
    bits: c_int,
    null_raises: bool,
    cells: *mut sift_abi::PgNode,
    valid: *const u64,
    poison: *mut u64,
) {
    unsafe {
        let lay = &*lay_ptr;
        let (np, ne) = (lay.n_parents as usize, lay.n_elems as usize);
        let pwords = lay.n_parents.div_ceil(64) as usize;
        let ewords = lay.n_elems.div_ceil(64) as usize;
        let (offsets, cells_s, valid_s, poison_s) = (
            c_slice(lay.offsets, np + 1),
            c_slice_mut(cells.cast::<u64>(), ne),
            opt_slice(valid, ewords),
            c_slice_mut(poison, pwords),
        );
        unnest_int_cells(offsets, bits, null_raises, cells_s, valid_s, poison_s);
    }
}
