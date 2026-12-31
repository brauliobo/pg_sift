use sift_agg_exec::distinct_pack::{
    DIST_ARENA_LIMIT, DIST_PACK_MAX, dist_arena_place, dist_group_bytes, dist_pack, dist_unpack, plan_distinct_nparts,
    slot_is_valued_bits, spill_part_of,
};
use sift_agg_exec::sweep_plan::{SweepPlan, SweepUnit, places_of, sweep_pays};

#[test]
fn distinct_pack_roundtrip_and_helpers() {
    let inputs: &[&[u8]] =
        &[b"", &[0, 0, 0, 0], &[0, 42, 0, 0, 7, 0, 255, 1, 0, 99], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]];
    let mut packed = Vec::new();
    let mut scratch = [0u8; DIST_PACK_MAX];
    for &inp in inputs {
        dist_pack(&mut packed, inp);
        let out = dist_unpack(&packed, &mut scratch);
        assert_eq!(out, inp);
    }
    let mut raw = vec![u8::MAX, 10, 20, 30];
    assert_eq!(dist_unpack(&raw, &mut scratch), &[10, 20, 30]);
    raw[0] = 0;
    assert_eq!(dist_group_bytes(&[1, 2]), 0);
    let mut key = 12u32.to_ne_bytes().to_vec();
    key.extend_from_slice(&[0u8; 12]);
    assert_eq!(dist_group_bytes(&key), 16);
    assert_eq!(spill_part_of(3u64 << 32, 8), 3);
    assert!(plan_distinct_nparts(32 * 1024, 64) >= 2);
    assert!(slot_is_valued_bits(&[0b1010], 1));
    assert!(!slot_is_valued_bits(&[0b1010], 2));
}

#[test]
fn sweep_plan_ordering_and_routing() {
    let (p0, dlo0, dhi0) = places_of(false, 0, 10);
    let (p1, dlo1, dhi1) = places_of(false, 20, 30);
    let (p2, dlo2, dhi2) = places_of(false, 40, 50);
    let units = vec![
        SweepUnit {
            ref_idx: 2,
            g: 0,
            rows: 100,
            lrows: 0,
            exact: true,
            lo: p2,
            dlo: dlo2,
            dhi: dhi2,
            llo: 0.0,
            lhi: 0.0,
        },
        SweepUnit {
            ref_idx: 0,
            g: 0,
            rows: 100,
            lrows: 0,
            exact: true,
            lo: p0,
            dlo: dlo0,
            dhi: dhi0,
            llo: 0.0,
            lhi: 0.0,
        },
        SweepUnit {
            ref_idx: 1,
            g: 0,
            rows: 100,
            lrows: 0,
            exact: true,
            lo: p1,
            dlo: dlo1,
            dhi: dhi1,
            llo: 0.0,
            lhi: 0.0,
        },
    ];
    let mut plan = match SweepPlan::build(false, true, units, 300.0, 0) {
        Some(p) => p,
        None => {
            assert!(false);
            return;
        }
    };
    let mut sorted = plan.units.clone();
    assert!(sweep_pays(&mut sorted));
    assert_eq!(plan.next_unit(), Some((0, 0)));
    assert_eq!(plan.band_of(plan.value_place(5)), 0);
    assert_eq!(plan.band_of(plan.value_place(25)), 1);
    assert_eq!(plan.band_of(plan.value_place(45)), 2);
    plan.advance_read();
    assert_eq!(plan.next_unit(), Some((1, 0)));
}

#[test]
fn distinct_arena_offset_checked_at_limit() {
    // Fits within a small artificial limit.
    let (off, len1) = dist_arena_place(0, 16, 64).expect("fits in 64-byte arena");
    assert_eq!((off, len1.get()), (0, 17));
    let (off, len1) = dist_arena_place(48, 16, 64).expect("exact fit at 64");
    assert_eq!((off, len1.get()), (48, 17));
    // Exceeding the artificial limit must fail instead of wrapping or truncating.
    assert!(dist_arena_place(49, 16, 64).is_none());
    assert!(dist_arena_place(64, 1, 64).is_none());
    // Over 4 GiB must fail even when limit is larger than u32::MAX.
    assert!(dist_arena_place((u32::MAX as usize) + 1, 4, usize::MAX).is_none());
    assert!(dist_arena_place(DIST_ARENA_LIMIT, 1, DIST_ARENA_LIMIT).is_none());
    assert!(dist_arena_place(0, u32::MAX as usize, DIST_ARENA_LIMIT).is_none());
}
