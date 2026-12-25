#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use sift_f2_part::{
    PartView, PartWriteOpts, PinWin, PullPrune, PullPruneSpec, SIFT_PIN_WIN_SLOTS_MAX,
    SIFT_ZONE_HAS_NAN, SecInput, ShadowAlloc, SiftVariantExcSummary, SiftZone, ZoneVerdict,
    encode_zones, open_part, write_part, zone_verdict,
};
use sift_f2_wire::daymask::{DAYMASK_USECS_PER_DAY, DaymaskBuilder};
use sift_f2_wire::key_marks::{
    KeyMarksBuilder, SIFT_KEY_COLS_MAX, SiftKeyCol, SiftKeyKind, SiftKeySpec, SiftKeyVal,
    SiftMarkRange, encode_key_tuple,
};
use sift_f2_wire::tags::{SIFT_PARTHDR_VERSION_2_4, SiftSectionTag};
use sift_granule::{
    AuxBudget, ColDef, ColIn, ColOp, ColPred, ColStore, GranuleDesc, MinMaxZone, PredVal,
    SKIP_DECL_BLOOM, build_skip_index,
};
use sift_host::{BlockOwnerKind, RelHandle};

use common::TrackingCompHost;

fn pred(col: usize, op: ColOp, vals: Vec<PredVal>) -> ColPred {
    ColPred {
        col,
        op,
        vals,
        utf8_ic: false,
    }
}

fn encode_i64_key(spec: &SiftKeySpec, v: i64) -> [u8; 8] {
    let mut out = [0u8; 8];
    encode_key_tuple(spec, &[SiftKeyVal::Int(v)], &mut out).unwrap();
    out
}

#[test]
fn zone_verdict_int_float_nan_nulls_and_exceptions() {
    let idef = ColDef::simple(ColStore::Int);
    let z_const = SiftZone::from_ints(&[10, 10, 10], None);
    let z_range = SiftZone::from_ints(&[10, 20, 30], None);
    let z_with_null = SiftZone::from_ints(&[10, 10, 0], Some(&[false, false, true]));
    let z_all_null = SiftZone::from_ints(&[0, 0, 0], Some(&[true, true, true]));

    let eq10 = pred(0, ColOp::Eq, vec![PredVal::Int(10)]);
    let eq99 = pred(0, ColOp::Eq, vec![PredVal::Int(99)]);
    let gt5 = pred(0, ColOp::Gt, vec![PredVal::Int(5)]);
    let lt10 = pred(0, ColOp::Lt, vec![PredVal::Int(10)]);
    let in_cover = pred(0, ColOp::In, (10..=30).map(PredVal::Int).collect());
    let is_null = pred(0, ColOp::IsNull, vec![]);
    let is_not_null = pred(0, ColOp::IsNotNull, vec![]);

    assert_eq!(
        zone_verdict(&idef, &eq10, &z_const, 3, false),
        ZoneVerdict::AllMatch
    );
    assert_eq!(
        zone_verdict(&idef, &eq10, &z_range, 3, false),
        ZoneVerdict::Partial
    );
    assert_eq!(
        zone_verdict(&idef, &eq99, &z_range, 3, false),
        ZoneVerdict::AllSkip
    );
    assert_eq!(
        zone_verdict(&idef, &gt5, &z_range, 3, false),
        ZoneVerdict::AllMatch
    );
    assert_eq!(
        zone_verdict(&idef, &lt10, &z_range, 3, false),
        ZoneVerdict::AllSkip
    );
    assert_eq!(
        zone_verdict(&idef, &in_cover, &z_range, 3, false),
        ZoneVerdict::AllMatch
    );
    assert_eq!(
        zone_verdict(&idef, &eq10, &z_with_null, 3, false),
        ZoneVerdict::Partial
    );
    assert_eq!(
        zone_verdict(&idef, &is_null, &z_all_null, 3, false),
        ZoneVerdict::AllMatch
    );
    assert_eq!(
        zone_verdict(&idef, &is_not_null, &z_all_null, 3, false),
        ZoneVerdict::AllSkip
    );
    assert_eq!(
        zone_verdict(&idef, &is_not_null, &z_range, 3, false),
        ZoneVerdict::AllMatch
    );
    // Exceptions suppress pruning conservatively.
    assert_eq!(
        zone_verdict(&idef, &eq99, &z_range, 3, true),
        ZoneVerdict::Partial
    );

    // Float zones with PostgreSQL NaN ordering + ALL_INT_EXACT.
    let fdef = ColDef::simple(ColStore::F8);
    let z_f_int = SiftZone::from_floats(&[1.0, 2.0, 3.0], None);
    let eq_frac = pred(0, ColOp::Eq, vec![PredVal::Float(1.5)]);
    assert_eq!(
        zone_verdict(&fdef, &eq_frac, &z_f_int, 3, false),
        ZoneVerdict::AllSkip
    );

    let z_f_nan = SiftZone::from_floats(&[1.0, f64::NAN, 3.0], None);
    assert_ne!(z_f_nan.flags & SIFT_ZONE_HAS_NAN, 0);
    let gt5_f = pred(0, ColOp::Gt, vec![PredVal::Float(5.0)]);
    // PostgreSQL: NaN > 5.0 is TRUE, so z_f_nan MUST NOT be skipped!
    assert_eq!(
        zone_verdict(&fdef, &gt5_f, &z_f_nan, 3, false),
        ZoneVerdict::Partial
    );
    let lt5_f = pred(0, ColOp::Lt, vec![PredVal::Float(0.0)]);
    // NaN < 0.0 is FALSE and min=1.0 >= 0.0 -> AllSkip!
    assert_eq!(
        zone_verdict(&fdef, &lt5_f, &z_f_nan, 3, false),
        ZoneVerdict::AllSkip
    );
}

#[test]
fn pin_win_bounded_lru_and_pull_prune_across_all_indexes() {
    let host = TrackingCompHost::shadow();
    let rel = RelHandle::null();
    let mut alloc = ShadowAlloc::new(&host.inner);

    // Build a 6-granule part with:
    // - col 0: sort key (i64), increasing across granules 0..6
    // - col 1: timestamp (usec) with SEC_TIME_DAYMASK
    // - col 2: high-cardinality category (i64) with SKP2 Bloom index
    // - SEC_ZONES, SEC_KEY_MARKS v2 (with 256-row subgranule marks + time bounds),
    //   SEC_VARIANT_EXC (marking granule 4 col 0 as having an exception)
    let ng = 6u32;
    let rows_per_g = 512usize; // 2 subgranule frames of 256 rows each!

    // 1. SEC_GRANULE_DIR
    let mut gdir_bytes = Vec::new();
    for g in 0..ng {
        let gd = GranuleDesc {
            data_off: u64::from(g) * 4096,
            data_len: 4096,
            nrows: rows_per_g as u16,
            row_base: u64::from(g) * (rows_per_g as u64),
            ..GranuleDesc::default()
        };
        gdir_bytes.extend_from_slice(&gd.to_bytes());
    }

    // 2. SEC_ZONES (3 columns x 6 granules)
    let mut z_col0 = Vec::new();
    let mut z_col1 = Vec::new();
    let mut z_col2 = Vec::new();
    let mut dm_builder = DaymaskBuilder::new(1, true);

    let mut key_cols = [SiftKeyCol::default(); SIFT_KEY_COLS_MAX];
    key_cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let key_spec = SiftKeySpec {
        ncols: 1,
        key_bytes: 8,
        cols: key_cols,
    };
    let mut km_builder = KeyMarksBuilder::new(key_spec, true).unwrap();
    km_builder.enable_subgran(2); // 1 + leaf_idx(1) = 2

    // Also collect data for SKP2 skip index on col 2.
    let mut all_c0: Vec<i64> = Vec::new();
    let mut all_c1: Vec<i64> = Vec::new();
    let mut all_c2: Vec<i64> = Vec::new();
    let mut gstart: Vec<usize> = vec![0];

    for g in 0..ng {
        let k_lo = i64::from(g) * 1000;
        let k_mid = k_lo + 255;
        let k_hi = k_lo + 511;
        z_col0.push(SiftZone::from_ints(&[k_lo, k_hi], None));

        // Granule g has rows on day (g * 10) for frame 0, and day (g * 10 + 2) for frame 1.
        let t0 = i64::from(g * 10) * DAYMASK_USECS_PER_DAY;
        let t1 = i64::from(g * 10 + 2) * DAYMASK_USECS_PER_DAY;
        z_col1.push(SiftZone::from_ints(&[t0, t1], None));
        dm_builder.add_granule(&[Some(t0), Some(t1)]);

        // Key marks v2 with 2 subgranule frames per granule.
        let f0_lo = encode_i64_key(&key_spec, k_lo);
        let f0_hi = encode_i64_key(&key_spec, k_mid);
        let f1_lo = encode_i64_key(&key_spec, k_mid + 1);
        let f1_hi = encode_i64_key(&key_spec, k_hi);
        km_builder
            .add_sub_raw(&f0_lo, &f0_hi, t0, t0, false)
            .unwrap();
        km_builder
            .add_sub_raw(&f1_lo, &f1_hi, t1, t1, false)
            .unwrap();
        km_builder.add_raw(&f0_lo, Some(&f1_hi), false).unwrap();

        // Col 2: granule 2 contains 77777; other granules contain distinct high-card values.
        let c2_vals: Vec<i64> = (0..rows_per_g)
            .map(|r| {
                if g == 2 && r == 10 {
                    77_777
                } else {
                    i64::from(g) * 100_000 + (r as i64) + 1
                }
            })
            .collect();
        z_col2.push(SiftZone::from_ints(&c2_vals, None));
        all_c0.extend(std::iter::repeat_n(k_lo, rows_per_g));
        all_c1.extend(std::iter::repeat_n(t0, rows_per_g));
        all_c2.extend_from_slice(&c2_vals);
        gstart.push(all_c2.len());
    }

    let zones_bytes = encode_zones(&[&z_col0, &z_col1, &z_col2]);
    let daymask_bytes = dm_builder.finish().unwrap();
    let km_bytes = km_builder.finish().unwrap();

    // Build SKP2 Bloom index on col 2.
    let col_defs = vec![
        ColDef::simple(ColStore::Int),
        ColDef::simple(ColStore::Int),
        ColDef::simple(ColStore::Int),
    ];
    let skip_cols = [
        ColIn::int(&all_c0, None),
        ColIn::int(&all_c1, None),
        ColIn::int(&all_c2, None),
    ];
    let budget = AuxBudget::new(1 << 20, all_c2.len() as u32, ng, 1).with_budget(1 << 20);
    let skip_bytes = build_skip_index(
        &skip_cols,
        all_c2.len(),
        &gstart,
        None,
        Some(&[0, 0, SKIP_DECL_BLOOM]),
        &budget,
    )
    .unwrap();

    // Mark granule 4 col 0 as having a variant exception.
    let exc = SiftVariantExcSummary {
        granule: 4,
        col: 0,
        class_flags: 1,
        n_entries: 1,
        pad2: 0,
    };
    let mut exc_bytes = vec![0u8; SiftVariantExcSummary::WIRE_SIZE];
    exc.encode(&mut exc_bytes);

    // Include a multi-page dummy SEC_GRANULES payload to exercise PinWin LRU eviction too.
    let dummy_grans = vec![0xCDu8; 40_000];
    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_gen: 404,
        part_id: 6,
        level: 1,
        ncols: 3,
        nrows: (ng as u64) * (rows_per_g as u64),
        ngranules: ng,
        granule_rows: rows_per_g as u32,
        ..PartWriteOpts::default()
    };
    let wres = write_part(
        &host,
        rel,
        &mut alloc,
        &opts,
        vec![
            SecInput::new(SiftSectionTag::SecGranuleDir, gdir_bytes),
            SecInput::new(SiftSectionTag::SecGranules, dummy_grans),
            SecInput::new(SiftSectionTag::SecZones, zones_bytes),
            SecInput::new(SiftSectionTag::SecTimeDaymask, daymask_bytes),
            SecInput::new(SiftSectionTag::SecKeyMarks, km_bytes),
            SecInput::new(SiftSectionTag::SecSkipIndex, skip_bytes),
            SecInput::new(SiftSectionTag::SecVariantExc, exc_bytes),
        ],
    )
    .unwrap();
    alloc.promote_all(
        wres.commit_proof.as_ref().unwrap(),
        BlockOwnerKind::PartData,
        404,
    );
    host.inner.assert_strict_conservation();

    // 1. Bounded PinWin LRU cache test (max_slots = 2 across 5+ data pages).
    assert!(PinWin::new(&host, rel, 0).is_err());
    assert!(PinWin::new(&host, rel, SIFT_PIN_WIN_SLOTS_MAX + 1).is_err());
    let pin_win = PinWin::new(&host, rel, 2).unwrap();
    let part = open_part(&pin_win, rel, wres.header_blk, 404, 6).unwrap();

    // Read blocks 0, 1, 0 (hit!), 2 (evicts 1!), 3 (evicts 0!).
    let b0 = part.page_block(0).unwrap();
    let b1 = part.page_block(1).unwrap();
    let b2 = part.page_block(2).unwrap();
    let b3 = part.page_block(3).unwrap();
    pin_win.clear();
    let misses_before = pin_win.stats().page_misses;
    host.reset_reads();
    let mut tmp = [0u8; 8192];
    pin_win.read_page(b0, &mut tmp).unwrap();
    pin_win.read_page(b1, &mut tmp).unwrap();
    pin_win.read_page(b0, &mut tmp).unwrap(); // cache hit!
    pin_win.read_page(b2, &mut tmp).unwrap(); // evicts b1
    pin_win.read_page(b3, &mut tmp).unwrap(); // evicts b0
    let pw_stats = pin_win.stats();
    assert_eq!(pw_stats.pinned_slots, 2);
    assert_eq!(pw_stats.page_hits, 1);
    assert_eq!(pw_stats.page_misses - misses_before, 4);
    assert_eq!(pw_stats.evictions, 2);
    assert_eq!(host.read_ops(), 4);

    // 2. PullPrune combining KeyMarks + Daymask + SKP2 Bloom + Subgranule frames!
    let view = PartView::new(&pin_win, rel, part);
    let r_lo = encode_i64_key(&key_spec, 1000);
    let r_hi = encode_i64_key(&key_spec, 4500);
    let mut range = SiftMarkRange {
        has_lo: true,
        has_hi: true,
        hi_exact: false,
        ..SiftMarkRange::default()
    };
    range.lo[..8].copy_from_slice(&r_lo);
    range.hi[..8].copy_from_slice(&r_hi);

    // Key range [1000..4500] skips granules 0 and 5 via KeyMarks.
    // Daymask window covers days 19..=23 -> skips granules 1, 3, 4!
    // SKP2 Bloom on col 2 == 77777 keeps granule 2!
    let t_lo = 19 * DAYMASK_USECS_PER_DAY;
    let t_hi = 23 * DAYMASK_USECS_PER_DAY;
    let spec = PullPruneSpec {
        col_defs: col_defs.clone(),
        preds: vec![pred(2, ColOp::Eq, vec![PredVal::Int(77_777)])],
        key_spec: Some(key_spec),
        key_ranges: vec![range],
        time_window: Some((t_lo, t_hi)),
        extra_minmax: vec![(
            2,
            vec![MinMaxZone::from_ints(&[0, 1_000_000], None); ng as usize],
        )],
    };

    let mut pr = PullPrune::open(&view, spec).unwrap();
    let mut kept = Vec::new();
    while let Some((g, verdict)) = pr.next_granule().unwrap() {
        kept.push((g, verdict));
    }
    assert_eq!(kept, vec![(2, ZoneVerdict::Partial)]);
    assert_eq!(pr.stats.granules_key_skipped, 2); // granules 0 & 5
    assert!(pr.stats.granules_daymask_skipped + pr.stats.granules_zone_skipped >= 3);

    // Subgranule 256-row frame pruning on granule 2:
    // Frame 0 has time = day 20, frame 1 has time = day 22.
    // Narrow time window to day 20 only -> frame 1 must be pruned while frame 0 stays!
    let spec_sub = PullPruneSpec {
        col_defs: col_defs.clone(),
        preds: vec![],
        key_spec: Some(key_spec),
        key_ranges: vec![range],
        time_window: Some((20 * DAYMASK_USECS_PER_DAY, 20 * DAYMASK_USECS_PER_DAY)),
        extra_minmax: vec![],
    };
    let mut pr_sub = PullPrune::open(&view, spec_sub).unwrap();
    let mut active_bits = [u64::MAX; 8]; // 512 rows = 2 frames x 4 u64 words
    let pruned_frames = pr_sub.prune_subgranule_frames(2, &mut active_bits).unwrap();
    assert_eq!(pruned_frames, 1);
    assert_eq!(&active_bits[0..4], &[u64::MAX; 4]);
    assert_eq!(&active_bits[4..8], &[0u64; 4]);

    // 3. Verify SKP2 Bloom skips a granule whose zone overlaps [77777..200512] but Bloom lacks 150000.
    let spec_bloom_absent = PullPruneSpec {
        col_defs: col_defs.clone(),
        preds: vec![pred(2, ColOp::Eq, vec![PredVal::Int(150_000)])],
        key_spec: None,
        key_ranges: vec![],
        time_window: None,
        extra_minmax: vec![],
    };
    let mut pr_b = PullPrune::open(&view, spec_bloom_absent).unwrap();
    assert_eq!(pr_b.evaluate_granule(2).unwrap(), ZoneVerdict::AllSkip);
    assert_eq!(pr_b.stats.granules_bloom_skipped, 1);

    // 4. Verify SEC_VARIANT_EXC on (granule=4, col=0) prevents unsound zone skipping!
    let spec_exc = PullPruneSpec {
        col_defs,
        preds: vec![pred(0, ColOp::Eq, vec![PredVal::Int(999_999)])],
        key_spec: None,
        key_ranges: vec![],
        time_window: None,
        extra_minmax: vec![],
    };
    let mut pr_exc = PullPrune::open(&view, spec_exc).unwrap();
    assert_eq!(pr_exc.evaluate_granule(3).unwrap(), ZoneVerdict::AllSkip);
    assert_eq!(pr_exc.evaluate_granule(4).unwrap(), ZoneVerdict::Partial);
}
