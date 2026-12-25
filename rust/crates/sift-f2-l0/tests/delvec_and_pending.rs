#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_fsm::{FsmEngine, FsmHorizons, ShadowDiskLifecycle};
use sift_f2_wire::caps::{SIFT_F2_FMT_2_5, SiftAmKind};
use sift_host::{RelHandle, ShadowDisk};

use sift_f2_l0::{
    DelRouteDecision, DelVec, DvCursor, DvHeader, DvMark, INVALID_BLOCK_NO, INVALID_XID,
    MvccSnapshot, PendDelIndex, PendDelRec, SIFT_DV_COV_SIZE, SIFT_DV_DELTA_HDR_SIZE,
    SIFT_DV_DELTA_HDR32_SIZE, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_ALL_SETTLED,
    SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_FLAG_HAS_COV, SIFT_DV_FLAG_RLE_XMAX, SIFT_DV_FLAG_SINGLE_XMAX,
    SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC, SIFT_DV_VERSION_BASE, SIFT_DV_VERSION_V2, SIFT_DV_XMAX_SIZE,
    SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_REC_SIZE, SIFT_PEND_DEL_SETTLED,
    SlabDueState, StaticXidOracle, append_delta_tail, decide_del_route, del_slab_hits,
    evaluate_slab_due, fold_delta_tail, is_row_visible_dead, pack_tid, pd_decode, pd_encode,
    pd_read_chain, pd_unpair, pd_write_chain, read_delvec, retire_dv_extent,
    try_append_dv_delta_in_place, v2_coverage_granule_dirty, visible_pending_tids, write_dv_stream,
};

#[test]
fn dv20_base_v2_encodings_delta_tail_fold_and_visibility() {
    assert_eq!(SIFT_DV_HDR_SIZE, 72);
    assert_eq!(SIFT_DV_COV_SIZE, 16);
    assert_eq!(SIFT_DV_ENTRY_SIZE, 24);
    assert_eq!(SIFT_DV_XMAX_SIZE, 8);
    assert_eq!(SIFT_DV_DELTA_HDR_SIZE, 16);
    assert_eq!(SIFT_DV_DELTA_HDR32_SIZE, 20);
    assert_eq!(SIFT_PEND_DEL_HDR_SIZE, 32);
    assert_eq!(SIFT_PEND_DEL_REC_SIZE, 16);
    assert_eq!(SIFT_PEND_DEL_CAP, 507);

    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    oracle.commit(11);
    oracle.commit(12);
    oracle.abort(13);
    // xid 14 stays in progress

    // 5 granules:
    // g0 (100 rows): Array16 + SINGLE_XMAX (xid 10)
    // g1 (1000 rows): Bitmap (600 dead rows) + RLE_XMAX palette (3 deleters: 10, 11, 12)
    // g2 (64 rows): ALL_DEAD + settled (xmax = 0)
    // g3 (200 rows): clean initially -> touched via delta tail later!
    // g4 (200 rows): clean always -> v2 O(1) negative probe!
    let grows = vec![100u16, 1000, 64, 200, 200];
    let mut marks = Vec::new();
    for r in [2u16, 10, 50, 99] {
        marks.push(DvMark {
            granule: 0,
            row: r,
            xmax: 10,
            cmax: 1,
        });
    }
    for r in 0..600u16 {
        let xmax = match r % 3 {
            0 => 10,
            1 => 11,
            _ => 12,
        };
        marks.push(DvMark {
            granule: 1,
            row: r,
            xmax,
            cmax: 0,
        });
    }
    for r in 0..64u16 {
        marks.push(DvMark {
            granule: 2,
            row: r,
            xmax: INVALID_XID,
            cmax: 0,
        });
    }

    let base = DelVec::new(42, 1, 5);
    let dv = base
        .merge_marks(&marks, 1, &grows, &oracle)
        .expect("merge marks");
    assert_eq!(dv.ndead_total(), 4 + 600 + 64);

    // Round-trip v1.
    let base_bytes = dv.encode_base(&oracle).expect("encode v1");
    let base_hdr = DvHeader::decode(&base_bytes).unwrap();
    assert_eq!(base_hdr.magic, SIFT_DV_MAGIC);
    assert_eq!(base_hdr.version, SIFT_DV_VERSION_BASE);
    assert_eq!(base_hdr.flags & SIFT_DV_FLAG_HAS_COV, 0);
    assert_ne!(base_hdr.flags & SIFT_DV_FLAG_SINGLE_XMAX, 0);
    assert_ne!(base_hdr.flags & SIFT_DV_FLAG_RLE_XMAX, 0);
    assert_ne!(base_hdr.flags & SIFT_DV_FLAG_ALL_SETTLED, 0);
    let base_dec = DelVec::decode(&base_bytes, 42, 1, &grows, &oracle).expect("decode v1");
    assert_eq!(base_dec.gran, dv.gran);
    assert_eq!(v2_coverage_granule_dirty(&base_bytes, 4).unwrap(), None);

    // Round-trip v2 + O(1) negative granule probe.
    let mut v2_bytes = dv.encode_v2(&oracle).expect("encode v2");
    let v2_hdr = DvHeader::decode(&v2_bytes).unwrap();
    assert_eq!(v2_hdr.version, SIFT_DV_VERSION_V2);
    assert_ne!(v2_hdr.flags & SIFT_DV_FLAG_HAS_COV, 0);
    assert_eq!(v2_coverage_granule_dirty(&v2_bytes, 0).unwrap(), Some(true));
    assert_eq!(v2_coverage_granule_dirty(&v2_bytes, 1).unwrap(), Some(true));
    assert_eq!(
        v2_coverage_granule_dirty(&v2_bytes, 3).unwrap(),
        Some(false)
    );
    assert_eq!(
        v2_coverage_granule_dirty(&v2_bytes, 4).unwrap(),
        Some(false)
    );

    // Append in-place delta tail hitting g0 (new row + duplicate row) and g3 (aborted + in-progress).
    let delta_marks = vec![
        DvMark {
            granule: 0,
            row: 10,
            xmax: 12,
            cmax: 0,
        }, // already dead in base -> base deleter wins
        DvMark {
            granule: 0,
            row: 77,
            xmax: 14,
            cmax: 0,
        }, // in-progress
        DvMark {
            granule: 3,
            row: 5,
            xmax: 13,
            cmax: 0,
        }, // aborted
        DvMark {
            granule: 3,
            row: 6,
            xmax: 12,
            cmax: 2,
        }, // committed
    ];
    append_delta_tail(&mut v2_bytes, &delta_marks, &grows, &oracle).expect("append delta tail");
    let tailed_hdr = DvHeader::decode(&v2_bytes).unwrap();
    assert_ne!(tailed_hdr.flags & SIFT_DV_FLAG_DELTA_TAIL, 0);
    assert_eq!(tailed_hdr.flags & SIFT_DV_FLAG_ALL_SETTLED, 0); // xid 14 in-progress
    // v2 coverage bitmap updated for g3 while g4 remains cleanly negative!
    assert_eq!(v2_coverage_granule_dirty(&v2_bytes, 3).unwrap(), Some(true));
    assert_eq!(
        v2_coverage_granule_dirty(&v2_bytes, 4).unwrap(),
        Some(false)
    );

    let dec = DelVec::decode(&v2_bytes, 42, 1, &grows, &oracle).expect("decode tailed v2");
    let g0 = dec.granule(0).unwrap();
    assert_eq!(g0.find(10).unwrap().xmax, 10); // base deleter preserved
    assert_eq!(g0.find(77).unwrap().xmax, 14);

    // Visibility checks across snapshots.
    let snap_before_12 = MvccSnapshot::at(12);
    assert!(g0.is_row_deleted(10, Some(&snap_before_12), &oracle));
    assert!(!g0.is_row_deleted(77, Some(&snap_before_12), &oracle)); // xid 14 in-progress
    let g3 = dec.granule(3).unwrap();
    assert!(!g3.is_row_deleted(5, Some(&MvccSnapshot::at(20)), &oracle)); // xid 13 aborted
    assert!(g3.is_row_deleted(6, Some(&MvccSnapshot::at(20)), &oracle));
    assert!(!g3.is_row_deleted(6, Some(&snap_before_12), &oracle)); // xmax 12 not visible at 12

    // Cursor & mask64 checks.
    let mut cur = DvCursor::new(Some(g0));
    assert!(cur.find(1).is_none());
    assert_eq!(cur.find(2).unwrap().xmax, 10);
    assert_eq!(cur.find(77).unwrap().xmax, 14);
    let (mask, cnt) = g0.mask64(Some(&MvccSnapshot::at(20)), &oracle);
    assert_eq!(cnt, 4); // rows 2, 10, 50, 99 (row 77 is in-progress xid 14)
    assert_ne!(mask[0] & (1u64 << 2), 0);
    assert_eq!(mask[1] & (1u64 << (77 - 64)), 0);

    // Fold delta tail -> untailed v2.
    let folded = fold_delta_tail(&v2_bytes, 42, 1, 2, &grows, &oracle).expect("fold tail");
    let fhdr = DvHeader::decode(&folded).unwrap();
    assert_eq!(fhdr.flags & SIFT_DV_FLAG_DELTA_TAIL, 0);
    assert_eq!(fhdr.dv_gen, 2);

    // Settle at horizon 14: xids 10, 11, 12 become plain dead; xid 13 (aborted) is dropped; xid 14 stays!
    let (settled, stripped) = dec.settle(14, 3, &oracle);
    assert_eq!(stripped, 12);
    let sg3 = settled.granule(3).unwrap();
    assert_eq!(sg3.rows, vec![6]); // aborted row 5 resurrected!
    assert!(sg3.xmax[0].is_settled());
    let sg0 = settled.granule(0).unwrap();
    assert_eq!(sg0.find(77).unwrap().xmax, 14);
}

#[test]
fn dv20_corruption_rejection() {
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    let grows = vec![64u16, 64];
    let dv = DelVec::new(9, 1, 2)
        .merge_marks(
            &[DvMark {
                granule: 0,
                row: 3,
                xmax: 10,
                cmax: 0,
            }],
            1,
            &grows,
            &oracle,
        )
        .unwrap();
    let valid = dv.encode_v2(&oracle).unwrap();

    // 1. Bad magic.
    let mut bad_magic = valid.clone();
    bad_magic[0] ^= 0xFF;
    assert!(DelVec::decode(&bad_magic, 9, 1, &grows, &oracle).is_err());

    // 2. Corrupted payload CRC.
    let mut bad_crc = valid.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0x01;
    assert!(DelVec::decode(&bad_crc, 9, 1, &grows, &oracle).is_err());

    // 3. Corrupted v2 coverage bitmap CRC.
    let mut bad_cov = valid.clone();
    bad_cov[SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE] ^= 0x80;
    assert!(v2_coverage_granule_dirty(&bad_cov, 0).is_err());

    // 4. Wrong part_gen / dv_gen.
    assert!(DelVec::decode(&valid, 999, 1, &grows, &oracle).is_err());
    assert!(DelVec::decode(&valid, 9, 2, &grows, &oracle).is_err());

    // 5. Truncated stream.
    assert!(DelVec::decode(&valid[..40], 9, 1, &grows, &oracle).is_err());
}

#[test]
fn pending_deletes_run_codec_routing_visibility_and_shadow_disk_io() {
    let mut oracle = StaticXidOracle::new();
    oracle.commit(20);
    oracle.commit(21);
    oracle.abort(22);

    // 1. Contiguous UPDATE pairs collapse into a single SIFT_PD_TID_RUN pair!
    let mut recs = Vec::new();
    for k in 0..10u64 {
        let pair = PendDelRec::update_pair(
            pack_tid(1, (10 + k) as u16),
            pack_tid(2, (50 + k) as u16),
            20,
            1,
        );
        recs.extend_from_slice(&pair);
    }
    recs.push(PendDelRec::plain(pack_tid(5, 7), 21, 0));
    recs.push(PendDelRec::plain(pack_tid(5, 8), 22, 0)); // aborted

    let (consumed, encoded) = pd_encode(&recs, SIFT_PEND_DEL_CAP, 0);
    assert_eq!(consumed, recs.len());
    assert_eq!(encoded.len(), 4); // 2 slots for 10-pair RUN + 2 plain deletes!
    assert!(encoded[0].is_run());
    assert_eq!(encoded[1].xmax, 10);

    let expanded = pd_decode(&encoded, consumed).expect("pd_decode");
    assert_eq!(expanded, recs);

    // 2. Unpair against removable horizon 21: xid 20 pairs are past horizon -> dropped from keep.
    let (plain, keep) = pd_unpair(&expanded, 21, &oracle);
    assert_eq!(plain.len(), 12); // 10 updated old TIDs + 2 plain
    assert!(keep.is_empty());

    // Unpair against horizon 20: xid 20 pairs are NOT past horizon -> preserved in keep!
    let (_, keep_active) = pd_unpair(&expanded, 20, &oracle);
    assert_eq!(keep_active.len(), 20);

    // 3. Routing & grace rules.
    assert_eq!(decide_del_route(10, 0), DelRouteDecision::AppendPending);
    assert_eq!(decide_del_route(10, 4), DelRouteDecision::AppendAndFold);
    assert_eq!(
        decide_del_route(64, 2),
        DelRouteDecision::BulkResolve {
            fold_existing_pending: true
        }
    );
    let sorted_hrefs = vec![pack_tid(1, 10), pack_tid(1, 15), pack_tid(5, 7)];
    let (hit_cnt, hit_flags) = del_slab_hits(&sorted_hrefs, &expanded);
    assert_eq!(hit_cnt, 3);
    assert!(hit_flags[0]);
    assert_eq!(evaluate_slab_due(false, 0, 0, 0, 100), SlabDueState::Absent);
    assert_eq!(
        evaluate_slab_due(true, 10, 1, 105, 100),
        SlabDueState::Waiting { wait_xid: 105 }
    );
    assert_eq!(
        evaluate_slab_due(true, 2047, 1, 105, 100),
        SlabDueState::Waiting { wait_xid: 105 }
    );
    assert_eq!(
        evaluate_slab_due(true, 2048, 1, 105, 100),
        SlabDueState::Due
    );
    assert_eq!(evaluate_slab_due(true, 10, 1, 90, 100), SlabDueState::Due);

    // 4. Visibility + PendDelIndex + ShadowDisk page round-trip for PDEL & DV20.
    let snap = MvccSnapshot::at(25);
    let vis_tids = visible_pending_tids(&expanded, &snap, &oracle);
    assert_eq!(vis_tids.len(), 11); // 10 from xid 20 + 1 from xid 21 (xid 22 aborted excluded)

    let parent_idx = PendDelIndex::build(&[pack_tid(99, 1)]);
    let chained = PendDelIndex::chain(&vis_tids, Some(parent_idx)).unwrap();
    assert!(chained.contains(pack_tid(5, 7)));
    assert!(chained.contains(pack_tid(99, 1)));
    assert!(!chained.contains(pack_tid(5, 8))); // aborted
    assert!(is_row_visible_dead(
        0,
        pack_tid(5, 7),
        None,
        Some(&chained),
        &snap,
        &oracle
    ));

    // Page-backed DV20 write -> in-place delta append -> CoW rewrite -> quarantine on ShadowDisk!
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let fsm = FsmEngine::on_shadow_disk(&disk, rel);
    let lc = ShadowDiskLifecycle::new(&disk);
    let _ = fsm
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_5, 0, 0)
        .unwrap();
    let horizons = FsmHorizons {
        horizon_xid: 100,
        ..FsmHorizons::default()
    };

    let grows = vec![100u16, 100];
    let dv = DelVec::new(5, 1, 2)
        .merge_marks(
            &[DvMark {
                granule: 0,
                row: 4,
                xmax: 20,
                cmax: 0,
            }],
            1,
            &grows,
            &oracle,
        )
        .unwrap();
    let raw_dv = dv.encode_v2(&oracle).unwrap();
    let mut dv_ref = write_dv_stream(&fsm, &disk, rel, 3, 1, &raw_dv, &horizons, &lc).unwrap();
    disk.assert_strict_conservation();

    let appended = try_append_dv_delta_in_place(
        &disk,
        rel,
        &mut dv_ref,
        &[DvMark {
            granule: 1,
            row: 12,
            xmax: 21,
            cmax: 0,
        }],
        &grows,
        &oracle,
    )
    .unwrap();
    assert!(appended);
    let reloaded = read_delvec(&disk, rel, dv_ref, 5, &grows, &oracle).unwrap();
    assert_eq!(reloaded.ndead_total(), 2);
    assert!(reloaded.granule(1).unwrap().find(12).is_some());

    retire_dv_extent(&fsm, dv_ref, 105, &horizons).unwrap();
    disk.assert_strict_conservation();

    // Page-backed PDEL chain write + read with settled boundary.
    let mut pd_alloc = 200u32;
    let host = sift_host::MemHost::new();
    let (settled_head, _) = pd_write_chain(
        &host,
        rel,
        3,
        INVALID_BLOCK_NO,
        SIFT_PEND_DEL_SETTLED,
        &recs[..2],
        &oracle,
        || {
            pd_alloc += 1;
            Ok((sift_host::BlockNo::new(pd_alloc), 1))
        },
    )
    .unwrap();
    let (live_head, _) =
        pd_write_chain(&host, rel, 3, settled_head, 0, &recs[2..], &oracle, || {
            pd_alloc += 1;
            Ok((sift_host::BlockNo::new(pd_alloc), 2))
        })
        .unwrap();
    let (unsettled, _, stopped_at) = pd_read_chain(&host, rel, 3, live_head, true).unwrap();
    assert_eq!(stopped_at, Some(settled_head));
    assert_eq!(unsettled, recs[2..]);
}
