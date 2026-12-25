#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Behavioral and edge-case tests for the LSM compaction planner, N-epoch
//! `time_slice` mapping, ClickHouse-style tiered selector, Fenwick-tree stray
//! host matching, `DictMerge`, and `CorrRowBuf` / `TRMC` wire codec.

use sift_f2_compact::{
    CompactChain, CompactCut, CompactMode, CompactPolicy, CompactResult, CorrRowBuf, EpochKind,
    EpochSink, FinishedDictCol, HybClassItem, SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_STRAY_BYTES,
    SIFT_EPOCH_USECS_PER_DAY, SIFT_MAX_PART_LEVEL, bounds_hold, classify_part_tier,
    compact_candidates, decode_corr_row, decode_trmc, due_score, encode_corr_row, encode_trmc,
    epoch_of, epoch_of_part, finish_dict_column, hyb_class_close, is_code_map_identity, l0_crowded,
    l0_pressure, light_maybe, parse_epoch_spec, part_aged, part_flag, part_follows, parts_overlap,
    pick_tiered, plan_compact, plan_compact_all, plan_compact_chained, plan_compact_cut,
    plan_compact_rewrites, plan_dict_merge, split_rowbuf_by_epoch,
};
use sift_f2_l0::{Cell, PartSpec, RowBuf};
use sift_f2_manifest::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_TIME_HOT,
    SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_tier::{TierClass, TierPolicyInput, parse_tier_policy_row};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;
use sift_granule::{ColKind, DictKind, PartDict};

fn make_key(v: u64) -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0] = 1;
    b[1..9].copy_from_slice(&v.to_be_bytes());
    b
}

fn make_part(gen_id: u64, level: u8, nbytes: u64, lo: u64, hi: u64) -> SiftPartDesc {
    SiftPartDesc {
        part_gen: gen_id,
        header_blk: (gen_id as u32) + 10,
        level,
        nrows: 1000,
        ndead: 0,
        nbytes,
        key_lo: make_key(lo),
        key_hi: make_key(hi),
        ngranules: 1,
        ..SiftPartDesc::default()
    }
}

#[test]
fn epoch_parse_and_calendar_mapping() {
    assert_eq!(parse_epoch_spec("").unwrap(), (EpochKind::None, 1));
    assert_eq!(parse_epoch_spec("off").unwrap(), (EpochKind::None, 1));
    assert_eq!(parse_epoch_spec("day").unwrap(), (EpochKind::Day, 1));
    assert_eq!(parse_epoch_spec("7 days").unwrap(), (EpochKind::Day, 7));
    assert_eq!(parse_epoch_spec("2 weeks").unwrap(), (EpochKind::Week, 2));
    assert_eq!(parse_epoch_spec("month").unwrap(), (EpochKind::Month, 1));
    assert_eq!(
        parse_epoch_spec("quarter").unwrap(),
        (EpochKind::Quarter, 1)
    );
    assert_eq!(parse_epoch_spec("year").unwrap(), (EpochKind::Year, 1));
    assert!(parse_epoch_spec("0 days").is_err());
    assert!(parse_epoch_spec("10001 days").is_err());
    assert!(parse_epoch_spec("3 fortnights").is_err());

    // 2000-01-01 (day 0) vs 2000-02-01 (day 31) in Month epochs.
    let cut = CompactCut::time_slice(0, 31, true, EpochKind::Month, 1, SIFT_EPOCH_USECS_PER_DAY);
    let ep_jan = epoch_of(&cut, 0);
    let ep_feb = epoch_of(&cut, 31);
    assert_eq!(ep_jan, 0);
    assert_eq!(ep_feb, 1);
    assert_eq!(part_flag(&cut, ep_jan), SIFT_PART_FLAG_TIME_COLD as u16);
    assert_eq!(part_flag(&cut, ep_feb), SIFT_PART_FLAG_TIME_HOT as u16);

    let mut hot_part = make_part(1, 1, 64 * 1024, 1, 100);
    hot_part.flags = (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_HAS_TIME0) as u16;
    hot_part.time_min[0] = 0;
    hot_part.time_max[0] = 15;
    assert_eq!(epoch_of_part(&hot_part, &cut, true), Some(0));
    assert!(part_aged(&hot_part, &cut, true));
    assert!(!bounds_hold(Some(&cut), SIFT_CDLA_DIRTY_TIME0));
    assert!(!part_aged(&hot_part, &cut, false));
}

#[test]
fn epoch_split_rowbuf_splits_mixed_epochs() {
    let mut spec = PartSpec::simple(vec![ColKind::Int, ColKind::Int], vec![0]);
    spec.time_cols = [Some(1), None];
    let mut rb = RowBuf::new(&spec);
    for (i, ts) in [(1, 10), (2, 20), (3, 100), (4, 150)] {
        let cells = vec![Cell::int(i), Cell::int(ts)];
        let k = spec.row_key(&cells, i as u64);
        rb.add_row(i as u64, 2, 0, 0, k, &cells, None).unwrap();
    }
    let cut = CompactCut::hot_cut(50);
    let mut sink = EpochSink::new(0);
    assert!(
        split_rowbuf_by_epoch(&cut, &spec, &rb, &mut sink)
            .unwrap()
            .is_none()
    );
    assert_eq!(sink.items.len(), 2);
    assert!(sink.held_bytes() > 0);
    assert!(sink.largest_nonempty().is_some());
}

#[test]
fn planner_l0_fanout_dead_tiered_strays_and_tier_awareness() {
    // 1. L0 fanout triggers compaction into one group.
    let l0_parts: Vec<SiftPartDesc> = (1..=SIFT_COMPACT_L0_FANOUT as u64)
        .map(|g| make_part(g, 0, 64 * 1024, g * 10, g * 10 + 5))
        .collect();
    let groups = plan_compact(&l0_parts, u64::MAX, i64::MIN);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].gens.len(), SIFT_COMPACT_L0_FANOUT as usize);

    // 2. Dead candidate detection + remote part exclusion.
    let mut dead_p = make_part(10, 1, 128 * 1024, 1, 50);
    dead_p.ndead = 200; // 20% dead
    let mut remote_p = make_part(11, 1, 128 * 1024, 51, 100);
    remote_p.ndead = 500;
    remote_p.ext_flags |= SIFT_PART_EXT_REMOTE;
    assert_eq!(compact_candidates(&[dead_p, remote_p], 10), vec![10, 11]);
    let g_dead = plan_compact(&[dead_p, remote_p], u64::MAX, i64::MIN);
    assert_eq!(g_dead.len(), 1);
    assert_eq!(g_dead[0].gens, vec![10]); // remote part skipped!

    // 3. ClickHouse-style tiered L2 selector picks comparable-sized batch.
    let l2_parts: Vec<SiftPartDesc> = (1..=8)
        .map(|i| {
            make_part(
                100 + i,
                SIFT_MAX_PART_LEVEL,
                4 * 1024 * 1024,
                i * 100,
                i * 100 + 99,
            )
        })
        .collect();
    let cands: Vec<usize> = (0..l2_parts.len()).collect();
    let mut taken = vec![false; l2_parts.len()];
    let picked = pick_tiered(&l2_parts, &cands, 64 << 20, &mut taken);
    assert!(picked.len() >= 6);
    assert!(picked.iter().all(|&i| taken[i]));

    // 4. Fenwick-tree stray host matching attaches small stray into covering L2 host.
    let host = make_part(200, SIFT_MAX_PART_LEVEL, 512 * 1024, 1, 1000);
    let stray = make_part(201, 1, SIFT_COMPACT_STRAY_BYTES / 2, 100, 200);
    let all = vec![host, stray];
    let rw_groups = plan_compact_rewrites(&all, &all, 16 << 20, None);
    assert_eq!(rw_groups.len(), 1);
    assert_eq!(rw_groups[0].gens, vec![200, 201]);

    // 5. Overlap & follows predicates + forced plan_compact_all.
    assert!(parts_overlap(&host, &stray));
    assert!(part_follows(&l0_parts[0], &l0_parts[1]));
    let all_groups = plan_compact_all(&l0_parts, u64::MAX, None);
    assert_eq!(all_groups.len(), 1);

    // 6. TierPolicy cold-part awareness via `sift-f2-tier`.
    let mut cold_cand = make_part(300, SIFT_MAX_PART_LEVEL, 16 << 20, 1, 100);
    cold_cand.flags = SIFT_PART_FLAG_HAS_TIME0 as u16;
    cold_cand.time_min[0] = 0;
    cold_cand.time_max[0] = 1_000_000;
    let tpol = parse_tier_policy_row(&TierPolicyInput {
        policy_id: 1,
        uri: "file:///tmp/tier-test",
        endpoint: None,
        move_after_us: 86_400_000_000,
        cache_mb: 64,
        scope_id: 1,
        db_oid: 1,
    })
    .unwrap();
    let tclass = classify_part_tier(&cold_cand, 1, &tpol, 0, i64::MAX / 4, 1);
    assert_eq!(tclass, TierClass::Cold);

    // 7. L0 pressure & due_score & light_maybe.
    let mut e1 = SiftPartitionEntry::empty(1, [0; 40], make_key(500), false);
    e1.l0_count = 15;
    e1.nparts = 16;
    e1.total_bytes = 2 << 20;
    let mut e2 = SiftPartitionEntry::empty(2, make_key(500), [0; 40], false);
    e2.l0_count = 12;
    e2.nparts = 14;
    e2.total_bytes = 4 << 20;
    assert!(l0_crowded(&[e1, e2]));
    let press = l0_pressure(&[e1, e2]);
    assert!(press.aggregate_crowded);
    assert_eq!(press.target_part_id, 1);
    assert!(due_score(&e1, true) > due_score(&e2, true));
    assert!(light_maybe(&e1, &CompactCut::none(), false));

    // 8. Chained planner respects Light mode and fold_gens.
    let chain = CompactChain {
        fold_gens: vec![10],
        mode: CompactMode::Light,
        ..CompactChain::default()
    };
    let cg = plan_compact_chained(&[dead_p], u64::MAX, None, &chain);
    assert_eq!(cg.len(), 1);
    let _ = plan_compact_cut(&l0_parts, u64::MAX, Some(&CompactCut::none()));
}

#[test]
fn dead_scale_decides_the_rewrite_unless_the_l0_threshold_is_zero() {
    let mut part = make_part(1, 1, 128 * 1024, 1, 50);
    part.ndead = 200;
    let rewrites = |l0_threshold| {
        let policy = CompactPolicy {
            l0_threshold,
            dead_scale: 0.21,
            dead_rewrite_pct: 20,
        };
        let chain = CompactChain {
            policy,
            ..CompactChain::default()
        };
        plan_compact_chained(&[part], u64::MAX, None, &chain).len()
    };
    assert_eq!(rewrites(-1), 0, "an unset threshold keeps dead_scale");
    assert_eq!(rewrites(4), 0);
    assert_eq!(rewrites(0), 1, "0 rewrites by dead_rewrite_pct");
}

#[test]
fn hybrid_class_closure_handles_overlap_mix_and_small_neighbours() {
    let mut items = vec![
        // Part 0: g0 [10..20] clean, g1 [30..40] clean, g2 [50..60] small neighbour of g3
        HybClassItem {
            part_idx: 0,
            granule: 0,
            lo: make_key(10),
            hi: make_key(20),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 1,
            lo: make_key(30),
            hi: make_key(40),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 2,
            small: true,
            lo: make_key(50),
            hi: make_key(60),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 3,
            rewrite: true,
            lo: make_key(70),
            hi: make_key(80),
            ..HybClassItem::default()
        },
        // Part 1: overlaps Part 0 g1 [35..45] -> triggers cross-part mix rewrite!
        HybClassItem {
            part_idx: 1,
            granule: 0,
            lo: make_key(35),
            hi: make_key(45),
            ..HybClassItem::default()
        },
    ];
    hyb_class_close(&mut items, 9);
    assert!(!items[0].rewrite, "disjoint g0 must stay pass-through");
    assert!(items[1].rewrite, "g1 overlapped by part 1 must rewrite");
    assert!(items[4].rewrite, "part 1 overlapping g1 must rewrite");
    assert!(
        items[2].rewrite,
        "small neighbour g2 of rewritten g3 must rewrite"
    );
    assert!(items[3].rewrite, "explicitly dirty g3 must rewrite");
}

#[test]
fn dict_merge_and_corr_row_trmc_roundtrip() {
    let make_dict = |col: u16, strs: &[&str]| -> PartDict {
        let mut off = vec![0u32];
        let mut bytes = Vec::new();
        for s in strs {
            bytes.extend_from_slice(s.as_bytes());
            off.push(bytes.len() as u32);
        }
        PartDict {
            col,
            kind: DictKind::Str,
            off,
            bytes,
            fsst: None,
        }
    };

    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let d0 = make_dict(1, &["alpha", "delta"]);
    let d1 = make_dict(1, &["beta", "delta", "gamma"]);
    let dm = plan_dict_merge(
        &spec,
        &[vec![None, Some(d0)], vec![None, Some(d1)]],
        None,
        1 << 20,
    );
    let merged = dm.dicts[1].as_ref().unwrap();
    assert_eq!(merged.len(), 4);
    assert_eq!(merged.get_str(0), Some(b"alpha".as_slice()));
    assert_eq!(merged.get_str(1), Some(b"beta".as_slice()));
    assert_eq!(merged.get_str(2), Some(b"delta".as_slice()));
    assert_eq!(merged.get_str(3), Some(b"gamma".as_slice()));
    assert!(!is_code_map_identity(&dm.maps[1].to));
    assert_eq!(dm.maps[1].to, vec![0, 2]);
    assert_eq!(dm.maps[3].to, vec![1, 2, 3]);

    let mut cres = CompactResult::default();
    let inline = finish_dict_column(merged, &[0, 2, 2, 0], &[false; 4], &mut cres).unwrap();
    assert!(matches!(inline, FinishedDictCol::Inline(_)));
    let many_codes: Vec<i64> = (0..64).map(|i| if i % 2 == 0 { 0 } else { 2 }).collect();
    let finished = finish_dict_column(merged, &many_codes, &[false; 64], &mut cres).unwrap();
    match finished {
        FinishedDictCol::Dict { dict, codes } => {
            assert_eq!(dict.len(), 2);
            assert_eq!(codes.len(), 64);
            assert_eq!(codes[0], 0);
            assert_eq!(codes[1], 1);
        }
        FinishedDictCol::Inline(_) => panic!("expected dictionary output"),
    }

    // Correlation row + TRMC encode/decode + corruption rejection.
    let mut rb = RowBuf::new(&spec);
    let cells = vec![Cell::int(42), Cell::str_val("hello")];
    rb.add_row(100, 2, 0, 0, spec.row_key(&cells, 100), &cells, None)
        .unwrap();
    let row_bytes = encode_corr_row(&rb, 0);
    let decoded = decode_corr_row(&row_bytes).unwrap();
    assert_eq!(decoded.vals.len(), 2);
    assert_eq!(decoded.vals[0].val, 42);
    assert_eq!(&decoded.strings, b"hello");

    let mut cbuf = CorrRowBuf::new(true);
    let mut dead = sift_f2_compact::DeadBits::with_granules(1);
    dead.set_dead(0, 0, 1);
    cbuf.capture_dead(&rb, 55, 0, &dead);
    assert_eq!(cbuf.corrs.len(), 1);
    let raw_trmc = encode_trmc(&cbuf.corrs, &cbuf.payload, false).unwrap();
    let trmc = decode_trmc(&raw_trmc, Some(1)).unwrap();
    assert_eq!(trmc.corrs.len(), 1);
    assert_eq!(trmc.corrs[0].source_gen, 55);

    // Corrupt magic must be rejected.
    let mut bad = raw_trmc.clone();
    bad[0] ^= 0xFF;
    assert!(decode_trmc(&bad, None).is_err());
    // Truncation must be rejected.
    assert!(decode_trmc(&raw_trmc[..8], None).is_err());
}
