//! Core portable checks ported from `sqlite/tests/hash.c` and `sqlite/tests/limit.c`.
#![forbid(unsafe_code)]

use sift_abi::hash::{SIFT_FIB64, fmix64, fold64};
use sift_bm25::analyze::{AnalyzerConfig, Stemmer};
use sift_sqlite::write::Pending;

#[test]
fn hash_mixers_pinned() {
    let want: [(u64, u64, u64, u64); 6] = [
        (0x0, 0x0, 0x4D0A_2BBE_35B3_010F, 0x0),
        (0x1, 0x9E37_79B9_7F4A_7C15, 0x7621_2D05_CF59_037C, 0xB456_BCFC_34C2_CB2C),
        (0x2, 0x3C6E_F372_FE94_F82A, 0xFADC_292F_0266_FC35, 0x3ABF_2A20_6506_83E7),
        (u64::MAX, 0x61C8_8646_80B5_83EB, 0xDC0C_D589_63F3_015E, 0x64B5_720B_4B82_5F21),
        (0x0123_4567_89AB_CDEF, 0x0C93_A7B7_9AED_A89B, 0x0007_0715_4C67_448E, 0x87CB_FBFE_8902_2CEA),
        (0xF_4243, 0xD7C5_23BA_C9B6_E37F, 0x76E8_3004_7343_C962, 0xE714_4FF0_F6F2_E94C),
    ];
    for (x, fib, fold, fmix) in want {
        assert_eq!(x.wrapping_mul(SIFT_FIB64), fib, "fib64({x:#x})");
        assert_eq!(fold64(SIFT_FIB64, x), fold, "fold64({x:#x})");
        assert_eq!(fmix64(x), fmix, "fmix64({x:#x})");
    }
}

#[test]
fn pending_buffer_tracks_postings_and_bytes() {
    let mut pending = Pending::new();
    assert!(pending.is_empty());
    assert_eq!(pending.postings(), 0);
    assert_eq!(pending.bytes(), 0);

    pending
        .add(1, b"word", true, || {
            let mut cfg = AnalyzerConfig::new(false, false, Stemmer::builtin(b"").unwrap());
            cfg.accent_fold = false;
            cfg.refresh_hash();
            Ok(cfg)
        })
        .unwrap();
    assert!(!pending.is_empty());
    assert_eq!(pending.postings(), 1);
    assert!(pending.bytes() > 0);

    assert!(pending.remove(1));
    assert!(pending.is_empty());
    pending.clear();
    assert_eq!(pending.postings(), 0);
    assert_eq!(pending.bytes(), 0);
}
