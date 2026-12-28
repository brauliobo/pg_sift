use sift_bm25::bitmap::{
    BlobKind, ContainerType, EncodeOpts, check_blob_cstr, chunk_check_cstr,
    chunk_decode_array_into, chunk_encode_with_scan, decode_keylist_cstr, encode_blob, sift_tid,
};
use sift_bm25::dict::block::{
    ValidateDictGeometryArgs, dict_prefix_successor_into, dict_root_range,
    dict_wildcard_prefix_into, validate_dict_geometry,
};
use sift_bm25::estimate_cache::{EstimateCache, EstimateVal};
use sift_bm25::planner_math::{
    SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_LE, SIFT_AT_LT, attr_commute_op,
    attr_op_from_btree_strat, compute_bm25_index_work,
};
use sift_bm25::posting::phrase::{
    keyspool_decode_one, keyspool_encode_into, phrase_match_n, phrase_match2, pos_decode_into,
    pos_next_record,
};
use sift_bm25::rank::{Bm25Params, bound_u8, tf_encode_slice, topk_push_by, topk_sort_by};
use sift_bm25::wbuf_codec::{
    WbufTermSize, wbuf_bloom_add, wbuf_bloom_has, wbuf_fit_piece, wbuf_terms_pos_inlineable,
};

#[test]
fn bitmap_ffi_wrap_and_keylist_roundtrip() {
    let tids = [
        sift_tid(0, 1),
        sift_tid(0, 5),
        sift_tid(12, 3),
        sift_tid(300, 9),
    ];
    let list_blob = encode_blob(
        &tids,
        None,
        None,
        &EncodeOpts {
            kind: Some(BlobKind::List),
            ..EncodeOpts::default()
        },
    );
    assert!(check_blob_cstr(&list_blob).is_none());
    assert_eq!(decode_keylist_cstr(&list_blob).unwrap(), tids);
    assert!(check_blob_cstr(&list_blob[..2]).is_some());

    let pm = [1u64 | (1u64 << 3), 0, 0, 0];
    let mut om = [0u64; 16];
    om[0] = 0b1011;
    om[8] = 0b100;
    let sz = chunk_encode_with_scan(&pm, &om, 4, 4, ContainerType::Array, None);
    let mut buf = vec![0u8; sz];
    assert_eq!(
        chunk_encode_with_scan(&pm, &om, 4, 4, ContainerType::Array, Some(&mut buf)),
        sz
    );
    assert!(chunk_check_cstr(&buf).is_none());
    let mut pages = [0u64; 4];
    let mut grp_buf = vec![0u8; 64];
    chunk_decode_array_into(&buf[4..], 4, 1, &mut pages, &mut grp_buf).unwrap();
    assert_eq!(pages, pm);
    assert_eq!(grp_buf[0], 0b1011);
    assert_eq!(grp_buf[1], 0b100);
}

#[test]
fn dict_block_helpers_geometry_root_successor_wildcard() {
    assert_eq!(
        validate_dict_geometry(ValidateDictGeometryArgs {
            dict_off: 100,
            dict_len: 500,
            idx_off: 600,
            idx_len: 16 * 3,
            root_off: 648,
            nroot: 1,
            nterms: 80,
            fmt64: false
        })
        .unwrap(),
        3
    );
    assert!(
        validate_dict_geometry(ValidateDictGeometryArgs {
            dict_off: 100,
            dict_len: 500,
            idx_off: 601,
            idx_len: 16 * 3,
            root_off: 649,
            nroot: 1,
            nterms: 80,
            fmt64: false
        })
        .is_err()
    );

    let roots = [10u64, 20, 20, 20, 50];
    assert_eq!(dict_root_range(&roots, 20), (0, 4));
    assert_eq!(dict_root_range(&roots, 25), (3, 4));
    assert_eq!(dict_root_range(&roots, 5), (0, 0));

    let mut out = [0u8; 16];
    assert_eq!(dict_prefix_successor_into(b"ab\xff", &mut out), Some(2));
    assert_eq!(&out[..2], b"ac");
    assert_eq!(dict_prefix_successor_into(b"\xff\xff", &mut out), None);

    let wlen = dict_wildcard_prefix_into(br"foo\*bar*baz", &mut out);
    assert_eq!(&out[..wlen], b"foo*bar");
}

#[test]
fn pos_phrase_rank_and_keyspool() {
    // Multi-pos record: first pos = 3 (v0 = (3<<1)|1 = 7), count = 3 (v1 = 1), gaps = 1 (+1->5), 3 (+1->9)
    let rec = [7u8, 1, 1, 3];
    let (used, cnt, last) = pos_next_record(&rec).unwrap();
    assert_eq!((used, cnt, last), (4, 3, 9));
    let mut decoded = [0u32; 3];
    pos_decode_into(&rec, &mut decoded);
    assert_eq!(decoded, [3, 5, 9]);

    let keys = [sift_tid(0, 1), sift_tid(0, 7), sift_tid(2, 3)];
    let mut kbuf = [0u8; 64];
    let (mut enc_last, mut maxoff) = (0u64, 0u32);
    let klen = keyspool_encode_into(&keys, &mut enc_last, &mut maxoff, &mut kbuf);
    assert_eq!(maxoff, 7);
    let (mut at, mut dec_last) = (0usize, 0u64);
    for &expect in &keys {
        assert_eq!(
            keyspool_decode_one(&kbuf[..klen], &mut at, &mut dec_last),
            Some(expect)
        );
    }

    assert!(phrase_match2(&[2, 10, 20], 0, &[5, 11, 25], 1));
    assert!(!phrase_match2(&[2, 10], 0, &[4, 15], 1));
    let mut starts = [0u32; 4];
    assert!(phrase_match_n(
        &[&[1, 10], &[2, 11], &[3, 12]],
        &[0, 1, 2],
        &mut starts
    ));

    let params = Bm25Params::new(1.2, 0.75, 100.0);
    assert!(bound_u8(&params, 5, 50) > bound_u8(&params, 1, 200));

    let tf = [1u8, 1, 3, 20, 1];
    let (mut l1, mut nib, mut esc) = ([0u8; 2], [0u8; 4], [0u8; 4]);
    let (mut rank, mut nib_pos, mut esc_pos) = (0u32, 0u32, 0u32);
    tf_encode_slice(
        &mut l1,
        &mut nib,
        &mut esc,
        &mut rank,
        &mut nib_pos,
        &mut esc_pos,
        &tf,
    );
    assert_eq!((rank, nib_pos, esc_pos), (5, 2, 1));
    assert_eq!(esc[0], 3);

    let mut hits = [(0u64, 0.0f32); 3];
    let mut n = 0usize;
    let better = |a: &(u64, f32), b: &(u64, f32)| a.1 > b.1 || (a.1 == b.1 && a.0 < b.0);
    for &(k, s) in &[(1, 1.0), (2, 3.0), (3, 2.0), (4, 5.0)] {
        topk_push_by(&mut hits, &mut n, 3, (k, s), better);
    }
    topk_sort_by(&mut hits[..n], better);
    assert_eq!(hits, [(4, 5.0), (2, 3.0), (3, 2.0)]);
}

#[test]
fn estimate_cache_wbuf_and_planner_math() {
    let mut cache = EstimateCache::new();
    let est1 = EstimateVal {
        docs: 10.0,
        postings: 25.0,
        terms: 2.0,
        range_terms: 0.0,
        ndocs: 100.0,
    };
    let est2 = EstimateVal { docs: 40.0, ..est1 };
    assert!(cache.store(b"locA:q1", est1, 1024, 1, false));
    assert!(cache.store(b"locB:q2", est2, 1024, 2, false));
    assert_eq!(cache.oldest_tick(), 1);
    assert_eq!(cache.find(b"locA:q1", 10), Some(est1));
    assert_eq!(cache.oldest_tick(), 2);
    assert!(cache.evict_one());
    assert_eq!(cache.find(b"locB:q2", 11), None);
    assert_eq!(cache.drop_prefix(b"locA"), 1);
    assert!(cache.is_empty());

    let mut bloom = [0u64; 4];
    wbuf_bloom_add(&mut bloom, 0x1234_5678);
    assert!(wbuf_bloom_has(&bloom, 0x1234_5678));
    let terms = [
        WbufTermSize {
            term_len: 5,
            pos_len: 2,
            has_pos_ptr: true,
        },
        WbufTermSize {
            term_len: 6,
            pos_len: 1,
            has_pos_ptr: true,
        },
    ];
    assert!(wbuf_terms_pos_inlineable(&terms, 0, 4096));
    let fit = wbuf_fit_piece(256, &terms, 0, true);
    assert_eq!(fit.count, 2);
    assert_eq!(fit.term_bytes, 11);
    assert_eq!(fit.pos_bytes, 3);
    assert!(!fit.has_empty);

    let work = compute_bm25_index_work(5.0, 2.0, 1000.0, 4.0, 1.0, 0.0025, 8192.0);
    assert!(work.dict_cost > 0.0 && work.total_cost >= work.dict_cost);
    assert_eq!(attr_commute_op(SIFT_AT_LT), SIFT_AT_GT);
    assert_eq!(attr_commute_op(SIFT_AT_LE), SIFT_AT_GE);
    assert_eq!(attr_op_from_btree_strat(3), SIFT_AT_EQ);
}

#[test]
fn wbuf_field_header_c_rc18_1136_layout_roundtrip() {
    use sift_bm25::wbuf_asm::{WbufPageHost, WbufReaderDriver};
    use sift_bm25::wbuf_read::{
        SIFT_WBUF_HDR_BASE, SIFT_WBUF_HDR_FIELD, SIFT_WBUF_HDR_WIDE, SIFT_WBUF_WIDE_WORDS,
        WbufPackPieceIntoArgs, WbufPackTerm, wbuf_build_wide_bloom, wbuf_collect_page_docs,
        wbuf_pack_piece_into, wbuf_verify_page,
    };
    use sift_host::SiftError;

    struct OnePageHost {
        recs: Vec<u8>,
        flags: u16,
        emitted: bool,
    }
    impl WbufPageHost for OnePageHost {
        fn next_page(&mut self, _force: bool) -> Result<Option<(usize, u16, bool)>, SiftError> {
            if self.emitted {
                return Ok(None);
            }
            self.emitted = true;
            Ok(Some((self.recs.len(), self.flags, false)))
        }
        fn page_recs(&self) -> &[u8] {
            &self.recs
        }
    }

    // C `v6.0.0rc18` `SiftWbufFieldHeaderData`: 48 base + 1024 wide + 56 sum_fdl + 4 nfdocs + 4 pad = 1136.
    assert_eq!(SIFT_WBUF_HDR_BASE, 48);
    assert_eq!(SIFT_WBUF_HDR_WIDE, 1072);
    assert_eq!(SIFT_WBUF_HDR_FIELD, 1136);

    let tid = [0u16, 1, 7];
    let fdl = [2u16, 3u16];
    let term = WbufPackTerm {
        hash: 0xDEAD_BEEF,
        tf: 2,
        term: b"hello",
        pos: &[],
    };
    let mut page = vec![0u8; 2048];
    let mut bloom = [0u64; 4];
    let rec_len = wbuf_pack_piece_into(WbufPackPieceIntoArgs {
        dst: &mut page[SIFT_WBUF_HDR_FIELD..],
        tid_words: tid,
        dl: 5,
        fdl: &fdl,
        cont: false,
        terms: &[term],
        term_bytes: term.term.len(),
        store_pos: false,
        pos_bytes: 0,
        has_empty: false,
        bloom: &mut bloom,
    });
    let used = SIFT_WBUF_HDR_FIELD + rec_len;

    // Populate C `SiftWbufFieldHeaderData` at exact C offsets:
    // ndocs @ 4, flags @ 6 (SIFT_WBUFPAGE_WIDE = 0x0004), sum_dl @ 8, bloom[4] @ 16..48.
    page[4..6].copy_from_slice(&1u16.to_le_bytes());
    page[6..8].copy_from_slice(&0x0004u16.to_le_bytes());
    page[8..12].copy_from_slice(&5u32.to_le_bytes());
    for (i, w) in bloom.iter().enumerate() {
        page[16 + i * 8..24 + i * 8].copy_from_slice(&w.to_le_bytes());
    }
    // wide[128] @ 48..1072
    let mut wide = [0u64; SIFT_WBUF_WIDE_WORDS];
    wbuf_build_wide_bloom(&page[SIFT_WBUF_HDR_FIELD..used], &[], &mut wide);
    for (i, w) in wide.iter().enumerate() {
        page[48 + i * 8..56 + i * 8].copy_from_slice(&w.to_le_bytes());
    }
    // sum_fdl[14] @ 1072..1128, nfdocs @ 1128..1132, trailing struct pad @ 1132..1136 (zero)
    page[1072..1076].copy_from_slice(&2u32.to_le_bytes());
    page[1076..1080].copy_from_slice(&3u32.to_le_bytes());
    page[1128..1132].copy_from_slice(&1u32.to_le_bytes());

    let live = wbuf_verify_page(&page, used, SIFT_WBUF_HDR_FIELD, true, 1, 0)
        .expect("C rc18 1136-byte SiftWbufFieldHeaderData page must verify");
    assert_eq!(live, 1);

    // Passing the old buggy 1132-byte unpadded offset must fail verification.
    assert!(wbuf_verify_page(&page, used, 1132, true, 1, 0).is_err());

    let collected = wbuf_collect_page_docs(&page[SIFT_WBUF_HDR_FIELD..used], SIFT_WBUF_HDR_FIELD)
        .expect("collect docs at offset 1136");
    assert_eq!(collected, vec![(SIFT_WBUF_HDR_FIELD, tid)]);

    let mut host = OnePageHost {
        recs: page[SIFT_WBUF_HDR_FIELD..used].to_vec(),
        flags: 0x0004,
        emitted: false,
    };
    let mut drv = WbufReaderDriver::new(1);
    drv.note_page(1, 5, false, 0, &[]);
    let doc = drv.next_doc(&mut host).unwrap().unwrap();
    assert_eq!(doc.dl, 5);
    assert_eq!(doc.nfields, 2);
    assert_eq!(doc.nterms, 1);
    assert!(!doc.assembled);
}
