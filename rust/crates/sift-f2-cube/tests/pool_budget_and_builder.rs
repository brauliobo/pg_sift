#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::TestLz4Host;
use sift_alloc::BudgetClass;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::builder::{
    NodeRec, ScopeBuildConfig, ScopeGranRef, ScopeRunBuilder, coalesce_l1_nodes,
};
use sift_f2_cube::pool::{
    BLCKSZ, MemSpillFactory, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_PRESSURE_CLAMP, ScopePool,
    SharedPoolBudget, SpillFileFactory,
};
use sift_f2_cube::shape::{
    SIFT_L1_FULL_SHAPE, ScopeRowInput, SiftScopeCubeAcc, SiftScopeShape, USECS_PER_DAY,
};

#[test]
fn scope_pool_tight_shared_budget_clamps_to_32k_and_never_overshoots() {
    let host = TestLz4Host::default();
    // Tight 256 KiB shared budget across 3 concurrent pools (simulating 1 MiB scope_summary cap).
    let budget_limit = 256 * 1024u64;
    let budget = SharedPoolBudget::new(budget_limit);
    let factory: Arc<dyn SpillFileFactory> = Arc::new(MemSpillFactory::default());

    let mut p1 = ScopePool::new(
        "pool_l0",
        96 * 1024,
        SIFT_SCOPE_SPILL_BLK,
        4,
        Some(Arc::clone(&budget)),
        Arc::clone(&factory),
    );
    let mut p2 = ScopePool::new(
        "pool_l1",
        96 * 1024,
        SIFT_SCOPE_SPILL_BLK,
        4,
        Some(Arc::clone(&budget)),
        Arc::clone(&factory),
    );
    let mut p3 = ScopePool::new(
        "pool_opt",
        96 * 1024,
        SIFT_SCOPE_SPILL_BLK,
        4,
        Some(Arc::clone(&budget)),
        factory,
    );

    // Push 140 KiB into each pool (420 KiB total > 256 KiB shared budget).
    let mut expected1 = Vec::new();
    let mut expected2 = Vec::new();
    let mut expected3 = Vec::new();
    for chunk_idx in 0..35u32 {
        let mut blk = vec![0u8; 4096];
        for (i, b) in blk.iter_mut().enumerate() {
            *b = ((chunk_idx as usize + i / 32) & 0xFF) as u8;
        }
        p1.append(&blk, Some(&host)).unwrap();
        expected1.extend_from_slice(&blk);

        blk[0] ^= 0x55;
        p2.append(&blk, Some(&host)).unwrap();
        expected2.extend_from_slice(&blk);

        blk[0] ^= 0xAA;
        p3.append(&blk, Some(&host)).unwrap();
        expected3.extend_from_slice(&blk);
    }

    assert!(p1.is_spilled() && p2.is_spilled() && p3.is_spilled());
    // Under shared pressure, spill block must clamp to <= 32 KiB (8c114ffdc8) and
    // peak live bytes must remain strictly <= budget_limit (319ff789df)!
    assert!(
        p3.active_spill_blk() <= SIFT_SCOPE_SPILL_PRESSURE_CLAMP,
        "spill blk {} exceeded 32 KiB clamp",
        p3.active_spill_blk()
    );
    assert!(
        !p3.has_retained_prefix(),
        "shared-pressure spill must release inline prefix before allocating spill buffer"
    );
    assert!(
        budget.peak_bytes() <= budget_limit,
        "peak live {} exceeded shared budget {}",
        budget.peak_bytes(),
        budget_limit
    );

    // Seal all pools and verify bit-exact reads.
    p1.seal(Some(&host)).unwrap();
    p2.seal(Some(&host)).unwrap();
    p3.seal(Some(&host)).unwrap();
    assert_eq!(p1.to_vec(Some(&host)).unwrap(), expected1);
    assert_eq!(p2.to_vec(Some(&host)).unwrap(), expected2);
    assert_eq!(p3.to_vec(Some(&host)).unwrap(), expected3);

    // Dropping all pools refunds every RAII BudgetPermit to exact zero!
    drop(p1);
    drop(p2);
    drop(p3);
    assert_eq!(budget.live_bytes(), 0);
}

#[test]
fn scope_pool_refuses_spill_when_temp_file_limit_is_zero() {
    let factory = Arc::new(MemSpillFactory {
        temp_file_limit: Some(0),
    });
    let mut pool = ScopePool::new("no_spill", 16 * 1024, BLCKSZ, 1, None, factory);
    pool.append(&vec![7u8; 8 * 1024], None).unwrap();
    let err = pool.append(&vec![9u8; 16 * 1024], None).unwrap_err();
    assert!(err.to_string().contains("temp_file_limit = 0"));
}

#[test]
fn run_cuts_enabled_during_incremental_refresh_and_part_gen_scoped_l1_coalescing_8c7cdfadf9() {
    let host = TestLz4Host::default();
    let shape = SiftScopeShape {
        nmeas: 8,
        ndims: 1,
        float_meas: SiftMeasMask::ZERO,
        bin_meas: SiftMeasMask::ZERO,
        nrollups: 0,
        ndsets: 0,
        minmax: true,
        dim_bins: false,
        ..SiftScopeShape::default()
    };

    // Incremental refresh mode (`has_mask = true`, `slice_base > 0`) + tight budget (64 KiB)
    // + `l1_full_shape = true` + `track_pcontrib = true`.
    let cfg = ScopeBuildConfig {
        shape,
        mem_budget: 64 * 1024,
        budget_class: BudgetClass::MaintMem,
        slice_base: 100,
        has_mask: true,
        l1_full_shape: true,
        track_pcontrib: true,
        topk_depth: 16,
        topk_wide: false,
    };
    assert!(cfg.run_cuts_enabled());

    let mut builder = ScopeRunBuilder::new(cfg).unwrap();

    // Ingest granules across 40 keys and two part generations (gen 10 and gen 11) of part_id 1.
    for g in 0..80u32 {
        let sk = i64::from(g % 20) + 1;
        let part_gen = if g < 40 { 10u64 } else { 11u64 };
        let meas: Vec<_> = (0..8).map(|m| Some(Ok(i64::from(g) + m))).collect();
        let dims = [i64::from(g % 3)];
        let row = ScopeRowInput {
            time: Some(USECS_PER_DAY * (3000 + i64::from(g % 25))),
            meas: &meas,
            dims: &dims,
            dsets: &[],
        };
        builder
            .ingest_granule_key(
                sk,
                sk * 100 + i64::from(g),
                1,
                part_gen,
                g,
                100 + g,
                &[row],
                None,
                Some(&host),
            )
            .unwrap();
    }

    let (summaries, stats) = builder.finish(Some(&host)).unwrap();
    assert!(
        stats.run_cuts >= 2,
        "expected run cuts during incremental refresh, got {}",
        stats.run_cuts
    );
    assert!(
        stats.l1_nodes_after_coalesce < stats.l1_nodes_before_coalesce,
        "expected same-part_gen L1 fragments to coalesce ({} -> {})",
        stats.l1_nodes_before_coalesce,
        stats.l1_nodes_after_coalesce
    );
    assert_eq!(summaries.len(), 20);

    for s in &summaries {
        // Each key saw 2 granules in part_gen 10 and 2 granules in part_gen 11 ->
        // coalescing merges within each part_gen but NEVER across part_gen 10 and 11!
        assert_eq!(s.l1_nodes.len(), 2);
        assert_eq!(s.l1_nodes[0].part_gen, 10);
        assert_eq!(s.l1_nodes[1].part_gen, 11);
        assert_eq!(s.l1_nodes[0].refs.len(), 2);
        assert_eq!(s.l1_nodes[1].refs.len(), 2);
        assert_ne!(s.l1_nodes[0].flags & SIFT_L1_FULL_SHAPE, 0);
        assert!(
            !s.l2_from_l1,
            "part_contrib-tracked keys must not set l2_from_l1"
        );
        assert_eq!(s.all_cube.row_count, 4);
    }

    // Direct unit check on `coalesce_l1_nodes` across mixed `(part_id, part_gen)`.
    let make_node = |part_id: u64, part_gen: u64, gidx: u32| -> NodeRec {
        let mut c = SiftScopeCubeAcc::new(shape).unwrap();
        let meas = [Some(Ok(1)); 8];
        c.add_row(
            &ScopeRowInput {
                time: Some(USECS_PER_DAY * 10),
                meas: &meas,
                dims: &[1],
                dsets: &[],
            },
            None,
        );
        NodeRec {
            part_id,
            part_gen,
            flags: 0,
            refs: vec![ScopeGranRef {
                global_granule_idx: gidx,
                slice_id: gidx,
            }],
            member_lo: 1,
            member_hi: 1,
            member_count: 1,
            bloom_bytes: Vec::new(),
            all_cube: c,
        }
    };
    let coalesced = coalesce_l1_nodes(
        vec![
            make_node(1, 5, 0),
            make_node(1, 5, 1), // merges with prev
            make_node(1, 6, 2), // different part_gen -> separate!
            make_node(2, 6, 3), // different part_id -> separate!
        ],
        true,
    )
    .unwrap();
    assert_eq!(coalesced.len(), 3);
    assert_eq!(coalesced[0].refs.len(), 2);
    assert_eq!(coalesced[0].all_cube.row_count, 2);
    assert_eq!(coalesced[1].part_gen, 6);
    assert_eq!(coalesced[2].part_id, 2);
}
