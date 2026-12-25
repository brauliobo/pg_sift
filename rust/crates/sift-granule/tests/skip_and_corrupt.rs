#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::make_tids;
use sift_granule::{
    AuxBudget, ColIn, ColOp, ColPred, ColStore, DictEnc, DictPredCache, GranuleDesc, GranuleIn,
    GranuleView, MinMaxZone, SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM, SKIP_MAGIC, SkipIndexReader,
    SkipKind, SkipQuery, SkipVerdict, build_skip_index, encode_granule, join_skip_indexes,
    skip_decl_take, skip_hash_bytes, skip_hash_i64, skip_hash_trigram, skip_trigram,
    verify_skip_index,
};
use sift_host::MemHost;

#[test]
fn skip_indexes_all_kinds_build_verify_join_and_prune() {
    let g_size = 2048usize;
    let ng = 3usize;
    let total = g_size * ng;
    let gstart = [0usize, g_size, 2 * g_size, total];

    // col 0: INT_BITSET64 (span < 64)
    let mut c0 = Vec::with_capacity(total);
    // col 1: EXACT_SET int (wide span, <= 16 distinct per granule)
    let mut c1 = Vec::with_capacity(total);
    // col 2: BLOOM_SB int (many distinct values per granule)
    let mut c2 = Vec::with_capacity(total);
    // col 3: DICT_BITSET str (small part dictionary across 3 granules)
    let mut c3_owned = Vec::with_capacity(total);
    // col 4: EXACT_SET str hashes (<= 16 distinct) + TRIGRAM_SB (explicit)
    let mut c4_owned = Vec::with_capacity(total);
    let mut c0_null = vec![false; total];

    for g in 0..ng {
        for r in 0..g_size {
            if g == 2 {
                // Granule 2 all-null in col 0 -> SKIP_GRAN_EMPTY
                c0.push(0);
                c0_null[g * g_size + r] = true;
            } else {
                c0.push((g as i64) * 100 + (r % 5) as i64 * 2); // even values only
            }
            c1.push((g as i64) * 1_000_000 + ((r % 4) as i64) * 10_000);
            c2.push((g as i64) * 100_000 + (r as i64));
            c3_owned.push(format!("cat-{g}-{}", r % 3));
            c4_owned.push(format!("Hotel-Plaza-{g}-Suite-{:02}", r % 8));
        }
    }
    let c3_refs: Vec<&[u8]> = c3_owned.iter().map(|s| s.as_bytes()).collect();
    let c4_refs: Vec<&[u8]> = c4_owned.iter().map(|s| s.as_bytes()).collect();

    let col3 = ColIn::str(&c3_refs, None);
    let dict3 = DictEnc::build(&col3, total).unwrap();
    let pdict3 = dict3.to_part_dict(3);

    let cols = [
        ColIn::int(&c0, Some(&c0_null)),
        ColIn::int(&c1, None),
        ColIn::int(&c2, None),
        col3,
        ColIn::str(&c4_refs, None),
    ];
    let dicts = [None, None, None, Some(&dict3), None];
    let skip_decl = [0u8, 0, SKIP_DECL_BLOOM, 0, SKIP_DECL_TRIGRAM];
    let aux = AuxBudget::new(10_000_000, total as u32, ng as u32, 2).with_budget(256 * 1024);

    let sec = build_skip_index(&cols, total, &gstart, Some(&dicts), Some(&skip_decl), &aux)
        .expect("skip index should be built");
    verify_skip_index(&sec, cols.len(), ng as u32).unwrap();

    let reader = SkipIndexReader::open(&sec, cols.len(), ng as u32).unwrap();
    assert_eq!(reader.header().magic, SKIP_MAGIC);

    // 1. INT_BITSET64: granule 0 has {0,2,4,6,8}, granule 1 has {100,102,104,106,108}, granule 2 EMPTY
    let p_odd = ColPred::int_op(0, ColOp::Eq, 3);
    let q_odd = SkipQuery::prepare(&reader, ColStore::Int, &p_odd, None).unwrap();
    assert_eq!(
        reader.probe_kind(&q_odd, 0, true).unwrap(),
        (SkipVerdict::Prune, Some(SkipKind::IntBitset64))
    );
    assert_eq!(reader.probe(&q_odd, 1, true).unwrap(), SkipVerdict::Prune);
    assert_eq!(reader.probe(&q_odd, 2, false).unwrap(), SkipVerdict::Prune);

    let p_le10 = ColPred::int_op(0, ColOp::Le, 10);
    let q_le10 = SkipQuery::prepare(&reader, ColStore::Int, &p_le10, None).unwrap();
    assert_eq!(
        reader.probe(&q_le10, 0, true).unwrap(),
        SkipVerdict::AllMatch
    );
    assert_eq!(reader.probe(&q_le10, 1, true).unwrap(), SkipVerdict::Prune);

    // 2. EXACT_SET int: granule 0 has {0, 10000, 20000, 30000}
    let p_ex_miss = ColPred::int_op(1, ColOp::Eq, 5_000);
    let q_ex_miss = SkipQuery::prepare(&reader, ColStore::Int, &p_ex_miss, None).unwrap();
    assert_eq!(
        reader.probe_kind(&q_ex_miss, 0, true).unwrap(),
        (SkipVerdict::Prune, Some(SkipKind::ExactSet))
    );
    let p_ex_hit = ColPred::int_op(1, ColOp::Eq, 1_020_000);
    let q_ex_hit = SkipQuery::prepare(&reader, ColStore::Int, &p_ex_hit, None).unwrap();
    assert_eq!(
        reader.probe(&q_ex_hit, 0, true).unwrap(),
        SkipVerdict::Prune
    );
    assert_eq!(
        reader.probe(&q_ex_hit, 1, true).unwrap(),
        SkipVerdict::MayMatch
    );

    // 3. BLOOM_SB int: zero false negatives + high prune rate on misses
    let p_bf_hit = ColPred::int_op(2, ColOp::Eq, 100_500);
    let q_bf_hit = SkipQuery::prepare(&reader, ColStore::Int, &p_bf_hit, None).unwrap();
    assert_eq!(
        reader.probe(&q_bf_hit, 1, true).unwrap(),
        SkipVerdict::MayMatch
    );
    let mut pruned = 0usize;
    for probe_v in 500_000..500_100i64 {
        let p = ColPred::int_op(2, ColOp::Eq, probe_v);
        let q = SkipQuery::prepare(&reader, ColStore::Int, &p, None).unwrap();
        if reader.probe(&q, 0, true).unwrap() == SkipVerdict::Prune {
            pruned += 1;
        }
    }
    assert!(
        pruned >= 90,
        "SBBF should prune >= 90% of misses, pruned {pruned}"
    );

    // 4. DICT_BITSET str
    let p_dict = ColPred::str_op(3, ColOp::Eq, b"cat-1-2");
    let dcache = DictPredCache::prepare(&p_dict, pdict3.len(), &pdict3.off, &pdict3.bytes);
    let q_dict = SkipQuery::prepare(&reader, ColStore::Str, &p_dict, Some(&dcache)).unwrap();
    assert_eq!(
        reader.probe_kind(&q_dict, 0, true).unwrap(),
        (SkipVerdict::Prune, Some(SkipKind::DictBitset))
    );
    assert_eq!(
        reader.probe(&q_dict, 1, true).unwrap(),
        SkipVerdict::MayMatch
    );
    assert_eq!(reader.probe(&q_dict, 2, true).unwrap(), SkipVerdict::Prune);

    // 5. TRIGRAM_SB str (ASCII case-folded ICONTAINS)
    let p_tri_hit = ColPred::str_op(4, ColOp::IContains, b"plaza-2");
    let q_tri_hit = SkipQuery::prepare(&reader, ColStore::Str, &p_tri_hit, None).unwrap();
    assert_eq!(
        reader.probe(&q_tri_hit, 2, true).unwrap(),
        SkipVerdict::MayMatch
    );
    assert_eq!(
        reader.probe_kind(&q_tri_hit, 0, true).unwrap(),
        (SkipVerdict::Prune, Some(SkipKind::TrigramSb))
    );

    // 6. Multi-part join_skip_indexes preserves verdicts across joined granules
    let joined = join_skip_indexes(
        &[Some(&sec), Some(&sec)],
        &[ng as u32, ng as u32],
        cols.len(),
    )
    .unwrap()
    .unwrap();
    verify_skip_index(&joined, cols.len(), (ng * 2) as u32).unwrap();
    let jreader = SkipIndexReader::open(&joined, cols.len(), (ng * 2) as u32).unwrap();
    let jq = SkipQuery::prepare(&jreader, ColStore::Int, &p_ex_hit, None).unwrap();
    assert_eq!(jreader.probe(&jq, 1, true).unwrap(), SkipVerdict::MayMatch);
    assert_eq!(jreader.probe(&jq, 4, true).unwrap(), SkipVerdict::MayMatch);
    assert_eq!(jreader.probe(&jq, 0, true).unwrap(), SkipVerdict::Prune);
    assert_eq!(jreader.probe(&jq, 3, true).unwrap(), SkipVerdict::Prune);

    // 7. MinMaxZone O(1) pruning
    let z_int = MinMaxZone::from_ints(&c1[..g_size], None);
    assert_eq!(z_int.prune_key(ColOp::Eq, -1, -1), SkipVerdict::Prune);
    assert_eq!(
        z_int.prune_key(ColOp::Ge, 0, 100_000),
        SkipVerdict::AllMatch
    );
    let z_str = MinMaxZone::from_strs(&c3_refs[..g_size], None);
    assert_eq!(
        z_str.prune_str(&ColPred::str_op(3, ColOp::Prefix, b"cat-2")),
        SkipVerdict::Prune
    );
    assert_eq!(
        z_str.prune_str(&ColPred::str_op(3, ColOp::Prefix, b"cat-0")),
        SkipVerdict::MayMatch
    );

    // 8. Hash & DDL parity helpers
    assert_eq!(skip_hash_i64(42) & 1, 1);
    assert_eq!(skip_hash_bytes(b"hello") & 1, 1);
    assert_eq!(skip_trigram(*b"ABC"), skip_trigram(*b"abc"));
    assert_eq!(skip_hash_trigram(skip_trigram(*b"abc")) & 1, 1);
    assert_eq!(skip_decl_take(":bloom, next"), (SKIP_DECL_BLOOM, ", next"));
    assert_eq!(skip_decl_take(" :trigram "), (SKIP_DECL_TRIGRAM, ""));
}

#[test]
fn rejects_malformed_and_corrupt_granule_and_skip_blobs() {
    let host = MemHost::new();
    let n = 64usize;
    let tids = make_tids(n, 0);
    let vals: Vec<i64> = (0..n as i64).collect();
    let cols = [ColIn::int(&vals, None)];
    let inp = GranuleIn::new(&tids, &cols);
    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();

    // Truncated record
    assert!(GranuleView::open(&rec[..8], Some(&desc), None).is_err());
    // Corrupt magic
    let mut bad_magic = rec.clone();
    bad_magic[0] ^= 0xFF;
    assert!(GranuleView::open(&bad_magic, None, None).is_err());
    // CRC32C mismatch against GranuleDesc
    let mut bad_crc = desc;
    bad_crc.crc32c ^= 1;
    assert!(GranuleView::open(&rec, Some(&bad_crc), None).is_err());
    // Row count mismatch against desc
    let mut bad_rows = desc;
    bad_rows.nrows = 32;
    assert!(GranuleView::open(&rec, Some(&bad_rows), None).is_err());
    // Misaligned chunk offset
    let mut bad_align = rec.clone();
    bad_align[16] |= 1; // chunk 0 off not multiple of 8
    assert!(GranuleView::open(&bad_align, None, None).is_err());
    // Chunk extending past record end
    let mut bad_len = rec.clone();
    let huge = u32::MAX.to_le_bytes();
    bad_len[20..24].copy_from_slice(&huge);
    assert!(GranuleView::open(&bad_len, None, None).is_err());
    // Truncated GranuleDesc
    assert!(GranuleDesc::from_bytes(&[0u8; 32]).is_err());

    // Corrupt SKP2 skip index rejection
    let gstart = [0usize, n];
    let aux = AuxBudget::new(1_000_000, n as u32, 1, 2).with_budget(65_536);
    let sec = build_skip_index(&cols, n, &gstart, None, None, &aux).unwrap();
    verify_skip_index(&sec, 1, 1).unwrap();

    assert!(verify_skip_index(&sec[..16], 1, 1).is_err());
    let mut bad_smagic = sec.clone();
    bad_smagic[0] ^= 1;
    assert!(verify_skip_index(&bad_smagic, 1, 1).is_err());
    let mut bad_sver = sec.clone();
    bad_sver[4] = 99;
    assert!(verify_skip_index(&bad_sver, 1, 1).is_err());
    assert!(verify_skip_index(&sec, 1, 2).is_err()); // ngranules mismatch
    // Corrupt non-zero initial offset
    let r = SkipIndexReader::open(&sec, 1, 1).unwrap();
    let meta_off = r.descriptors()[0].meta_off as usize;
    let mut bad_off0 = sec.clone();
    bad_off0[meta_off] = 4;
    assert!(verify_skip_index(&bad_off0, 1, 1).is_err());
    // Corrupt flag to invalid value 99
    let mut bad_flag = sec.clone();
    bad_flag[meta_off + 8] = 99;
    assert!(verify_skip_index(&bad_flag, 1, 1).is_err());

    // Corrupt nnonnull mismatch inside a granule chunk
    let mut bad_nn = rec.clone();
    bad_nn[16 + 16 + 12..16 + 16 + 16].copy_from_slice(&5u32.to_le_bytes()); // chunk 1 says 5 nonnull on ALL_VALID 64-row chunk
    let v_bad_nn = GranuleView::open(&bad_nn, None, None).unwrap();
    assert!(v_bad_nn.open_col(0, &host).is_err());

    // Corrupt _tid mode byte to invalid mode 99
    let mut bad_tid = rec.clone();
    let tid_off = GranuleView::open(&rec, None, None)
        .unwrap()
        .chunk_ref(0)
        .unwrap()
        .off as usize;
    bad_tid[tid_off] = 99;
    let v_bad_tid = GranuleView::open(&bad_tid, None, None).unwrap();
    assert!(v_bad_tid.decode_tids(&host).is_err());
}
