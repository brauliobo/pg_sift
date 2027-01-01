#![cfg(feature = "host-pg")]

use core::ptr;
use sift_pg_f2_agg::sink::part::plan_next_entry;
use sift_pg_table::types::CSiftPlanSnapshot;

#[test]
fn worker_pull_without_plan_stops_without_deref() {
    assert!(plan_next_entry(None, 0).is_none());
}

#[test]
fn pull_with_plan_advances_within_partition_bounds() {
    let mut plan: CSiftPlanSnapshot = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut entries: [_; 2] = core::array::from_fn(|_| sift_pg_base::zero::FromZeros::new_zeroed());
    // SAFETY: the two entries outlive the plan's use.
    unsafe { plan.set_partitions(entries.as_mut_ptr(), 2) };
    for (ent, expect) in [(-1, None), (0, Some(0)), (1, Some(1)), (2, None)] {
        let got = plan_next_entry(Some(&plan), ent).map(|(p, idx)| (ptr::from_ref(p), idx));
        assert_eq!(got, expect.map(|idx| (ptr::from_ref(&plan), idx)), "ent={ent}");
    }
}
