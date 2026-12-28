//! Comprehensive unit tests for safe `#![forbid(unsafe_code)]` column-delta,
//! lock, VM, vacuum, and scan modules in `sift-table-f2`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET};
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::chain;
use sift_table_f2::col_delta::chain::DirAddMode;
use sift_table_f2::col_delta::chain::McGenTracker;
use sift_table_f2::col_delta::chain::PlacedRow;
use sift_table_f2::col_delta::chain::SIFT_CDENT_FLAG_NOOP;
use sift_table_f2::col_delta::chain::SIFT_CDENT_FLAG_SUBXID;
use sift_table_f2::col_delta::chain::SIFT_CDLA_DIRTY_SCOPE;
use sift_table_f2::col_delta::chain::SIFT_CDLA_DIRTY_TIME0;
use sift_table_f2::col_delta::chain::SIFT_CDLA_INDEXED_DIR;
use sift_table_f2::col_delta::chain::SIFT_CDLA_TID_ONLY;
use sift_table_f2::col_delta::chain::SIFT_CDPG_LEAVES;
use sift_table_f2::col_delta::chain::SIFT_CDPG_SEALED;
use sift_table_f2::col_delta::chain::SIFT_XL_CDDIR_DIRTY_SC;
use sift_table_f2::col_delta::chain::SIFT_XL_CDDIR_DIRTY_T0;
use sift_table_f2::col_delta::chain::SIFT_XL_CDDIR_LEAVES;
use sift_table_f2::col_delta::chain::TidRemapMap;
use sift_table_f2::col_delta::chain::TrailPageMeta;
use sift_table_f2::col_delta::dir_cov::{
    self, COL_DELTA_PAGE_HDR_SIZE, COV_HDR_SIZE, CdCoverage, CovHdr, DIR_ENTRY_SIZE, DIR_HDR_SIZE,
    DirHdr, ENTRY_HDR_SIZE, PAGE_DATA_OFF, SIFT_CDCOV_MAGIC, SIFT_CDDIR_HAS_COV, SIFT_CDDIR_VER_V2,
    SIFT_PAR_CDVIEW_MAGIC,
};
use sift_table_f2::col_delta::{
    EpqAckLast, EpqState, FoldIdxState, FoldWinProbe, ForeignEntryHdr, ForeignKey, ForeignRun,
    WatchDecideEntryArgs, WatchEntryAction, WatchMatchesFieldsArgs, finalize_gran_col_digests,
    lru_remove, lru_touch, merge_runs_tail, retain_runs_in_place, scan_matching_runs,
    walk_reverse_check_data_blk, watch_compute_head_seen, watch_decide_entry, watch_matches_fields,
    watch_same_page_bytes,
};
use sift_table_f2::lock::mxid::{
    self, HoldAddOutcome, MX_STATUS_FOR_KEY_SHARE, MX_STATUS_FOR_NO_KEY_UPDATE,
    MX_STATUS_FOR_UPDATE, PG_ACCESS_EXCLUSIVE_LOCK, PG_ACCESS_SHARE_LOCK, PgMxMember,
    XID_COMMITTED, XID_RUNNING, XidAskBuf,
};
use sift_table_f2::lock::spill::{
    self, SIFT_ROWLOCK_SPILL_CAP, TouchedSpillRec, esc_allow_rel_whole, esc_eff_caps,
    pick_min_spill_cursor, sort_dedup_spill_recs,
};
use sift_table_f2::lock::touched::{TouchedCore, VecTouchedStorage};
use sift_table_f2::lock::{
    LockTupleMode, RowLockEntry, RowLockKey, SIFT_ESC_PART_ALL, SIFT_ROWLOCK_COL_DELTA,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_SPECULATIVE, SIFT_ROWLOCK_STAGED_INSERT,
    rowlock_dirty_probe_entry, rowlock_peek_entry, rowlock_range_bounds, rowlock_stage_range,
};
use sift_table_f2::scan::tbl_f2_fetch_cost;
use sift_table_f2::vacuum::tbl_vacuum_tid_limit;
use sift_table_f2::vm::recycle::{
    ActiveResvTracker, ShmVblkRelPool, vm_recycle_compute_gaps, vm_recycle_hash64,
};
use sift_table_f2::vm::state::{
    VmClearRange, VmClearTracker, VmCountsStoredArgs, vm_counts_stored, vm_merge_ranges,
    vm_orphan_hash,
};

fn make_raw_delta_rec(part_gen: u64, granule_id: u32, rec_bytes: u16) -> Vec<u8> {
    let mut rec = vec![0u8; rec_bytes as usize];
    rec[0..8].copy_from_slice(&part_gen.to_le_bytes());
    rec[8..12].copy_from_slice(&granule_id.to_le_bytes());
    rec[20..22].copy_from_slice(&rec_bytes.to_le_bytes());
    rec
}

fn make_v2_dir_page() -> Vec<u8> {
    let mut page = vec![0u8; SIFT_RS_BLCKSZ];
    let hdr = DirHdr {
        magic: 0x4344_4452,
        version: SIFT_CDDIR_VER_V2,
        flags: SIFT_CDDIR_HAS_COV,
        crc32c: 0,
        part_id: 7,
        nentries: 0,
        total_delta_pages: 0,
        next_dir_blk: u32::MAX,
        chain_mask: 0,
        min_xid: 0,
        max_xid: 0,
    };
    hdr.encode_le(&mut page[PAGE_DATA_OFF..PAGE_DATA_OFF + DIR_HDR_SIZE]);
    let ch = CovHdr {
        magic: SIFT_CDCOV_MAGIC,
        ncov: 0,
        cov_crc: 0,
        flags: 0,
    };
    ch.encode_le(
        &mut page[PAGE_DATA_OFF + DIR_HDR_SIZE..PAGE_DATA_OFF + DIR_HDR_SIZE + COV_HDR_SIZE],
    );
    dir_cov::page_set_used(&mut page, DIR_HDR_SIZE + COV_HDR_SIZE);
    page
}

#[test]
fn dir_cov_v2_page_lifecycle_and_pruning() {
    let mut page = make_v2_dir_page();
    assert!(dir_cov::page_is_v2(&page));
    assert!(dir_cov::cov_page_check(&page).is_ok());
    assert!(dir_cov::cov_page_room(&page, 1, 2));

    let ent = vec![0u8; DIR_ENTRY_SIZE];
    let mut cov_bytes = vec![0u8; 2 * 24];
    CdCoverage {
        part_gen: 10,
        word_no: 0,
        page_ordinal: 0,
        flags: 0,
        granules: (1u64 << 3) | (1u64 << 5),
    }
    .encode_le(&mut cov_bytes[0..24]);
    CdCoverage {
        part_gen: 10,
        word_no: 0,
        page_ordinal: 0,
        flags: 0,
        granules: 1u64 << 7,
    }
    .encode_le(&mut cov_bytes[24..48]);

    assert!(dir_cov::cov_page_append(
        &mut page, &ent, 1, &cov_bytes, 2, 100, 120
    ));
    assert!(dir_cov::cov_page_check(&page).is_ok());

    // Widen last entry with two raw records (granule 65 -> word 1, granule 4 -> word 0).
    let mut batch = make_raw_delta_rec(10, 4, ENTRY_HDR_SIZE as u16);
    batch.extend(make_raw_delta_rec(10, 65, ENTRY_HDR_SIZE as u16));
    assert!(dir_cov::cov_can_widen_last(&page, &batch));
    assert!(dir_cov::cov_page_widen_last(&mut page, &batch));
    assert!(dir_cov::cov_page_check(&page).is_ok());

    // Extract coverage from raw data page.
    let mut data_page = vec![0u8; SIFT_RS_BLCKSZ];
    let first = PAGE_DATA_OFF + COL_DELTA_PAGE_HDR_SIZE;
    data_page[first..first + batch.len()].copy_from_slice(&batch);
    dir_cov::page_set_used(&mut data_page, COL_DELTA_PAGE_HDR_SIZE + batch.len());
    let mut extracted = [CdCoverage::default(); 8];
    let n = dir_cov::cov_extract_page(&data_page, 2, &mut extracted);
    assert_eq!(n, 2);
    assert!(dir_cov::cov_granule_dirty(&extracted[..n], 10, 4));
    assert!(dir_cov::cov_granule_dirty(&extracted[..n], 10, 65));
    assert!(!dir_cov::cov_granule_dirty(&extracted[..n], 10, 66));

    let mut wanted = [0u8; 4];
    let marked = dir_cov::cov_mark_pages(&extracted[..n], 10, true, 64, 70, &mut wanted);
    assert_eq!(marked, 1);
    assert_eq!(wanted, [0, 0, 1, 0]);

    // Corrupt CRC fails check.
    let (ch_off, _) = dir_cov::cov_page_offsets(&page).unwrap();
    page[ch_off + 8] ^= 0xFF;
    assert!(dir_cov::cov_page_check(&page).is_err());

    // Parallel view header round-trip & magic validation.
    let par_hdr = dir_cov::par_cdview_encode_hdr(3, 5, true);
    let layout = dir_cov::par_cdview_decode_hdr(&par_hdr).unwrap();
    assert_eq!(layout.nentries, 3);
    assert_eq!(layout.ncov, 5);
    assert!(layout.cov_complete);
    assert_eq!(layout.cov_off, 16 + 3 * DIR_ENTRY_SIZE);
    let mut bad_hdr = par_hdr;
    bad_hdr[0] ^= 1;
    assert_ne!(dir_cov::par_cdview_decode_hdr(&bad_hdr), Ok(layout));
    assert_eq!(SIFT_PAR_CDVIEW_MAGIC, 0x4344_5632);
}

#[test]
fn epq_watch_fold_idx_and_foreign_algorithms() {
    let loc = RelFileLocator::new(1663, 1, 100);
    let mut epq = EpqState::new();
    let seen = EpqAckLast {
        found: true,
        xid: 50,
        cid: 2,
    };
    assert!(epq.record(loc, 99, 1, seen));
    assert!(epq.matches(loc, 99, 1, seen));
    let s1 = epq.alloc_scope();
    let prev = epq.enter_scope(s1);
    assert_eq!(epq.current_scope(), s1);
    assert!(!epq.matches(loc, 99, 1, seen));
    assert!(!epq.record(loc, 99, 1, seen));
    assert!(epq.matches(loc, 99, 1, seen));
    epq.leave_scope(s1, prev);
    assert_eq!(epq.current_scope(), 0);
    assert!(epq.matches(loc, 99, 1, seen));
    epq.reset_xact();
    assert!(!epq.matches(loc, 99, 1, seen));

    // Watch head checksum & entry decisions.
    let mut pg = vec![0u8; SIFT_RS_BLCKSZ];
    let gen_off = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;
    pg[gen_off..gen_off + 8].copy_from_slice(&42u64.to_le_bytes());
    let d_off = SIFT_PAGE_DATA_OFFSET as usize;
    pg[d_off + 12..d_off + 16].copy_from_slice(&7u32.to_le_bytes());
    pg[d_off + 18..d_off + 20].copy_from_slice(&3u16.to_le_bytes());
    pg[d_off + 64..d_off + 72].copy_from_slice(b"deltadat");
    dir_cov::page_set_used(&mut pg, 72);
    let head = watch_compute_head_seen(&pg, 72).unwrap();
    assert!(watch_same_page_bytes(&head, &pg));
    pg[d_off + 65] ^= 1;
    assert!(!watch_same_page_bytes(&head, &pg));
    assert!(watch_matches_fields(WatchMatchesFieldsArgs {
        w_npages: 3,
        w_manifest_blk: 1,
        w_manifest_gen: 2,
        w_tail_blk: 4,
        w_delta_head_blkno: 5,
        manifest_blk: 1,
        manifest_gen: 2,
        tail_blk: 4,
        delta_head_blkno: 5,
        npages: 3
    }));
    assert_eq!(
        watch_decide_entry(WatchDecideEntryArgs {
            i: 0,
            watch_npages: 1,
            watch_blk: 10,
            anchor_npages: 3,
            entry_blkno: 10,
            entry_part_gen: 5,
            entry_attnum_bloom: 0xFF,
            entry_wanted: false,
            prune_present: true,
            prune_part_gen: 5,
            prev_blk: u32::MAX
        }),
        WatchEntryAction::ReadHead
    );
    assert_eq!(
        watch_decide_entry(WatchDecideEntryArgs {
            i: 1,
            watch_npages: 1,
            watch_blk: 10,
            anchor_npages: 3,
            entry_blkno: 11,
            entry_part_gen: 5,
            entry_attnum_bloom: 0xAB,
            entry_wanted: false,
            prune_present: true,
            prune_part_gen: 5,
            prev_blk: 10
        }),
        WatchEntryAction::Skip {
            add_skipped_bloom: 0xAB
        }
    );
    assert_eq!(
        watch_decide_entry(WatchDecideEntryArgs {
            i: 2,
            watch_npages: 1,
            watch_blk: 10,
            anchor_npages: 3,
            entry_blkno: 12,
            entry_part_gen: 5,
            entry_attnum_bloom: 0xAB,
            entry_wanted: false,
            prune_present: true,
            prune_part_gen: 5,
            prev_blk: 11
        }),
        WatchEntryAction::ReadNew {
            expected_depth: 3,
            expected_prev: 11
        }
    );
    assert!(walk_reverse_check_data_blk(true, 12, 12));
    assert!(!walk_reverse_check_data_blk(true, 12, 13));

    // FoldIdx & granule digest finalization.
    let mut fidx = FoldIdxState::new(&[10, 20], 4);
    fidx.add(0, 1, 65, 10, 3, 4);
    assert!(fidx.has_part(0));
    assert!(!fidx.has_part(1));
    assert!(fidx.bit_test(65));
    assert!(fidx.page_hits(0, 1, 2, 4));
    assert_eq!(
        fidx.win_probe(0, 3, false, true),
        FoldWinProbe::Miss { win_hi: 4 }
    );
    fidx.win_set(true, 0, 3, 4, false);
    assert_eq!(fidx.win_probe(0, 3, false, false), FoldWinProbe::Hit);

    let mut cols = vec![(5i16, 0u64, 0u64), (2i16, 0u64, 0u64)];
    let (h0, h1) = finalize_gran_col_digests(
        &mut cols,
        |c| {
            c.1 = 0;
            c.2 = 0;
            (c.1, c.2)
        },
        |c| c.0,
    );
    assert_eq!((h0, h1), (1, 0));
    assert_eq!(cols[0].0, 2);
    assert_eq!(cols[1].0, 5);

    // Foreign runs coalescing, tail merge, newest-first scan, and LRU.
    let h1 = ForeignEntryHdr {
        part_gen: 10,
        granule_id: 0,
        tid_blk: 1,
        tid_off: 1,
        row_ordinal: 0,
        xmin: 60,
        cid: 1,
        ..ForeignEntryHdr::default()
    };
    let h2 = ForeignEntryHdr {
        tid_off: 2,
        row_ordinal: 1,
        ..h1
    };
    let mut r1 = ForeignRun::new_single(&h1, 0);
    assert!(r1.continues(&h2, 1));
    let span = r1.extend_with(&h2);
    assert_eq!(span, 2);
    let h3 = ForeignEntryHdr {
        tid_off: 2,
        row_ordinal: 1,
        xmin: 70,
        cid: 2,
        ..h1
    };
    let mut runs = vec![r1, ForeignRun::new_single(&h3, 2)];
    merge_runs_tail(&mut runs, 1);
    let scanned = scan_matching_runs(&runs, span, h2.tid());
    assert_eq!(scanned.as_slice().len(), 2);
    assert_eq!(scanned.as_slice()[0].xmin, 70);
    assert_eq!(scanned.as_slice()[1].xmin, 60);
    let kept = retain_runs_in_place(&mut runs, |r| r.xmin >= 70);
    assert_eq!(kept, 1);

    let fk1 = ForeignKey {
        part_id: 1,
        part_gen: 1,
        loc,
        granule: 0,
    };
    let fk2 = ForeignKey { granule: 1, ..fk1 };
    let mut lru = Vec::new();
    lru_touch(&mut lru, fk1);
    lru_touch(&mut lru, fk2);
    lru_touch(&mut lru, fk1);
    assert_eq!(lru, vec![fk2, fk1]);
    lru_remove(&mut lru, fk2);
    assert_eq!(lru, vec![fk1]);
}

#[test]
fn pinned_index_delta_chain_uses_one_eighth_of_partition_pages() {
    let page = SIFT_RS_BLCKSZ as u64;
    for (pages, limit, expected) in [
        (0, 512, 32),
        (1151, 512, 143),
        (1152, 512, 144),
        (4096, 64, 64),
    ] {
        assert_eq!(chain::index_max_pages(pages * page, limit), expected);
    }
}

#[test]
fn chain_ops_trail_placement_and_trackers() {
    let upd = chain::cddir_apply_tail_anchor(chain::CddirApplyTailAnchorArgs {
        cur_flags: SIFT_CDLA_TID_ONLY,
        cur_min_xid: 500,
        cur_max_xid: 600,
        dblk: 42,
        ntot: 12,
        rec_flags: SIFT_XL_CDDIR_DIRTY_T0 | SIFT_XL_CDDIR_DIRTY_SC | SIFT_XL_CDDIR_LEAVES,
        rec_min_xid: 400,
        rec_max_xid: 700,
    });
    assert_eq!(upd.delta_head_blkno, 42);
    assert_eq!(upd.npages, 12);
    assert_eq!(
        upd.flags,
        SIFT_CDLA_INDEXED_DIR | SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_SCOPE
    );
    assert_eq!((upd.min_xid, upd.max_xid), (400, 700));
    assert_eq!(chain::cddir_entry_flags_of_batch(0, 0), 1);
    assert_eq!(chain::cddir_entry_flags_of_batch(0, SIFT_CDPG_LEAVES), 0);
    assert_eq!(
        chain::cddir_plan_add_mode(true, false, 10),
        DirAddMode::UnpublishedInPlace
    );
    assert_eq!(
        chain::cddir_plan_add_mode(false, false, 10),
        DirAddMode::PublishedTailInPlace
    );
    assert_eq!(
        chain::cddir_plan_add_mode(false, true, 10),
        DirAddMode::PublishedCow
    );
    assert_eq!(chain::cddir_cow_xid_bounds(20, 90, 30, 50), (20, 90));
    assert_eq!(chain::cd_page_append_room(SIFT_CDPG_SEALED, 100), 0);
    assert!(chain::cd_page_append_room(0, 100) > 0);
    assert!(chain::disk_new_page_use_data_alloc(true, 1024, 5, false));
    assert!(!chain::disk_new_page_use_data_alloc(false, 1024, 99, false));
    assert_eq!(
        chain::view_tail_find_index(&[10, 20, 30], Some(1), 20),
        Some(1)
    );
    assert_eq!(
        chain::view_tail_find_index(&[10, 20, 30], Some(0), 30),
        Some(2)
    );

    let mut blks = [5u32, 2, 5, 1, 2];
    let n = chain::sort_dedup_u32(&mut blks);
    assert_eq!(&blks[..n], &[1, 2, 5]);

    let pre = [
        TrailPageMeta {
            blk: 10,
            first_seq: 0,
            nrecords: 4,
        },
        TrailPageMeta {
            blk: 11,
            first_seq: 4,
            nrecords: 3,
        },
    ];
    assert!(chain::trail_prefix_blocks_match(&[10, 11, 12], &pre));
    assert!(!chain::trail_prefix_blocks_match(&[10, 99, 12], &pre));
    assert!(chain::trail_prefix_head_matches(77, 3, 77, 5));
    assert!(!chain::trail_prefix_head_matches(77, 3, 78, 5));
    assert!(chain::trail_should_shrink(8, 7));
    assert!(!chain::trail_should_shrink(16, 15));
    assert!(chain::replace_segment_release_valid(2, 2, 1, 99, 99));
    assert!(!chain::replace_segment_release_valid(2, 2, 1, 99, 100));

    let want = [10u64, 20, 30];
    let mut placed = [
        PlacedRow {
            tid: 30,
            part_gen: 2,
            granule_id: 1,
            row: 5,
        },
        PlacedRow {
            tid: 10,
            part_gen: 1,
            granule_id: 0,
            row: 2,
        },
    ];
    let (dup, resolved) = chain::resolve_placed_rows(&want, &mut placed);
    assert!(!dup);
    assert_eq!(resolved[0].unwrap().row, 2);
    assert!(resolved[1].is_none());
    assert_eq!(resolved[2].unwrap().row, 5);

    let mut dup_placed = [placed[0], placed[0]];
    let (dup2, _) = chain::resolve_placed_rows(&want, &mut dup_placed);
    assert!(dup2);
    assert!(chain::all_gens_present_sorted(&[2, 5], &[1, 2, 3, 5, 9]));
    assert!(!chain::all_gens_present_sorted(&[2, 6], &[1, 2, 3, 5, 9]));

    let mut remap = TidRemapMap::new();
    assert_eq!(remap.resolve(100), 100);
    remap.record(100, 200);
    assert_eq!(remap.resolve(100), 200);
    assert_eq!(chain::fallback_split_point(0, 4, 2, |i| i != 2), 1);
    assert_eq!(
        chain::stage_plan_record_flags(0, 2, 0),
        SIFT_CDENT_FLAG_SUBXID | SIFT_CDENT_FLAG_NOOP
    );
    assert!(chain::partition_gens_cover_all(&[1, 2, 3], &[2, 3]));
    assert!(!chain::partition_gens_cover_all(&[1, 2], &[2, 3]));

    let mut tracker = McGenTracker::new();
    assert!(tracker.find_and_bump(5, 1).is_none());
    let _ = tracker.get_or_insert(5, 1, || 101u32);
    assert_eq!(tracker.find_and_bump(5, 9).copied(), Some(101));
    assert_eq!(tracker.as_slice(), &[(5, 101, 9)]);
}

#[test]
fn lock_mxid_spill_touched_and_vm_core() {
    let loc = RelFileLocator::new(1663, 2, 55);
    let key = RowLockKey::new(loc, 42);
    let mut entry = RowLockEntry::for_key(key);

    assert_eq!(mxid::lock_2pc_mode(0), PG_ACCESS_SHARE_LOCK);
    assert_eq!(mxid::lock_2pc_mode(3), PG_ACCESS_EXCLUSIVE_LOCK);
    assert_eq!(mxid::mx_status_of(2), MX_STATUS_FOR_NO_KEY_UPDATE);

    let mut ask = XidAskBuf::default();
    assert!(ask.ask_running(200, |x| x == 100));
    assert!(ask.must_ask());
    ask.xid[0] = 200;
    ask.state[0] = XID_COMMITTED;
    ask.n = 1;
    assert!(ask.committed(200));
    assert!(!ask.ask_running(200, |x| x == 100));

    let members = [
        PgMxMember {
            xid: 100,
            status: MX_STATUS_FOR_KEY_SHARE,
        },
        PgMxMember {
            xid: 300,
            status: MX_STATUS_FOR_UPDATE,
        },
    ];
    assert!(mxid::mx_live(&members, &[true, false], false, |x| x == 100));
    assert!(!mxid::mx_live(&members, &[true, false], true, |x| x == 100));
    assert_eq!(mxid::mx_held_mode(&members, |x| x == 100), 0);
    let mut filtered = [PgMxMember::default(); 3];
    let (above, wn) = mxid::mx_lower_filter(&members, 300, 1, &mut filtered);
    assert!(above);
    assert_eq!(wn, 2);

    assert_eq!(
        mxid::hold_add(&mut entry, 1, 100, 1, &mut ask, &[], 0, 0, 0, |x| x == 100),
        HoldAddOutcome::Added
    );
    assert_eq!(mxid::hold_held_mode(&entry, |x| x == 100), 1);
    ask.xid[1] = 201;
    ask.state[1] = XID_RUNNING;
    ask.n = 2;
    assert_eq!(
        mxid::hold_add(&mut entry, 1, 201, 1, &mut ask, &[], 0, 0, 0, |x| x == 100),
        HoldAddOutcome::Added
    );
    assert_eq!(
        mxid::hold_conflict(&mut entry, 3, &[], &[], Some(&mut ask), |x| x == 100),
        201
    );

    // Tier1 spec/peek/dirty helpers.
    let mut e2 = RowLockEntry::for_key(key);
    assert!(rowlock_stage_range(
        &mut e2,
        100,
        rowlock_range_bounds(1, 3)
    ));
    e2.flags |= SIFT_ROWLOCK_STAGED_INSERT;
    e2.updater_fxid = 100;
    assert!(rowlock_stage_range(
        &mut e2,
        100,
        rowlock_range_bounds(4, 6)
    ));
    assert_eq!(e2.updated_tid, rowlock_range_bounds(1, 6));
    e2.flags = SIFT_ROWLOCK_COL_DELTA;
    e2.updater_fxid = 88;
    e2.updater_cid = 3;
    let pk = rowlock_peek_entry(&e2);
    assert_eq!((pk.delta_xid, pk.delta_cid), (88, 3));
    e2.flags = SIFT_ROWLOCK_SPECULATIVE | SIFT_ROWLOCK_DELETED;
    e2.spec_token = 17;
    assert_eq!(rowlock_dirty_probe_entry(&e2), (17, 88));

    // Spill helpers.
    assert_eq!(
        esc_eff_caps(32_768, 32_768, 1, 16_384, -1),
        (SIFT_ROWLOCK_SPILL_CAP, SIFT_ROWLOCK_SPILL_CAP)
    );
    assert!(esc_allow_rel_whole(100, 1, false, false));
    let mut recs = [
        TouchedSpillRec {
            key: RowLockKey::new(loc, 9),
            part_id: 1,
            xid: 10,
            subxid: 1,
        },
        TouchedSpillRec {
            key: RowLockKey::new(loc, 5),
            part_id: 1,
            xid: 10,
            subxid: 1,
        },
        TouchedSpillRec {
            key: RowLockKey::new(loc, 9),
            part_id: 1,
            xid: 10,
            subxid: 2,
        },
    ];
    let uniq = sort_dedup_spill_recs(&mut recs);
    assert_eq!(uniq, 2);
    assert_eq!(
        pick_min_spill_cursor(&recs[..uniq], |_| false, |r| r),
        Some(0)
    );
    assert!(spill::spill_rec_matches(&recs[0], Some(loc), 1, 1));

    // TouchedCore past TOUCHED_INDEXED_AT (32) triggers hash index + swap-delete + subxact promote.
    let mut tc = TouchedCore::with_storage(VecTouchedStorage::default());
    for t in 0..40u64 {
        tc.insert_unchecked(TouchedSpillRec {
            key: RowLockKey::new(loc, t),
            part_id: if t < 5 { SIFT_ESC_PART_ALL } else { 1 },
            xid: 100,
            subxid: if t < 10 { 2 } else { 1 },
        })
        .unwrap();
    }
    assert_eq!(tc.ntouched, 40);
    assert_eq!(tc.nstaged, 5);
    assert!(tc.lookup(&RowLockKey::new(loc, 25), 100).is_some());
    let sub_indices = tc.collect_sub_of(loc, SIFT_ESC_PART_ALL, 2);
    assert_eq!(sub_indices.len(), 10);
    assert!(sub_indices.windows(2).all(|w| w[0] > w[1]));
    let mut staged_out = [0u64; 8];
    assert_eq!(tc.collect_staged_tids(loc, &mut staged_out), 5);
    let promoted = tc.promote_sub(2, 1);
    assert_eq!(promoted.len(), 10);
    let _ = tc.remove(0);
    assert_eq!(tc.ntouched, 39);
    tc.reset();
    assert_eq!(tc.ntouched, 0);

    // VM state, recycle pool, vacuum, and scan fetch cost.
    let mut ranges = [
        VmClearRange::new(10, 12),
        VmClearRange::new(1, 4),
        VmClearRange::new(5, 8),
    ];
    assert_eq!(vm_merge_ranges(&mut ranges), 2);
    assert_eq!(ranges[0], VmClearRange::new(1, 8));
    let mut vct = VmClearTracker::default();
    assert!(vct.record_locked(loc, 3));
    assert!(!vct.record_locked(loc, 3));
    assert!(!vct.batch_hit(loc, 10, 35));
    vct.batch_mark(35);
    assert!(vct.batch_hit(loc, 10, 35));
    assert_eq!(vct.take_release_snapshot(true).len(), 1);
    assert_ne!(vm_orphan_hash(2, 55), 0);
    assert!(vm_counts_stored(VmCountsStoredArgs {
        ro_compat_flags: 1,
        rocompat_table_vm: 1,
        state_flags: 3,
        cur_all_vis: 5,
        cur_all_frz: 2,
        cur_total: 10,
        enable_vm: true,
        counts: true,
        all_visible: 5,
        all_frozen: 2,
        total: 10,
        set_flags: 1,
        clear_flags: 4
    }));

    assert_ne!(vm_recycle_hash64(loc), 0);
    let mut pool = ShmVblkRelPool::default();
    pool.push_batch(0, &[VmClearRange::new(5, 10), VmClearRange::new(11, 15)]);
    assert_eq!(pool.nruns, 1);
    let (blk, take, tok) = pool.pop_lowest(3, 1);
    assert_eq!((blk, take), (5, 3));
    assert_eq!(pool.clamp_resv_floor(100), 5);
    pool.confirm_resv(tok);
    assert_eq!(pool.nresv, 0);
    let mut gap_count = 0usize;
    vm_recycle_compute_gaps(20, &[VmClearRange::new(5, 10)], Some(&pool), |g| {
        gap_count += g.len();
    });
    assert_eq!(gap_count, 2);
    let mut resv = ActiveResvTracker::default();
    resv.set(loc, 77);
    assert_eq!(resv.take_exit(), Some((loc, 77)));
    assert_eq!(tbl_vacuum_tid_limit(true, false, 0, 65_536, 1), 4);
    assert!(tbl_f2_fetch_cost(false, 100.0, 2, true, 10.0) > 0.0);
    let _ = LockTupleMode::Exclusive;
}

#[test]
fn fold_btree_spill_trail_disk_ops_page_ops_and_fold_engine() {
    use core::ffi::CStr;
    use sift_host::SiftError;
    use sift_table_f2::col_delta::disk;
    use sift_table_f2::col_delta::disk::init_v2_dir_page_payload;
    use sift_table_f2::col_delta::disk::promote_fits_v2;
    use sift_table_f2::col_delta::fold_btree::{FoldBTree, MemSpillBackend};
    use sift_table_f2::col_delta::fold_engine::{
        self, FoldSession, GcAction, GcPassHost, decide_gc_action, run_gc_pass,
    };
    use sift_table_f2::col_delta::page;
    use sift_table_f2::col_delta::trail::{TrailHost, TrailState};
    use sift_table_f2::col_delta::watch_exec::{WalkAnchor, cd_cell_digest, cd_record_cut};

    // 1. FoldBTree with aggressive spill (cap = 2 pages, > 600 keys triggers multiple splits + spill).
    let mut tree = FoldBTree::new(2, MemSpillBackend::default());
    for tid in 1..=650u64 {
        assert!(tree.want_add(tid).unwrap());
    }
    assert!(!tree.want_add(42).unwrap());
    assert!(tree.splits >= 2 && tree.searches > 650);
    let mut leaf = 0u32;
    let mut total_seen = 0usize;
    loop {
        let (keys, next) = tree.leaf_keys(leaf).unwrap();
        let mut placed: Vec<PlacedRow> = keys
            .iter()
            .map(|&t| PlacedRow {
                tid: t,
                part_gen: 7,
                granule_id: (t / 100) as u32,
                row: (t % 100) as u16,
            })
            .collect();
        assert!(!tree.leaf_apply_placed(leaf, &mut placed).unwrap());
        total_seen += keys.len();
        if next == 0 {
            break;
        }
        leaf = next;
    }
    assert_eq!(total_seen, 650);
    assert_eq!(tree.lookup_placed(321).unwrap(), Some((7, 3, 21)));
    assert_eq!(tree.lookup_placed(9999).unwrap(), None);

    // 2. TrailState open + prefix reuse.
    struct MockTrailHost {
        pages: Vec<(u32, Vec<u8>)>,
    }
    impl TrailHost for MockTrailHost {
        fn check_interrupts(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn read_and_check_page(
            &mut self,
            blk: u32,
            dst: &mut [u8],
        ) -> Result<Option<&'static CStr>, SiftError> {
            if let Some((_, p)) = self.pages.iter().find(|(b, _)| *b == blk) {
                dst.copy_from_slice(p);
                Ok(None)
            } else {
                Ok(Some(c"missing block"))
            }
        }
        fn check_link(&self, _page: &[u8], _depth: i32, _prev_blk: u32) -> Option<&'static CStr> {
            None
        }
    }
    let make_cd_pg = |gen_id: u64, prev: u32, nent: u16, min_xid: u64| {
        let mut p = vec![0u8; SIFT_RS_BLCKSZ];
        let goff = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;
        p[goff..goff + 8].copy_from_slice(&gen_id.to_le_bytes());
        let d = SIFT_PAGE_DATA_OFFSET as usize;
        p[d + 6..d + 8].copy_from_slice(&nent.to_le_bytes());
        p[d + 12..d + 16].copy_from_slice(&prev.to_le_bytes());
        p[d + 24..d + 32].copy_from_slice(&min_xid.to_le_bytes());
        p
    };
    let mut th = MockTrailHost {
        pages: vec![
            (10, make_cd_pg(100, u32::MAX, 4, 500)),
            (11, make_cd_pg(101, 10, 6, 450)),
        ],
    };
    let anc = WalkAnchor {
        magic: 0x4344_4C41,
        version: 1,
        npages: 2,
        delta_head_blkno: 11,
        flags: 0,
        pad: 0,
    };
    let mut t1 = TrailState::new(1);
    assert!(
        t1.finish_open(&mut th, anc, None, Vec::new(), None)
            .unwrap()
            .is_none()
    );
    assert_eq!(t1.nrecords, 10);
    assert_eq!(t1.min_xid, 450);
    let mut t2 = TrailState::new(1);
    assert!(
        t2.finish_open(&mut th, anc, None, Vec::new(), Some(&t1))
            .unwrap()
            .is_none()
    );
    assert!(t2.prefix_held);
    assert_eq!(t2.nrecords, 10);

    // 3. disk_ops, page_ops, watch_exec math, and fold_engine GC/density.
    assert!(promote_fits_v2(4, 10));
    let mut v2pg = vec![0u8; SIFT_RS_BLCKSZ];
    init_v2_dir_page_payload(&mut v2pg, u32::MAX, 0, 5);
    assert!(dir_cov::page_is_v2(&v2pg));
    assert!(dir_cov::cov_page_check(&v2pg).is_ok());
    let hm = page::decode_head_mask_page(&v2pg, true).unwrap();
    assert_eq!(hm.magic, 0x4344_4452);
    assert_eq!(page::time_col_flags_for_att(3, 3, 5), 1 << 2);
    assert_eq!(page::staged_pages_from_bytes(9000, 8000), 2);
    assert!(page::point_tail_cache_hit(page::PointTailCacheHitArgs {
        cacheable: true,
        cached_ver: 1,
        cached_gen: 2,
        cached_part_id: 3,
        cached_appends: 4,
        cached_tail_blk: 5,
        ver: 1,
        gen_id: 2,
        part_id: 3,
        appends: 4,
        tail_blk: 5
    }));
    assert_ne!(cd_cell_digest(1, 2, 3, 0, 999), 0);
    assert_eq!(
        cd_record_cut(&th.pages[0].1, SIFT_PAGE_DATA_OFFSET as usize + 64 + 32),
        (100u64 << 16) | 4
    );

    let (live, mut rank) = fold_engine::init_fold_density(&[(20, 4096, false), (10, 8192, true)]);
    fold_engine::record_fold_density(&live, &mut rank, 20, false, 128);
    fold_engine::record_fold_density(&live, &mut rank, 10, true, 64);
    assert_eq!(rank[0].remaps, 0);
    assert_eq!(rank[1].patches, 128);

    let mut sess = FoldSession::new(&[30, 10, 20], 4);
    sess.mark_leaf(2);
    sess.finalize_open(2, 10, 55, 6);
    assert_eq!(sess.delta_cut, (55u64 << 16) | 6);
    assert_eq!(decide_gc_action(0, 0, 0), GcAction::DropChain);
    assert_eq!(decide_gc_action(5, 100, 0), GcAction::ReplaceFull);
    assert_eq!(decide_gc_action(5, 0, 2), GcAction::ShrinkSegment);
    assert_eq!(decide_gc_action(5, 0, 0), GcAction::Noop);

    struct MockGcHost {
        pages_written: u64,
        dropped: bool,
    }
    impl GcPassHost for MockGcHost {
        fn try_lock_compact(&mut self) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn lock_change(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn unlock_both(&mut self) {}
        fn open_trail(&mut self) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn close_trail(&mut self) {}
        fn build_plan(&mut self) -> Result<(u32, u64, u32), SiftError> {
            Ok((0, 0, 3))
        }
        fn free_plan(&mut self) {}
        fn commit_drop_chain(&mut self) -> Result<(), SiftError> {
            self.dropped = true;
            self.pages_written += 2;
            Ok(())
        }
        fn replace_full(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn prepare_shrink_segment(&mut self) -> Result<Option<(i32, i32)>, SiftError> {
            Ok(None)
        }
        fn replace_shrunk(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn xlog_pages_written(&self) -> u64 {
            self.pages_written
        }
    }
    let mut mh = MockGcHost {
        pages_written: 10,
        dropped: false,
    };
    let (gone, bytes) = run_gc_pass(&mut mh).unwrap();
    assert!(gone && mh.dropped);
    assert_eq!(bytes, 2 * SIFT_RS_BLCKSZ as u64);
    let _ = disk::SIFT_XL_CDDIR_HAS_TAIL;
}
