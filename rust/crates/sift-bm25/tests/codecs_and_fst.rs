#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wire-format parity tests for varint/hash, `FST1`, `sift_bitmap` (`LIST` / `GROUPED` /
//! `ARRAY` / `PACKED` / `POFF64` / `gallop_tid` / `om_scan` / `ef_pack`), `PostingWriter` +
//! `PostingCursor` (`FMT1..FMT11`, `SiftBmw128`, `SiftListRestart`, `SiftTfCkpt`, `posblk`),
//! and `live2` `BND2` wire structs.

use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::bitmap::{
    BitmapCursor, BlobKind, ContainerType, EncodeOpts, SIFT_BLOB_GROUPED, SIFT_BLOB_LIST,
    blob_kind, blob_n, check_blob, chunk_check, chunk_count, chunk_encode, chunk_offsets,
    chunk_pagemask, decode_blob_tids, ef_decode, ef_highs, ef_l, ef_lows, ef_pack, ef_rank,
    encode_blob, gallop_tid, om_scan, sift_tid,
};
use sift_bm25::dict::fst::{Fst, FstBuilder, FstHeader, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use sift_bm25::posting::posblk::{PosBlk, pos_decode_record, posblk_put};
use sift_bm25::posting::{
    PostingCursor, PostingWriter, ScoreRef, SiftBmw128, SiftGroupScore, SiftGroupedSideHdr,
    SiftListRestart, SiftTfCkpt, SiftWinDirEnt, TfPos, tf_decode, tf_encode,
};
use sift_bm25::segment::live::{
    Live2BoundEntry, Live2BoundsHdr, Live2Header, LiveHeader, SIFT_LIVE2_BOUNDS_MAGIC,
    live2_bounds_checksum,
};
use sift_bm25::segment::{
    DocSbRef, FieldDlRef, FieldDlTrailer, SiftSegEntry, encode_dl_row, expand_dl,
};
use sift_bm25::varint::{fnv1a_32, get_u24, get_varint64_n, put_u24, term_hash, term_hash64};

#[test]
fn wire_struct_sizes_and_roundtrips_match_c_spec() {
    assert_eq!(SiftBmw128::WIRE_SIZE, 4);
    assert_eq!(SiftGroupScore::WIRE_SIZE, 12);
    assert_eq!(SiftGroupedSideHdr::WIRE_SIZE, 8);
    assert_eq!(SiftWinDirEnt::WIRE_SIZE, 8);
    assert_eq!(SiftTfCkpt::WIRE_SIZE, 24);
    assert_eq!(SiftListRestart::WIRE_SIZE, 24);
    assert_eq!(LiveHeader::WIRE_SIZE, 8);
    assert_eq!(Live2Header::WIRE_SIZE, 48);
    assert_eq!(Live2BoundsHdr::WIRE_SIZE, 24);
    assert_eq!(Live2BoundEntry::WIRE_SIZE, 32);
    assert_eq!(SiftSegEntry::WIRE_SIZE, 56);
    assert_eq!(DocSbRef::WIRE_SIZE, 16);
    assert_eq!(FieldDlRef::WIRE_SIZE, 16);
    assert_eq!(FieldDlTrailer::WIRE_SIZE, 272);

    // Varint & zigzag edge values
    for &v in &[0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX] {
        let mut buf = Vec::new();
        put_varint(&mut buf, v);
        assert_eq!(get_varint64_n(&buf), Some((v, buf.len())));
    }
    for &s in &[
        0i64,
        -1,
        1,
        -2,
        2,
        i32::MIN as i64,
        i32::MAX as i64,
        i64::MIN,
        i64::MAX,
    ] {
        assert_eq!(unzigzag(zigzag(s)), s);
    }
    for &v in &[0u32, 1, 0x12_3456, 0xFF_FFFF] {
        assert_eq!(get_u24(put_u24(v)), v);
    }

    // Stable term hash determinism
    let h64 = term_hash64(b"hospitality");
    assert_eq!(term_hash(b"hospitality"), (h64 >> 32) as u32);
    assert_ne!(term_hash64(b"hospitality"), term_hash64(b"hospitaliti"));

    // BND2 FNV-1a checksum sensitivity
    let mut e = Live2BoundEntry {
        post_off: 4096,
        sb: 7,
        pad: 0,
        blk: [120; 16],
    };
    let c1 = live2_bounds_checksum(&[e]);
    assert_eq!(c1, fnv1a_32(&e.to_le_bytes()));
    e.blk[5] = 119;
    assert_ne!(live2_bounds_checksum(&[e]), c1);
    let bh = Live2BoundsHdr {
        magic: SIFT_LIVE2_BOUNDS_MAGIC,
        cap: 256,
        nentries: 1,
        ndead: 3,
        checksum: c1,
        pad: 0,
    };
    assert_eq!(Live2BoundsHdr::from_le_bytes(bh.to_le_bytes()), bh);
}

#[test]
fn fst1_build_lookup_prefix_fuzzy_wildcard_and_regex() {
    let mut terms: Vec<(&[u8], u64)> = vec![
        (b"apple", 0),
        (b"application", 0),
        (b"apply", 1),
        (b"banana", 1),
        (b"band", 2),
        (b"bandana", 2),
        (b"caf\xC3\xA9", 3), // café
        (b"cat", 3),
        (b"caterpillar", 4),
        (b"dog", 5),
        (b"dogs", 5),
        (b"dorm", 6),
    ];
    terms.sort_by_key(|&(t, _)| t);

    let mut builder = FstBuilder::new();
    for &(t, blk) in &terms {
        builder.add(t, blk).unwrap();
    }
    let (hdr, payload) = builder.finish();
    assert_eq!(hdr.magic, SIFT_FST_MAGIC);
    assert_eq!(hdr.version, SIFT_FST_VERSION);
    assert_eq!(hdr.fst_bytes, payload.len() as u64);
    assert_eq!(FstHeader::from_le_bytes(hdr.to_le_bytes()), hdr);

    let fst = Fst::open_mem(payload).unwrap();
    for &(t, blk) in &terms {
        assert_eq!(fst.lookup(t), Some(blk));
    }
    assert_eq!(fst.lookup(b"missing"), None);
    assert_eq!(fst.lookup(b"app"), None);

    // Prefix scan
    let mut blks = Vec::new();
    fst.scan_prefix(b"app", None, &mut |b| {
        blks.push(b);
        true
    });
    assert_eq!(blks, vec![0, 1]);

    // Fuzzy Levenshtein scan (1 edit from "band" -> "band", "banana" is 2 edits away)
    blks.clear();
    let tail: Vec<char> = "and".chars().collect();
    assert!(fst.scan_fuzzy(b"b", &tail, 1, None, &mut |b| {
        blks.push(b);
        true
    }));
    assert_eq!(blks, vec![2]);

    // Wildcard scan: "ban*a" -> banana (1), bandana (2)
    blks.clear();
    assert!(fst.scan_wildcard(b"ban*a", None, &mut |b| {
        blks.push(b);
        true
    }));
    assert_eq!(blks, vec![1, 2]);

    // Regex NFA scan: "do(g|gs|rm)" -> 5, 6
    blks.clear();
    assert!(fst.scan_regex(b"do(g|gs|rm)", None, &mut |b| {
        blks.push(b);
        true
    }));
    assert_eq!(blks, vec![5, 6]);
}

#[test]
fn bitmap_codecs_gallop_om_scan_ef_pack_and_boolean_cursors() {
    // Build a multi-superblock TID set spanning sparse + dense superblocks
    let mut tids_a = Vec::new();
    for sb in [0u32, 2, 5, 12] {
        for pg in 0..40u32 {
            let blk = (sb << 8) + pg * 3;
            for off in [1u16, 7, 19, 64, 200] {
                tids_a.push(sift_tid(blk, off));
            }
        }
    }
    let mut tids_b = Vec::new();
    for sb in [2u32, 5, 9] {
        for pg in 0..40u32 {
            let blk = (sb << 8) + pg * 3;
            for off in [7u16, 19, 100] {
                tids_b.push(sift_tid(blk, off));
            }
        }
    }

    // gallop_tid accuracy across every SB boundary
    for sb in 0..15u32 {
        let idx = gallop_tid(&tids_a, 0, sb);
        let expected = tids_a.partition_point(|&t| (t >> 24) < u64::from(sb));
        assert_eq!(idx, expected);
    }

    // Direct ef_pack / ef_decode / ef_rank round-trip
    let slice = &tids_a[..256];
    let ob = 8u32;
    let x0 = ((slice[0] >> 16) << ob) | ((slice[0] & 0xFFFF) - 1);
    let xn = ((slice[255] >> 16) << ob) | ((slice[255] & 0xFFFF) - 1);
    let u = xn - x0 + 1;
    let l = ef_l(u, 256);
    let mut lows = vec![0u8; ef_lows(256, l)];
    let mut highs = vec![0u8; ef_highs(u, 256, l)];
    ef_pack(slice, ob, x0, l, &mut lows, &mut highs);
    let mut decoded = Vec::new();
    ef_decode(x0, 256, l, ob, &lows, &highs, &mut decoded).unwrap();
    assert_eq!(decoded, slice);
    let (ones_before, _pos) = ef_rank(&highs, 1);
    assert!(ones_before <= 256);

    // Encode + verify + decode all blob & container variants
    for (kind, ctype, poff64) in [
        (BlobKind::List, ContainerType::Auto, false),
        (BlobKind::Grouped, ContainerType::Bitmap, false),
        (BlobKind::Grouped, ContainerType::Array, false),
        (BlobKind::Grouped, ContainerType::Packed, false),
        (BlobKind::Grouped, ContainerType::Packed, true),
    ] {
        let opts = EncodeOpts {
            kind: Some(kind),
            ctype,
            poff64,
            ..EncodeOpts::default()
        };
        let blob = encode_blob(&tids_a, None, None, &opts);
        assert_eq!(
            blob_kind(&blob),
            match kind {
                BlobKind::List => SIFT_BLOB_LIST,
                BlobKind::Grouped => SIFT_BLOB_GROUPED,
            }
        );
        assert_eq!(blob_n(&blob).unwrap(), tids_a.len() as u32);
        check_blob(&blob).unwrap();
        assert_eq!(decode_blob_tids(&blob).unwrap(), tids_a);
    }

    // Corruption detection in check_blob
    let mut bad = encode_blob(
        &tids_a,
        None,
        None,
        &EncodeOpts {
            kind: Some(BlobKind::List),
            ..EncodeOpts::default()
        },
    );
    bad.truncate(bad.len() - 5);
    assert!(check_blob(&bad).is_err());

    // Standalone chunk + om_scan
    let pm = [0b10101u64, 0, 0, 0];
    let mut om = vec![0u64; 3 * 8];
    om[0] = 0b1011; // 3 bits, maxbit 4
    om[8 + 2] = 1u64 << 10; // 1 bit, maxbit 139
    om[16] = 0b11; // 2 bits
    assert_eq!(om_scan(&om), (6, 139));
    let chunk = chunk_encode(&pm, &om, ContainerType::Auto);
    chunk_check(&chunk).unwrap();
    assert_eq!(chunk_count(&chunk), 6);
    assert_eq!(chunk_pagemask(&chunk), pm);
    let mut decoded_om = vec![0u64; 3 * 8];
    assert_eq!(chunk_offsets(&chunk, &[u64::MAX; 4], &mut decoded_om), 3);
    assert_eq!(decoded_om, om);

    // Composable AND / OR / ANDNOT cursors
    let blob_a = encode_blob(
        &tids_a,
        None,
        None,
        &EncodeOpts {
            kind: Some(BlobKind::Grouped),
            ctype: ContainerType::Packed,
            ..EncodeOpts::default()
        },
    );
    let blob_b = encode_blob(
        &tids_b,
        None,
        None,
        &EncodeOpts {
            kind: Some(BlobKind::List),
            ..EncodeOpts::default()
        },
    );
    let mut and_cur = BitmapCursor::and(vec![
        BitmapCursor::from_blob(&blob_a).unwrap(),
        BitmapCursor::from_blob(&blob_b).unwrap(),
    ]);
    let and_res = and_cur.collect_tids().unwrap();
    let expected_and: Vec<u64> = tids_a
        .iter()
        .copied()
        .filter(|t| tids_b.contains(t))
        .collect();
    assert_eq!(and_res, expected_and);

    let mut andnot_cur = BitmapCursor::andnot(
        BitmapCursor::from_blob(&blob_a).unwrap(),
        BitmapCursor::from_blob(&blob_b).unwrap(),
    );
    let expected_andnot: Vec<u64> = tids_a
        .iter()
        .copied()
        .filter(|t| !tids_b.contains(t))
        .collect();
    assert_eq!(andnot_cur.collect_tids().unwrap(), expected_andnot);

    let mut or_cur = BitmapCursor::or(vec![
        BitmapCursor::from_blob(&blob_a).unwrap(),
        BitmapCursor::from_blob(&blob_b).unwrap(),
    ]);
    let mut expected_or = tids_a.clone();
    expected_or.extend_from_slice(&tids_b);
    expected_or.sort_unstable();
    expected_or.dedup();
    assert_eq!(or_cur.collect_tids().unwrap(), expected_or);
}

#[test]
fn posting_fmt11_bmw128_tf_stream_posblk_and_expand_dl() {
    // TF encode/decode covering tf=1, nibbles 2..=16, and escape 17..=255
    let tfs: Vec<u8> = vec![1, 1, 2, 5, 16, 17, 18, 42, 1, 255, 1, 3];
    let (l1, nib, esc) = tf_encode(&tfs);
    let mut pos = TfPos::default();
    let mut out = Vec::new();
    tf_decode(&l1, &nib, &esc, &mut pos, tfs.len(), &mut out).unwrap();
    assert_eq!(out, tfs);

    // posblk Format 4+ Rice/gamma + BLK_RAW fallback round-trip
    let mut raw_recs = Vec::new();
    let mut expected_pos = Vec::new();
    for i in 0..32u32 {
        let ps = if i % 3 == 0 {
            vec![i * 5, i * 5 + 1, i * 5 + 4, i * 5 + 12]
        } else {
            vec![i * 7 + 2]
        };
        raw_recs.extend_from_slice(&encode_pos_record(&ps));
        expected_pos.push(ps);
    }
    let mut blk_bytes = Vec::new();
    posblk_put(&raw_recs, 32, &mut blk_bytes).unwrap();
    let pb = PosBlk::open(&blk_bytes, 32).unwrap();
    assert!(pb.verify_end());
    for (i, exp) in expected_pos.iter().enumerate() {
        assert_eq!(&pb.get(i).unwrap(), exp);
        let leb = pb.to_leb_record(i).unwrap();
        let (dec, used) = pos_decode_record(&leb).unwrap();
        assert_eq!(used, leb.len());
        assert_eq!(&dec, exp);
    }

    // Full FMT11 GROUPED posting blob with SiftGroupedSideHdr, SiftWinDirEnt, SiftTfCkpt, SiftBmw128, posblk
    let score_ref = ScoreRef {
        k1: 1.2,
        b: 0.75,
        avgdl: 50.0,
        avgdl_ref: [0.0; 14],
    };
    let mut pw = PostingWriter::new(score_ref);
    pw.configure_format(11);
    pw.grouped_min_df = 128; // force GROUPED with >= 256 postings in SB 0 for SiftTfCkpt!

    let mut all_keys = Vec::new();
    let mut all_tfs = Vec::new();
    let mut all_pos = Vec::new();
    for i in 0..300u32 {
        let sb = if i < 270 { 0u32 } else { 3u32 };
        let local = if i < 270 { i } else { i - 270 };
        let pg = local / 4;
        let off = ((local % 4) + 1) as u16;
        let key = sift_tid((sb << 8) + pg, off);
        let tf = if i % 5 == 0 {
            20
        } else if i % 2 == 0 {
            3
        } else {
            1
        };
        let dl = (10 + (i % 90)) as u16;
        let ps: Vec<u32> = (0..u32::from(tf)).map(|j| j * 3 + (i % 7)).collect();
        let rec = encode_pos_record(&ps);
        pw.add(key, tf, dl, Some(&rec)).unwrap();
        all_keys.push(key);
        all_tfs.push(tf);
        all_pos.push(ps);
    }
    let (info, blob) = pw.finish_mem().unwrap();
    let blob = blob.unwrap();
    let cur = PostingCursor::open_blob(&info, Some(&blob), true).unwrap();
    assert_eq!(cur.gs.len(), 2);
    assert_eq!(cur.windir.len(), 1);
    assert_eq!(cur.tf_ckpts.len(), 1); // SB 0 has 270 >= 256 non-TF1 postings!
    assert_eq!(cur.bmw.len(), 3); // ceil(300 / 128) == 3
    assert!(cur.has_bmw128());
    let ub = cur.bmw128_ub(0, 128, 1.2, 0.75, 50.0, 2.5).unwrap();
    assert!(ub > 0.0);

    // Check decoded TFs & positions across all 300 postings
    let dec_tfs = cur.decode_tfs(0, 300).unwrap();
    assert_eq!(dec_tfs, all_tfs);
    for (r, exp) in all_pos.iter().enumerate() {
        assert_eq!(&cur.positions(r as u32).unwrap(), exp);
    }

    // expand_dl across 4-bit, 8-bit, and 16-bit codes
    for (code, vals) in [
        (2u8, vec![0u16, 1, 7, 15, 3, 12, 9]),
        (1u8, vec![0u16, 16, 255, 100, 42]),
        (0u8, vec![0u16, 256, 1024, 65535, 300]),
    ] {
        let enc = encode_dl_row(&vals, code);
        assert_eq!(expand_dl(&enc, vals.len(), code), vals);
    }
}

#[test]
fn posting_fmt11_list_restart_records_roundtrip() {
    // 2500 postings (< grouped_min_df 8192) -> LIST blob with 1 SiftListRestart at rank 2048 + BMW128
    let score_ref = ScoreRef {
        k1: 1.2,
        b: 0.75,
        avgdl: 40.0,
        avgdl_ref: [0.0; 14],
    };
    let mut pw = PostingWriter::new(score_ref);
    pw.configure_format(11);
    let mut expected_tfs = Vec::with_capacity(2500);
    for i in 0..2500u32 {
        let key = sift_tid(i * 2, ((i % 3) + 1) as u16);
        let tf = if i % 10 == 0 {
            19
        } else if i % 4 == 0 {
            2
        } else {
            1
        };
        pw.add(key, tf, 40, None).unwrap();
        expected_tfs.push(tf);
    }
    let (info, blob) = pw.finish_mem().unwrap();
    let blob = blob.unwrap();
    let cur = PostingCursor::open_blob(&info, Some(&blob), true).unwrap();
    assert_eq!(cur.list_restarts.len(), 1);
    assert_eq!(cur.bmw.len(), 20); // ceil(2500 / 128) == 20
    assert_eq!(cur.decode_tfs(0, 2500).unwrap(), expected_tfs);
}
