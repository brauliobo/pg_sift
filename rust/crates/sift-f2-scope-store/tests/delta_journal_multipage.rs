//! Synthetic regression and backward-compatibility tests for Format Track 10A:
//! - `SDJ1` v1 inline (`<= 8 KiB`) backward compatibility
//! - Multi-page out-of-line `SDJ1` (`> INLINE_CAP`, up to 64 MiB) + `base_nbytes64 > u32::MAX`
//! - 15% auto-compaction threshold and `> 64 MiB` rejection

use sift_f2_scope_store::delta_journal::{
    BoundedDeltaBuf, SIFT_SCOPE_DELTA_MAGIC, SIFT_SCOPE_DELTA_VER, SIFT_SCOPE_DJ_HDR_LEN,
    SIFT_SCOPE_DJ_INLINE_CAP, SIFT_SCOPE_DJ_LZ4, SIFT_SCOPE_DJ_MAX_BYTES,
    SIFT_SCOPE_DJ_MAX_RAW_BYTES, SIFT_SCOPE_DJ_OUT_OF_LINE, SIFT_SCOPE_DJ_ZSTD,
    SIFT_SCOPE_POOL_MAX_INLINE, ScopeDeltaJournalHeader, dj_effective_base_nbytes,
    dj_max_journal_bytes, dj_max_raw_bytes, dj_needs_out_of_line, dj_should_compact,
    dj_write_exceeds_budget, scpool_clamp_inline_limit,
};
use sift_f2_wire::page::crc32c;

#[test]
fn sdj1_inline_backward_compat_roundtrip() {
    // Construct a legacy v1 SDJ1 header (flags without OUT_OF_LINE, reserved = [0, 0]).
    let payload = vec![0x5Au8; 1024];
    let sec_len = (SIFT_SCOPE_DJ_HDR_LEN + payload.len()) as u64;
    assert!(sec_len <= SIFT_SCOPE_DJ_INLINE_CAP as u64);

    let mut raw_hdr = [0u8; SIFT_SCOPE_DJ_HDR_LEN];
    raw_hdr[0..4].copy_from_slice(&SIFT_SCOPE_DELTA_MAGIC.to_le_bytes());
    raw_hdr[4..6].copy_from_slice(&SIFT_SCOPE_DELTA_VER.to_le_bytes());
    raw_hdr[6..8].copy_from_slice(&SIFT_SCOPE_DJ_LZ4.to_le_bytes());
    raw_hdr[8..16].copy_from_slice(&42u64.to_le_bytes()); // base_part_gen
    raw_hdr[16..20].copy_from_slice(&7u32.to_le_bytes()); // base_header_blk
    raw_hdr[20..24].copy_from_slice(&500_000u32.to_le_bytes()); // base_nbytes
    raw_hdr[24..28].copy_from_slice(&12u32.to_le_bytes()); // nkeys
    raw_hdr[28..32].copy_from_slice(&(payload.len() as u32).to_le_bytes()); // raw_len
    raw_hdr[32..36].copy_from_slice(&(payload.len() as u32).to_le_bytes()); // comp_len
    raw_hdr[36..40].copy_from_slice(&crc32c(&payload).to_le_bytes());
    raw_hdr[40..48].copy_from_slice(&sec_len.to_le_bytes());
    // reserved[0..2] = 0

    let hdr = ScopeDeltaJournalHeader::decode(&raw_hdr, sec_len)
        .expect("legacy v1 SDJ1 header must decode cleanly");
    assert_eq!(hdr.flags, SIFT_SCOPE_DJ_LZ4);
    assert_eq!(hdr.flags & SIFT_SCOPE_DJ_OUT_OF_LINE, 0);
    assert_eq!(hdr.base_part_gen, 42);
    assert_eq!(hdr.base_header_blk, 7);
    assert_eq!(hdr.base_nbytes, 500_000);
    assert_eq!(hdr.reserved, [0, 0]);
    assert_eq!(hdr.effective_base_nbytes(), 500_000);
    assert_eq!(
        dj_effective_base_nbytes(hdr.base_nbytes, hdr.reserved[0], hdr.flags),
        500_000
    );

    // Building a new small journal for a < 4 GiB base must stay v1-compatible (no OUT_OF_LINE).
    let built = ScopeDeltaJournalHeader::build(
        42,
        7,
        500_000,
        12,
        payload.len() as u32,
        payload.len() as u32,
        SIFT_SCOPE_DJ_LZ4,
        crc32c(&payload),
    )
    .expect("inline v1 journal must fit within budget");
    assert_eq!(built.flags & SIFT_SCOPE_DJ_OUT_OF_LINE, 0);
    assert_eq!(built.reserved[0], 0);
    assert_eq!(built.encode(), raw_hdr);
}

#[test]
fn sdj1_out_of_line_multipage_and_base_nbytes64_roundtrip() {
    const BASE_9GIB: u64 = 9 * 1024 * 1024 * 1024;
    assert!(BASE_9GIB > u64::from(u32::MAX));

    // 64 KiB payload (> SIFT_SCOPE_DJ_INLINE_CAP, spans multiple pages).
    let payload: Vec<u8> = (0..(64 * 1024))
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let sec_len = (SIFT_SCOPE_DJ_HDR_LEN + payload.len()) as u64;
    assert!(sec_len > SIFT_SCOPE_DJ_INLINE_CAP as u64);
    assert!(dj_needs_out_of_line(sec_len, BASE_9GIB));
    assert!(!dj_write_exceeds_budget(sec_len, BASE_9GIB));

    let crc = crc32c(&payload);
    let hdr = ScopeDeltaJournalHeader::build(
        999,
        1234,
        BASE_9GIB,
        150,
        payload.len() as u32,
        payload.len() as u32,
        SIFT_SCOPE_DJ_ZSTD,
        crc,
    )
    .expect("64 KiB out-of-line journal on 9 GiB base must succeed");

    assert_ne!(hdr.flags & SIFT_SCOPE_DJ_OUT_OF_LINE, 0);
    assert_ne!(hdr.flags & SIFT_SCOPE_DJ_ZSTD, 0);
    assert_eq!(hdr.base_nbytes, u32::MAX);
    assert_eq!(hdr.reserved[0], BASE_9GIB);
    assert_eq!(hdr.effective_base_nbytes(), BASE_9GIB);

    let wire = hdr.encode();
    let mut section = Vec::with_capacity(sec_len as usize);
    section.extend_from_slice(&wire);
    section.extend_from_slice(&payload);

    let decoded = ScopeDeltaJournalHeader::decode(&section[..SIFT_SCOPE_DJ_HDR_LEN], sec_len)
        .expect("out-of-line SDJ1 must decode cleanly");
    assert_eq!(decoded, hdr);
    assert_eq!(decoded.effective_base_nbytes(), BASE_9GIB);
    assert_eq!(crc32c(&section[SIFT_SCOPE_DJ_HDR_LEN..]), decoded.crc32c);

    // Small payload on > 4 GiB base must also set OUT_OF_LINE to preserve base_nbytes64.
    let small_len = 512u32;
    let small_hdr = ScopeDeltaJournalHeader::build(
        1000,
        1235,
        BASE_9GIB,
        4,
        small_len,
        small_len,
        0,
        0x1234_5678,
    )
    .expect("small journal on 9 GiB base must succeed");
    assert_ne!(small_hdr.flags & SIFT_SCOPE_DJ_OUT_OF_LINE, 0);
    assert_eq!(small_hdr.base_nbytes, u32::MAX);
    assert_eq!(small_hdr.reserved[0], BASE_9GIB);
    assert_eq!(small_hdr.effective_base_nbytes(), BASE_9GIB);
}

#[test]
fn sdj1_budget_compaction_and_64mib_cap() {
    assert_eq!(SIFT_SCOPE_DJ_MAX_BYTES, 64 * 1024 * 1024);

    // Tiny bases floor at SIFT_SCOPE_DJ_INLINE_CAP.
    assert_eq!(dj_max_journal_bytes(0), SIFT_SCOPE_DJ_INLINE_CAP);
    assert_eq!(dj_max_journal_bytes(10_000), SIFT_SCOPE_DJ_INLINE_CAP);

    // Medium bases scale at 15% of base_nbytes.
    assert_eq!(dj_max_journal_bytes(1_000_000), 150_000);
    assert_eq!(dj_max_journal_bytes(100_000_000), 15_000_000);

    // Large bases (> ~427 MiB) cap at 64 MiB.
    const BASE_9GIB: u64 = 9 * 1024 * 1024 * 1024;
    assert_eq!(dj_max_journal_bytes(BASE_9GIB), SIFT_SCOPE_DJ_MAX_BYTES);
    assert_eq!(dj_max_journal_bytes(u64::MAX), SIFT_SCOPE_DJ_MAX_BYTES);

    // 15% auto-compaction threshold for medium base (1 MiB -> 15% = 157_286.4 B).
    let base_1mib = 1024 * 1024u64;
    assert!(!dj_should_compact(150_000, base_1mib));
    assert!(dj_should_compact(160_000, base_1mib));
    assert!(!dj_write_exceeds_budget(150_000, base_1mib));
    assert!(dj_write_exceeds_budget(160_000, base_1mib));

    // > 64 MiB rejection even on a 9 GiB base (where 15% is 1.35 GiB).
    let max_b = SIFT_SCOPE_DJ_MAX_BYTES as u64;
    assert!(!dj_write_exceeds_budget(max_b, BASE_9GIB));
    assert!(dj_write_exceeds_budget(max_b + 1, BASE_9GIB));
    assert!(!dj_should_compact(max_b - 1, BASE_9GIB));
    assert!(dj_should_compact(max_b, BASE_9GIB));

    let too_big = ScopeDeltaJournalHeader::build(
        55,
        10,
        BASE_9GIB,
        100,
        (SIFT_SCOPE_DJ_MAX_BYTES + 1) as u32,
        (SIFT_SCOPE_DJ_MAX_BYTES + 1) as u32,
        0,
        0,
    );
    assert!(
        too_big.is_none(),
        "journal exceeding 64 MiB must be rejected"
    );
}

#[test]
fn sdj1_rejects_unknown_flags_and_corrupt_header() {
    let hdr = ScopeDeltaJournalHeader::build(1, 2, 1_000_000, 5, 256, 256, 0, 0xABCD).unwrap();
    let mut wire = hdr.encode();
    let sec_len = (SIFT_SCOPE_DJ_HDR_LEN + 256) as u64;

    // Unknown flag bit (1 << 3) must fail decode.
    wire[6..8].copy_from_slice(&(1u16 << 3).to_le_bytes());
    assert!(ScopeDeltaJournalHeader::decode(&wire, sec_len).is_none());

    // Mismatched section length must fail decode.
    let valid_wire = hdr.encode();
    assert!(ScopeDeltaJournalHeader::decode(&valid_wire, sec_len + 1).is_none());
}

#[test]
fn bounded_delta_buf_caps_and_flags_overflow() {
    const CAP: u64 = 64 * 1024;
    let mut buf = BoundedDeltaBuf::new(CAP);
    assert!(!buf.exceeded());
    assert!(buf.as_slice().is_empty());

    // Feed 16 KiB chunks up to exact cap (4 * 16 KiB == 64 KiB).
    let chunk = vec![0xA5u8; 16 * 1024];
    for i in 1..=4 {
        assert!(buf.append(&chunk));
        assert!(!buf.exceeded());
        assert_eq!(buf.as_slice().len(), i * 16 * 1024);
    }

    // Next byte pushes past cap: must set exceeded, never grow past cap, never panic.
    assert!(!buf.append(&[0x01]));
    assert!(buf.exceeded());
    assert!(buf.as_slice().len() as u64 <= CAP);
    assert_eq!(buf.as_slice().len() as u64, CAP);

    // Subsequent chunks remain rejected once exceeded.
    assert!(!buf.append(&chunk));
    assert!(buf.exceeded());
    assert_eq!(buf.as_slice().len() as u64, CAP);

    // Partial chunk overflow leaves previously accepted bytes capped at <= cap.
    let mut buf2 = BoundedDeltaBuf::new(CAP);
    let big_chunk = vec![0x3Cu8; 40 * 1024];
    assert!(buf2.append(&big_chunk));
    assert!(!buf2.exceeded());
    assert!(!buf2.append(&big_chunk));
    assert!(buf2.exceeded());
    assert_eq!(buf2.as_slice().len(), 40 * 1024);
    assert!(buf2.as_slice().len() as u64 <= CAP);
}

#[test]
fn dj_max_raw_bytes_bounds_small_and_huge_scopes() {
    const PG_1GIB: u64 = 1024 * 1024 * 1024;
    assert_eq!(SIFT_SCOPE_DJ_MAX_RAW_BYTES, 256 * 1024 * 1024);
    assert!(SIFT_SCOPE_DJ_MAX_RAW_BYTES < PG_1GIB);

    let floor = (SIFT_SCOPE_DJ_INLINE_CAP as u64) * 8;
    assert_eq!(dj_max_raw_bytes(0), floor);
    assert_eq!(dj_max_raw_bytes(10 * 1024), floor);

    let small = dj_max_raw_bytes(100 * 1024);
    assert_eq!(small, (dj_max_journal_bytes(100 * 1024) as u64) * 8);
    assert!(small >= floor);
    assert!(small <= SIFT_SCOPE_DJ_MAX_RAW_BYTES);
    assert!(small < PG_1GIB);

    let medium = dj_max_raw_bytes(100 * 1024 * 1024);
    assert_eq!(medium, (dj_max_journal_bytes(100 * 1024 * 1024) as u64) * 8);
    assert!(medium <= SIFT_SCOPE_DJ_MAX_RAW_BYTES);

    const BASE_9GIB: u64 = 9 * 1024 * 1024 * 1024;
    let huge = dj_max_raw_bytes(BASE_9GIB);
    assert_eq!(huge, SIFT_SCOPE_DJ_MAX_RAW_BYTES);
    assert!(huge < PG_1GIB);
    assert_eq!(dj_max_raw_bytes(u64::MAX), SIFT_SCOPE_DJ_MAX_RAW_BYTES);
}

#[test]
fn scpool_clamp_inline_limit_caps_at_max_inline() {
    const FOUR_GIB: u64 = 4 * 1024 * 1024 * 1024;
    const PG_MAX_ALLOC: u64 = 0x3fff_ffff;
    assert_eq!(SIFT_SCOPE_POOL_MAX_INLINE, (PG_MAX_ALLOC / 2) - 1);

    assert_eq!(
        scpool_clamp_inline_limit(FOUR_GIB),
        SIFT_SCOPE_POOL_MAX_INLINE
    );
    assert!(scpool_clamp_inline_limit(FOUR_GIB) <= SIFT_SCOPE_POOL_MAX_INLINE);
    assert_eq!(
        scpool_clamp_inline_limit(u64::MAX),
        SIFT_SCOPE_POOL_MAX_INLINE
    );

    assert_eq!(scpool_clamp_inline_limit(0), 0);
    assert_eq!(
        scpool_clamp_inline_limit(64 * 1024 * 1024),
        64 * 1024 * 1024
    );
    assert_eq!(
        scpool_clamp_inline_limit(SIFT_SCOPE_POOL_MAX_INLINE),
        SIFT_SCOPE_POOL_MAX_INLINE
    );
}
