mod common;

use std::collections::HashSet;
use std::sync::Arc;

use sift_f2_derived::{
    DerivedCubeBinding, DerivedLedger, DerivedLedgerVersion, DerivedListPart, DerivedRecord,
    LedgerReadMode, LedgerWriteOptions, LookupDepsHdr, LookupDepsSlot, LookupRawHdr,
    LookupRouteHdr, PartDesc, ProjLink, RdepDirHdr, RdepEntry, ShadowDerivedAlloc, V4LeafPack,
    V4LeafReadMode, compute_retired_blocks, compute_retired_payloads, decode_v4_leaf,
    decode_v4_leaf_one, part_repack_payloads, read_ledger, retain_superseded_records, write_ledger,
};
use sift_f2_wire::caps::{SIFT_DERIVED_RETAINED, SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{SiftConnStamp, SiftDerivedResumeCursor, V4_LEAF_PAYLOAD};
use sift_host::{BlockNo, ExtentRange, RelHandle, ShadowDisk};

use common::{PureLz4, make_epoch, make_record, must};

#[test]
fn wire_struct_sizes_match_c_static_asserts() {
    assert_eq!(core::mem::size_of::<PartDesc>(), 312);
    assert_eq!(core::mem::size_of::<DerivedRecord>(), 384);
    assert_eq!(core::mem::size_of::<LookupDepsHdr>(), 32);
    assert_eq!(core::mem::size_of::<LookupDepsSlot>(), 64);
    assert_eq!(core::mem::size_of::<LookupRouteHdr>(), 104);
    assert_eq!(core::mem::size_of::<LookupRawHdr>(), 40);
    assert_eq!(core::mem::size_of::<RdepDirHdr>(), 32);
    assert_eq!(core::mem::size_of::<RdepEntry>(), 32);
    assert_eq!(core::mem::size_of::<ProjLink>(), 32);
}

#[test]
fn v4_leaf_pack_lz4_overflow_preserves_committed_bytes() {
    // Regression proof for Blueprint Section 3.2 (`ledger_dir_v4_write.c:143`):
    // Speculative LZ4 compression writes into a separate scratch buffer and
    // swaps into `committed_lz4` ONLY on `Ok(clen <= max_payload)`.
    let lz4 = PureLz4;
    let mut pack = V4LeafPack::new();
    let mut scratch = Vec::new();
    let small_limit = 512usize;

    let mut added = 0u64;
    for i in 1..=200u64 {
        let rec = make_record(i, 777, 42, 100);
        if !pack.try_add(&lz4, &rec, small_limit, true, &mut scratch) {
            break;
        }
        added += 1;
    }
    assert!(added > 10, "expected LZ4 to pack >10 records into 512B");
    assert!(pack.is_lz4(), "pack must be in committed LZ4 state");
    let before_lz4 = must(
        pack.committed_lz4().ok_or("missing committed_lz4"),
        "committed_lz4",
    )
    .to_vec();
    let before_len = pack.len();

    // Force an incompressible full-part record with pseudo-random bytes so
    // `try_pack_lz4` overflows `small_limit` and fails!
    let mut overflow_rec = make_record(999_999, 888_888, 99, 50);
    for (idx, b) in overflow_rec.part.key_lo.iter_mut().enumerate() {
        *b = ((idx as u8).wrapping_mul(73)).wrapping_add(19);
    }
    for (idx, b) in overflow_rec.part.key_hi.iter_mut().enumerate() {
        *b = ((idx as u8).wrapping_mul(137)).wrapping_add(5);
    }
    overflow_rec.part.member_bloom = [
        0xDEAD_BEEF_CAFE_BABE,
        0x1234_5678_9ABC_DEF0,
        0xFEDC_BA98_7654_3210,
        0xA5A5_5A5A_3C3C_C3C3,
    ];
    let ok = pack.try_add(&lz4, &overflow_rec, small_limit, true, &mut scratch);
    assert!(!ok, "overflowing incompressible record must be rejected");

    // Committed LZ4 bytes and record count must be 100% untouched!
    assert_eq!(pack.len(), before_len);
    assert_eq!(pack.committed_lz4(), Some(before_lz4.as_slice()));

    let mut emitted = vec![0u8; V4_LEAF_PAYLOAD + 16];
    let nbytes = must(pack.emit(&mut emitted), "emit V4 leaf");
    let verify = must(
        decode_v4_leaf(
            &lz4,
            10,
            &emitted[..nbytes],
            pack.len(),
            V4LeafReadMode::VerifyOnly,
        ),
        "VerifyOnly",
    );
    assert_eq!(verify.used_bytes, nbytes);
    assert_eq!(verify.first_src_gen, Some(1));

    let mut decoded = Vec::new();
    let full = must(
        decode_v4_leaf(
            &lz4,
            10,
            &emitted[..nbytes],
            pack.len(),
            V4LeafReadMode::DecodeAll(&mut decoded),
        ),
        "DecodeAll",
    );
    assert_eq!(full.first_src_gen, Some(1));
    assert_eq!(decoded.len(), before_len);
    for (i, rec) in decoded.iter().enumerate() {
        assert_eq!(rec.link.src_gen, (i as u64) + 1);
        assert_eq!(rec.link.derived_gen, 777);
    }

    let one = must(
        decode_v4_leaf_one(&lz4, 10, &emitted[..nbytes], pack.len(), before_len - 1),
        "decode_v4_leaf_one",
    );
    assert_eq!(one.link.src_gen, before_len as u64);
}

#[test]
fn ledger_v0_to_v4_roundtrip_and_verify_only_health_check() {
    let disk = ShadowDisk::new();
    let alloc = ShadowDerivedAlloc::new(&disk);
    let lz4 = PureLz4;
    let rel = RelHandle::null();

    let versions = [
        (DerivedLedgerVersion::V0V1, 25usize, 0usize),
        (DerivedLedgerVersion::V2, 30usize, 10usize),
        (DerivedLedgerVersion::V3, 45usize, 12usize),
        (DerivedLedgerVersion::V4, 650usize, 300usize),
    ];

    let mut prev_v4: Option<DerivedLedger> = None;
    for (idx, (ver, nrecs, nepochs)) in versions.into_iter().enumerate() {
        let mut ledger = DerivedLedger::new(
            1000,
            1663,
            0xABCD_1234,
            0x5678_9ABC,
            SiftDerivedState::Ready,
            SiftDerivedLinkMode::Part1To1,
        );
        ledger.has_dv = ver.is_keyed();
        if ver.is_keyed() {
            ledger.lookup_certified = true;
            ledger.certified_lookup = [
                SiftConnStamp {
                    lineage: 11,
                    xmin: 200,
                    reserved: 0,
                },
                SiftConnStamp {
                    lineage: 22,
                    xmin: 300,
                    reserved: 0,
                },
            ];
            ledger.validated.version = 50 + idx as u64;
        }
        if ver.is_v3_or_newer() {
            ledger.has_diag = true;
            ledger.diag_dirty_granules = 7;
            ledger.corr_ack_seq = 99;
            ledger.total_slack_bytes = 4096;
        }
        for i in 1..=(nrecs as u64) {
            let mut rec = make_record(i, 10_000 + i, 500 + i as u32, 256);
            if i % 5 == 0 {
                rec.certify_lookup(ledger.certified_lookup);
            }
            ledger.records.push(rec);
        }
        for i in 0..nepochs {
            let part_id = (i % 4) as u32;
            let src_gen = ((i / 4) as u64) + 1;
            ledger
                .epochs
                .push(make_epoch(part_id, src_gen, 3, i as u64));
        }
        ledger
            .epochs
            .sort_unstable_by_key(sift_f2_derived::SiftDerivedEpoch::key);

        let generation = (idx as u64) + 1;
        let opts = LedgerWriteOptions {
            version: Some(ver),
            f25_write_allowed: true,
            allow_lz4: true,
            below: None,
        };
        let wr = must(
            write_ledger(&disk, &lz4, rel, &alloc, &ledger, None, generation, opts),
            "write_ledger",
        );
        assert_eq!(wr.version, ver);

        // Header-only health check exercises `V4LeafReadMode::VerifyOnly` on V4
        // (eliminating `ledger_dir.c:274` NULL deref!).
        let hdr_only = must(
            read_ledger(
                &disk,
                &lz4,
                rel,
                wr.root_blk,
                generation,
                nrecs,
                LedgerReadMode::HeaderOnly,
            ),
            "read_ledger HeaderOnly",
        );
        assert_eq!(hdr_only.version, Some(ver));
        assert!(
            hdr_only.records.is_empty(),
            "HeaderOnly must not decode all records"
        );

        let full = must(
            read_ledger(
                &disk,
                &lz4,
                rel,
                wr.root_blk,
                generation,
                nrecs,
                LedgerReadMode::Full,
            ),
            "read_ledger Full",
        );
        assert_eq!(full.version, Some(ver));
        assert_eq!(full.records, ledger.records);
        if ver.is_keyed() {
            assert_eq!(full.epochs, ledger.epochs);
        }
        if ver == DerivedLedgerVersion::V4 {
            assert!(wr.levels >= 2, "650 records should span multiple V4 leaves");
            assert!(wr.epoch_levels >= 1);
            assert_ne!(wr.epoch_digest, 0);
            prev_v4 = Some(full);
        }
    }

    // Verify CoW reuse + `ledger_retain` + FSM block retirement on ShadowDisk.
    let mut prev = must(prev_v4.ok_or("missing V4 ledger"), "prev_v4");
    let mut next = prev.clone();
    next.records.retain(|r| r.link.src_gen > 3);
    next.records.push(make_record(651, 20_651, 9000, 128));
    let mut lineage = HashSet::new();
    lineage.insert(2u64);
    let retained = must(
        retain_superseded_records(&prev, &mut next, &lineage),
        "retain_superseded_records",
    );
    assert_eq!(retained, 1);
    let rec2 = must(next.find_record(2).ok_or("rec 2 missing"), "find rec 2");
    assert_ne!(rec2.link.flags & SIFT_DERIVED_RETAINED, 0);

    let wr2 = must(
        write_ledger(
            &disk,
            &lz4,
            rel,
            &alloc,
            &next,
            Some(&prev),
            100,
            LedgerWriteOptions::default(),
        ),
        "write_ledger V4 CoW update",
    );
    assert!(
        wr2.reused_pages > 0,
        "expected CoW page reuse from previous V4 ledger"
    );

    let full2 = must(
        read_ledger(
            &disk,
            &lz4,
            rel,
            wr2.root_blk,
            100,
            next.records.len(),
            LedgerReadMode::Full,
        ),
        "read updated V4 ledger",
    );
    let retired_blks = compute_retired_blocks(&prev, &full2);
    assert!(!retired_blks.is_empty());
    let retired_payloads = compute_retired_payloads(&prev, &full2);
    assert_eq!(
        retired_payloads.len(),
        2,
        "records 1 and 3 payloads retired (2 retained)"
    );

    for blk in retired_blks {
        let range = must(ExtentRange::single(BlockNo::new(blk)), "single range");
        let q = disk.quarantine_extent(range, 500);
        let reclaimed = disk.reclaim_quarantined(q, 500);
        assert!(reclaimed.is_ok());
    }
    disk.assert_conservation();
    prev.resume = SiftDerivedResumeCursor::with_target(10, 2, 50);
    assert_eq!(prev.resume.target(), 50);
}

#[test]
fn derived_cube_binding_arc_sharing_and_repack_slices() {
    let shared = Arc::new(DerivedListPart::new(
        42,
        SiftConnStamp {
            lineage: 1,
            xmin: 10,
            reserved: 0,
        },
        SiftConnStamp {
            lineage: 2,
            xmin: 20,
            reserved: 0,
        },
        Arc::from([1u8, 2, 3, 4]),
    ));
    let arm1 = DerivedCubeBinding::new(Arc::clone(&shared), 0);
    let arm2 = DerivedCubeBinding::new(Arc::clone(&shared), 1);
    assert_eq!(arm1.strong_count(), 3);
    drop(arm1);
    assert_eq!(arm2.strong_count(), 2);
    assert_eq!(arm2.part.part_gen, 42);
    drop(shared);
    assert_eq!(arm2.strong_count(), 1);

    let mut rec = make_record(5, 500, 10, 1000);
    rec.part.ngranules = 10;
    assert!(rec.range_slice(2, 6, true));
    assert!(rec.is_slice());
    assert_eq!(rec.granule, 2);
    assert_eq!(rec.slice_offset(), 2);
    assert_eq!(rec.granule_span(), 6);
    assert_eq!(rec.part.nrows, 600);

    let (needs_repack, set) = part_repack_payloads(&[rec], 5);
    assert!(needs_repack, "40% shadowed granules must trigger repack");
    assert!(set.contains(500));
}
