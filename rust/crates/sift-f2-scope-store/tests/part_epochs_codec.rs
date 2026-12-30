//! Synthetic regression and benchmark tests for `SEC_SCOPE_PART_EPOCHS` (`0x0428`) wire codec
//! and epoch pruning / compaction planner.

use std::mem::size_of;
use std::time::Instant;

use sift_f2_scope_store::part_epochs::{
    SCOPE_EPOCH_F_MONOLITHIC, SCOPE_PART_EPOCHS_MAGIC, SCOPE_PART_EPOCHS_MAX,
    SCOPE_PART_EPOCHS_VERSION, SEC_SCOPE_PART_EPOCHS, ScopePartEpochEntry, ScopePartEpochHdr,
    decode_part_epochs, encode_part_epochs, monolithic_as_epoch0, select_overlapping_epochs,
    should_compact_epochs,
};

fn sample_epoch(i: u32) -> ScopePartEpochEntry {
    let base = i * 4096;
    ScopePartEpochEntry {
        epoch_id: i,
        part_id_lo: i * 10 + 1,
        part_id_hi: i * 10 + 10,
        route_off: base,
        route_len: 512,
        cubes_off: base + 512,
        cubes_len: 2048,
        em_off: base + 2560,
        em_len: 1024,
        min_day: (i as i32) * 30,
        max_day: (i as i32) * 30 + 29,
        flags: 0,
    }
}

#[test]
fn roundtrip_1_to_16_epochs_and_reject_corrupt() {
    assert_eq!(SEC_SCOPE_PART_EPOCHS, 0x0428);
    assert_eq!(SCOPE_PART_EPOCHS_MAX, 16);
    assert_eq!(size_of::<ScopePartEpochEntry>(), 48);
    assert_eq!(ScopePartEpochHdr::WIRE_SIZE, 12);
    assert_eq!(ScopePartEpochEntry::WIRE_SIZE, 48);

    for k in 1..=SCOPE_PART_EPOCHS_MAX {
        let entries: Vec<ScopePartEpochEntry> = (0..k as u32).map(sample_epoch).collect();
        let encoded = encode_part_epochs(&entries, 0x0000_0005).expect("encode");
        assert_eq!(
            encoded.len(),
            ScopePartEpochHdr::WIRE_SIZE + k * ScopePartEpochEntry::WIRE_SIZE
        );

        let (hdr, decoded) = decode_part_epochs(&encoded).expect("decode");
        assert_eq!(hdr.magic, SCOPE_PART_EPOCHS_MAGIC);
        assert_eq!(hdr.version, SCOPE_PART_EPOCHS_VERSION);
        assert_eq!(hdr.nepochs, k as u16);
        assert_eq!(hdr.flags, 0x0000_0005);
        assert_eq!(decoded, entries);
    }

    // Reject > SCOPE_PART_EPOCHS_MAX on encode.
    let too_many: Vec<ScopePartEpochEntry> = (0..=(SCOPE_PART_EPOCHS_MAX as u32))
        .map(sample_epoch)
        .collect();
    assert!(encode_part_epochs(&too_many, 0).is_err());

    // Reject corrupt magic, bad version, truncated buffer, and trailing bytes.
    let valid = encode_part_epochs(&[sample_epoch(0)], 0).expect("valid");
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(decode_part_epochs(&bad_magic).is_err());

    let mut bad_ver = valid.clone();
    bad_ver[4] = 99;
    assert!(decode_part_epochs(&bad_ver).is_err());

    assert!(decode_part_epochs(&valid[..valid.len() - 1]).is_err());
    assert!(decode_part_epochs(&valid[..8]).is_err());

    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(decode_part_epochs(&trailing).is_err());
}

#[test]
fn window_pruning_skips_out_of_window_epochs() {
    // 16 non-overlapping 30-day epochs: [0..29], [30..59], ..., [450..479].
    let epochs: Vec<ScopePartEpochEntry> = (0..16u32).map(sample_epoch).collect();

    // Window [100, 140] overlaps only epoch 3 ([90..119]) and epoch 4 ([120..149]).
    assert_eq!(select_overlapping_epochs(&epochs, 100, 140), vec![3, 4]);
    // Exact boundary day 30 hits only epoch 1 ([30..59]).
    assert_eq!(select_overlapping_epochs(&epochs, 30, 30), vec![1]);
    // Out-of-range windows skip all 16 epochs.
    assert!(select_overlapping_epochs(&epochs, -100, -1).is_empty());
    assert!(select_overlapping_epochs(&epochs, 480, 600).is_empty());
    // Inverted window selects nothing.
    assert!(select_overlapping_epochs(&epochs, 200, 100).is_empty());
    // Full span hits all 16 epochs.
    assert_eq!(
        select_overlapping_epochs(&epochs, 0, 479),
        (0..16).collect::<Vec<usize>>()
    );

    // Micro-benchmark O(K) window pruning over 10,000 queries.
    let t0 = Instant::now();
    let mut hits = 0usize;
    for q in 0..10_000i32 {
        let lo = (q % 450) - 10;
        let hi = lo + 25;
        hits += select_overlapping_epochs(&epochs, lo, hi).len();
    }
    let dt = t0.elapsed();
    assert!(hits > 0);
    eprintln!(
        "SEC_SCOPE_PART_EPOCHS window pruning (10k queries x 16 epochs): {:?} (total hits={})",
        dt, hits
    );
}

#[test]
fn compaction_trigger_policy() {
    for n in 0..=SCOPE_PART_EPOCHS_MAX {
        assert!(!should_compact_epochs(n, false));
        assert!(should_compact_epochs(n, true));
    }
    assert!(should_compact_epochs(SCOPE_PART_EPOCHS_MAX + 1, false));
    assert!(should_compact_epochs(SCOPE_PART_EPOCHS_MAX + 1, true));
}

#[test]
fn monolithic_format_25_auto_upgrade_to_epoch0() {
    let ep0 = monolithic_as_epoch0(1, 500, 64, 4096, 4160, 65536, 69696, 8192, -365, 3650);
    assert_eq!(ep0.epoch_id, 0);
    assert_eq!(ep0.part_id_lo, 1);
    assert_eq!(ep0.part_id_hi, 500);
    assert_eq!(ep0.route_off, 64);
    assert_eq!(ep0.route_len, 4096);
    assert_eq!(ep0.cubes_off, 4160);
    assert_eq!(ep0.cubes_len, 65536);
    assert_eq!(ep0.em_off, 69696);
    assert_eq!(ep0.em_len, 8192);
    assert_eq!(ep0.min_day, -365);
    assert_eq!(ep0.max_day, 3650);
    assert_ne!(ep0.flags & SCOPE_EPOCH_F_MONOLITHIC, 0);

    let wire = encode_part_epochs(&[ep0], 0).expect("encode epoch0");
    let (hdr, decoded) = decode_part_epochs(&wire).expect("decode epoch0");
    assert_eq!(hdr.nepochs, 1);
    assert_eq!(decoded, vec![ep0]);
    assert_eq!(select_overlapping_epochs(&decoded, 0, 30), vec![0]);
    assert!(select_overlapping_epochs(&decoded, 4000, 4100).is_empty());

    // Unbounded monolithic epoch 0 matches any valid day window.
    let unbounded = monolithic_as_epoch0(1, 500, 0, 100, 100, 200, 300, 400, i32::MIN, i32::MAX);
    assert_eq!(
        select_overlapping_epochs(&[unbounded], -10_000, 10_000),
        vec![0]
    );
}
