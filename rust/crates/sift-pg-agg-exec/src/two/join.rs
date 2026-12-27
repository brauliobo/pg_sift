use core::ffi::{c_char, c_int, c_void};
use core::slice;
use sift_agg_two::cohort::{
    build_pair_elem_map, format_two_io_memory, pair_elem_mask_equal, partition_arm_cohorts,
};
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
    let s = format_two_io_memory(
        peak_mem_bytes,
        budget_mem_bytes,
        spill_count,
        spill_bytes,
        spill_partitions,
    );
    let b = s.as_bytes();
    let n = b.len().min(buf_len - 1);
    let dst = unsafe { slice::from_raw_parts_mut(buf, buf_len) };
    for (d, &ch) in dst.iter_mut().take(n).zip(b) {
        *d = ch as c_char;
    }
    dst[n] = 0;
}
type ArmsCompatFn = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_two_partition_arm_cohorts(
    order: &[c_int],
    nord: c_int,
    narms: c_int,
    eligible: &[bool],
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: &mut [c_int],
    cohort_sz: &mut [c_int],
    cb_ctx: *mut c_void,
    compat_fn: ArmsCompatFn,
) -> c_int {
    unsafe {
        let _no = nord.max(0) as usize;
        let na = narms.max(0) as usize;
        let (ord_s, elig_s, cof, csz) = (order, eligible, cohort_of, cohort_sz);
        partition_arm_cohorts(
            ord_s,
            na,
            elig_s,
            has_pair,
            pair_a0,
            pair_a1,
            cof,
            csz,
            |rep, arm| compat_fn(cb_ctx, rep, arm),
        ) as c_int
    }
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
