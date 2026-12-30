use sift_sketches::kll::Kll;
use sift_sketches::mstats_sketch::{
    MColAcc, SS_CAP, SS_HT_LEN, SiftMStatsNdv, SsSlot, mix64, ndv_add_inline, ss_add,
};

fn empty_acc() -> Result<MColAcc, sift_host::SiftError> {
    Ok(MColAcc {
        ndv: SiftMStatsNdv::default(),
        ss: [SsSlot::default(); SS_CAP],
        ss_ht: [0; SS_HT_LEN],
        ss_min_val: 0,
        ss_min_cursor: 0,
        n_ss: 0,
        hist: Kll::new(64)?,
        min_i64: i64::MAX,
        max_i64: i64::MIN,
        nonnull: 0,
        exact_ndv: 0,
        is_int: true,
        is_str: false,
        exact: false,
    })
}

#[test]
fn space_saving_retains_heavy_hitters_across_evictions() -> Result<(), sift_host::SiftError> {
    let mut acc = empty_acc()?;
    // Insert a heavy hitter with count 500 and 200 distinct tail items with count 1.
    ss_add(&mut acc, 42, 500);
    for v in 1000u64..1200u64 {
        ss_add(&mut acc, v, 1);
    }
    assert_eq!(acc.n_ss, SS_CAP);
    let heavy = acc.ss.iter().find(|s| s.val == 42);
    assert_eq!(heavy.map(|s| s.count), Some(500));
    Ok(())
}

#[test]
fn ndv_add_inline_updates_registers_monotonically() {
    let mut ndv = SiftMStatsNdv::default();
    for i in 0u64..512 {
        ndv_add_inline(&mut ndv, mix64(i));
    }
    let nonzero = ndv.reg.iter().filter(|&&r| r > 0).count();
    assert!(nonzero > 100);
}
