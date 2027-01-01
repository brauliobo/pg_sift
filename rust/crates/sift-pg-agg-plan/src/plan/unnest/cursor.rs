use crate::plan::bridge::support::CSiftArrayLayout;
use crate::plan::common::c_slice;

pub use sift_pg_agg_exec::shared::plan::unnest_cursor::CSiftUnnestIn;

pub use sift_planner::unnest_exec::CSiftUnnestCursor;
pub use sift_planner::unnest_exec::unnest_int_cells;
use sift_planner::unnest_exec::{unnest_any, unnest_elem_mask, unnest_expand, unnest_semi, unnest_weights};
#[derive(Copy, Clone)]
struct UnnestSlices<'a> {
    n_parents: u32,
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
        let offsets = c_slice(lay.offsets, np + 1);
        let ewords = lay.n_elems.div_ceil(64) as usize;
        UnnestSlices {
            n_parents: lay.n_parents,
            left: inp.left,
            offsets,
            pmask: (!inp.parent_mask.is_null()).then(|| crate::guard::opt_slice(inp.parent_mask, pwords)),
            emask: (!inp.elem_mask.is_null()).then(|| crate::guard::opt_slice(inp.elem_mask, ewords)),
            poison: (!inp.poison.is_null()).then(|| crate::guard::opt_slice(inp.poison, pwords)),
            dvalid: (!inp.doc_valid.is_null()).then(|| crate::guard::opt_slice(inp.doc_valid, pwords)),
        }
    }
}
pub unsafe fn sift_unnest_done(input: &CSiftUnnestIn, cur: &CSiftUnnestCursor) -> bool {
    unsafe { cur.parent >= (*input.lay).n_parents }
}
pub unsafe fn sift_unnest_expand(
    input: &CSiftUnnestIn,
    cur: &mut CSiftUnnestCursor,
    parents: &mut [u32],
    elems: &mut [u32],
    fallback: Option<&mut [u64]>,
) -> u32 {
    let u = unsafe { borrow_unnest_in(input) };
    unnest_expand(u.n_parents, u.offsets, u.pmask, u.emask, u.poison, u.dvalid, u.left, cur, parents, elems, fallback)
}
pub unsafe fn sift_unnest_any(
    lay: &CSiftArrayLayout,
    hits: Option<&[u64]>,
    parents: Option<&[u64]>,
    valid: Option<&[u64]>,
    truth: &mut [u64],
    known: &mut [u64],
) {
    let offsets = unsafe { c_slice(lay.offsets, lay.n_parents as usize + 1) };
    unnest_any(lay.n_parents, offsets, hits, parents, valid, truth, known);
}
pub unsafe fn sift_unnest_weights(input: &CSiftUnnestIn, weight: &mut [u32], fallback: Option<&mut [u64]>) -> u64 {
    let u = unsafe { borrow_unnest_in(input) };
    unnest_weights(u.n_parents, u.offsets, u.pmask, u.emask, u.poison, u.dvalid, u.left, weight, fallback)
}
pub unsafe fn sift_unnest_elem_mask(input: &CSiftUnnestIn, out: &mut [u64]) -> (u32, u32, u32) {
    let u = unsafe { borrow_unnest_in(input) };
    let elems = unsafe { (!input.elem_mask.is_null()).then(|| crate::guard::opt_slice(input.elem_mask, out.len())) };
    unnest_elem_mask(u.n_parents, u.offsets, u.pmask, elems, u.poison, u.dvalid, out)
}
pub unsafe fn sift_unnest_semi(input: &CSiftUnnestIn, hits: &mut [u64], fallback: Option<&mut [u64]>) -> u32 {
    let u = unsafe { borrow_unnest_in(input) };
    unnest_semi(u.n_parents, u.offsets, u.pmask, u.emask, u.poison, u.dvalid, hits, fallback)
}
pub use sift_planner::agg2::unnest_float_to_int;
pub use sift_planner::unnest_exec::{UnnestCountCodesArgs, unnest_count_codes};
