//! Zero-copy borrowed vs owned cardinality estimation parity tests.

use sift_cost::{
    CARD_HIST_BUCKETS, CARD_MAX_PREDS, CARD_MCV_MAX, CSTAT_HAS_HIST, CSTAT_HAS_KEY_PRESENT,
    CSTAT_HAS_MCV, CSTAT_HAS_MEAN, CSTAT_HAS_MSTATS, CSTAT_HAS_NDV, CSTAT_HAS_RANGE,
    CSTAT_HAS_SKIP, CSTAT_HIST_REST, CSTAT_KEY_LEAF, CSTAT_SAMPLED, CZONE_KEY_ALL, CZONE_KEY_NONE,
    CardEst, CardJoint, CardMcv, CardPartition, CardPred, CardPredKind, CardPredRef, CardQuery,
    CardQuerySource, CardScopeRoot, CardStatsSource, CardStatsView, CardZone, ColCardStats,
    ColCardStatsSource, MCV_IS_HASH, PeriodRange, SampleGranule, card_estimate, card_estimate_from,
    card_mean, card_sample_kept, card_sample_kept_into, card_scope_rows,
    range_join_period_selectivity, range_join_prune_share,
};

/// Safe mirror of `SiftColCardStats` fixed-array layout (no heap `Vec`s).
#[derive(Clone, Copy)]
struct FixedColStats {
    flags: u16,
    n_hist: u8,
    n_mcv: u8,
    total_rows: u64,
    null_rows: u64,
    key_present_rows: u64,
    unheld_rows: u64,
    ndv_est: f64,
    avg_comp_bytes_row: f64,
    avg_dec_bytes_row: f64,
    zone_overlap_ratio: f64,
    zone_monotonicity: f64,
    min_i64: i64,
    max_i64: i64,
    skip_cover: f64,
    skip_keys: f64,
    mean: f64,
    hist_bounds: [i64; CARD_HIST_BUCKETS + 1],
    mcvs: [CardMcv; CARD_MCV_MAX],
}

impl From<&ColCardStats> for FixedColStats {
    fn from(c: &ColCardStats) -> Self {
        let nh = c.n_hist();
        let nm = c.n_mcv();
        let mut hist_bounds = [0i64; CARD_HIST_BUCKETS + 1];
        if nh > 0 {
            hist_bounds[..=nh].copy_from_slice(&c.hist_bounds[..=nh]);
        }
        let mut mcvs = [CardMcv::default(); CARD_MCV_MAX];
        mcvs[..nm].copy_from_slice(&c.mcvs[..nm]);
        Self {
            flags: c.flags,
            n_hist: nh as u8,
            n_mcv: nm as u8,
            total_rows: c.total_rows,
            null_rows: c.null_rows,
            key_present_rows: c.key_present_rows,
            unheld_rows: c.unheld_rows,
            ndv_est: c.ndv_est,
            avg_comp_bytes_row: c.avg_comp_bytes_row,
            avg_dec_bytes_row: c.avg_dec_bytes_row,
            zone_overlap_ratio: c.zone_overlap_ratio,
            zone_monotonicity: c.zone_monotonicity,
            min_i64: c.min_i64,
            max_i64: c.max_i64,
            skip_cover: c.skip_cover,
            skip_keys: c.skip_keys,
            mean: c.mean,
            hist_bounds,
            mcvs,
        }
    }
}

impl ColCardStatsSource for FixedColStats {
    fn flags(&self) -> u16 {
        self.flags
    }
    fn total_rows(&self) -> u64 {
        self.total_rows
    }
    fn null_rows(&self) -> u64 {
        self.null_rows
    }
    fn key_present_rows(&self) -> u64 {
        self.key_present_rows
    }
    fn unheld_rows(&self) -> u64 {
        self.unheld_rows
    }
    fn ndv_est(&self) -> f64 {
        self.ndv_est
    }
    fn avg_comp_bytes_row(&self) -> f64 {
        self.avg_comp_bytes_row
    }
    fn avg_dec_bytes_row(&self) -> f64 {
        self.avg_dec_bytes_row
    }
    fn zone_overlap_ratio(&self) -> f64 {
        self.zone_overlap_ratio
    }
    fn zone_monotonicity(&self) -> f64 {
        self.zone_monotonicity
    }
    fn min_i64(&self) -> i64 {
        self.min_i64
    }
    fn max_i64(&self) -> i64 {
        self.max_i64
    }
    fn skip_cover(&self) -> f64 {
        self.skip_cover
    }
    fn skip_keys(&self) -> f64 {
        self.skip_keys
    }
    fn mean(&self) -> f64 {
        self.mean
    }
    fn hist_fences(&self) -> &[i64] {
        let nh = usize::from(self.n_hist).min(CARD_HIST_BUCKETS);
        if nh > 0 {
            &self.hist_bounds[..=nh]
        } else {
            &[]
        }
    }
    fn n_mcv(&self) -> usize {
        usize::from(self.n_mcv).min(CARD_MCV_MAX)
    }
    fn mcv(&self, idx: usize) -> CardMcv {
        self.mcvs[idx]
    }
}

enum BorrowedZoneLayout<'a> {
    Flat(&'a [CardZone]),
    PerCol(&'a [Option<&'a [CardZone]>]),
}

struct BorrowedStatsView<'a> {
    total_live_rows: u64,
    total_granules: u64,
    has_l0: bool,
    cols: &'a [FixedColStats],
    parts: &'a [CardPartition],
    sample: &'a [SampleGranule],
    zones: BorrowedZoneLayout<'a>,
    scope: &'a [CardScopeRoot],
    scope_total_rows: u64,
    joints: &'a [CardJoint],
}

impl CardStatsSource for BorrowedStatsView<'_> {
    type Col = FixedColStats;

    fn total_live_rows(&self) -> u64 {
        self.total_live_rows
    }
    fn total_granules(&self) -> u64 {
        self.total_granules
    }
    fn has_l0(&self) -> bool {
        self.has_l0
    }
    fn ncols(&self) -> usize {
        self.cols.len()
    }
    fn col(&self, col: usize) -> Option<&FixedColStats> {
        self.cols.get(col)
    }
    fn nparts(&self) -> usize {
        self.parts.len()
    }
    fn part(&self, idx: usize) -> Option<CardPartition> {
        self.parts.get(idx).copied()
    }
    fn n_sample(&self) -> usize {
        self.sample.len()
    }
    fn sample(&self, g: usize) -> SampleGranule {
        self.sample[g]
    }
    fn zone(&self, col: usize, g: usize) -> CardZone {
        match self.zones {
            BorrowedZoneLayout::Flat(zs) => zs
                .get(col.saturating_mul(self.sample.len()).saturating_add(g))
                .copied()
                .unwrap_or(CardZone::UNBOUNDED),
            BorrowedZoneLayout::PerCol(cols) => cols
                .get(col)
                .and_then(|opt| *opt)
                .and_then(|slice| slice.get(g).copied())
                .unwrap_or(CardZone::UNBOUNDED),
        }
    }
    fn n_scope(&self) -> usize {
        self.scope.len()
    }
    fn scope_at(&self, idx: usize) -> CardScopeRoot {
        self.scope[idx]
    }
    fn scope_total_rows(&self) -> u64 {
        self.scope_total_rows
    }
    fn n_joints(&self) -> usize {
        self.joints.len()
    }
    fn joint_at(&self, idx: usize) -> CardJoint {
        self.joints[idx]
    }
}

struct BorrowedQuery<'a> {
    preds: &'a [CardPredRef<'a>],
    has_window: bool,
    win_lo: i64,
    win_hi: i64,
    lead_col: Option<u16>,
    payload_cols: &'a [u16],
    has_uncovered: bool,
}

impl CardQuerySource for BorrowedQuery<'_> {
    fn npreds(&self) -> usize {
        self.preds.len()
    }
    fn pred(&self, idx: usize) -> CardPredRef<'_> {
        self.preds[idx]
    }
    fn has_window(&self) -> bool {
        self.has_window
    }
    fn win_lo(&self) -> i64 {
        self.win_lo
    }
    fn win_hi(&self) -> i64 {
        self.win_hi
    }
    fn lead_col(&self) -> Option<u16> {
        self.lead_col
    }
    fn payload_cols(&self) -> &[u16] {
        self.payload_cols
    }
    fn has_uncovered(&self) -> bool {
        self.has_uncovered
    }
}

fn assert_est_bit_identical(label: &str, a: &CardEst, b: &CardEst) {
    assert_eq!(
        a.total_live_rows.to_bits(),
        b.total_live_rows.to_bits(),
        "{label}: total_live_rows"
    );
    assert_eq!(
        a.est_rows.to_bits(),
        b.est_rows.to_bits(),
        "{label}: est_rows"
    );
    assert_eq!(
        a.selectivity.to_bits(),
        b.selectivity.to_bits(),
        "{label}: selectivity"
    );
    assert_eq!(a.g_eff.to_bits(), b.g_eff.to_bits(), "{label}: g_eff");
    assert_eq!(a.g_total.to_bits(), b.g_total.to_bits(), "{label}: g_total");
    assert_eq!(
        a.b_pred_comp.to_bits(),
        b.b_pred_comp.to_bits(),
        "{label}: b_pred_comp"
    );
    assert_eq!(
        a.b_pay_dec.to_bits(),
        b.b_pay_dec.to_bits(),
        "{label}: b_pay_dec"
    );
    assert_eq!(
        a.key_correlation.to_bits(),
        b.key_correlation.to_bits(),
        "{label}: key_correlation"
    );
    assert_eq!(
        a.confidence.to_bits(),
        b.confidence.to_bits(),
        "{label}: confidence"
    );
    assert_eq!(a.exact_zero, b.exact_zero, "{label}: exact_zero");
    assert_eq!(a.used_scope_l2, b.used_scope_l2, "{label}: used_scope_l2");
    assert_eq!(
        a.has_uncovered_quals, b.has_uncovered_quals,
        "{label}: has_uncovered_quals"
    );
    assert_eq!(a.shared, b.shared, "{label}: shared");
    assert_eq!(a.decided.len(), b.decided.len(), "{label}: decided len");
    for (i, (da, db)) in a.decided.iter().zip(b.decided.iter()).enumerate() {
        assert_eq!(da.to_bits(), db.to_bits(), "{label}: decided[{i}]");
    }
}

fn fixture_view() -> CardStatsView {
    let col0 = ColCardStats {
        col: 0,
        flags: CSTAT_HAS_RANGE
            | CSTAT_HAS_NDV
            | CSTAT_HAS_HIST
            | CSTAT_HAS_MCV
            | CSTAT_HAS_MSTATS
            | CSTAT_HIST_REST
            | CSTAT_HAS_SKIP,
        total_rows: 200_000,
        null_rows: 10_000,
        ndv_est: 500.0,
        avg_comp_bytes_row: 3.5,
        avg_dec_bytes_row: 8.0,
        zone_overlap_ratio: 0.15,
        zone_monotonicity: 0.92,
        min_i64: -100,
        max_i64: 999,
        skip_cover: 0.9,
        skip_keys: 64.0,
        mean: 0.0,
        hist_bounds: (0..=16).map(|i| -100 + i * 68).collect(),
        mcvs: vec![
            CardMcv {
                val_or_hash: 42,
                freq: 0.22,
                flags: 0,
            },
            CardMcv {
                val_or_hash: (-50i64) as u64,
                freq: 0.11,
                flags: 0,
            },
            CardMcv {
                val_or_hash: 777,
                freq: 0.08,
                flags: 0,
            },
        ],
        ..ColCardStats::default()
    };
    let col1 = ColCardStats {
        col: 1,
        flags: CSTAT_HAS_RANGE
            | CSTAT_HAS_NDV
            | CSTAT_HAS_MCV
            | CSTAT_HAS_MSTATS
            | CSTAT_HAS_KEY_PRESENT
            | CSTAT_KEY_LEAF,
        total_rows: 200_000,
        null_rows: 20_000,
        key_present_rows: 150_000,
        ndv_est: 3.0,
        avg_comp_bytes_row: 2.0,
        avg_dec_bytes_row: 4.0,
        zone_overlap_ratio: 0.4,
        zone_monotonicity: -0.6,
        min_i64: 1,
        max_i64: 3,
        mcvs: vec![
            CardMcv {
                val_or_hash: 1,
                freq: 0.5,
                flags: 0,
            },
            CardMcv {
                val_or_hash: 2,
                freq: 0.3,
                flags: 0,
            },
            CardMcv {
                val_or_hash: 3,
                freq: 0.1,
                flags: 0,
            },
        ],
        ..ColCardStats::default()
    };
    let col2 = ColCardStats {
        col: 2,
        flags: CSTAT_HAS_RANGE | CSTAT_HAS_NDV | CSTAT_HAS_MCV | CSTAT_HAS_MSTATS | CSTAT_SAMPLED,
        total_rows: 200_000,
        null_rows: 5_000,
        unheld_rows: 12_000,
        ndv_est: 2_000.0,
        avg_comp_bytes_row: 6.0,
        avg_dec_bytes_row: 16.0,
        zone_overlap_ratio: 0.75,
        zone_monotonicity: 0.1,
        min_i64: 10,
        max_i64: 10_000,
        mcvs: vec![
            CardMcv {
                val_or_hash: 0xDEAD_BEEF,
                freq: 0.18,
                flags: MCV_IS_HASH,
            },
            CardMcv {
                val_or_hash: 0xCAFE_BABE,
                freq: 0.09,
                flags: MCV_IS_HASH,
            },
        ],
        ..ColCardStats::default()
    };
    let parts = vec![
        CardPartition {
            rows: 50_000,
            lo: -100,
            hi: 199,
        },
        CardPartition {
            rows: 50_000,
            lo: 200,
            hi: 499,
        },
        CardPartition {
            rows: 50_000,
            lo: 500,
            hi: 799,
        },
        CardPartition {
            rows: 50_000,
            lo: 800,
            hi: 999,
        },
    ];
    let sample = vec![
        SampleGranule {
            part_idx: 0,
            nrows: 8192,
            weight: 1.0,
            tid_min: 0,
            tid_max: 8191,
        },
        SampleGranule {
            part_idx: 0,
            nrows: 8192,
            weight: 1.5,
            tid_min: 8192,
            tid_max: 16383,
        },
        SampleGranule {
            part_idx: 1,
            nrows: 8192,
            weight: 1.0,
            tid_min: 16384,
            tid_max: 24575,
        },
        SampleGranule {
            part_idx: 2,
            nrows: 4096,
            weight: 2.0,
            tid_min: 24576,
            tid_max: 28671,
        },
        SampleGranule {
            part_idx: 3,
            nrows: 8192,
            weight: 1.0,
            tid_min: 28672,
            tid_max: 36863,
        },
    ];
    let sample_zones = vec![
        // col 0 zones (includes decided single-value granule & null granule)
        CardZone {
            min: -100,
            max: 50,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 42,
            max: 42,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 200,
            max: 499,
            nnull: 500,
            flags: 0,
        },
        CardZone {
            min: 500,
            max: 799,
            nnull: 4096,
            flags: 0,
        },
        CardZone {
            min: 800,
            max: 999,
            nnull: 100,
            flags: 0,
        },
        // col 1 zones (with CZONE_KEY_ALL / CZONE_KEY_NONE)
        CardZone {
            min: 1,
            max: 2,
            nnull: 0,
            flags: CZONE_KEY_ALL,
        },
        CardZone {
            min: 1,
            max: 1,
            nnull: 0,
            flags: CZONE_KEY_ALL,
        },
        CardZone {
            min: 2,
            max: 3,
            nnull: 1000,
            flags: 0,
        },
        CardZone {
            min: 1,
            max: 3,
            nnull: 0,
            flags: CZONE_KEY_NONE,
        },
        CardZone {
            min: 3,
            max: 3,
            nnull: 8192,
            flags: CZONE_KEY_NONE,
        },
        // col 2 zones
        CardZone {
            min: 10,
            max: 2500,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 100,
            max: 5000,
            nnull: 200,
            flags: 0,
        },
        CardZone {
            min: 2000,
            max: 7000,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 4000,
            max: 9000,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 8000,
            max: 10_000,
            nnull: 0,
            flags: 0,
        },
    ];
    let scope = (0..400)
        .map(|i| CardScopeRoot {
            key: (i as i64) * 3 - 50,
            nrows: ((i % 17) as u64 + 1) * 25,
        })
        .collect();
    let joints = vec![
        CardJoint {
            col_a: 0,
            col_b: 1,
            ndv_est: 650.0,
        },
        CardJoint {
            col_a: 0,
            col_b: 2,
            ndv_est: 120_000.0,
        },
    ];
    CardStatsView {
        total_live_rows: 200_000,
        total_granules: 25,
        total_bytes: 3_200_000,
        nfiles: 4,
        has_l0: false,
        rows_from_pg: false,
        cols: vec![col0, col1, col2],
        parts,
        sample,
        sample_zones,
        scope,
        scope_total_rows: 90_000,
        joints,
    }
}

fn check_query_parity(
    label: &str,
    owned_view: &CardStatsView,
    borrowed_flat: &BorrowedStatsView<'_>,
    borrowed_per_col: &BorrowedStatsView<'_>,
    q: &CardQuery,
) {
    let pred_refs: Vec<CardPredRef<'_>> = q.preds.iter().map(CardPred::as_ref_view).collect();
    let bq = BorrowedQuery {
        preds: &pred_refs,
        has_window: q.has_window,
        win_lo: q.win_lo,
        win_hi: q.win_hi,
        lead_col: q.lead_col,
        payload_cols: &q.payload_cols,
        has_uncovered: q.has_uncovered,
    };

    let est_owned = card_estimate(owned_view, q);
    let est_flat = CardEst::from(card_estimate_from(borrowed_flat, &bq));
    let est_per_col = CardEst::from(card_estimate_from(borrowed_per_col, &bq));
    assert_est_bit_identical(&format!("{label} (flat)"), &est_owned, &est_flat);
    assert_est_bit_identical(&format!("{label} (per_col)"), &est_owned, &est_per_col);

    let kept_owned = card_sample_kept(owned_view, q);
    let mut kept_flat = vec![false; owned_view.sample.len()];
    let mut kept_per_col = vec![false; owned_view.sample.len()];
    card_sample_kept_into(borrowed_flat, &bq, &mut kept_flat);
    card_sample_kept_into(borrowed_per_col, &bq, &mut kept_per_col);
    assert_eq!(kept_owned, kept_flat, "{label}: kept flat");
    assert_eq!(kept_owned, kept_per_col, "{label}: kept per_col");
}

#[test]
fn zerocopy_borrowed_parity_across_all_predicates_and_layouts() {
    let owned = fixture_view();
    let fixed_cols: Vec<FixedColStats> = owned.cols.iter().map(FixedColStats::from).collect();
    let ns = owned.sample.len();
    let per_col_zones = [
        Some(&owned.sample_zones[0..ns]),
        Some(&owned.sample_zones[ns..2 * ns]),
        Some(&owned.sample_zones[2 * ns..3 * ns]),
    ];
    let borrowed_flat = BorrowedStatsView {
        total_live_rows: owned.total_live_rows,
        total_granules: owned.total_granules,
        has_l0: owned.has_l0,
        cols: &fixed_cols,
        parts: &owned.parts,
        sample: &owned.sample,
        zones: BorrowedZoneLayout::Flat(&owned.sample_zones),
        scope: &owned.scope,
        scope_total_rows: owned.scope_total_rows,
        joints: &owned.joints,
    };
    let borrowed_per_col = BorrowedStatsView {
        zones: BorrowedZoneLayout::PerCol(&per_col_zones),
        ..borrowed_flat
    };

    let big_unsorted_in: Vec<u64> = (0..320)
        .map(|i| (((i * 37) % 180) as i64 - 80) as u64)
        .collect();
    let big_scope_keys: Vec<u64> = (0..320).map(|i| ((i as i64) * 3 - 50) as u64).collect();
    let over_max_preds: Vec<CardPred> = (0..(CARD_MAX_PREDS + 2))
        .map(|i| CardPred {
            kind: CardPredKind::Eq,
            col: (i % 3) as u16,
            vals: vec![(i % 5) as u64 + 1],
            ..CardPred::default()
        })
        .collect();

    let cases: &[(&str, CardQuery)] = &[
        (
            "empty_with_window",
            CardQuery {
                has_window: true,
                win_lo: -50,
                win_hi: 350,
                lead_col: Some(0),
                payload_cols: vec![0, 1, 2],
                ..CardQuery::default()
            },
        ),
        (
            "eq_mcv_and_window",
            CardQuery {
                preds: vec![CardPred {
                    kind: CardPredKind::Eq,
                    col: 0,
                    vals: vec![42],
                    ..CardPred::default()
                }],
                has_window: true,
                win_lo: -100,
                win_hi: 199,
                lead_col: Some(0),
                payload_cols: vec![1, 2],
                ..CardQuery::default()
            },
        ),
        (
            "eq_out_of_range_exact_zero",
            CardQuery {
                preds: vec![CardPred {
                    kind: CardPredKind::Eq,
                    col: 0,
                    vals: vec![99_999],
                    ..CardPred::default()
                }],
                ..CardQuery::default()
            },
        ),
        (
            "eq_dict_absent_and_hash",
            CardQuery {
                preds: vec![
                    CardPred {
                        kind: CardPredKind::Eq,
                        col: 2,
                        vals: vec![0xDEAD_BEEF],
                        is_hash: true,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::Eq,
                        col: 1,
                        dict_absent: true,
                        ..CardPred::default()
                    },
                ],
                ..CardQuery::default()
            },
        ),
        (
            "in_sorted_unique",
            CardQuery {
                preds: vec![CardPred {
                    kind: CardPredKind::In,
                    col: 0,
                    vals: vec![(-50i64) as u64, 10, 42, 300, 777],
                    ..CardPred::default()
                }],
                ..CardQuery::default()
            },
        ),
        (
            "in_unsorted_with_dups_inline_scratch",
            CardQuery {
                preds: vec![CardPred {
                    kind: CardPredKind::In,
                    col: 0,
                    vals: vec![777, 42, (-50i64) as u64, 42, 777, 15, (-50i64) as u64, 1200],
                    ..CardPred::default()
                }],
                payload_cols: vec![0, 2],
                ..CardQuery::default()
            },
        ),
        (
            "in_unsorted_over_scratch_heap_fallback",
            CardQuery {
                preds: vec![CardPred {
                    kind: CardPredKind::In,
                    col: 0,
                    vals: big_unsorted_in,
                    ..CardPred::default()
                }],
                ..CardQuery::default()
            },
        ),
        (
            "in_hash_unsorted_and_param_unknown_len",
            CardQuery {
                preds: vec![
                    CardPred {
                        kind: CardPredKind::In,
                        col: 2,
                        vals: vec![0xCAFE_BABE, 0xDEAD_BEEF, 0xCAFE_BABE, 0x1234],
                        is_hash: true,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::In,
                        col: 0,
                        unknown_len: true,
                        ..CardPred::default()
                    },
                ],
                ..CardQuery::default()
            },
        ),
        (
            "range_hist_rest_plus_joint_col1_and_col2",
            CardQuery {
                preds: vec![
                    CardPred {
                        kind: CardPredKind::Range,
                        col: 0,
                        has_lo: true,
                        has_hi: true,
                        lo: -60,
                        hi: 450,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::Range,
                        col: 1,
                        has_lo: true,
                        has_hi: true,
                        lo: 1,
                        hi: 2,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::Range,
                        col: 2,
                        has_lo: true,
                        has_hi: false,
                        lo: 500,
                        ..CardPred::default()
                    },
                ],
                lead_col: Some(1),
                payload_cols: vec![0, 2],
                has_uncovered: true,
                ..CardQuery::default()
            },
        ),
        (
            "null_key_prefix_and_scope_exact",
            CardQuery {
                preds: vec![
                    CardPred {
                        kind: CardPredKind::IsNotNull,
                        col: 0,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::KeyExists,
                        col: 1,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::LikePrefix,
                        col: 2,
                        dict_lo: 10,
                        dict_hi: 25,
                        dict_n: 200,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::ScopeIn,
                        vals: vec![(-50i64) as u64, (-47i64) as u64, 10, 100],
                        ..CardPred::default()
                    },
                ],
                ..CardQuery::default()
            },
        ),
        (
            "scope_sampled_large_and_key_absent_is_null",
            CardQuery {
                preds: vec![
                    CardPred {
                        kind: CardPredKind::ScopeIn,
                        vals: big_scope_keys.clone(),
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::KeyAbsent,
                        col: 1,
                        ..CardPred::default()
                    },
                    CardPred {
                        kind: CardPredKind::IsNull,
                        col: 0,
                        ..CardPred::default()
                    },
                ],
                ..CardQuery::default()
            },
        ),
        (
            "over_card_max_preds_truncation",
            CardQuery {
                preds: over_max_preds,
                ..CardQuery::default()
            },
        ),
    ];

    for (label, q) in cases {
        check_query_parity(label, &owned, &borrowed_flat, &borrowed_per_col, q);
    }

    // No-sample branch parity (exercises joint_backoff without granule sample).
    let mut owned_nosample = owned.clone();
    owned_nosample.sample.clear();
    owned_nosample.sample_zones.clear();
    let borrowed_nosample = BorrowedStatsView {
        sample: &[],
        zones: BorrowedZoneLayout::Flat(&[]),
        ..borrowed_flat
    };
    let borrowed_nosample_pc = BorrowedStatsView {
        sample: &[],
        zones: BorrowedZoneLayout::PerCol(&[]),
        ..borrowed_flat
    };
    for (label, q) in cases {
        check_query_parity(
            &format!("nosample_{label}"),
            &owned_nosample,
            &borrowed_nosample,
            &borrowed_nosample_pc,
            q,
        );
    }

    // `card_mean`, `card_scope_rows`, `range_join_period_selectivity`, `range_join_prune_share`.
    let explicit_mean = ColCardStats {
        flags: CSTAT_HAS_MEAN | CSTAT_HAS_RANGE,
        mean: 123.456,
        min_i64: 0,
        max_i64: 500,
        ..ColCardStats::default()
    };
    let no_range = ColCardStats::default();
    for (i, col) in owned
        .cols
        .iter()
        .chain([&explicit_mean, &no_range])
        .enumerate()
    {
        let fc = FixedColStats::from(col);
        assert_eq!(
            card_mean(col).map(f64::to_bits),
            card_mean(&fc).map(f64::to_bits),
            "card_mean[{i}]"
        );
    }

    for keys in [
        &[][..],
        &[(-50i64) as u64, 10, 9999][..],
        big_scope_keys.as_slice(),
    ] {
        let (ro, eo) = card_scope_rows(&owned, keys);
        let (rb, eb) = card_scope_rows(&borrowed_flat, keys);
        assert_eq!((ro.to_bits(), eo), (rb.to_bits(), eb));
    }

    let periods = [
        PeriodRange::closed(-80, 50),
        PeriodRange::closed(30, 120),
        PeriodRange::closed(121, 200),
        PeriodRange::closed(600, 850),
    ];
    for base_implies in [false, true] {
        let so = range_join_period_selectivity(&owned.cols[0], &periods, 0.4, base_implies);
        let sb = range_join_period_selectivity(&fixed_cols[0], &periods, 0.4, base_implies);
        assert_eq!(so.to_bits(), sb.to_bits(), "period_sel({base_implies})");
    }
    let po = range_join_prune_share(&owned, 0, &periods);
    let pb = range_join_prune_share(&borrowed_flat, 0, &periods);
    assert_eq!(po.to_bits(), pb.to_bits(), "range_join_prune_share");
}
