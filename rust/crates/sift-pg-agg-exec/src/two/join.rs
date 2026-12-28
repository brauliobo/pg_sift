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
type ArmsCompatFn = unsafe fn(*mut c_void, c_int, c_int) -> bool;
#[derive(Debug)]
pub struct SiftRsTwoPartitionArmCohortsArgs<'a0, 'a1, 'a2, 'a3> {
    pub order: &'a0 [c_int],
    pub nord: c_int,
    pub narms: c_int,
    pub eligible: &'a1 [bool],
    pub has_pair: bool,
    pub pair_a0: c_int,
    pub pair_a1: c_int,
    pub cohort_of: &'a2 mut [c_int],
    pub cohort_sz: &'a3 mut [c_int],
    pub cb_ctx: *mut c_void,
    pub compat_fn: ArmsCompatFn,
}
pub unsafe fn sift_rs_two_partition_arm_cohorts(
    SiftRsTwoPartitionArmCohortsArgs {
        order,
        nord,
        narms,
        eligible,
        has_pair,
        pair_a0,
        pair_a1,
        cohort_of,
        cohort_sz,
        cb_ctx,
        compat_fn,
    }: SiftRsTwoPartitionArmCohortsArgs<'_, '_, '_, '_>,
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
        ) as i32
    }
}
#[derive(Debug)]
pub struct SiftRsTwoPairElemCheckArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub leaves0: &'a0 [c_int],
    pub n0: c_int,
    pub leaves1: &'a1 [c_int],
    pub n1: c_int,
    pub map_out: &'a2 mut [c_int],
    pub identity_out: &'a3 mut bool,
    pub m0: &'a4 [u64],
    pub m1: &'a5 [u64],
    pub nmasks: c_int,
}
pub fn sift_rs_two_pair_elem_check(
    SiftRsTwoPairElemCheckArgs {
        leaves0,
        n0,
        leaves1,
        n1,
        map_out,
        identity_out,
        m0,
        m1,
        nmasks,
    }: SiftRsTwoPairElemCheckArgs<'_, '_, '_, '_, '_, '_>,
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
