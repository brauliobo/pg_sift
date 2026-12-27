#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::format::SIFT_KEY_DESC;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_f1_store::dir_substrate::live::{
    LiveUnit, SIFT_LIVE2_BOUNDS_MAX, SiftLive2BoundEntry, SiftLive2Dead, dir_clear_order,
    live1_audit, live1_bits, live1_clear, live1_dirty, live1_ndead, live1_repair, live1_write,
    live2_bounds_cap, live2_bounds_checksum, live2_bounds_header, live2_bounds_read, live2_clear,
    live2_dead_all, live2_dead_fields, live2_dirty, live2_header, live2_region, live2_set_bounds,
    live2_set_dead, live2_write, payload_pages,
};
use sift_f1_store::dir_substrate::wire::{
    SIFT_CHAIN_REF_SIZE, SIFT_META_BASE_SIZE, SIFT_META_FULL_SIZE, SIFT_SEG_ENTRY_SIZE,
    SIFT_SEG_SCOPE, SiftBound, SiftChainRef, SiftComp, SiftMetaPage, SiftRange, SiftSegEntry,
    SiftSegKind, WireCursor, range_span,
};
use sift_host::{Host, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard};

fn make_bound(v: i64) -> [u8; 40] {
    let mut b = SiftBound::empty();
    assert!(b.push_i64(v));
    b.pack()
}

#[test]
fn wire_struct_sizes_and_bound_ordering() {
    let base_meta = SiftMetaPage::default();
    assert!(!base_meta.is_extended());
    let enc_base = base_meta.encode();
    assert_eq!(enc_base.len(), SIFT_META_BASE_SIZE);
    assert_eq!(SiftMetaPage::decode(&enc_base).unwrap(), base_meta);

    let mut ext_meta = base_meta;
    ext_meta.inserted = 42;
    ext_meta.analyzer_config[..7].copy_from_slice(b"english");
    assert!(ext_meta.is_extended());
    let enc_ext = ext_meta.encode();
    assert_eq!(enc_ext.len(), SIFT_META_FULL_SIZE);
    assert_eq!(SiftMetaPage::decode(&enc_ext).unwrap(), ext_meta);

    let seg = SiftSegEntry {
        generation: 7,
        kind: SiftSegKind::Immutable as u8,
        format: 55,
        flags: SIFT_SEG_SCOPE,
        header_blk: 10,
        sb_lo: 0,
        sb_hi: 5,
        reserved: 1,
        pad: 2,
        ndocs: 1000,
        sum_dl: 9000,
        bytes: 65_536,
    };
    let mut sb = Vec::new();
    seg.encode(&mut sb);
    assert_eq!(sb.len(), SIFT_SEG_ENTRY_SIZE);
    assert_eq!(
        SiftSegEntry::decode(&mut WireCursor::new(&sb)).unwrap(),
        seg
    );

    let cref = SiftChainRef {
        blk: 99,
        n: 4,
        at: 1,
        generation: 12,
        lineage: 77,
        lo: make_bound(-50),
    };
    let mut cb = Vec::new();
    cref.encode(&mut cb);
    assert_eq!(cb.len(), SIFT_CHAIN_REF_SIZE);
    assert_eq!(
        SiftChainRef::decode(&mut WireCursor::new(&cb)).unwrap(),
        cref
    );

    // Verify SiftBound ASC / DESC / NULLS_FIRST / TID ordering & unpack validation.
    let mut b_neg = SiftBound::empty();
    assert!(b_neg.push_i64(-100));
    assert!(b_neg.push_tid(42));
    let mut b_pos = SiftBound::empty();
    assert!(b_pos.push_i64(100));
    let mut b_null = SiftBound::empty();
    assert!(b_null.push_null());
    assert!(b_neg < b_pos);
    assert!(b_pos < b_null);
    assert_eq!(b_neg.comp(0), SiftComp::Value(-100));
    assert_eq!(b_neg.tid(), Some(42));
    assert_eq!(b_null.comp(0), SiftComp::Null);

    let packed = b_neg.pack();
    assert_eq!(SiftBound::unpack(&packed), Some(b_neg));

    // Malformed packed bound (trailing garbage after zero) must fail.
    let mut bad = packed;
    bad[39] = 0xAA;
    assert_eq!(SiftBound::unpack(&bad), None);

    // DESC + NULLS_FIRST ordering.
    let mut nf_null = SiftBound::empty();
    nf_null.push_key_null(SIFT_KEY_NULLS_FIRST);
    let mut nf_hi = SiftBound::empty();
    nf_hi.push_key_i64(500, SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST);
    let mut nf_lo = SiftBound::empty();
    nf_lo.push_key_i64(10, SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST);
    assert!(nf_null < nf_hi);
    assert!(nf_hi < nf_lo);

    let bounds = vec![b_neg, b_pos, b_null];
    let mut qlo = SiftBound::empty();
    qlo.push_i64(0);
    let mut qhi = SiftBound::empty();
    qhi.push_i64(200);
    let span = range_span(&bounds, &SiftRange { lo: qlo, hi: qhi }, false);
    assert_eq!(span, (0, 2));
}

#[test]
fn live1_live2_bnd2_and_p8_clear_order_on_shadow_disk() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();

    // P8 clear order: scope segments come strictly before entity segments; TOMB skipped.
    let dir_segs = vec![
        SiftSegEntry {
            generation: 1,
            kind: SiftSegKind::Immutable as u8,
            flags: 0,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 2,
            kind: SiftSegKind::Tomb as u8,
            flags: 0,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 3,
            kind: SiftSegKind::Immutable as u8,
            flags: SIFT_SEG_SCOPE,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 4,
            kind: SiftSegKind::Immutable as u8,
            flags: SIFT_SEG_SCOPE,
            ..SiftSegEntry::default()
        },
    ];
    assert_eq!(dir_clear_order(&dir_segs), vec![2, 3, 0]);

    // Live1 lifecycle + audit + repair.
    let ext1 = disk.alloc_extent(2).unwrap();
    let live1 = live1_write(&disk, rel, 11, 4, 200, ext1.start()).unwrap();
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 0);
    live1_clear(&disk, rel, &live1, 1, &[5, 10, 64, 199]).unwrap();
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 4);
    assert_eq!(live1_dirty(&disk, rel, &live1).unwrap()[0], 0b0010);
    let bits = live1_bits(&disk, rel, &live1, 0, 70).unwrap();
    assert_eq!((bits[0] >> 5) & 1, 0);
    assert_eq!((bits[0] >> 6) & 1, 1);
    assert_eq!(bits[1] & 1, 0); // rank 64 cleared

    // Corrupt special space & ndead on block 0 of live1, then verify audit + repair fixes it!
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let slot = tx.register_full(live1.first).unwrap();
    let mut raw = [0u8; 8192];
    disk.read_page(rel, live1.first.as_u32(), &mut raw).unwrap();
    // Corrupt ndead in header to 0 and clear dirty bitmap to simulate lost unit.
    raw[24 + 4..24 + 8].copy_from_slice(&0u32.to_le_bytes());
    raw[24 + 8] = 0;
    tx.page_mut(slot).copy_from_slice(&raw);
    let _ = tx.commit(&SiftPageValidator).unwrap();

    let units = vec![
        LiveUnit {
            sbidx: 0,
            nrows: 100,
            rank_base: 0,
        },
        LiveUnit {
            sbidx: 1,
            nrows: 100,
            rank_base: 100,
        },
    ];
    let audit = live1_audit(&disk, rel, &live1, &units).unwrap();
    assert_eq!(audit.cleared, 4);
    assert_eq!(audit.ndead_header, 0);
    assert_eq!(audit.units_lost, 2);

    let rep = live1_repair(&disk, rel, &live1, &units).unwrap();
    assert_eq!(rep.pages_written, 1);
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 4);
    let audit2 = live1_audit(&disk, rel, &live1, &units).unwrap();
    assert_eq!(audit2.units_lost, 0);

    // Live2 + 14-field dead_fdl + dead-posting table + BND2 bounded by SIFT_LIVE2_BOUNDS_MAX!
    assert_eq!(live2_bounds_cap(1000, 1000), SIFT_LIVE2_BOUNDS_MAX);
    assert_eq!(live2_bounds_cap(4, 10), 40);

    let nsb = 4u32;
    let nslots = 16u32;
    let region_bytes = vec![0xFFu8; 64];
    let region_offsets = vec![0u64, 16, 32, 48, 64];
    // Reserve enough blocks for live2 + BND2 sidecar.
    let est_pages = payload_pages(4096) + 2;
    let ext2 = disk.alloc_extent(est_pages).unwrap();
    let (live2, hdr) = live2_write(
        &disk,
        rel,
        22,
        nsb,
        500,
        nslots,
        &region_offsets,
        &region_bytes,
        true,
        ext2.start(),
    )
    .unwrap();

    let rhdr = live2_header(&disk, rel, &live2).unwrap();
    assert_eq!(rhdr, hdr);
    assert!(rhdr.has_fields());
    assert_eq!(
        live2_region(&disk, rel, &live2, &rhdr, 2).unwrap(),
        (rhdr.rows_off + 32, 16)
    );

    // Clear 2 bits inside region 1 and record dead_dl + field lengths.
    let bit_base = (rhdr.rows_off + 16) * 8;
    let mut dead_delta = SiftLive2Dead {
        dl: 42,
        fdl: [0; 14],
    };
    dead_delta.fdl[0] = 15;
    dead_delta.fdl[3] = 27;
    live2_clear(
        &disk,
        rel,
        &live2,
        &rhdr,
        1,
        &[bit_base + 1, bit_base + 9],
        &dead_delta,
    )
    .unwrap();

    let rhdr2 = live2_header(&disk, rel, &live2).unwrap();
    assert_eq!(rhdr2.ndead, 2);
    assert_eq!(rhdr2.dead_dl, 42);
    assert_eq!(live2_dirty(&disk, rel, &live2, &rhdr2).unwrap()[0], 0b0010);
    let fdl = live2_dead_fields(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(fdl[0], 15);
    assert_eq!(fdl[3], 27);

    // Update dead-posting table & verify tbl_ndead catches up to ndead.
    let dead_counts: Vec<u32> = (0..nslots).map(|i| i * 3).collect();
    live2_set_dead(&disk, rel, &live2, &rhdr2, 0, &dead_counts).unwrap();
    assert_eq!(
        live2_dead_all(&disk, rel, &live2, &rhdr2).unwrap(),
        dead_counts
    );
    assert_eq!(live2_header(&disk, rel, &live2).unwrap().tbl_ndead, 2);

    // Write BND2 dirty-block bound overrides & verify FNV-1a checksum round-trip!
    let bh0 = live2_bounds_header(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(bh0.cap, 64);
    let bnd_entries = vec![
        SiftLive2BoundEntry {
            post_off: 1024,
            sb: 1,
            pad: 0,
            blk: [12; 16],
        },
        SiftLive2BoundEntry {
            post_off: 4096,
            sb: 2,
            pad: 0,
            blk: [34; 16],
        },
    ];
    let lsn_before_bnd = disk.current_lsn();
    live2_set_bounds(&disk, rel, &live2, &rhdr2, &bnd_entries, 2).unwrap();
    let bh1 = live2_bounds_header(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(bh1.nentries, 2);
    assert_eq!(bh1.checksum, live2_bounds_checksum(&bnd_entries));
    assert_eq!(
        live2_bounds_read(&disk, rel, &live2, &rhdr2).unwrap(),
        bnd_entries
    );

    // Exceeding BND2 capacity must fail with ErrLimit.
    let too_many = vec![SiftLive2BoundEntry::default(); (bh0.cap as usize) + 1];
    assert!(live2_set_bounds(&disk, rel, &live2, &rhdr2, &too_many, 2).is_err());

    // Crash recovery at lsn_before_bnd cleanly rolls back BND2 to 0 entries while keeping live2 valid.
    let crashed = disk.clone_at_lsn(lsn_before_bnd).unwrap();
    assert!(
        live2_bounds_read(&crashed, rel, &live2, &rhdr2)
            .unwrap()
            .is_empty()
    );

    // Corrupt a BND2 entry byte -> live2_bounds_read MUST detect checksum mismatch!
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let s = tx.register_delta(live2.first).unwrap();
    let ent_off = 24 + (rhdr2.bounds_off() as usize) + 24;
    tx.page_mut(s)[ent_off] ^= 0xFF;
    let _ = tx.commit(&SiftPageValidator).unwrap();
    assert!(live2_bounds_read(&disk, rel, &live2, &rhdr2).is_err());
}
