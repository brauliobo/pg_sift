#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::bitmap::{
    BlobKind, ContainerType, EncodeOpts, SIFT_BLOB_GROUPED, SIFT_BLOB_LIST, blob_kind, blob_n,
    check_blob, chunk_check, chunk_count, chunk_encode, chunk_offsets, chunk_pagemask,
    decode_blob_tids, ef_decode, ef_highs, ef_l, ef_lows, ef_pack, ef_rank, encode_blob,
    gallop_tid, om_scan, sift_tid,
};
use sift_bm25::dict::fst::{Fst, FstBuilder, FstHeader, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use sift_bm25::posting::posblk::{PosBlk, pos_decode_record, posblk_put};
use sift_bm25::posting::postw_logic::{CGroupScore, CListRestart, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::{SiftBmw128, TfPos, tf_decode, tf_encode};
use sift_bm25::segment::live::{Live2BoundEntry, live2_bounds_checksum};
use sift_bm25::segment::{dl_row_bytes, encode_dl_row, expand_dl};
use sift_bm25::varint::{fnv1a_32, get_u24, get_varint64_n, put_u24, term_hash, term_hash64};

#[test]
fn wire_struct_sizes_and_roundtrips_match_c_spec() {
    assert_eq!(SiftBmw128::WIRE_SIZE, 4);
    assert_eq!(size_of::<CGroupScore>(), 12);
    assert_eq!(size_of::<CWinDirEnt>(), 8);
    assert_eq!(size_of::<CTfCkpt>(), 24);
    assert_eq!(size_of::<CListRestart>(), 24);
    assert_eq!(Live2BoundEntry::WIRE_SIZE, 32);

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
fn bitmap_codecs_gallop_om_scan_ef_pack() {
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
    // gallop_tid accuracy across every SB boundary
    for sb in 0..15u32 {
        let idx = gallop_tid(&tids_a, 0, sb, |span, limit| {
            span.partition_point(|&v| v < limit)
        });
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
}

#[test]
fn posting_tf_stream_posblk_and_expand_dl() {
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

    // expand_dl across 4-bit, 8-bit, and 16-bit codes
    for (code, vals) in [
        (2, vec![0u16, 1, 7, 15, 3, 12, 9]),
        (1, vec![0u16, 16, 255, 100, 42]),
        (0, vec![0u16, 256, 1024, 65535, 300]),
    ] {
        let mut enc = vec![0xff; dl_row_bytes(code, vals.len())];
        encode_dl_row(&vals, &mut enc, code);
        assert!(expand_dl(&enc, vals.len(), code).eq(vals));
    }
}

#[test]
fn galloping_matches_lower_bound_from_every_start() {
    let keys: Vec<_> = (0..257u32).map(|i| i / 3 * 5).collect();
    for start in 0..=keys.len() {
        for target in (0..435u64).chain([u64::MAX]) {
            let expected = start + keys[start..].partition_point(|&k| u64::from(k) < target);
            assert_eq!(sift_bm25::bitmap::gallop32(&keys, start, target), expected);
        }
    }
}
