mod common;

use sift_f2_derived::{
    EpochKey, PriorEpochTree, ShadowDerivedAlloc, SiftDerivedEpoch, SortedEpochs, epochs_unchanged,
    lookup_epoch_tree, read_epoch_chain, read_epoch_tree, scan_epoch_tree_range, write_epoch_chain,
    write_epoch_tree,
};
use sift_f2_wire::epoch_wire::{EPOCH_TREE_HDR, SiftDerivedWatermark};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, Host, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard};

use common::{PureLz4, make_epoch, must};

#[test]
fn multipartition_epoch_tree_interleaved_src_gen_and_cow_reuse() {
    // Explicitly exercises Blueprint Section 3.2 (`rc18-1`):
    // 8 partitions (`part_id` 0..8) with interleaved `src_gen` values where
    // partition 0 ends at high `src_gen` while partition 1 starts at `src_gen=2`!
    let disk = ShadowDisk::new();
    let alloc = ShadowDerivedAlloc::new(&disk);
    let lz4 = PureLz4;
    let rel = RelHandle::null();

    let mut raw_epochs: Vec<SiftDerivedEpoch> = Vec::new();
    for part_id in 0..8u32 {
        for k in 0..160u64 {
            let src_gen = (k * 7) + u64::from(part_id) + 1;
            raw_epochs.push(make_epoch(part_id, src_gen, k * 2, k % 17));
        }
    }
    let _ = must(
        SortedEpochs::sort_in_place(&mut raw_epochs),
        "sort multipartition epochs",
    );
    let sorted = must(SortedEpochs::validate(&raw_epochs), "validate sorted");
    assert_eq!(sorted.len(), 1280);

    // Build without LZ4 first to force a multi-level tree (1280 / 254 = 6 leaves, 2 levels).
    let wr1 = must(
        write_epoch_tree(&disk, &lz4, rel, &alloc, sorted, None, 10, None, false),
        "write_epoch_tree v1",
    );
    assert_eq!(wr1.levels, 2);
    assert!(wr1.npages >= 7);
    assert_ne!(wr1.digest, 0);

    let mark1 = SiftDerivedWatermark {
        version: 1,
        head: wr1.root_blk,
        count: sorted.len() as u32,
    };
    let rd1 = must(
        read_epoch_tree(&disk, &lz4, rel, &mark1, wr1.levels, wr1.npages),
        "read_epoch_tree v1",
    );
    assert_eq!(rd1.epochs, raw_epochs);
    assert!(epochs_unchanged(wr1.digest, mark1.count, sorted));

    // Point lookups across partition boundaries using strongly-typed `EpochKey`.
    for part_id in 0..8u32 {
        let target_gen = 15 * 7 + u64::from(part_id) + 1;
        let found = must(
            lookup_epoch_tree(
                &disk,
                &lz4,
                rel,
                &mark1,
                wr1.levels,
                wr1.npages,
                EpochKey::new(part_id, target_gen),
            ),
            "lookup_epoch_tree",
        );
        assert_eq!(found, Some(make_epoch(part_id, target_gen, 30, 15)));
    }
    let missing = must(
        lookup_epoch_tree(
            &disk,
            &lz4,
            rel,
            &mark1,
            wr1.levels,
            wr1.npages,
            EpochKey::new(9, 1),
        ),
        "lookup missing key",
    );
    assert!(missing.is_none());

    // Range scan spanning partition 2 tail through partition 4 head.
    let lo = EpochKey::new(2, 150 * 7 + 3);
    let hi = EpochKey::new(4, 10 * 7 + 5);
    let scanned = must(
        scan_epoch_tree_range(&disk, &lz4, rel, &mark1, wr1.levels, wr1.npages, lo, hi),
        "scan_epoch_tree_range",
    );
    assert!(!scanned.is_empty());
    for pair in scanned.windows(2) {
        assert!(pair[0].key() < pair[1].key());
    }
    assert!(scanned.first().is_some_and(|e| e.key() >= lo));
    assert!(scanned.last().is_some_and(|e| e.key() <= hi));

    // CoW update: mutate only partition 7's last epoch and verify untouched leaves are reused!
    let mut updated = raw_epochs.clone();
    if let Some(last) = updated.last_mut() {
        last.dv_gen += 99;
        last.ndead += 5;
    }
    let sorted2 = must(SortedEpochs::validate(&updated), "validate updated");
    let prior = PriorEpochTree {
        epochs: sorted,
        levels: wr1.levels,
        leaf_end: &rd1.leaf_end,
        pages: &rd1.pages,
    };
    let wr2 = must(
        write_epoch_tree(
            &disk,
            &lz4,
            rel,
            &alloc,
            sorted2,
            Some(&prior),
            11,
            None,
            false,
        ),
        "write_epoch_tree v2 CoW",
    );
    assert!(
        wr2.reused_pages >= 4,
        "expected untouched leaves to be reused in CoW EpochTree (got {})",
        wr2.reused_pages
    );
    assert_ne!(wr2.digest, wr1.digest);

    // LZ4 EpochTree build (compresses >254 entries per leaf!).
    let wr_lz4 = must(
        write_epoch_tree(&disk, &lz4, rel, &alloc, sorted2, None, 12, None, true),
        "write_epoch_tree LZ4",
    );
    assert!(
        wr_lz4.npages < wr2.npages,
        "LZ4 EpochTree ({} pages) must be smaller than raw ({} pages)",
        wr_lz4.npages,
        wr2.npages
    );
    let mark_lz4 = SiftDerivedWatermark {
        version: 2,
        head: wr_lz4.root_blk,
        count: sorted2.len() as u32,
    };
    let rd_lz4 = must(
        read_epoch_tree(&disk, &lz4, rel, &mark_lz4, wr_lz4.levels, wr_lz4.npages),
        "read_epoch_tree LZ4",
    );
    assert_eq!(rd_lz4.epochs, updated);
    disk.assert_conservation();
}

#[test]
fn epoch_tree_crash_at_lsn_recovery_and_standby_view() {
    let disk = ShadowDisk::new();
    let alloc = ShadowDerivedAlloc::new(&disk);
    let lz4 = PureLz4;
    let rel = RelHandle::null();

    let mut ep1: Vec<SiftDerivedEpoch> = (0..6u32)
        .flat_map(|p| (1..=60u64).map(move |g| make_epoch(p, g * 3, 1, 0)))
        .collect();
    let _ = must(SortedEpochs::sort_in_place(&mut ep1), "sort ep1");
    let s1 = must(SortedEpochs::validate(&ep1), "val ep1");
    let wr1 = must(
        write_epoch_tree(&disk, &lz4, rel, &alloc, s1, None, 1, None, false),
        "write v1",
    );
    let lsn_after_first = disk.current_lsn();
    let mark1 = SiftDerivedWatermark {
        version: 1,
        head: wr1.root_blk,
        count: s1.len() as u32,
    };

    let mut ep2 = ep1.clone();
    ep2.push(make_epoch(7, 1, 10, 2));
    let _ = must(SortedEpochs::sort_in_place(&mut ep2), "sort ep2");
    let s2 = must(SortedEpochs::validate(&ep2), "val ep2");
    let wr2 = must(
        write_epoch_tree(&disk, &lz4, rel, &alloc, s2, None, 2, None, false),
        "write v2",
    );
    let lsn_after_v2 = disk.current_lsn();
    assert!(lsn_after_v2 > lsn_after_first);

    // Crash/recover back to EVERY intermediate WAL LSN between V1 and V2:
    // V1 root must remain completely intact and block conservation must hold at every LSN!
    for lsn in disk.snapshot_lsns() {
        if lsn >= lsn_after_first {
            let crashed = must(disk.clone_at_lsn(lsn), "clone_at_lsn");
            let rd_crashed = must(
                read_epoch_tree(&crashed, &lz4, rel, &mark1, wr1.levels, wr1.npages),
                "read v1 after crash recovery at LSN",
            );
            assert_eq!(rd_crashed.epochs, ep1);
            crashed.assert_conservation();
        }
    }

    // Standby replay view at `lsn_after_first` must also read V1 cleanly while primary is at V2!
    let standby = must(disk.standby_view(lsn_after_first), "standby_view v1");
    let rd_standby = must(
        read_epoch_tree(&standby, &lz4, rel, &mark1, wr1.levels, wr1.npages),
        "read v1 on lagging standby",
    );
    assert_eq!(rd_standby.epochs, ep1);

    let mark2 = SiftDerivedWatermark {
        version: 2,
        head: wr2.root_blk,
        count: s2.len() as u32,
    };
    let rd2 = must(
        read_epoch_tree(&disk, &lz4, rel, &mark2, wr2.levels, wr2.npages),
        "read v2 on primary",
    );
    assert_eq!(rd2.epochs, ep2);
}

#[test]
fn epoch_tree_corruption_rejection_and_legacy_pge2_chain() {
    let disk = ShadowDisk::new();
    let alloc = ShadowDerivedAlloc::new(&disk);
    let lz4 = PureLz4;
    let rel = RelHandle::null();

    // 1. Legacy PGE2 reverse chain round-trip + tail reuse.
    let mut ep: Vec<SiftDerivedEpoch> = (0..3u32)
        .flat_map(|p| (1..=120u64).map(move |g| make_epoch(p, g, 0, 0)))
        .collect();
    let _ = must(SortedEpochs::sort_in_place(&mut ep), "sort chain ep");
    let s = must(SortedEpochs::validate(&ep), "val chain ep");
    let (head1, blks1) = must(
        write_epoch_chain(&disk, rel, &alloc, s, None, None, false, 1, None),
        "write PGE2 chain",
    );
    let mark_chain = SiftDerivedWatermark {
        version: 1,
        head: head1,
        count: s.len() as u32,
    };
    let (rd_ep, rd_blks, is_rev) =
        must(read_epoch_chain(&disk, rel, &mark_chain), "read PGE2 chain");
    assert!(is_rev);
    assert_eq!(rd_ep, ep);
    assert_eq!(rd_blks, blks1);

    // Append one epoch and reuse first page of PGE2 chain.
    let mut ep2 = ep.clone();
    ep2.push(make_epoch(3, 1, 0, 0));
    let _ = must(SortedEpochs::sort_in_place(&mut ep2), "sort chain ep2");
    let s2 = must(SortedEpochs::validate(&ep2), "val chain ep2");
    let (_, blks2) = must(
        write_epoch_chain(
            &disk,
            rel,
            &alloc,
            s2,
            Some(&ep),
            Some(&blks1),
            true,
            2,
            None,
        ),
        "write PGE2 chain reuse",
    );
    assert_eq!(blks2[0], blks1[0], "prefix PGE2 page should be reused");

    // 2. Corruption rejection on PGE3 EpochTree:
    let wr = must(
        write_epoch_tree(&disk, &lz4, rel, &alloc, s, None, 3, None, false),
        "write PGE3 for corruption test",
    );
    let leaf_blk = wr.pages[0];
    let mut page = [0u8; BLCKSZ];
    must(disk.read_page(rel, leaf_blk, &mut page), "read leaf");
    page[SIFT_PAGE_DATA_OFFSET + EPOCH_TREE_HDR + 1] ^= 0xFF;
    let mut tx = must(XlogGuard::start(&disk, rel), "xlog start");
    let _ = must(tx.register_full_page(BlockNo::new(leaf_blk), &page), "reg");
    let _ = must(tx.commit(&SiftPageValidator), "commit corrupt page");

    let mark_bad = SiftDerivedWatermark {
        version: 3,
        head: wr.root_blk,
        count: s.len() as u32,
    };
    let err = read_epoch_tree(&disk, &lz4, rel, &mark_bad, wr.levels, wr.npages);
    assert!(
        err.is_err(),
        "corrupted EpochTree leaf CRC must be rejected"
    );

    // 3. Unordered EpochKey rejection by `SortedEpochs::validate`.
    let unordered = [make_epoch(1, 10, 0, 0), make_epoch(0, 20, 0, 0)];
    assert!(SortedEpochs::validate(&unordered).is_err());
}
