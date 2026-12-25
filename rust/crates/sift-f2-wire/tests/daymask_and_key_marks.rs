#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_wire::daymask::*;
use sift_f2_wire::key_marks::*;

#[test]
fn daymask_negative_usec_floor_division_and_all_five_modes() {
    // Exact PG pre-2000 negative timestamp floor division
    assert_eq!(val_to_day(0, true), 0);
    assert_eq!(val_to_day(DAYMASK_USECS_PER_DAY - 1, true), 0);
    assert_eq!(val_to_day(DAYMASK_USECS_PER_DAY, true), 1);
    assert_eq!(val_to_day(-1, true), -1);
    assert_eq!(val_to_day(-DAYMASK_USECS_PER_DAY, true), -1);
    assert_eq!(val_to_day(-DAYMASK_USECS_PER_DAY - 1, true), -2);
    // Extreme i64::MIN does not overflow
    assert_eq!(val_to_day(i64::MIN, true), -106_751_992);
    // DateADT passthrough
    assert_eq!(val_to_day(-5, false), -5);

    let mut b = DaymaskBuilder::new(2, true);
    // Granule 0: EMPTY (all NULL)
    b.add_granule(&[None, None]);
    // Granule 1: INLINE (pre-2000 negative usec + positive usec, span < 64)
    b.add_granule(&[
        Some(-DAYMASK_USECS_PER_DAY - 1), // day -2
        None,
        Some(-1),                        // day -1
        Some(5 * DAYMASK_USECS_PER_DAY), // day +5
    ]);
    // Granule 2: SPARSE (span 1000 >= 64, only 3 distinct days -> 6 B < 128 B bitset)
    b.add_granule(&[
        Some(100 * DAYMASK_USECS_PER_DAY),
        Some(500 * DAYMASK_USECS_PER_DAY),
        Some(1100 * DAYMASK_USECS_PER_DAY),
    ]);
    // Granule 3: BITSET (span 200, 40 distinct days > SPARSE_CAP 32)
    let mut g3 = Vec::new();
    for d in (0..40).map(|i| 1000 + i * 5) {
        g3.push(Some(d * DAYMASK_USECS_PER_DAY));
    }
    b.add_granule(&g3);
    // Granule 4: FULL (span >= 4096)
    b.add_granule(&[Some(0), Some(5000 * DAYMASK_USECS_PER_DAY)]);
    // Granule 5: FULL via non-zero exception tag
    b.add_granule_slices(&[0, DAYMASK_USECS_PER_DAY], None, Some(&[0, 1]));

    let blob = b.finish().unwrap();
    let dm = Daymask::verify(&blob, 6).unwrap();
    assert_eq!(dm.col(), 2);
    assert!(dm.is_usec());
    assert_eq!(dm.granule(0).unwrap().mode, SiftDaymaskMode::Empty as u8);
    assert_eq!(dm.granule(1).unwrap().mode, SiftDaymaskMode::Inline as u8);
    assert_eq!(dm.granule(2).unwrap().mode, SiftDaymaskMode::Sparse as u8);
    assert_eq!(dm.granule(3).unwrap().mode, SiftDaymaskMode::Bitset as u8);
    assert_eq!(dm.granule(4).unwrap().mode, SiftDaymaskMode::Full as u8);
    assert_eq!(dm.granule(5).unwrap().mode, SiftDaymaskMode::Full as u8);

    // Pruning checks
    assert!(!dm.overlaps(0, i64::MIN, i64::MAX)); // EMPTY never overlaps
    assert!(dm.overlaps(1, -2 * DAYMASK_USECS_PER_DAY, -DAYMASK_USECS_PER_DAY - 1)); // hits day -2
    assert!(!dm.overlaps(1, 0, 4 * DAYMASK_USECS_PER_DAY + 10)); // gap days 0..4
    assert!(dm.overlaps(1, 5 * DAYMASK_USECS_PER_DAY, 6 * DAYMASK_USECS_PER_DAY)); // hits day 5
    assert!(!dm.overlaps(2, 101 * DAYMASK_USECS_PER_DAY, 499 * DAYMASK_USECS_PER_DAY));
    assert!(dm.overlaps(2, 500 * DAYMASK_USECS_PER_DAY, 500 * DAYMASK_USECS_PER_DAY));
    assert!(!dm.overlaps(
        3,
        1001 * DAYMASK_USECS_PER_DAY,
        1004 * DAYMASK_USECS_PER_DAY
    ));
    assert!(dm.overlaps(
        3,
        1005 * DAYMASK_USECS_PER_DAY,
        1005 * DAYMASK_USECS_PER_DAY
    ));
    assert!(dm.overlaps(
        4,
        999_999 * DAYMASK_USECS_PER_DAY,
        999_999 * DAYMASK_USECS_PER_DAY
    )); // FULL never prunes
    assert!(!dm.overlaps(4, 100, 50)); // inverted range -> false

    // Concat preserves offsets and passes verify
    let cat = concat_daymasks(&[&blob, &blob]).unwrap();
    let dm_cat = Daymask::verify(&cat, 12).unwrap();
    assert!(dm_cat.overlaps(8, 500 * DAYMASK_USECS_PER_DAY, 500 * DAYMASK_USECS_PER_DAY));
    assert!(!dm_cat.overlaps(8, 200 * DAYMASK_USECS_PER_DAY, 300 * DAYMASK_USECS_PER_DAY));

    // Corruptions rejected
    let mut bad_magic = blob.clone();
    bad_magic[0] ^= 0xFF;
    assert!(Daymask::verify(&bad_magic, 6).is_err());

    let mut bad_mode = blob.clone();
    bad_mode[SiftDaymaskHdr::WIRE_SIZE + 6] = 9; // invalid mode
    assert!(Daymask::verify(&bad_mode, 6).is_err());

    let mut bad_inline_span = blob;
    bad_inline_span[SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE + 4..][..2]
        .copy_from_slice(&64u16.to_le_bytes());
    assert!(Daymask::verify(&bad_inline_span, 6).is_err());
}

#[test]
fn key_encoding_preserves_order_across_types() {
    // Int8 ASC & DESC + NULLS_FIRST/LAST
    let col_asc = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let col_desc = SiftKeyCol::new(SiftKeyKind::Int8, true, true);
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    let mut c = [0u8; 16];
    encode_key_val(&col_asc, SiftKeyVal::Int(-10), &mut a).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Int(0), &mut b).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Null, &mut c).unwrap();
    assert!(a < b && b < c);

    encode_key_val(&col_desc, SiftKeyVal::Null, &mut a).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(100), &mut b).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(-5), &mut c).unwrap();
    assert!(a < b && b < c);

    // Float8: -inf < -1.0 < -0.0 == +0.0 < 1.0 < +inf < NaN
    let col_f8 = SiftKeyCol::new(SiftKeyKind::Float8, false, false);
    let fvals = [
        f64::NEG_INFINITY,
        -1.5,
        -0.0,
        0.0,
        1.5,
        f64::INFINITY,
        f64::NAN,
    ];
    let encs: Vec<[u8; 9]> = fvals
        .iter()
        .map(|&v| {
            let mut out = [0u8; 9];
            encode_key_val(&col_f8, SiftKeyVal::Float(v), &mut out).unwrap();
            out
        })
        .collect();
    assert!(encs[0] < encs[1]);
    assert!(encs[1] < encs[2]);
    assert_eq!(encs[2], encs[3]); // -0.0 == +0.0
    assert!(encs[3] < encs[4]);
    assert!(encs[4] < encs[5]);
    assert!(encs[5] < encs[6]); // NaN greatest

    // Numeric: -Infinity < -100 < -0.5 < 0 < 0.05 < 10 < Infinity < NaN
    let col_num = SiftKeyCol::new(SiftKeyKind::Numeric, false, false);
    let nums: &[&[u8]] = &[
        b"-Infinity",
        b"-100",
        b"-0.50",
        b"0.00",
        b"0.05",
        b"10",
        b"Infinity",
        b"NaN",
    ];
    let nencs: Vec<Vec<u8>> = nums
        .iter()
        .map(|&s| {
            let mut out = vec![0u8; 32];
            let (n, trunc) = encode_key_val(&col_num, SiftKeyVal::Bytes(s), &mut out).unwrap();
            assert!(!trunc);
            out.truncate(n);
            out
        })
        .collect();
    for pair in nencs.windows(2) {
        assert!(pair[0] < pair[1]);
    }
}

#[test]
fn key_marks_v2_subgran_cap_aux_budget_and_frame_pruning() {
    let mut spec = SiftKeySpec {
        ncols: 1,
        key_bytes: 16,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    spec.cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    assert!(spec.is_valid());

    // Build v2 key marks with 2 granules, 2 sub-granules (256 rows each) per granule, and time_col = 2
    let mut b = KeyMarksBuilder::new(spec, true).unwrap();
    b.enable_subgran(2);
    // Granule 0: frame 0 keys [10..20], time [100..150]; frame 1 keys [21..30], time [200..250]
    b.add_sub(&[SiftKeyVal::Int(10)], &[SiftKeyVal::Int(20)], 100, 150)
        .unwrap();
    b.add_sub(&[SiftKeyVal::Int(21)], &[SiftKeyVal::Int(30)], 200, 250)
        .unwrap();
    b.add(&[SiftKeyVal::Int(10)], Some(&[SiftKeyVal::Int(30)]))
        .unwrap();
    // Granule 1: frame 0 keys [40..50], time [300..350]; frame 1 keys [51..60], time [400..450]
    b.add_sub(&[SiftKeyVal::Int(40)], &[SiftKeyVal::Int(50)], 300, 350)
        .unwrap();
    b.add_sub(&[SiftKeyVal::Int(51)], &[SiftKeyVal::Int(60)], 400, 450)
        .unwrap();
    b.add(&[SiftKeyVal::Int(40)], Some(&[SiftKeyVal::Int(60)]))
        .unwrap();

    // Generous 10% cap retains v2
    b.cap_subgran_10pct(100_000);
    let v2_blob = b.finish().unwrap();

    // Base-only aux budget excludes sub-granule tail!
    let expected_base_bytes = key_marks_base_size(2, 16, true);
    assert_eq!(key_marks_aux_bytes(&v2_blob), expected_base_bytes);
    assert!((v2_blob.len() as u64) > expected_base_bytes);

    let km = KeyMarks::verify(&v2_blob, &spec, 2).unwrap();
    assert!(km.has_sub());
    assert_eq!(km.sub_frame_rows(), 256);
    assert_eq!(km.sub_time_col(), 2);
    assert_eq!(km.sub_count(0), 2);
    assert_eq!(km.sub_time(0, 0), Some((100, 150)));
    assert_eq!(km.sub_time(1, 1), Some((400, 450)));

    // Frame-mask pruning: query key in [22..25] should prune frame 0 of granule 0, keep frame 1
    let mut range = SiftMarkRange {
        has_lo: true,
        has_hi: true,
        hi_exact: true,
        ..SiftMarkRange::default()
    };
    encode_key_tuple(&spec, &[SiftKeyVal::Int(22)], &mut range.lo[..16]).unwrap();
    encode_key_tuple(&spec, &[SiftKeyVal::Int(26)], &mut range.hi[..16]).unwrap();

    let mut active = [u64::MAX; 8]; // 2 frames * 4 words = 512 rows
    let pruned = km.prune_granule_frames(0, 512, Some(&[range]), None, &mut active);
    assert_eq!(pruned, 1);
    assert_eq!(&active[0..4], &[0u64; 4]);
    assert_eq!(&active[4..8], &[u64::MAX; 4]);

    // Time-window pruning: [180..220] prunes frame 0 ([100..150]), keeps frame 1 ([200..250])
    let mut active_t = [u64::MAX; 8];
    let pruned_t = km.prune_granule_frames(0, 512, None, Some((180, 220)), &mut active_t);
    assert_eq!(pruned_t, 1);
    assert_eq!(&active_t[0..4], &[0u64; 4]);
    assert_eq!(&active_t[4..8], &[u64::MAX; 4]);

    // Tight 10% cap drops sub-granule marks cleanly to v1
    let mut b_capped = KeyMarksBuilder::new(spec, true).unwrap();
    b_capped.enable_subgran(2);
    b_capped
        .add_sub(&[SiftKeyVal::Int(10)], &[SiftKeyVal::Int(20)], 100, 150)
        .unwrap();
    b_capped
        .add(&[SiftKeyVal::Int(10)], Some(&[SiftKeyVal::Int(20)]))
        .unwrap();
    b_capped.cap_subgran_10pct(100); // 10 B budget -> drops subgran
    let base_blob = b_capped.finish().unwrap();
    let km_base = KeyMarks::verify(&base_blob, &spec, 1).unwrap();
    assert!(!km_base.has_sub());
    assert_eq!(key_marks_aux_bytes(&base_blob), base_blob.len() as u64);

    // Concat v2 + v2 stays v2 (when ascending)
    let mut b2 = KeyMarksBuilder::new(spec, true).unwrap();
    b2.enable_subgran(2);
    b2.add_sub(&[SiftKeyVal::Int(70)], &[SiftKeyVal::Int(80)], 500, 550)
        .unwrap();
    b2.add(&[SiftKeyVal::Int(70)], Some(&[SiftKeyVal::Int(80)]))
        .unwrap();
    let v2_part2 = b2.finish().unwrap();
    let cat = concat_key_marks(&[&v2_blob, &v2_part2]).unwrap();
    let km_cat = KeyMarks::verify(&cat, &spec, 3).unwrap();
    assert!(km_cat.has_sub());
    assert_eq!(km_cat.total_sub(), 5);
    assert_eq!(km_cat.sub_time(2, 0), Some((500, 550)));

    // Corrupt sub-granule boundary mismatch rejected
    let mut bad_v2 = v2_blob;
    let last_byte = bad_v2.len() - 1;
    // Corrupt frame 0's lo key to differ from granule 0's lo key
    let off_to_sub_base = (expected_base_bytes as usize)
        + SiftKeySubMarksHdr::WIRE_SIZE
        + (key_marks_sub_off_bytes(2) as usize);
    bad_v2[off_to_sub_base + 5] ^= 0x01;
    assert!(KeyMarks::verify(&bad_v2, &spec, 2).is_err());
    let _ = last_byte;
}
