//! Integration tests for `sift-table-am` safe Rust engines:
//! `ddl_vac_engine`, `cache_util_engine`, `vac_runs_engine`, `f2_vac_orch`,
//! and `vm_plan`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::xid::xid_follows;
use sift_abi::xid::xid_precedes;
use sift_table_am::cache_util_engine::{
    F2OrphanBatch, F2RowIndex, classify_alter_index_opt, granule_holds_all_tids,
    mark_dense_vblock_seen, vm_clear_ranges_page_batches, vm_clear_ranges_stripe_mask,
};
use sift_table_am::ddl_vac_engine::{
    CurColSpec, F2SnapKey, F2VacDeadBatch, PartColId, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_CHINT_AUTO, SIFT_CHINT_F4, SIFT_CMAP_DIRECT, SIFT_CMAP_MISSING, SIFT_CMAP_RECAST,
    SIFT_CMAP_WIDEN_N64, VacPartInput, analyze_block_granule_range, blob_payload_pages,
    build_col_map_plan, coalesce_tid_block_runs, ddl_is_time_oid, ddl_type_storage_compat,
    filter_vblock_granule_rows, plan_compact_chunks, sample_granule_is_dense, scan_next_selected,
    slice_blob_extents, snap_key_matches,
};
use sift_table_am::f2_vac_orch::{
    F2VacFullHost, F2VacSettleHost, F2VacStageHost, VacRunInit, VacStageItemMeta, VacStagePartMeta,
    dv_xmax_removable, run_vac_full, run_vac_settle, run_vac_stage, select_granule_dead_rows,
    sort_parts_by_held, stage_window_should_flush, vac_relstats_dirty, vac_should_flush_l0,
};
use sift_table_am::vac_order::SIFT_VAC_BOUND_BYTES;
use sift_table_am::vac_runs_engine::{
    F2ParImageQueue, F2PathReadyRegistry, F2ValidateBitmap, StrayRangeNode, VacSortKey,
    increment_bound_key, sel_popcount, tags_has_wide_blob,
};
use sift_table_am::vm_plan::{vm_horizon_xid, vm_stripe, xid_newest};

#[test]
fn ddl_col_map_and_compat_cases() {
    let cur = vec![
        CurColSpec {
            attnum: 1,
            kind: SIFT_CELL_INT as u8,
            hint: SIFT_CHINT_AUTO,
            scale: 2,
            is_path: false,
            path_flags: 0,
            path_hash16: 0,
        },
        CurColSpec {
            attnum: 2,
            kind: SIFT_CELL_F8 as u8,
            hint: SIFT_CHINT_AUTO,
            scale: 0,
            is_path: false,
            path_flags: 0,
            path_hash16: 0,
        },
        CurColSpec {
            attnum: 3,
            kind: SIFT_CELL_STR as u8,
            hint: SIFT_CHINT_AUTO,
            scale: 0,
            is_path: false,
            path_flags: 0,
            path_hash16: 0,
        },
    ];
    let stored = vec![
        PartColId {
            attnum: 1,
            phys_kind: SIFT_CELL_INT as u8,
            phys_hint: SIFT_CHINT_AUTO,
            phys_scale: 1,
            flags: 0,
            path_hash16: 0,
        },
        PartColId {
            attnum: 2,
            phys_kind: SIFT_CELL_F8 as u8,
            phys_hint: SIFT_CHINT_F4,
            phys_scale: 0,
            flags: 0,
            path_hash16: 0,
        },
    ];
    let (entries, leaf_of_phys, has_missing) = build_col_map_plan(&stored, &cur);
    assert!(has_missing);
    assert_eq!(leaf_of_phys, vec![0, 1]);
    assert_eq!(entries[0].mode, SIFT_CMAP_WIDEN_N64);
    assert_eq!(entries[1].mode, SIFT_CMAP_DIRECT);
    assert_eq!(entries[2].mode, SIFT_CMAP_MISSING);

    assert!(ddl_type_storage_compat(
        false,
        SIFT_CELL_INT as u8,
        SIFT_CELL_INT as u8,
        false,
        false,
        false
    ));
    assert!(!ddl_type_storage_compat(
        false,
        SIFT_CELL_INT as u8,
        SIFT_CELL_STR as u8,
        false,
        false,
        false
    ));
    assert!(ddl_is_time_oid(1082));
    assert!(!ddl_is_time_oid(23));
    let _ = SIFT_CMAP_RECAST;
}

#[test]
fn vac_dead_batch_and_chunk_planner() {
    let mut b = F2VacDeadBatch::default();
    let tids = [(5u64 << 16) | 3, (5u64 << 16) | 1, (7u64 << 16) | 2];
    assert_eq!(b.push_slice(&tids, 2), 2);
    let runs = b.drain_block_runs(291);
    assert_eq!(runs, vec![(5, vec![1, 3])]);

    let mut lo1 = [0u8; SIFT_VAC_BOUND_BYTES];
    lo1[0] = 1;
    let mut hi1 = [0u8; SIFT_VAC_BOUND_BYTES];
    hi1[0] = 2;
    let parts = vec![
        VacPartInput {
            part_gen: 10,
            nbytes: 100,
            part_mem: 200,
            min_xid: 50,
            key_lo: lo1,
            key_hi: hi1,
        },
        VacPartInput {
            part_gen: 11,
            nbytes: 100,
            part_mem: 200,
            min_xid: 40,
            key_lo: lo1,
            key_hi: hi1,
        },
    ];
    let groups = plan_compact_chunks(&parts, &[10, 11], 1000, 1000);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].gens, vec![11, 10]);
}

#[test]
fn scan_blob_and_snap_helpers() {
    let mut sel = [0u64; SIFT_DV_MASK_WORDS];
    sel[0] = 0b1010_0100u64;
    assert_eq!(scan_next_selected(&sel, 10, -1, 1), 2);
    assert_eq!(scan_next_selected(&sel, 10, 2, 1), 5);
    assert_eq!(scan_next_selected(&sel, 10, 10, -1), 7);
    assert_eq!(analyze_block_granule_range(100, 1, 10), (10, 20));
    let t1 = (1u64 << 16) | 1;
    let t2 = (1u64 << 16) | 5;
    let t3 = (2u64 << 16) | 1;
    assert_eq!(
        coalesce_tid_block_runs(&[t1, t2, t3]),
        vec![(t1, t2), (t3, t3)]
    );
    assert!(sample_granule_is_dense(
        (1u64 << 16) | 1,
        (1u64 << 16) | 10,
        10
    ));
    assert!(!sample_granule_is_dense(
        (1u64 << 16) | 1,
        (5u64 << 16) | 10,
        10
    ));
    assert_eq!(blob_payload_pages(8152), 1);
    assert_eq!(blob_payload_pages(8153), 2);

    let tids = [(10u64 << 16) | 1, (10u64 << 16) | 5, (11u64 << 16) | 2];
    let out = filter_vblock_granule_rows(&tids, true, 10, None);
    assert_eq!(out, vec![(0, 1), (1, 5)]);

    let mut ei = 0usize;
    let mut off = 0u32;
    let exts = slice_blob_extents(&[(10, 3), (20, 2)], &mut ei, &mut off, 4);
    assert_eq!(exts, vec![(10, 3), (20, 1)]);
    assert_eq!((ei, off), (1, 1));

    let k1 = F2SnapKey {
        snap_type: 0,
        xmin: 10,
        xmax: 20,
        curcid: 1,
        xcnt: 1,
        subxcnt: 0,
        xids: vec![15],
        ..F2SnapKey::default()
    };
    let k2 = F2SnapKey {
        curcid: 2,
        ..k1.clone()
    };
    assert!(snap_key_matches(Some(&k1), &k1, 2, 0));
    assert!(!snap_key_matches(Some(&k1), &k2, 2, 0));
}

#[test]
fn cache_util_and_vac_runs_engines() {
    let mut ridx = F2RowIndex::default();
    ridx.push(42, 0);
    ridx.push(42, 1);
    ridx.push_skipped(2);
    assert_eq!(ridx.newest(42), 1);
    assert_eq!(ridx.prev(1), 0);
    assert_eq!(ridx.prev(0), -1);

    assert!(granule_holds_all_tids(
        (1u64 << 16) | 1,
        (1u64 << 16) | 3,
        3
    ));
    let mut seen = [0u64; 5];
    mark_dense_vblock_seen((2u64 << 16) | 1, (2u64 << 16) | 3, 2, &mut seen);
    assert_eq!(seen[0], 0b111);

    let mut ob = F2OrphanBatch::new(1);
    assert!(ob.take(100));
    assert!(!ob.take(101));
    assert!(ob.deferred);

    assert_ne!(vm_clear_ranges_stripe_mask(&[(0, 10)]), 0);
    let batches = vm_clear_ranges_page_batches(&[(0, 3)]);
    assert_eq!(batches.len(), 1);

    let ev = classify_alter_index_opt("maintenance_work_mem", Some("64MB"), false);
    assert!(ev.is_maint || ev.sets_rebind || ev.sets_def || ev.track_changes_lock >= 0);

    let mut key = [0xFFu8; SIFT_VAC_BOUND_BYTES];
    key[SIFT_VAC_BOUND_BYTES - 1] = 0xFE;
    assert!(increment_bound_key(&mut key));
    assert_eq!(key[SIFT_VAC_BOUND_BYTES - 1], 0xFF);

    let a = VacSortKey {
        xid: 5,
        gen_id: 1,
        part_xid: 5,
        part_gen: 1,
        lo: [0; SIFT_VAC_BOUND_BYTES],
    };
    let b = VacSortKey { xid: 6, ..a };
    assert!(a.cmp_order(&b, false).is_lt());
    let n = StrayRangeNode::cover(
        StrayRangeNode {
            lo: [1; SIFT_VAC_BOUND_BYTES],
            hi: [3; SIFT_VAC_BOUND_BYTES],
            live: true,
        },
        StrayRangeNode {
            lo: [2; SIFT_VAC_BOUND_BYTES],
            hi: [4; SIFT_VAC_BOUND_BYTES],
            live: true,
        },
    );
    assert!(n.overlaps(Some((
        &[2; SIFT_VAC_BOUND_BYTES],
        &[5; SIFT_VAC_BOUND_BYTES]
    ))));

    let mut bm = F2ValidateBitmap::new(10, 4096);
    bm.mark(2, 3, 0);
    assert!(bm.is_set(2, 3, 0));
    bm.clear();
    assert!(!bm.is_set(2, 3, 0));

    let mut q = F2ParImageQueue::default();
    q.push(100, 2, 0x1000);
    let aborted = q.on_subxact(false, 2, 1);
    assert_eq!(aborted, vec![0x1000]);
    assert_eq!(q.take_rel(100), None);

    assert!(tags_has_wide_blob(&[0, SIFT_COLTAG_WIDE_BLOB, 1]));
    assert_eq!(sel_popcount(&[0b1101u64], 4), 3);

    let mut pr = F2PathReadyRegistry::default();
    pr.insert(0x2000, 7);
    assert!(pr.contains(0x2000, 7));
    pr.drop_store(0x2000);
    assert!(!pr.contains(0x2000, 7));
}

#[test]
fn f2_vac_orch_and_vm_plan_engines() {
    assert!(xid_precedes(10, 20));
    assert!(xid_follows(20, 10));
    assert_eq!(xid_newest(10, 20), 20);
    assert_eq!(vm_horizon_xid(50, 100), 50);
    let _ = vm_stripe(42);

    assert!(stage_window_should_flush(1, true, 90, 0, 20, 0, 100, 1000));
    assert!(!stage_window_should_flush(
        1, false, 90, 0, 20, 0, 100, 1000
    ));
    assert!(vac_relstats_dirty(
        10, 5.0, 1, 1, 10, 11, 5.0, 1, 1, true, 10, 0, false
    ));
    assert!(!vac_relstats_dirty(
        10, 5.0, 1, 1, 10, 10, 5.0, 1, 1, true, 10, 0, false
    ));
    assert!(dv_xmax_removable(5, 10, |_| true));
    assert!(!dv_xmax_removable(15, 10, |_| true));

    let mut held = vec![(0, 30u64), (1, 10u64), (2, 10u64)];
    sort_parts_by_held(&mut held);
    assert_eq!(held, vec![(1, 10), (2, 10), (0, 30)]);

    let dead = select_granule_dead_rows(
        4,
        false,
        false,
        false,
        &[1, 3],
        &[5, 25],
        &[4, 4, 7, 4],
        10,
        |x| x == 5,
        |x| x == 7,
    );
    assert_eq!(dead, vec![1, 2]);
    assert!(vac_should_flush_l0(
        true, false, false, false, true, 2048, 2048
    ));
    assert!(!vac_should_flush_l0(
        true, false, false, false, true, 100, 2048
    ));

    struct MockStage {
        pages_left: usize,
        items_left: usize,
        flushed: usize,
        ended: bool,
    }
    impl F2VacStageHost for MockStage {
        type Err = ();
        fn stage_preflight(&mut self) -> Result<i32, ()> {
            Ok(2)
        }
        fn stage_classify_next(&mut self, metas: &mut Vec<VacStagePartMeta>) -> Result<bool, ()> {
            metas.clear();
            if self.pages_left == 0 {
                return Ok(false);
            }
            self.pages_left -= 1;
            metas.push(VacStagePartMeta {
                level: 0,
                flags: SIFT_PART_FLAG_UNFROZEN,
                has_dv: false,
                needs_compact: true,
            });
            Ok(true)
        }
        fn stage_classify_apply(
            &mut self,
            _keep: &[bool],
            _maint: bool,
            _compat: bool,
            _finish: bool,
        ) -> Result<u32, ()> {
            Ok(1)
        }
        fn stage_batch_begin(&mut self) -> Result<(u64, u64), ()> {
            Ok((100, 1000))
        }
        fn stage_ord_next(&mut self) -> Result<Option<VacStageItemMeta>, ()> {
            if self.items_left == 0 {
                return Ok(None);
            }
            self.items_left -= 1;
            Ok(Some(VacStageItemMeta {
                same_gen: true,
                nbytes: 60,
                part_mem: 100,
            }))
        }
        fn stage_grp_write(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn stage_flush_window(
            &mut self,
            _bytes: u64,
            _count: i32,
            rem: &mut u64,
            _final_win: bool,
        ) -> Result<(), ()> {
            self.flushed += 1;
            *rem = rem.saturating_sub(10);
            Ok(())
        }
        fn stage_batch_publish(
            &mut self,
            left: &mut u64,
            rem: u64,
            plan: &mut bool,
        ) -> Result<(), ()> {
            *left = rem;
            *plan = true;
            Ok(())
        }
        fn stage_batch_end(&mut self) -> Result<i32, ()> {
            self.ended = true;
            Ok(0)
        }
    }
    let mut ms = MockStage {
        pages_left: 1,
        items_left: 2,
        flushed: 0,
        ended: false,
    };
    let (mut left, mut plan, mut def) = (100u64, false, false);
    assert!(run_vac_stage(&mut ms, &mut left, &mut plan, &mut def).unwrap());
    assert_eq!(ms.flushed, 2);
    assert!(ms.ended);
    assert!(plan);
    assert!(!def);
    assert_eq!(left, 80);
    let _ = SIFT_PART_FLAG_PACKED_SLOT;

    struct MockSettle {
        locked: bool,
        unlocked: bool,
        compact_called: bool,
    }
    impl F2VacSettleHost for MockSettle {
        type Err = ();
        fn settle_delay(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn settle_try_stage(
            &mut self,
            _: &mut u64,
            _: &mut bool,
            _: &mut bool,
        ) -> Result<bool, ()> {
            Ok(false)
        }
        fn settle_lock(&mut self) -> Result<(), ()> {
            self.locked = true;
            Ok(())
        }
        fn settle_unlock(&mut self) -> Result<(), ()> {
            self.unlocked = true;
            Ok(())
        }
        fn settle_cmp_planned(&mut self, _: &mut u64) -> Result<(), ()> {
            Ok(())
        }
        fn settle_read_parts(&mut self) -> Result<Option<(bool, Vec<(u64, bool)>)>, ()> {
            Ok(Some((false, vec![(1, true), (2, false)])))
        }
        fn settle_seal_and_compact(
            &mut self,
            noncompact: &[u64],
            compact: &[u64],
            _cd: bool,
            _left: &mut u64,
        ) -> Result<(), ()> {
            assert_eq!(noncompact, &[2]);
            assert_eq!(compact, &[1]);
            self.compact_called = true;
            Ok(())
        }
        fn settle_pace_pay(&mut self) -> Result<(), ()> {
            Ok(())
        }
    }
    let mut mset = MockSettle {
        locked: false,
        unlocked: false,
        compact_called: false,
    };
    let mut l2 = 50u64;
    assert!(!run_vac_settle(&mut mset, false, &mut l2).unwrap());
    assert!(mset.locked && mset.unlocked && mset.compact_called);

    struct MockFull {
        settled_order: Vec<i32>,
        read_ended: bool,
        finied: bool,
    }
    impl F2VacFullHost for MockFull {
        type Err = ();
        fn vac_begin(&mut self) -> Result<VacRunInit, ()> {
            Ok(VacRunInit {
                nparts: 2,
                old_fx: 100,
                rewrite_budget: 500,
                use_window: false,
                skip_indexes: false,
            })
        }
        fn vac_step_spent(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn vac_collect_part(&mut self, _part_idx: i32) -> Result<(), ()> {
            Ok(())
        }
        fn vac_flush_orphans(&mut self) -> Result<(bool, bool), ()> {
            Ok((false, false))
        }
        fn vac_part_oldest(&mut self, part_idx: i32) -> Result<u64, ()> {
            Ok(if part_idx == 0 { 90 } else { 40 })
        }
        fn vac_settle_window(&mut self, _: &[i32]) -> Result<Option<Vec<bool>>, ()> {
            Ok(None)
        }
        fn vac_settle_one(&mut self, part_idx: i32, _rl: &mut u64) -> Result<bool, ()> {
            self.settled_order.push(part_idx);
            Ok(false)
        }
        fn vac_progress_vacuumed(&mut self, _: i32, _: i32) -> Result<(), ()> {
            Ok(())
        }
        fn vac_checkpoint(&mut self, _: u64) -> Result<(), ()> {
            Ok(())
        }
        fn vac_say_deferred(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn vac_post_settle(&mut self, _: bool, _: bool) -> Result<bool, ()> {
            Ok(false)
        }
        fn vac_read_end(&mut self) -> Result<(), ()> {
            self.read_ended = true;
            Ok(())
        }
        fn vac_truncate_report(&mut self, _: bool) -> Result<bool, ()> {
            Ok(true)
        }
        fn vac_fini(&mut self, vok: bool) -> Result<(), ()> {
            assert!(vok);
            self.finied = true;
            Ok(())
        }
    }
    let mut mf = MockFull {
        settled_order: Vec::new(),
        read_ended: false,
        finied: false,
    };
    run_vac_full(&mut mf).unwrap();
    assert_eq!(mf.settled_order, vec![1, 0]);
    assert!(mf.read_ended && mf.finied);
}
