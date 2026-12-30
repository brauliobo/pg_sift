use sift_agg_exec::distinct_pack::*;

#[test]
fn distinct_keys_roundtrip_across_bitmap_and_raw_boundaries() {
    let mut packed = Vec::new();
    let mut scratch = [0xff; DIST_PACK_MAX];
    for len in [0, 1, 7, 8, 9, DIST_PACK_MAX, DIST_PACK_MAX + 1, 512] {
        let key: Vec<_> = (0..len).map(|i| (i % 3) as u8).collect();
        dist_pack(&mut packed, &key);
        assert_eq!(dist_unpack(&packed, &mut scratch), key);
    }
}

#[test]
fn spill_fanout_stays_bounded_for_maximum_budget() {
    for (cap, expected) in [
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 2),
        (4, 4),
        (7, 4),
        (64, 64),
        (1024, 1024),
        (u32::MAX, 1 << 31),
    ] {
        assert_eq!(plan_distinct_nparts(u64::MAX, cap), expected);
    }
}
