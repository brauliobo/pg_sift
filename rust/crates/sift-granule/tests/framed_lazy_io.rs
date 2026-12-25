#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TestCompHost, make_tids};
use sift_codec::CcAlg;
use sift_granule::enc_str::fsst_beats_block;
use sift_granule::{
    CENC_FLOAT_BSS, CENC_INT_FOR, CENC_STR_BLOCK, ColIn, CompressTier, CountingSource, ENC_FRAMED,
    GranuleIn, GranuleView, LazyGranule, SliceSource, encode_granule,
};

#[test]
fn framed_partial_io_reads_strictly_proportional_bytes() {
    let host = TestCompHost::new();
    let n = 8192usize; // 32 frames of 256 rows each
    let tids = make_tids(n, 0);

    // Large high-entropy int64s (>= 16 KiB) -> framed INT_FOR
    let ints: Vec<i64> = (0..n as u64)
        .map(|i| {
            let x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
            (x & 0x000F_FFFF_FFFF) as i64
        })
        .collect();
    // Large strings -> framed STR_BLOCK
    let strs_owned: Vec<String> = (0..n)
        .map(|i| format!("payload-{i:06}-{}", "x".repeat(48 + (i % 24))))
        .collect();
    let str_refs: Vec<&[u8]> = strs_owned.iter().map(|s| s.as_bytes()).collect();
    // Floats with 16 distinct exponents & repeating low bytes -> framed FLOAT_BSS
    let floats: Vec<f64> = (0..n)
        .map(|i| {
            let exp: u64 = 1000 + ((i as u64) % 32) * 3;
            let sign: u64 = ((i as u64) & 1) << 63;
            let mant: u64 = (((i as u64) * 7) & 0xFFFF) << 16;
            f64::from_bits(sign | (exp << 52) | mant)
        })
        .collect();

    let cols = [
        ColIn::int(&ints, None),
        ColIn::str(&str_refs, None),
        ColIn::float(&floats, None),
    ];
    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::ColdL2;
    inp.compress_alg = Some(CcAlg::Zstd);
    inp.framed = true;

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();
    let full_view = GranuleView::open(&rec, Some(&desc), None).unwrap();

    // Verify all 3 columns encoded as SIFT_ENC_FRAMED
    assert_eq!(full_view.col_ref(0).unwrap().enc, CENC_INT_FOR | ENC_FRAMED);
    assert_eq!(
        full_view.col_ref(1).unwrap().enc,
        CENC_STR_BLOCK | ENC_FRAMED
    );
    assert_eq!(
        full_view.col_ref(2).unwrap().enc,
        CENC_FLOAT_BSS | ENC_FRAMED
    );

    let int_chunk_len = u64::from(full_view.col_ref(0).unwrap().len);
    let str_chunk_len = u64::from(full_view.col_ref(1).unwrap().len);
    let f8_chunk_len = u64::from(full_view.col_ref(2).unwrap().len);

    // 1. Open LazyGranule and load ONLY 1 surviving frame (rows in frame 17: 4352..4608)
    let src = CountingSource::new(SliceSource::new(&rec));
    let mut lg = LazyGranule::open(&src, 0, desc, cols.len()).unwrap();
    let open_bytes = src.bytes_read();
    assert_eq!(open_bytes, (16 + (cols.len() + 1) * 16) as u64);
    src.reset_counts();

    let probe_1frame = [4360u16, 4400, 4590];
    let (bytes_1, sparse_1) = lg.load_framed(&src, &[1, 2, 3], &probe_1frame).unwrap();
    assert_eq!(bytes_1, src.bytes_read());
    assert_eq!(
        sparse_1, 3,
        "all 3 framed columns should use partial frame I/O"
    );

    let total_chunk_bytes = int_chunk_len + str_chunk_len + f8_chunk_len;
    assert!(
        bytes_1 * 8 < total_chunk_bytes,
        "reading 1/32 frames must read far less than 1/8 of chunk bytes (read {bytes_1} vs total {total_chunk_bytes})"
    );
    // Untouched frames must NEVER be marked loaded
    assert!(lg.is_frame_loaded(1, 17));
    assert!(!lg.is_frame_loaded(1, 0));
    assert!(!lg.is_frame_loaded(1, 31));
    assert!(lg.is_frame_loaded(2, 17));
    assert!(!lg.is_frame_loaded(2, 5));

    // Point reads on the partially loaded granule must succeed bit-for-bit!
    let pview = lg.view(None).unwrap();
    let (pi, pinl) = pview.point_ints(0, &probe_1frame, &host).unwrap();
    let ps = pview.point_strs(1, &probe_1frame, &host).unwrap();
    let (pf, pfnl) = pview.point_f8(2, &probe_1frame, &host).unwrap();
    for (j, &r) in probe_1frame.iter().enumerate() {
        let ru = usize::from(r);
        assert!(!pinl[j] && !pfnl[j]);
        assert_eq!(pi[j], ints[ru]);
        assert_eq!(ps[j].bytes.as_deref(), Some(str_refs[ru]));
        assert_eq!(pf[j].to_bits(), floats[ru].to_bits());
    }

    // 2. Compare 1 frame vs 4 frames: bytes_read grows proportionally with surviving frames
    let src4 = CountingSource::new(SliceSource::new(&rec));
    let mut lg4 = LazyGranule::open(&src4, 0, desc, cols.len()).unwrap();
    src4.reset_counts();
    let probe_4frames = [10u16, 1030, 3080, 7950]; // 4 distinct frames: 0, 4, 12, 31
    let (bytes_4, sparse_4) = lg4.load_framed(&src4, &[1, 2, 3], &probe_4frames).unwrap();
    assert_eq!(sparse_4, 3);
    assert!(bytes_4 > bytes_1 * 2);
    assert!(bytes_4 * 3 < total_chunk_bytes);

    let pview4 = lg4.view(None).unwrap();
    let (pi4, _) = pview4.point_ints(0, &probe_4frames, &host).unwrap();
    let ps4 = pview4.point_strs(1, &probe_4frames, &host).unwrap();
    let (pf4, _) = pview4.point_f8(2, &probe_4frames, &host).unwrap();
    for (j, &r) in probe_4frames.iter().enumerate() {
        let ru = usize::from(r);
        assert_eq!(pi4[j], ints[ru]);
        assert_eq!(ps4[j].bytes.as_deref(), Some(str_refs[ru]));
        assert_eq!(pf4[j].to_bits(), floats[ru].to_bits());
    }

    // 3. Verify untouched frames are NEVER read even when poisoned in the backing buffer
    let mut poisoned = rec.clone();
    let cref_int = full_view.col_ref(0).unwrap();
    let int_table = 8 + ((33 * 4 + 7) & !7);
    let f0_lo = u32::from_le_bytes(
        rec[cref_int.off as usize + 8..cref_int.off as usize + 12]
            .try_into()
            .unwrap(),
    ) as usize;
    let f0_hi = u32::from_le_bytes(
        rec[cref_int.off as usize + 12..cref_int.off as usize + 16]
            .try_into()
            .unwrap(),
    ) as usize;
    poisoned[cref_int.off as usize + int_table + f0_lo..cref_int.off as usize + int_table + f0_hi]
        .fill(0xFF);
    let src_poison = CountingSource::new(SliceSource::new(&poisoned));
    let mut lg_poison = LazyGranule::open(&src_poison, 0, desc, cols.len()).unwrap();
    let (_, sp_poison) = lg_poison
        .load_framed(&src_poison, &[1], &[4360u16, 4400])
        .unwrap();
    assert_eq!(sp_poison, 1);
    let (pi_ok, _) = lg_poison
        .view(None)
        .unwrap()
        .point_ints(0, &[4360u16, 4400], &host)
        .unwrap();
    assert_eq!(pi_ok, vec![ints[4360], ints[4400]]);

    // 4. When >= 50% of frames are touched, falls back to full chunk load
    let src_many = CountingSource::new(SliceSource::new(&rec));
    let mut lg_many = LazyGranule::open(&src_many, 0, desc, cols.len()).unwrap();
    let many_rows: Vec<u16> = (0..20).map(|f| (f * 256 + 1) as u16).collect();
    let (_, sparse_many) = lg_many
        .load_framed(&src_many, &[1, 2, 3], &many_rows)
        .unwrap();
    assert_eq!(sparse_many, 0);
    assert!(lg_many.is_chunk_loaded(1));
    assert!(lg_many.is_chunk_loaded(2));
    assert!(lg_many.is_chunk_loaded(3));
}

#[test]
fn framed_large_bloat_guard_and_fsst_5pct_margin() {
    let host = TestCompHost::new();
    let n = 4096usize;
    let tids = make_tids(n, 0);

    // Random-spread 64-bit ints (> 16 KiB) encode well framed with <= 115% bloat
    let ints: Vec<i64> = (0..n as u64)
        .map(|i| (i.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> 12) as i64)
        .collect();
    let cols = [ColIn::int(&ints, None)];

    let mut plain_in = GranuleIn::new(&tids, &cols);
    plain_in.tier = CompressTier::WarmL1;
    let mut plain_rec = Vec::new();
    let plain_desc = encode_granule(&mut plain_rec, &plain_in, &host).unwrap();
    let plain_len = GranuleView::open(&plain_rec, Some(&plain_desc), None)
        .unwrap()
        .col_ref(0)
        .unwrap()
        .len;

    let mut fl_in = GranuleIn::new(&tids, &cols);
    fl_in.tier = CompressTier::WarmL1;
    fl_in.framed_large = true;
    let mut fl_rec = Vec::new();
    let fl_desc = encode_granule(&mut fl_rec, &fl_in, &host).unwrap();
    let fl_view = GranuleView::open(&fl_rec, Some(&fl_desc), None).unwrap();
    let fl_ref = fl_view.col_ref(0).unwrap();
    assert_ne!(
        fl_ref.enc & ENC_FRAMED,
        0,
        "framed_large should frame >=16KiB int chunk"
    );
    assert!(
        u64::from(fl_ref.len) * 100 <= u64::from(plain_len) * 115,
        "framed_large must honor <= 115% bloat guard (framed={} vs plain={})",
        fl_ref.len,
        plain_len
    );
    let (decoded, _) = fl_view.decode_ints(0, &host).unwrap();
    assert_eq!(decoded, ints);

    // Verify exact 5% FSST margin over framed STR_BLOCK on ColdL2
    assert!(fsst_beats_block(105, 100, CompressTier::ColdL2, true));
    assert!(!fsst_beats_block(106, 100, CompressTier::ColdL2, true));
    assert!(fsst_beats_block(100, 100, CompressTier::ColdL2, false));
    assert!(!fsst_beats_block(101, 100, CompressTier::ColdL2, false));
}
