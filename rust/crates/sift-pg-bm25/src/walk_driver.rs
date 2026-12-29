use crate::guard::opt_slice_mut;
use core::ffi::c_int;
use sift_bm25::walk_driver::{
    DirtySb, FieldDlHost, LiveBoundsHost, collect_dirty_sbs, compute_dead_field_sums,
    tighten_term_bounds, verify_segment_fields,
};
use sift_bm25::walk_verify::{BoundHeap, CLive2BoundEntry};
use sift_host::SiftError;

#[derive(Debug)]
pub struct RsBoundSession {
    dirty: Vec<DirtySb>,
    heap: BoundHeap,
}

pub fn sift_rs_lb_collect(
    host: &mut impl LiveBoundsHost,
    max_cand: u32,
    nsb_dm: i64,
    sb_lo: u32,
    total_dirty_bytes: u64,
) -> Result<(*mut RsBoundSession, u32), SiftError> {
    let dirty = collect_dirty_sbs(host, nsb_dm, sb_lo, total_dirty_bytes)?;
    let nd = dirty.len() as u32;
    let sess = RsBoundSession {
        dirty,
        heap: BoundHeap::new(max_cand as usize),
    };
    Ok((Box::into_raw(Box::new(sess)), nd))
}

pub unsafe fn sift_rs_lb_drop(s: *mut RsBoundSession) {
    if !s.is_null() {
        // SAFETY: `s` was allocated via `Box::into_raw` in `sift_rs_lb_collect`.
        drop(unsafe { Box::from_raw(s) });
    }
}

pub fn sift_rs_lb_term(
    s: &mut RsBoundSession,
    host: &mut impl LiveBoundsHost,
    post_off: u64,
    df: u32,
    field: c_int,
) -> Result<(), SiftError> {
    tighten_term_bounds(host, &s.dirty, post_off, df, field, &mut s.heap)
}

pub fn sift_rs_lb_len(s: &RsBoundSession) -> u32 {
    s.heap.len() as u32
}

pub unsafe fn sift_rs_lb_drain(sess: &mut RsBoundSession, out: *mut CLive2BoundEntry) -> u32 {
    let n = sess.heap.len();
    if n == 0 || out.is_null() {
        return 0;
    }
    let sorted = sess.heap.drain_sorted();
    // SAFETY: caller provides `out` with capacity for at least `sess.heap.len()` entries.
    let dst = unsafe { opt_slice_mut(out, sorted.len()) };
    dst.copy_from_slice(&sorted);
    sorted.len() as u32
}

pub fn sift_rs_fdl_dead_sums(
    host: &mut impl FieldDlHost,
    nf: c_int,
    sb_lo: u32,
    sb_hi: u32,
    dead_out: &mut [u64],
) -> Result<(), SiftError> {
    compute_dead_field_sums(host, nf.max(0) as usize, sb_lo, sb_hi, dead_out)
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_fdl_verify(
    host: &mut impl FieldDlHost,
    nf: c_int,
    sb_lo: u32,
    sb_hi: u32,
    want: &[u16],
    stored: &[u64],
    stored_nz: &[u64],
) -> Result<(), SiftError> {
    verify_segment_fields(
        host,
        nf.max(0) as usize,
        sb_lo,
        sb_hi,
        want,
        stored,
        stored_nz,
    )
}
