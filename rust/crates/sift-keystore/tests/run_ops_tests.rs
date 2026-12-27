//! Unit tests for `sift_keystore::run_ops`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_keystore::run_ops::{
    KsSegMeta, build_word_slots, collect_epoch_runs, find_run_for_code, probe_word_slots,
    vrun_head_matches, word_slot_capacity,
};
use sift_keystore::{VRUN_MAGIC, VRunHead};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct FakeKsSeg {
    kind: u8,
    epoch: u64,
    base: u64,
    ndocs: u64,
}

impl KsSegMeta for FakeKsSeg {
    fn ks_kind(&self) -> u8 {
        self.kind
    }
    fn ks_epoch(&self) -> u64 {
        self.epoch
    }
    fn ks_base(&self) -> u64 {
        self.base
    }
    fn ks_ndocs(&self) -> u64 {
        self.ndocs
    }
}

#[test]
fn epoch_run_collection_validation_and_lookup() {
    let segs = [
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 7,
            base: 100,
            ndocs: 50,
        },
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 7,
            base: 0,
            ndocs: 100,
        },
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 8,
            base: 0,
            ndocs: 10,
        },
        FakeKsSeg {
            kind: SiftSegKind::Immutable as u8,
            epoch: 7,
            base: 0,
            ndocs: 10,
        },
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 7,
            base: 150,
            ndocs: 0,
        },
    ];
    let runs = collect_epoch_runs(&segs, 7).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].base, 0);
    assert_eq!(runs[1].base, 100);
    assert_eq!(find_run_for_code(&runs, 0), 0);
    assert_eq!(find_run_for_code(&runs, 99), 0);
    assert_eq!(find_run_for_code(&runs, 100), 1);
    assert_eq!(find_run_for_code(&runs, 149), 1);

    let gapped = [
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 7,
            base: 0,
            ndocs: 10,
        },
        FakeKsSeg {
            kind: SiftSegKind::ValRun as u8,
            epoch: 7,
            base: 12,
            ndocs: 5,
        },
    ];
    assert!(collect_epoch_runs(&gapped, 7).is_err());

    let head = VRunHead {
        magic: VRUN_MAGIC,
        version: 1,
        epoch: 7,
        base: 100,
        n: 50,
        pad: 0,
    };
    assert!(vrun_head_matches(&head, 7, 100, 50));
    assert!(!vrun_head_matches(&head, 8, 100, 50));
}

#[test]
fn word_slot_build_and_probe_with_collisions_and_limit() {
    let cap = word_slot_capacity(6);
    assert_eq!(cap, 16);
    let mut slots = vec![0u32; cap];
    // Intentional low-bit hash collisions (all share bottom 4 bits = 3).
    let hashes = [0x103u64, 0x203, 0x303, 0x103, 0x507, 0x609];
    build_word_slots(&mut slots, hashes.len() as u32, |c| hashes[c as usize]);

    let words = [0x103i64, 0x999, 0x507];
    let mut matched = [false; 3];
    let mut hits = 0u32;
    let mut out = Vec::new();
    let ok = probe_word_slots(
        &slots,
        1000,
        &words,
        &mut matched,
        &mut hits,
        |c| hashes[c as usize],
        |code| -> Result<bool, ()> {
            out.push(code);
            Ok(true)
        },
    )
    .unwrap();
    assert!(ok);
    assert_eq!(hits, 2);
    assert_eq!(matched, [true, false, true]);
    assert_eq!(out, vec![1000, 1003, 1004]);

    // Early stop when limit reached.
    let mut limited = Vec::new();
    let ok2 = probe_word_slots(
        &slots,
        1000,
        &words,
        &mut [false; 3],
        &mut 0u32,
        |c| hashes[c as usize],
        |code| -> Result<bool, ()> {
            if !limited.is_empty() {
                return Ok(false);
            }
            limited.push(code);
            Ok(true)
        },
    )
    .unwrap();
    assert!(!ok2);
    assert_eq!(limited.len(), 1);
}
