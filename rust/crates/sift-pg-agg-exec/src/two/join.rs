use core::ffi::{c_char, c_int};
use sift_agg_two::cohort::{build_pair_elem_map, format_two_io_memory, pair_elem_mask_equal};
pub unsafe fn sift_rs_two_fmt_io_mem(
    peak_mem_bytes: u64,
    budget_mem_bytes: u64,
    spill_count: u64,
    spill_bytes: u64,
    spill_partitions: u64,
    buf: *mut c_char,
    buf_len: usize,
) {
    if buf.is_null() || buf_len == 0 {
        return;
    }
    let s = format_two_io_memory(peak_mem_bytes, budget_mem_bytes, spill_count, spill_bytes, spill_partitions);
    let b = s.as_bytes();
    let n = b.len().min(buf_len - 1);
    let dst = unsafe { crate::guard::opt_slice_mut(buf, buf_len) };
    for (d, &ch) in dst.iter_mut().take(n).zip(b) {
        *d = ch as c_char;
    }
    dst[n] = 0;
}
pub fn sift_rs_two_pair_elem_check(
    leaves0: &[c_int],
    n0: c_int,
    leaves1: &[c_int],
    n1: c_int,
    map_out: &mut [c_int],
    identity_out: &mut bool,
    m0: &[u64],
    m1: &[u64],
    nmasks: c_int,
) -> bool {
    let _n0u = n0.max(0) as usize;
    let _n1u = n1.max(0) as usize;
    let nmu = nmasks.max(0) as usize;
    let (l0, l1, map, a, b) = (leaves0, leaves1, map_out, m0, m1);
    let id = build_pair_elem_map(l0, l1, map);
    *identity_out = id;
    for i in 0..nmu {
        if !pair_elem_mask_equal(a[i], b[i], map) {
            return false;
        }
    }
    true
}
