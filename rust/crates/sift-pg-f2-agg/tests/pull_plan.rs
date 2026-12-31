#![cfg(feature = "host-pg")]

use core::ffi::c_int;
use core::ptr;
use sift_f2_agg::sink_slice_consts::{OFF_ENT, OFF_PLAN, SIFT_F2_PULL_SIZE};
use sift_pg_agg_exec::f2_bridge_stream::CSiftF2Pull;
use sift_pg_f2_agg::sink::helpers::{advance_entry_check, plan_next_entry};
use sift_pg_table::types::CSiftPlanSnapshot;

#[test]
fn worker_pull_without_plan_stops_without_deref() {
    assert!(plan_next_entry(None, 0).is_none());
    let pull_buf = [0u64; SIFT_F2_PULL_SIZE / 8];
    let pull = pull_buf.as_ptr().cast::<CSiftF2Pull>();
    // SAFETY: `pull_buf` is zero-initialized, 8-byte aligned, and `SIFT_F2_PULL_SIZE` bytes long.
    assert!(unsafe { advance_entry_check(pull) }.is_none());
}

#[test]
fn pull_with_plan_advances_within_partition_bounds() {
    let mut plan: CSiftPlanSnapshot = sift_pg_base::zero::FromZeros::new_zeroed();
    plan.npartitions = 2;
    for (ent, expect) in [(-1, None), (0, Some(0)), (1, Some(1)), (2, None)] {
        let got = plan_next_entry(Some(&plan), ent).map(|(p, idx)| (ptr::from_ref(p), idx));
        assert_eq!(got, expect.map(|idx| (ptr::from_ref(&plan), idx)), "ent={ent}");
    }
    let mut pull_buf = [0u64; SIFT_F2_PULL_SIZE / 8];
    let base = pull_buf.as_mut_ptr().cast::<u8>();
    // SAFETY: `OFF_PLAN` and `OFF_ENT` are 8- and 4-byte aligned offsets inside `CSiftF2Pull`.
    unsafe {
        ptr::write(base.byte_add(OFF_PLAN).cast::<*const CSiftPlanSnapshot>(), &raw const plan);
        for (ent, expect) in [(-1, None), (0, Some(0)), (1, Some(1)), (2, None)] {
            ptr::write(base.byte_add(OFF_ENT).cast::<c_int>(), ent);
            let got = advance_entry_check(base.cast::<CSiftF2Pull>()).map(|(p, idx)| (ptr::from_ref(p), idx));
            assert_eq!(got, expect.map(|idx| (ptr::from_ref(&plan), idx)), "ent={ent}");
        }
    }
}
