use sift_planner::analytical_plan::{
    FormatLackCode, SingleFormatLacksArgs, single_adjust_dead_dim_cost, single_format_lacks,
    single_prune_share_ppm,
};
use sift_planner::distinct_du64g::Du64GCore;
use sift_planner::distinct_tiered::{
    SIFT_TIER_INLINE, SIFT_TIER_NAN_BIT, TieredAcc, TieredSetCore, tiered_finalize,
};
use sift_planner::distinct_u64::{DistinctU64Core, SiftDuStats, du64_pair_hash};
use sift_planner::fallible_sort::{
    fallible_introsort_stoppable, fallible_sort, merge_sorted_slices,
};
use sift_planner::join::exec::AsofCursor;
use sift_planner::join::exec::CSiftAsofHit;
use sift_planner::join::exec::CSiftAsofSpec;
use sift_planner::join::exec::CSiftSeriesCursor;
use sift_planner::join::exec::SIFT_ASOF_ACT_DONE;
use sift_planner::join::exec::SIFT_ASOF_ACT_ERR_DIM_ORDER;
use sift_planner::join::exec::SIFT_ASOF_ACT_ERR_FACT_ORDER;
use sift_planner::join::exec::SIFT_ASOF_BACKWARD;
use sift_planner::join::exec::asof_probe_begin;
use sift_planner::join::exec::jpar_buf_append;
use sift_planner::join::exec::jpar_buf_cap;
use sift_planner::join::exec::jpar_next_rec;
use sift_planner::join::exec::jpar_worker_budget;
use sift_planner::join::exec::series_expand;
use sift_planner::join::exec::{AsofMatchArraysArgs, asof_match_arrays};
use sift_planner::join::exec::{AsofProbeStepArgs, asof_probe_step};
use sift_planner::join::order_plan::JOIN_KIND_HASH;
use sift_planner::join::order_plan::JOIN_KIND_MERGE;
use sift_planner::join::order_plan::JOIN_KIND_NEST;
use sift_planner::join::order_plan::PG_JOIN_ANTI;
use sift_planner::join::order_plan::PG_JOIN_LEFT;
use sift_planner::join::order_plan::PG_JOIN_RIGHT;
use sift_planner::join::order_plan::TdEmptyKind;
use sift_planner::join::order_plan::join_side_whole;
use sift_planner::join::order_plan::td_schedule_dims;
use sift_planner::join::order_plan::topo_sort_main_dims;
use sift_planner::join::order_plan::{TdClassifyAboveJoinArgs, td_classify_above_join};
use sift_planner::star_run_plan::{
    StarDimBudgetArgs, StarDimRunInfo, StarFiltersFactArgs, StarJoinsNoneArgs,
    StarOrderBuildDimsArgs, StarPassDim, star_budget, star_dim_budget, star_filters_fact,
    star_guards_ok, star_in_keys_budget, star_joins_none, star_next_pass, star_order_build_dims,
    star_pass_mode, star_scan_end_masks,
};
use sift_planner::tourn_sched::{
    STOK_GRANULE, SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournKey, SiftTournSpec,
    TieEffect, TournamentCore, Verdict, best_of,
};
use sift_planner::unnest_exec::{
    CSiftUnnestCursor, SIFT_UNNEST_NONE, UnnestCountCodesArgs, UnnestExpandArgs, UnnestSemiArgs,
    UnnestWeightsArgs, unnest_any, unnest_count_bits, unnest_count_codes, unnest_elem_mask,
    unnest_expand, unnest_int_cells, unnest_semi, unnest_weights,
};

#[test]
fn distinct_u64_du64g_and_tiered_engines() {
    // DistinctU64Core
    let mut u = DistinctU64Core::new(1 << 20);
    assert_eq!(u.add_batch(&[0, 1, 2, 1, 0, 3]), 6);
    assert_eq!(u.count(), 4);
    let mut cur = 0u64;
    let mut seen = Vec::new();
    while let Some(v) = u.iter_next(&mut cur) {
        seen.push(v);
    }
    seen.sort_unstable();
    assert_eq!(seen, vec![0, 1, 2, 3]);

    // Du64GCore converting to 64 radix buckets
    let mut g = Du64GCore::new(4 << 20, 64);
    let mut st = SiftDuStats::default();
    for i in 0u64..150 {
        let gid = (i % 5) as u32;
        assert!(g.put_one(gid, i / 2, du64_pair_hash(i / 2, gid), Some(&mut st)));
    }
    assert!(st.converted >= 1);
    g.prepare_groups(1 << 16, Some(&mut st), || Ok::<(), ()>(()))
        .expect("prepare");
    let mut gcur = 0u64;
    let mut gsum = 0u64;
    while let Some((_, cnt)) = g.groups_next(&mut gcur) {
        gsum += cnt;
    }
    assert!(gsum > 0 && gsum <= 150);

    // TieredSetCore: inline (3) -> slab (32) -> bitset -> spillable
    let mut ts = TieredSetCore::new(1 << 20);
    let mut gflat = Du64GCore::new(1 << 20, 1024);
    let mut acc = TieredAcc {
        n: (SIFT_TIER_INLINE | SIFT_TIER_NAN_BIT | (3u64 << 4)) as i64,
        v0: 100,
        v1: 101,
        aux: 102,
    };
    for v in 103u64..140 {
        assert_eq!(
            TieredSetCore::add_slow_tier(
                Some(&mut ts),
                Some(&mut gflat),
                2 << 20,
                &mut acc,
                0,
                v,
                None
            ),
            1
        );
    }
    let mut drained = vec![0u64; 8192];
    let n = TieredSetCore::drain_collect(Some(&mut ts), &mut acc, &mut drained);
    assert_eq!(n, 40);
    assert_eq!(acc.aux, 1); // preserved NaN bit

    let mut acc2 = TieredAcc {
        n: (SIFT_TIER_INLINE | (2u64 << 4)) as i64,
        v0: 1,
        v1: 2,
        aux: 0,
    };
    tiered_finalize(&mut acc2);
    assert_eq!(acc2.v0, 2);
}

#[test]
fn tournament_scheduler_bounds_ties_and_frontier() {
    let mut spec = SiftTournSpec {
        nkeys: 1,
        offset: 0,
        limit: 2,
        with_ties: true,
        ..SiftTournSpec::default()
    };
    spec.keys[0] = SiftTournKey {
        desc: true,
        nulls_first: false,
    };
    let mut t = TournamentCore::new(spec, 2, 1);

    let mk = |k0: i64, tid: u64| {
        let mut r = SiftTopNWinRow {
            tid,
            ..SiftTopNWinRow::default()
        };
        r.key[0] = k0;
        r
    };
    assert!(t.offer(mk(10, 1)).0);
    assert!(t.offer(mk(20, 2)).0);
    // Equal to boundary (10) -> goes to in-memory tie vec
    assert_eq!(t.offer(mk(10, 3)).2, TieEffect::None);
    // Second tie exceeds max_tie_rows=1 -> requests Spill
    assert_eq!(t.offer(mk(10, 4)).2, TieEffect::Spill(mk(10, 4)));
    // Better row (30) evicts 10 and resets ties
    let (acc, th, eff) = t.offer(mk(30, 5));
    assert!(acc && th.is_some() && eff == TieEffect::ResetSpill);

    // Granule with max=15 cannot beat boundary 20 in DESC mode
    let b = SiftTournBound {
        known: true,
        has_null: false,
        all_null: false,
        min: 1,
        max: 15,
    };
    let (bv, prio) = best_of(spec.keys[0], Some(&b));
    let tok = SiftTopNSchedTok {
        best_val: bv,
        null_prio: prio,
        kind: STOK_GRANULE,
        ..SiftTopNSchedTok::default()
    };
    assert_eq!(t.tok_verdict(&tok, 0), Verdict::CannotKey0);
    assert!(t.sched_add(tok));
    assert_eq!(t.sched_pop().best_val, 15);
}

#[test]
fn unnest_asof_series_jpar_and_sort_kernels() {
    // Unnest expand / weights / semi / elem_mask / int_cells
    let offsets = [0u32, 2, 2, 4];
    let mut cur = CSiftUnnestCursor::default();
    let mut pidx = [0u32; 8];
    let mut eidx = [0u32; 8];
    let n = unnest_expand(
        3,
        &offsets,
        None,
        None,
        None,
        None,
        UnnestExpandArgs {
            left: true,
            cur: &mut cur,
            parent_idx: &mut pidx,
            elem_idx: &mut eidx,
            fallback: None,
        },
    );
    assert_eq!(n, 5);
    assert_eq!(&pidx[..5], &[0, 0, 1, 2, 2]);
    assert_eq!(&eidx[..5], &[0, 1, SIFT_UNNEST_NONE, 2, 3]);

    let mut wt = [0u32; 3];
    assert_eq!(
        unnest_weights(
            3,
            &offsets,
            None,
            None,
            None,
            None,
            UnnestWeightsArgs {
                left: true,
                weight: &mut wt,
                fallback: None
            }
        ),
        5
    );
    assert_eq!(wt, [2, 1, 2]);
    let mut hit = [0u64; 1];
    assert_eq!(
        unnest_semi(
            3,
            &offsets,
            None,
            None,
            None,
            None,
            UnnestSemiArgs {
                hit_out: &mut hit,
                fallback: None
            }
        ),
        2
    );
    let mut tout = [0u64; 1];
    let mut kout = [0u64; 1];
    unnest_any(
        3,
        &offsets,
        Some(&[0b1001]),
        None,
        None,
        &mut tout,
        &mut kout,
    );
    assert_eq!(tout[0], 0b101);
    let mut em_out = [0u64; 1];
    assert_eq!(
        unnest_elem_mask(3, &offsets, None, Some(&[0b1011]), None, None, &mut em_out),
        (3, 0, 4)
    );
    assert_eq!(unnest_count_bits(Some(&[0b1011]), 0, 4), 3);

    let mut cells_cnt = [0u64; 8];
    unnest_count_codes(UnnestCountCodesArgs {
        code0: &[0, 1, 0, 1],
        valid0: None,
        code1: None,
        valid1: None,
        ncodes1: 0,
        sel: None,
        lo: 0,
        hi: 4,
        cells: &mut cells_cnt,
    });
    assert_eq!((cells_cnt[1], cells_cnt[2]), (2, 2));

    let mut raw_cells = [
        1.0f64.to_bits(),
        f64::NAN.to_bits(),
        3.0f64.to_bits(),
        4.0f64.to_bits(),
    ];
    let mut poison = [0u64; 1];
    unnest_int_cells(&offsets, 32, false, &mut raw_cells, None, &mut poison);
    assert_eq!(raw_cells[0] as i64, 1);
    assert_eq!(poison[0], 1); // parent 0 poisoned by NaN at elem 1

    // ASOF stream + arrays
    let mut acur = AsofCursor {
        spec: CSiftAsofSpec {
            dir: SIFT_ASOF_BACKWARD,
            strict: false,
        },
        eof: true,
        ..AsofCursor::default()
    };
    assert_eq!(asof_probe_begin(&mut acur, 1, false, 10, false).0, 1);
    let (rc, h, _) = asof_probe_step(AsofProbeStepArgs {
        cur: &mut acur,
        dim_keys: &[1, 1, 2],
        dim_ts: &[5, 12, 1],
        dim_tags: &[100, 200, 300],
        key_valid: None,
        ts_valid: None,
        key: 1,
        ts: 10,
    });
    assert_eq!(rc, SIFT_ASOF_ACT_DONE);
    assert!(h.found && h.tag == 100 && h.ts == 5);
    assert_eq!(
        asof_probe_begin(&mut acur, 1, false, 5, false).0,
        SIFT_ASOF_ACT_ERR_FACT_ORDER
    );
    let mut acur_bad = AsofCursor {
        spec: CSiftAsofSpec {
            dir: SIFT_ASOF_BACKWARD,
            strict: false,
        },
        eof: true,
        ..AsofCursor::default()
    };
    assert_eq!(
        asof_probe_step(AsofProbeStepArgs {
            cur: &mut acur_bad,
            dim_keys: &[2, 1],
            dim_ts: &[1, 1],
            dim_tags: &[1, 2],
            key_valid: None,
            ts_valid: None,
            key: 2,
            ts: 10
        })
        .0,
        SIFT_ASOF_ACT_ERR_DIM_ORDER
    );

    let mut ahits = [CSiftAsofHit::default(); 2];
    asof_match_arrays(AsofMatchArraysArgs {
        spec: CSiftAsofSpec {
            dir: SIFT_ASOF_BACKWARD,
            strict: false,
        },
        dim_keys: &[1, 1, 2],
        dim_ts: &[5, 15, 20],
        dim_tags: &[10, 20, 30],
        fact_keys: &[1, 2],
        fact_ts: &[10, 10],
        key_valid: None,
        ts_valid: None,
        hits: &mut ahits,
    });
    assert!(ahits[0].found && ahits[0].tag == 10 && !ahits[1].found);

    // Series expand + Jpar framing
    let mut scur = CSiftSeriesCursor::default();
    let mut srow = [0u32; 8];
    let mut sval = [0i64; 8];
    let mut svalid = [0u64; 1];
    let sn = series_expand(
        2,
        2,
        i64::MIN,
        i64::MAX,
        true,
        &[0b11],
        |r| {
            if r == 0 {
                (Some(1), Some(5))
            } else {
                (Some(10), Some(2))
            }
        },
        &mut scur,
        &mut srow,
        &mut sval,
        &mut svalid,
    );
    assert_eq!(sn, 4);
    assert_eq!(&sval[..3], &[1, 3, 5]);
    assert_eq!((svalid[0] >> 3) & 1, 0); // left-join null row

    assert!(jpar_worker_budget(1 << 20, 4) >= 64 * 1024);
    assert!(jpar_buf_cap(1024, 1 << 20, 2) >= 64 * 1024);
    let mut jbuf = vec![0u8; 256];
    let (mut used, mut cnt, mut off) = (0u64, 0u64, 0u64);
    assert!(jpar_buf_append(
        &mut jbuf, &mut used, &mut cnt, b"key", false, b"payload"
    ));
    let dec = jpar_next_rec(&jbuf[..used as usize], &mut off).expect("rec");
    assert_eq!(&jbuf[dec.key_off..dec.key_off + dec.klen as usize], b"key");
    assert_eq!(
        &jbuf[dec.pay_off..dec.pay_off + dec.plen as usize],
        b"payload"
    );
    assert!(jpar_next_rec(&jbuf[..used as usize], &mut off).is_none());

    // Fallible introsort + merge
    let mut v: Vec<i32> = (0..100).rev().collect();
    fallible_sort(&mut v, &mut |a, b| Ok::<i32, ()>(a.cmp(b) as i32)).expect("sort");
    assert!(v.windows(2).all(|w| w[0] <= w[1]));
    let mut v2 = vec![5, 3, 1, 4, 2];
    let err = fallible_introsort_stoppable(
        &mut v2,
        0,
        &mut |a, b| {
            if *a == 3 {
                Err("boom")
            } else {
                Ok(a.cmp(b) as i32)
            }
        },
        &mut || Ok(false),
    );
    assert_eq!(err, Err("boom"));
    let mut merged = [0i32; 6];
    merge_sorted_slices(&[1, 4, 5], &[2, 3, 6], &mut merged, |a, b| a.cmp(b) as i32);
    assert_eq!(merged, [1, 2, 3, 4, 5, 6]);
}
