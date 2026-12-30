use sift_f2_cube::l1_dayindex::{
    L1_DAYINDEX_EMPTY_EXCL_MAX, L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_ENTRY_LEN,
    L1_DAYINDEX_HDR_LEN, L1_DAYINDEX_MAGIC, L1_DAYINDEX_VER, L1DayIndexEntry,
    SIFT_PCONTRIB_FLAG_DAY_MASK, decode_l1_dayindex_entry, decode_l1_dayindex_entry_raw,
    decode_l1_dayindex_hdr, decode_pcontrib_day_mask, encode_l1_dayindex, encode_pcontrib_day_mask,
    l1_dayindex_byte_len, l1_dayindex_conservative_entry, l1_dayindex_entry_from_days,
    l1_excl_may_overlap, l1_live_daymask_may_overlap, pcontrib_day_mask_from_days,
    pcontrib_day_mask_may_overlap,
};

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_range(&mut self, lo: i32, hi: i32) -> i32 {
        let span = (i64::from(hi) - i64::from(lo) + 1) as u64;
        lo + (self.next_u64() % span) as i32
    }
}

#[test]
fn l1_dayindex_roundtrip_1024_nodes() {
    let mut entries = Vec::with_capacity(1024);
    for i in 0..1024u32 {
        let base = (i as i32) * 3 - 500;
        let entry = match i % 5 {
            0 => L1DayIndexEntry::from_days(base, &[base, base + 2], &[]),
            1 => L1DayIndexEntry::from_days(base, &[base, base + 1], &[base + 1]),
            2 => L1DayIndexEntry::from_days(base, &[base, base + 90], &[base, base + 90]),
            3 => L1DayIndexEntry::from_days(
                base,
                &[base, base + 15, base + 22, base + 29],
                &[base + 15, base + 30],
            ),
            _ => L1DayIndexEntry::from_days(base, &[base, base + 63], &[base + 10, base + 20]),
        };
        if i % 5 == 2 {
            assert_eq!(
                entry.day_bits,
                u64::MAX,
                "wide span > 64 days must saturate"
            );
        }
        if i % 5 == 4 {
            assert_eq!(
                entry.day_bits,
                (1u64 << 0) | (1u64 << 63),
                "64-day boundary (0 and 63) must remain exact"
            );
        }
        entries.push(entry);
    }

    let flags = 0x5u32;
    let blob = encode_l1_dayindex(&entries, flags);
    assert_eq!(blob.len() as u64, l1_dayindex_byte_len(1024));
    assert_eq!(
        blob.len(),
        L1_DAYINDEX_HDR_LEN + 1024 * L1_DAYINDEX_ENTRY_LEN
    );

    let hdr = decode_l1_dayindex_hdr(&blob).expect("valid header");
    assert_eq!(hdr.magic, L1_DAYINDEX_MAGIC);
    assert_eq!(hdr.version, L1_DAYINDEX_VER);
    assert_eq!(hdr.nnodes, 1024);
    assert_eq!(hdr.flags, flags);

    for (idx, expected) in entries.iter().enumerate() {
        let got = decode_l1_dayindex_entry(&blob, idx as u32).expect("valid entry");
        assert_eq!(&got, expected);
        let off = L1_DAYINDEX_HDR_LEN + idx * L1_DAYINDEX_ENTRY_LEN;
        let raw = decode_l1_dayindex_entry_raw(&blob[off..off + L1_DAYINDEX_ENTRY_LEN])
            .expect("valid raw entry");
        assert_eq!(&raw, expected);
    }

    // Corrupt / truncated inputs must fail cleanly.
    assert!(decode_l1_dayindex_hdr(&blob[..8]).is_err());
    let mut bad_magic = blob.clone();
    bad_magic[0] = b'X';
    assert!(decode_l1_dayindex_hdr(&bad_magic).is_err());
    let mut bad_ver = blob.clone();
    bad_ver[4..8].copy_from_slice(&99u32.to_le_bytes());
    assert!(decode_l1_dayindex_hdr(&bad_ver).is_err());
    assert!(decode_l1_dayindex_entry(&blob, 1024).is_err());
    assert!(decode_l1_dayindex_entry_raw(&[0u8; 8]).is_err());
}

#[test]
fn l1_dayindex_excl_pruning_skips_over_90_pct_sound() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut nodes: Vec<(L1DayIndexEntry, Vec<i32>)> = Vec::with_capacity(1024);

    for i in 0..1024u32 {
        let base = ((i as i32) * 365) / 1024;
        let excl_days = if i % 4 == 0 {
            Vec::new()
        } else if i % 4 == 1 {
            vec![base]
        } else {
            let d2 = base + rng.next_range(0, 3);
            vec![base, d2]
        };
        let entry = L1DayIndexEntry::from_days(base, &[base], &excl_days);
        nodes.push((entry, excl_days));
    }

    let lo_day = 180;
    let hi_day = 193;
    let mut out_of_window_total = 0usize;
    let mut out_of_window_skipped = 0usize;

    for (entry, excl_days) in &nodes {
        let truth = excl_days.iter().any(|&d| d >= lo_day && d <= hi_day);
        let may = l1_excl_may_overlap(entry, lo_day, hi_day);
        if truth {
            assert!(may, "false negative for excl window [{lo_day}, {hi_day}]");
        } else {
            out_of_window_total += 1;
            if !may {
                out_of_window_skipped += 1;
            }
        }
        // Inverted window always prunes.
        assert!(!l1_excl_may_overlap(entry, hi_day + 1, lo_day));
    }

    let skip_ratio = out_of_window_skipped as f64 / out_of_window_total as f64;
    assert!(
        skip_ratio >= 0.90,
        "expected >= 90% out-of-window excl L1 pruning, got {:.2}% ({out_of_window_skipped}/{out_of_window_total})",
        skip_ratio * 100.0
    );
}

#[test]
fn l1_dayindex_live_daymask_pruning_sparse_gaps_and_randomized_soundness() {
    // Explicit sparse gap check: live days at 100, 102, 105, 140, 145 -> mid-gap [110, 135] skips!
    let sparse_live = [100, 102, 105, 140, 145];
    let sparse_entry = L1DayIndexEntry::from_days(100, &sparse_live, &[]);
    assert!(!l1_live_daymask_may_overlap(100, &sparse_entry, 110, 135));
    assert!(l1_live_daymask_may_overlap(100, &sparse_entry, 105, 115));
    assert!(l1_live_daymask_may_overlap(100, &sparse_entry, 135, 140));
    assert!(!l1_live_daymask_may_overlap(100, &sparse_entry, 146, 160));
    assert!(!l1_live_daymask_may_overlap(100, &sparse_entry, 50, 99));

    // Randomized soundness across 512 nodes x 128 query windows.
    let mut rng = XorShift64(0xD1B5_4A32_D192_ED03);
    let mut nodes: Vec<(i32, L1DayIndexEntry, Vec<i32>)> = Vec::with_capacity(512);
    for i in 0..512u32 {
        let base = rng.next_range(-1000, 5000);
        let live_days: Vec<i32> = match i % 5 {
            0 => Vec::new(),
            1 => {
                // Sparse within 64 days (3..6 days)
                let k = rng.next_range(2, 6) as usize;
                let mut v = vec![base];
                for _ in 1..k {
                    v.push(base + rng.next_range(0, 63));
                }
                v
            }
            2 => {
                // Wide span > 64 days
                vec![base, base + 20, base + 80]
            }
            3 => {
                // Mid-month 15..30 window
                let mut v = vec![base];
                for off in 15..=30 {
                    if rng.next_u64() % 3 == 0 {
                        v.push(base + off);
                    }
                }
                v
            }
            _ => {
                // Full 64 consecutive days
                (0..64).map(|d| base + d).collect()
            }
        };
        let min_day = live_days.iter().copied().min().unwrap_or(base);
        let entry = L1DayIndexEntry::from_days(min_day, &live_days, &[]);
        nodes.push((min_day, entry, live_days));
    }

    let mut sparse_gap_queries = 0usize;
    let mut sparse_gap_pruned = 0usize;
    for (min_day, entry, live_days) in &nodes {
        for _ in 0..128 {
            let a = *min_day + rng.next_range(-15, 90);
            let b = a + rng.next_range(0, 12);
            let truth = live_days.iter().any(|&d| d >= a && d <= b);
            let may = l1_live_daymask_may_overlap(*min_day, entry, a, b);
            if truth {
                assert!(
                    may,
                    "false negative: min_day={min_day} mask={:#x} query=[{a},{b}]",
                    entry.day_bits
                );
            } else if entry.day_bits != 0 && entry.day_bits != u64::MAX {
                let max_day = live_days.iter().copied().max().unwrap_or(*min_day);
                if a >= *min_day && b <= max_day {
                    sparse_gap_queries += 1;
                    if !may {
                        sparse_gap_pruned += 1;
                    }
                }
            }
        }
    }

    assert!(sparse_gap_queries > 0);
    let gap_prune_ratio = sparse_gap_pruned as f64 / sparse_gap_queries as f64;
    assert!(
        gap_prune_ratio >= 0.90,
        "expected >= 90% in-bounds sparse gap pruning, got {:.2}% ({sparse_gap_pruned}/{sparse_gap_queries})",
        gap_prune_ratio * 100.0
    );
}

#[test]
fn pcontrib_day_mask_roundtrip_and_pruning_soundness() {
    assert_eq!(SIFT_PCONTRIB_FLAG_DAY_MASK, 1 << 1);

    let live_days = [200, 203, 210, 245];
    let min_day = 200;
    let max_day = 245;
    let mask = pcontrib_day_mask_from_days(min_day, live_days);
    let raw = encode_pcontrib_day_mask(mask);
    assert_eq!(decode_pcontrib_day_mask(&raw).expect("valid mask"), mask);
    assert!(decode_pcontrib_day_mask(&raw[..4]).is_err());

    // Sparse gap inside [min_day, max_day] is pruned.
    assert!(!pcontrib_day_mask_may_overlap(
        min_day, max_day, mask, 211, 244
    ));
    // Hit day is never pruned.
    for &d in &live_days {
        assert!(pcontrib_day_mask_may_overlap(min_day, max_day, mask, d, d));
    }

    // Legacy fallback (when SIFT_PCONTRIB_FLAG_DAY_MASK is absent -> pass u64::MAX).
    assert!(pcontrib_day_mask_may_overlap(
        min_day,
        max_day,
        u64::MAX,
        211,
        244
    ));
    assert!(!pcontrib_day_mask_may_overlap(
        min_day,
        max_day,
        u64::MAX,
        246,
        260
    ));

    // Wide span > 64 days saturates to u64::MAX and stays 100% sound.
    let wide_mask = pcontrib_day_mask_from_days(200, [200, 300]);
    assert_eq!(wide_mask, u64::MAX);
    assert!(pcontrib_day_mask_may_overlap(200, 300, wide_mask, 295, 305));
    assert!(!pcontrib_day_mask_may_overlap(
        200, 300, wide_mask, 301, 310
    ));
}

#[test]
fn l1_dayindex_entry_from_days_variants_and_verbatim_fallback() {
    // 1. Empty excl table -> (i32::MAX, i32::MIN), exact live mask.
    let e_empty_excl = l1_dayindex_entry_from_days(1000, &[1000, 1004, 1010], &[]);
    assert_eq!(e_empty_excl.excl_day_min, L1_DAYINDEX_EMPTY_EXCL_MIN);
    assert_eq!(e_empty_excl.excl_day_max, L1_DAYINDEX_EMPTY_EXCL_MAX);
    assert_eq!(
        e_empty_excl.day_bits,
        (1u64 << 0) | (1u64 << 4) | (1u64 << 10)
    );
    assert!(!l1_excl_may_overlap(&e_empty_excl, i32::MIN, i32::MAX));

    // 2. Multi-day excl (unsorted input) -> exact min/max bounds.
    let e_multi_excl = l1_dayindex_entry_from_days(500, &[500, 520], &[518, 505, 512]);
    assert_eq!(e_multi_excl.excl_day_min, 505);
    assert_eq!(e_multi_excl.excl_day_max, 518);
    assert!(!l1_excl_may_overlap(&e_multi_excl, 500, 504));
    assert!(l1_excl_may_overlap(&e_multi_excl, 504, 505));
    assert!(l1_excl_may_overlap(&e_multi_excl, 518, 525));
    assert!(!l1_excl_may_overlap(&e_multi_excl, 519, 530));

    // 3. Live sparse gaps within 64 days -> exact gap pruning.
    let e_sparse = l1_dayindex_entry_from_days(200, &[200, 201, 250, 263], &[250]);
    assert_eq!(
        e_sparse.day_bits,
        (1u64 << 0) | (1u64 << 1) | (1u64 << 50) | (1u64 << 63)
    );
    assert!(!l1_live_daymask_may_overlap(200, &e_sparse, 202, 249));
    assert!(l1_live_daymask_may_overlap(200, &e_sparse, 249, 250));
    assert!(l1_live_daymask_may_overlap(200, &e_sparse, 263, 270));
    assert!(!l1_live_daymask_may_overlap(200, &e_sparse, 264, 300));

    // 4. >64-day live span saturates to u64::MAX without false negatives.
    let e_wide = l1_dayindex_entry_from_days(200, &[200, 264], &[210, 264]);
    assert_eq!(e_wide.day_bits, u64::MAX);
    assert_eq!(e_wide.excl_day_min, 210);
    assert_eq!(e_wide.excl_day_max, 264);
    assert!(l1_live_daymask_may_overlap(200, &e_wide, 230, 235));
    assert!(l1_live_daymask_may_overlap(200, &e_wide, 264, 264));

    // 5. Verbatim-carry conservative fallback: (i32::MIN, i32::MAX, u64::MAX).
    let cons_both = L1DayIndexEntry::conservative();
    assert_eq!(cons_both.excl_day_min, i32::MIN);
    assert_eq!(cons_both.excl_day_max, i32::MAX);
    assert_eq!(cons_both.day_bits, u64::MAX);
    assert!(l1_excl_may_overlap(&cons_both, -500, -400));
    assert!(l1_excl_may_overlap(&cons_both, 9999, 10000));
    assert!(l1_live_daymask_may_overlap(100, &cons_both, 100, 100));
    assert!(l1_live_daymask_may_overlap(100, &cons_both, 5000, 5001));

    // Partial conservative: empty excl still prunes, empty live still prunes.
    let cons_live_only = l1_dayindex_conservative_entry(true, false);
    assert!(!l1_excl_may_overlap(&cons_live_only, 0, 10000));
    assert!(l1_live_daymask_may_overlap(100, &cons_live_only, 100, 150));

    let cons_excl_only = l1_dayindex_conservative_entry(false, true);
    assert!(l1_excl_may_overlap(&cons_excl_only, 0, 10000));
    assert!(!l1_live_daymask_may_overlap(100, &cons_excl_only, 100, 150));

    assert_eq!(
        l1_dayindex_conservative_entry(false, false),
        L1DayIndexEntry::empty()
    );
}

#[test]
fn l1_dayindex_end_to_end_v3_scan_pruning_and_absent_compat() {
    struct SynthL1Node {
        min_day: i32,
        live_days: Vec<i32>,
        excl_days: Vec<i32>,
        verbatim_unknown: bool,
    }

    let nodes = [
        SynthL1Node {
            min_day: 100,
            live_days: vec![100, 105, 110],
            excl_days: vec![],
            verbatim_unknown: false,
        },
        SynthL1Node {
            min_day: 200,
            live_days: vec![200, 202, 240],
            excl_days: vec![202, 205],
            verbatim_unknown: false,
        },
        SynthL1Node {
            min_day: 300,
            live_days: vec![300, 380],
            excl_days: vec![350],
            verbatim_unknown: false,
        },
        SynthL1Node {
            min_day: 400,
            live_days: vec![400, 410],
            excl_days: vec![405],
            verbatim_unknown: true,
        },
    ];

    let entries: Vec<L1DayIndexEntry> = nodes
        .iter()
        .map(|n| {
            if n.verbatim_unknown {
                L1DayIndexEntry::conservative()
            } else {
                l1_dayindex_entry_from_days(n.min_day, &n.live_days, &n.excl_days)
            }
        })
        .collect();

    let sec_bytes = encode_l1_dayindex(&entries, 0);
    let hdr = decode_l1_dayindex_hdr(&sec_bytes).expect("valid SDI1 header");
    assert_eq!(hdr.nnodes, nodes.len() as u32);

    // Simulates `v3_days_scan_with_root` indexing `node_idx = l1_first + i` with optional section.
    let scan_window =
        |dayindex: Option<&[u8]>, excl_mode: bool, lo: i32, hi: i32| -> (Vec<i32>, usize) {
            let mut out_days = Vec::new();
            let mut skipped = 0usize;
            for (idx, n) in nodes.iter().enumerate() {
                if let Some(blob) = dayindex {
                    let entry = decode_l1_dayindex_entry(blob, idx as u32).expect("valid entry");
                    let keep = if excl_mode {
                        l1_excl_may_overlap(&entry, lo, hi)
                    } else {
                        l1_live_daymask_may_overlap(n.min_day, &entry, lo, hi)
                    };
                    if !keep {
                        skipped += 1;
                        continue;
                    }
                }
                let src = if excl_mode {
                    &n.excl_days
                } else {
                    &n.live_days
                };
                for &d in src {
                    if d >= lo && d <= hi {
                        out_days.push(d);
                    }
                }
            }
            (out_days, skipped)
        };

    for (excl_mode, lo, hi, min_expected_skips) in [
        // Live sparse gap inside node 1 [200..240]: all non-verbatim nodes skipped!
        (false, 210, 235, 2),
        // Excl window hitting only node 1 [202..205]: node 0 (empty) and node 2 (350) skipped!
        (true, 200, 210, 2),
        // Excl window hitting node 3 (verbatim conservative) only: nodes 0, 1, 2 skipped!
        (true, 405, 405, 3),
        // Live window hitting wide node 2 (380): nodes 0 and 1 skipped!
        (false, 375, 385, 2),
    ] {
        let (with_idx, skipped) = scan_window(Some(&sec_bytes), excl_mode, lo, hi);
        let (without_idx, skipped_absent) = scan_window(None, excl_mode, lo, hi);
        assert_eq!(skipped_absent, 0);
        assert_eq!(
            with_idx, without_idx,
            "pruned scan must match unpruned scan exactly for excl={excl_mode} [{lo},{hi}]"
        );
        assert!(
            skipped >= min_expected_skips,
            "expected >= {min_expected_skips} skips, got {skipped} for excl={excl_mode} [{lo},{hi}]"
        );
    }
}
