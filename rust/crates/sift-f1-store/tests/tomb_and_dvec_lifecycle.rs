#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f1_store::tomb::{
    PairJournalDirPage, PairJournalPageSummary, SIFT_DV_BITMAP, SIFT_PJ_SUM_UNTAGGED,
    SIFT_TOMB_CAP, SIFT_TOMB_CURRENT, SIFT_TOMB_HOT, SIFT_TOMB_KEYS_KEY, SIFT_TOMB_SIZE, SiftTomb,
    SiftTombChan, SiftTombHdr, SiftTombKeys, SiftTombKind, TombLog, TombMemo, TombVerdict,
    XidState, dv_count_slots, dv_decode, dv_encode, dv_rekey_slots, dv_slots_of, sift_dv_key,
    tomb_verdict,
};
use sift_f1_store::wire::{SiftPageType, WireCursor, sift_key_make};
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};

fn alloc_live_block(disk: &ShadowDisk) -> BlockNo {
    let ext = disk.alloc_extent(1).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(2), 0);
    blk
}

#[test]
fn tomb_wire_pjd1_pjd2_crc32c_and_rejection() {
    // SiftTomb exact 32-byte wire round-trip.
    let ent = SiftTomb {
        key: sift_key_make(12, 3),
        xid: 500,
        cid: 2,
        succ: sift_key_make(12, 4),
        kind: SiftTombKind::Update as u16,
        flags: SIFT_TOMB_HOT,
        seq: 9,
    };
    let mut raw = Vec::new();
    ent.encode(&mut raw);
    assert_eq!(raw.len(), SIFT_TOMB_SIZE);
    assert_eq!(SiftTomb::decode(&mut WireCursor::new(&raw)).unwrap(), ent);

    // SiftTombHdr legacy (no keys) vs current (with keys).
    let legacy_hdr = SiftTombHdr {
        has_keys: false,
        nentries: 17,
        chan: SiftTombChan {
            flags: SIFT_TOMB_CURRENT,
            base_xid: 100,
            witness: [10, 20],
        },
        ..SiftTombHdr::default()
    };
    let mut lbuf = Vec::new();
    legacy_hdr.encode(&mut lbuf);
    assert_eq!(lbuf.len(), 32);
    let ldec = SiftTombHdr::decode(&lbuf).unwrap();
    assert!(!ldec.has_keys);
    assert_eq!(ldec.nentries, 17);

    // Bad TOMB magic rejected.
    lbuf[0] ^= 0xFF;
    assert!(SiftTombHdr::decode(&lbuf).is_err());

    // PJD1 & PJD2 (CRC32C) pair-journal directory round-trip + tag bloom + corruption detection.
    let mut sum0 = PairJournalPageSummary {
        block: 5,
        next: 6,
        min_xid: 100,
        max_xid: 200,
        nent: 40,
        jcount: 12,
        flags: SIFT_PJ_SUM_UNTAGGED,
        tag_bits: [0; 4],
    };
    sum0.set_tag(7);
    sum0.set_tag(199);
    let mut probe = [0u64; 4];
    probe[199 >> 6] |= 1u64 << (199 & 63);
    assert!(sum0.overlaps(&probe));

    for v2 in [false, true] {
        let dir = PairJournalDirPage {
            next: BlockNo::INVALID.as_u32(),
            flags: 0,
            v2,
            entries: vec![sum0],
        };
        let mut bytes = dir.encode().unwrap();
        let decoded = PairJournalDirPage::decode(&bytes).unwrap();
        assert_eq!(decoded.v2, v2);
        assert_eq!(decoded.entries, vec![sum0]);

        if v2 {
            // Flip a single payload bit -> PJD2 CRC32C MUST reject!
            let last = bytes.len() - 1;
            bytes[last] ^= 0x01;
            assert!(PairJournalDirPage::decode(&bytes).is_err());
        }
    }
}

#[test]
fn dvec_adaptive_list_vs_bitmap_rekey_and_corruption_rejection() {
    // Sparse rows -> position list encoding (flags == 0).
    let sparse_rows = vec![10u32, 50, 900, 12_000];
    let sparse_slots = dv_encode(42, 7, 1001, 3, &sparse_rows).unwrap();
    assert_eq!(sparse_slots.len(), dv_count_slots(&sparse_rows));
    assert_eq!(sparse_slots[0].flags & SIFT_DV_BITMAP, 0);
    let rec = dv_decode(&sparse_slots).unwrap();
    assert!(!rec.bitmap);
    assert_eq!(rec.gen_or_check(), 42);
    assert_eq!(rec.rows().unwrap(), sparse_rows);

    let mut bm = vec![0u64; 200];
    rec.or_bits(&mut bm).unwrap();
    for &r in &sparse_rows {
        assert_eq!((bm[r as usize / 64] >> (r % 64)) & 1, 1);
    }

    // Dense rows -> bitmap encoding (flags & SIFT_DV_BITMAP != 0).
    let dense_rows: Vec<u32> = (100..260).collect();
    let mut dense_slots = dv_encode(42, 7, 1002, 1, &dense_rows).unwrap();
    assert_ne!(dense_slots[0].flags & SIFT_DV_BITMAP, 0);
    let drec = dv_decode(&dense_slots).unwrap();
    assert!(drec.bitmap);
    assert_eq!(drec.rows().unwrap(), dense_rows);

    // Rekey contract: moves DVEC from (gen=42, part=7) -> (gen=99, part=3).
    dv_rekey_slots(&mut dense_slots, 99, 3).unwrap();
    let rekeyed = dv_decode(&dense_slots).unwrap();
    assert_eq!(rekeyed.generation, 99);
    assert_eq!(rekeyed.desc.part, 3);
    assert_eq!(dense_slots[0].key, sift_dv_key(99, 3));
    assert_eq!(rekeyed.rows().unwrap(), dense_rows);

    // Unsorted input rejected; truncated slots rejected.
    assert!(dv_encode(1, 0, 1, 0, &[5, 5]).is_err());
    assert_eq!(dv_slots_of(&sparse_slots[..1]), None);
    assert!(dv_decode(&sparse_slots[..2]).is_err());
}

trait DvGenExt {
    fn gen_or_check(&self) -> u64;
}
impl DvGenExt for sift_f1_store::tomb::SiftDvRec {
    fn gen_or_check(&self) -> u64 {
        self.generation
    }
}

#[test]
fn tomblog_shadow_disk_lifecycle_hot_chains_mvcc_and_crash_recovery() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let hdr_blk = alloc_live_block(&disk);
    let data0 = alloc_live_block(&disk);

    let mut log = TombLog::create(
        &disk,
        rel,
        7,
        hdr_blk,
        data0,
        SiftTombChan {
            flags: SIFT_TOMB_CURRENT,
            base_xid: 50,
            witness: [1, 2],
        },
        SiftTombKeys {
            lineage: 99,
            trim: 50,
            flags: 0,
        },
    )
    .unwrap();

    // Append HOT chain (k0 -> k1 -> k2), a DELETE, a KEYCHG, a LOCK, and a DVEC record,
    // plus enough filler entries to spill across > 1 tombstone page (> SIFT_TOMB_CAP = 254).
    let k0 = sift_key_make(1, 1);
    let k1 = sift_key_make(1, 2);
    let k2 = sift_key_make(1, 3);
    let mut batch = vec![
        SiftTomb {
            key: k0,
            xid: 100,
            cid: 1,
            succ: k1,
            kind: SiftTombKind::Update as u16,
            flags: SIFT_TOMB_HOT,
            seq: 0,
        },
        SiftTomb {
            key: k1,
            xid: 101,
            cid: 1,
            succ: k2,
            kind: SiftTombKind::Update as u16,
            flags: SIFT_TOMB_HOT,
            seq: 0,
        },
        SiftTomb {
            key: sift_key_make(2, 1),
            xid: 102,
            cid: 0,
            succ: 0,
            kind: SiftTombKind::Delete as u16,
            flags: 0,
            seq: 0,
        },
        SiftTomb {
            key: sift_key_make(2, 2),
            xid: 102,
            cid: 0,
            succ: 0,
            kind: SiftTombKind::Lock as u16,
            flags: 0,
            seq: 0,
        },
        SiftTomb {
            key: SIFT_TOMB_KEYS_KEY,
            xid: 103,
            cid: 0,
            succ: 777,
            kind: SiftTombKind::KeyChg as u16,
            flags: 0,
            seq: 0,
        },
    ];
    let dv_rows: Vec<u32> = (0..40).map(|i| i * 3).collect();
    batch.extend(dv_encode(55, 2, 104, 0, &dv_rows).unwrap());
    for i in 0..SIFT_TOMB_CAP {
        batch.push(SiftTomb {
            key: sift_key_make(10, (i as u16) + 1),
            xid: 105,
            cid: 0,
            succ: 0,
            kind: SiftTombKind::Delete as u16,
            flags: 0,
            seq: 0,
        });
    }

    let lsn_empty = disk.current_lsn();
    let extra_pages = log
        .append(&disk, rel, &batch, || Ok(alloc_live_block(&disk)))
        .unwrap();
    assert!(!extra_pages.is_empty());

    // Reload completely from ShadowDisk and verify everything persisted bit-exact.
    let reloaded = TombLog::load(&disk, rel, 7, hdr_blk).unwrap();
    assert_eq!(reloaded.entries().len(), batch.len());
    assert_eq!(reloaded.hot_root(k2), k0);
    assert_eq!(reloaded.find(sift_key_make(2, 1)).len(), 1);
    assert!(reloaded.any_in_range(sift_key_make(10, 1), sift_key_make(10, 5)));

    let dvs = reloaded.dvec_records(55, 2).unwrap();
    assert_eq!(dvs.len(), 1);
    assert_eq!(dvs[0].rows().unwrap(), dv_rows);

    // MVCC verdict + TombMemo caching.
    let del_ent = &reloaded.find(sift_key_make(2, 1))[0];
    let lock_ent = &reloaded.find(sift_key_make(2, 2))[0];
    assert_eq!(
        tomb_verdict(lock_ent, XidState::Committed, 200, &[], None, 0),
        TombVerdict::Keeps
    );
    assert_eq!(
        tomb_verdict(del_ent, XidState::Committed, 200, &[], None, 0),
        TombVerdict::Deletes
    );
    assert_eq!(
        tomb_verdict(del_ent, XidState::Committed, 200, &[102], None, 0),
        TombVerdict::Keeps
    );
    assert_eq!(
        tomb_verdict(del_ent, XidState::Unknown, 200, &[], None, 0),
        TombVerdict::Unknown
    );
    let mut memo = TombMemo::default();
    let v1 = memo.lookup(102, |_| TombVerdict::Deletes);
    let v2 = memo.lookup(102, |_| panic!("memo should hit"));
    assert_eq!(v1, TombVerdict::Deletes);
    assert_eq!(v2, TombVerdict::Deletes);

    // Compaction drops non-DVEC entries with xid == 105 while preserving DVEC whole.
    let kept = reloaded
        .compact_entries(|e| e.xid != 105, |_| true)
        .unwrap();
    assert!(kept.len() < batch.len());
    assert!(kept.iter().any(|e| e.kind == SiftTombKind::Dvec as u16));

    // Crash-at-LSN recovery: every intermediate LSN loads cleanly without corruption!
    for lsn in disk.snapshot_lsns() {
        if lsn < lsn_empty {
            continue;
        }
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        let snap_log = TombLog::load(&crashed, rel, 7, hdr_blk).unwrap();
        assert!(snap_log.entries().len() <= batch.len());
    }
}
