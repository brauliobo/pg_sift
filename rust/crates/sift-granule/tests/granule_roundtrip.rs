#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TestCompHost, make_tids};
use sift_codec::{CcAlg, FsstTable};
use sift_granule::{
    CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_DICT_CODE, CENC_FIXED16, CENC_FLOAT_BSS,
    CENC_INT_CONST, CENC_KEY_PRESENT, CENC_LIST_LEN, CENC_NUM64, CENC_STR_FSST, CENC_STR_VIEW,
    COLTAG_JNULL, COLTAG_OBJECT, ColHint, ColIn, CompressTier, DictEnc, DictKind, ENC_FRAMED,
    ENC_NONNULL_SPARSE, ENC_NULL_SPARSE, ENC_PART_DICT, ExcReader, GranuleDesc, GranuleIn,
    GranuleView, MaskState, PartDict, PartDicts, RangeZone, SIFT_VEC_WORDS, VecCursor, VecData,
    VecType, decode_vec, encode_granule,
};
use sift_host::MemHost;

#[test]
fn granule_roundtrip_all_column_types_and_null_modes() {
    let host = TestCompHost::new();
    let n = 1024usize;
    let tids = make_tids(n, 0);

    // 0: int all-valid
    let ints_all: Vec<i64> = (0..n as i64).map(|i| 10_000 + i * 7).collect();
    // 1: int sparse nulls (<= n/16 = 64)
    let ints_sparse_null: Vec<i64> = (0..n as i64).map(|i| i * 3 - 500).collect();
    let nl_sparse: Vec<bool> = (0..n).map(|i| i % 40 == 5).collect();
    // 2: int sparse nonnulls (<= n/16 = 64)
    let ints_sparse_nn: Vec<i64> = (0..n as i64).map(|i| i * 11).collect();
    let nl_mostly_null: Vec<bool> = (0..n).map(|i| i % 50 != 7).collect();
    // 3: int dense nulls (~50%)
    let ints_dense: Vec<i64> = (0..n as i64).map(|i| (i % 13) * 100).collect();
    let nl_dense: Vec<bool> = (0..n).map(|i| i % 2 == 0).collect();
    // 4: int all-null
    let ints_zero = vec![0i64; n];
    let nl_all = vec![true; n];
    // 5: int constant
    let ints_const = vec![42_4242i64; n];
    // 6: numeric(scale=4)
    let num64_vals: Vec<i64> = (0..n as i64).map(|i| i * 1234 - 50_000).collect();
    // 7: bool column
    let bool_vals: Vec<i64> = (0..n).map(|i| i64::from(i % 3 == 0)).collect();
    // 8: float ALP (decimals + non-canonical NaN payload + -0.0)
    let mut floats_alp: Vec<f64> = (0..n).map(|i| ((i as i64) - 500) as f64 / 100.0).collect();
    floats_alp[10] = -0.0;
    floats_alp[20] = f64::from_bits(0x7FF8_0000_0000_1234);
    floats_alp[30] = f64::from_bits(0xFFF8_0000_0000_5678);
    // 9: float ALP-RD / BSS (high-precision irrational floats)
    let floats_rd: Vec<f64> = (0..n)
        .map(|i| 1.0 + (i as f64) * std::f64::consts::FRAC_1_PI * 1e-6)
        .collect();
    // 10: string dictionary
    let dict_pool = [b"alpha".as_slice(), b"beta", b"gamma", b"delta", b"epsilon"];
    let strs_dict: Vec<&[u8]> = (0..n).map(|i| dict_pool[i % dict_pool.len()]).collect();
    // 11: string view
    let owned_views: Vec<String> = (0..n)
        .map(|i| {
            if i % 2 == 0 {
                format!("short-{i}")
            } else {
                format!("a-much-longer-heap-backed-string-value-{i:06}")
            }
        })
        .collect();
    let strs_view: Vec<&[u8]> = owned_views.iter().map(|s| s.as_bytes()).collect();
    // 12: JSONB with tags, exception payloads, and key_leaf
    let jsonb_owned: Vec<String> = (0..n)
        .map(|i| format!("{{\"id\":{i},\"ok\":{}}}", i % 2 == 0))
        .collect();
    let jsonb_refs: Vec<&[u8]> = jsonb_owned.iter().map(|s| s.as_bytes()).collect();
    let mut jsonb_tags = vec![0u8; n];
    let mut jsonb_xpay: Vec<&[u8]> = vec![b""; n];
    let mut jsonb_null = vec![false; n];
    jsonb_tags[5] = COLTAG_JNULL;
    jsonb_null[5] = true;
    jsonb_tags[17] = COLTAG_OBJECT;
    jsonb_null[17] = true;
    jsonb_xpay[17] = b"{\"overflow\":true}";
    // 13: UUID16 clustered -> FIXED16
    let uuids_owned: Vec<[u8; 16]> = (0..n)
        .map(|i| {
            let mut u = [0u8; 16];
            u[0..4].copy_from_slice(&0x0190_1234u32.to_le_bytes());
            u[8..16].copy_from_slice(&(i as u64).to_le_bytes());
            u
        })
        .collect();
    let uuid_refs: Vec<&[u8]> = uuids_owned.iter().map(|u| u.as_slice()).collect();
    // 14: array list lengths + 15: element column (CHUNK_ELEMS)
    let mut list_lens = Vec::with_capacity(n);
    let mut eoff = Vec::with_capacity(n + 1);
    let mut elem_vals = Vec::new();
    eoff.push(0u32);
    for i in 0..n {
        let len = (i % 4) as i64;
        list_lens.push(len);
        for j in 0..len {
            elem_vals.push((i as i64) * 10 + j);
        }
        eoff.push(elem_vals.len() as u32);
    }
    // 16: key-present-only column
    let kp_nulls: Vec<bool> = (0..n).map(|i| i % 5 == 0).collect();

    let cols = [
        ColIn::int(&ints_all, None),
        ColIn::int(&ints_sparse_null, Some(&nl_sparse)),
        ColIn::int(&ints_sparse_nn, Some(&nl_mostly_null)),
        ColIn::int(&ints_dense, Some(&nl_dense)),
        ColIn::int(&ints_zero, Some(&nl_all)),
        ColIn::int(&ints_const, None),
        ColIn::numeric(&num64_vals, 4, Some(&nl_sparse)),
        ColIn::bool_col(&bool_vals, Some(&nl_sparse)),
        ColIn::float(&floats_alp, Some(&nl_sparse)),
        ColIn::float(&floats_rd, None),
        ColIn::str(&strs_dict, Some(&nl_dense)),
        ColIn::str(&strs_view, Some(&nl_sparse)).with_hint(ColHint::View),
        ColIn::jsonb(&jsonb_refs, Some(&jsonb_null))
            .with_tags(&jsonb_tags, Some(&jsonb_xpay))
            .with_key_leaf(true),
        ColIn::str(&uuid_refs, None).with_hint(ColHint::Uuid),
        ColIn::list_lens(&list_lens, &eoff, None),
        ColIn::int(&elem_vals, None).with_group(14),
        ColIn::int(&ints_zero, Some(&kp_nulls)).with_hint(ColHint::KeyPresent),
    ];

    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::ColdL2;
    inp.compress_alg = Some(CcAlg::Zstd);

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();
    assert_eq!(desc.nrows as usize, n);
    assert_eq!(desc.data_len as usize, rec.len());

    // GranuleDesc 64-byte wire round-trip
    let desc_rt = GranuleDesc::from_bytes(&desc.to_bytes()).unwrap();
    assert_eq!(desc_rt, desc);

    let view = GranuleView::open(&rec, Some(&desc), None).unwrap();
    assert_eq!(view.nrows(), n);
    assert_eq!(view.ncols(), cols.len());

    // Verify expected chunk encodings and validity modifiers
    assert_ne!(view.col_ref(1).unwrap().enc & ENC_NULL_SPARSE, 0);
    assert_ne!(view.col_ref(2).unwrap().enc & ENC_NONNULL_SPARSE, 0);
    assert_eq!(view.col_ref(5).unwrap().base_enc(), CENC_INT_CONST);
    assert_eq!(view.col_ref(6).unwrap().base_enc(), CENC_NUM64);
    assert_eq!(view.col_ref(7).unwrap().base_enc(), CENC_BOOL_BITS);
    assert_eq!(view.col_ref(8).unwrap().base_enc(), CENC_ALP);
    assert!(matches!(
        view.col_ref(9).unwrap().base_enc(),
        CENC_ALP_RD | CENC_FLOAT_BSS
    ));
    assert_eq!(view.col_ref(10).unwrap().base_enc(), CENC_DICT_CODE);
    assert_eq!(view.col_ref(11).unwrap().base_enc(), CENC_STR_VIEW);
    assert_eq!(view.col_ref(13).unwrap().base_enc(), CENC_FIXED16);
    assert_eq!(view.col_ref(14).unwrap().base_enc(), CENC_LIST_LEN);
    assert_eq!(view.col_ref(16).unwrap().base_enc(), CENC_KEY_PRESENT);

    // _tid full and head decode
    assert_eq!(view.decode_tids(&host).unwrap(), tids);
    let mut head_tids = vec![0u64; 37];
    view.decode_tids_head(37, &mut head_tids, &host).unwrap();
    assert_eq!(head_tids, tids[..37]);

    // Ints, nulls, const, numeric, bools
    let (dec0, nl0) = view.decode_ints(0, &host).unwrap();
    assert_eq!(dec0, ints_all);
    assert!(nl0.iter().all(|&b| !b));

    let (dec1, nl1) = view.decode_ints(1, &host).unwrap();
    assert_eq!(nl1, nl_sparse);
    for i in 0..n {
        if !nl1[i] {
            assert_eq!(dec1[i], ints_sparse_null[i]);
        }
    }

    let (dec2, nl2) = view.decode_ints(2, &host).unwrap();
    assert_eq!(nl2, nl_mostly_null);
    for i in 0..n {
        if !nl2[i] {
            assert_eq!(dec2[i], ints_sparse_nn[i]);
        }
    }

    let (dec3, nl3) = view.decode_ints(3, &host).unwrap();
    assert_eq!(nl3, nl_dense);
    for i in 0..n {
        if !nl3[i] {
            assert_eq!(dec3[i], ints_dense[i]);
        }
    }

    let (_dec4, nl4) = view.decode_ints(4, &host).unwrap();
    assert!(nl4.iter().all(|&b| b));

    let (scale, dec6, nl6) = view.decode_num64(6, &host).unwrap();
    assert_eq!(scale, 4);
    assert_eq!(nl6, nl_sparse);
    for i in 0..n {
        if !nl6[i] {
            assert_eq!(dec6[i], num64_vals[i]);
        }
    }

    let bools = view.decode_bools(7, &host).unwrap();
    for (i, b) in bools.iter().enumerate() {
        let exp = (!nl_sparse[i]).then_some(bool_vals[i] != 0);
        assert_eq!(*b, exp);
    }

    // Floats bit-exact (including NaN payloads & -0.0!)
    let (f8, fnl8) = view.decode_f8(8, &host).unwrap();
    assert_eq!(fnl8, nl_sparse);
    for i in 0..n {
        if !fnl8[i] {
            assert_eq!(f8[i].to_bits(), floats_alp[i].to_bits());
        }
    }
    let (f9, _) = view.decode_f8(9, &host).unwrap();
    for i in 0..n {
        assert_eq!(f9[i].to_bits(), floats_rd[i].to_bits());
    }

    // Strings, views, JSONB + exceptions, UUID16
    let s10 = view.decode_strs(10, &host).unwrap();
    for (i, cell) in s10.iter().enumerate() {
        let exp = (!nl_dense[i]).then(|| strs_dict[i].to_vec());
        assert_eq!(cell.bytes, exp);
    }
    let s11 = view.decode_strs(11, &host).unwrap();
    for (i, cell) in s11.iter().enumerate() {
        let exp = (!nl_sparse[i]).then(|| strs_view[i].to_vec());
        assert_eq!(cell.bytes, exp);
    }
    let tags12 = view.decode_tags(12, &host).unwrap();
    assert_eq!(tags12, jsonb_tags);
    assert_eq!(
        view.exc_payload(12, 17, &host).unwrap().as_deref(),
        Some(b"{\"overflow\":true}".as_slice())
    );
    assert_eq!(view.exc_payload(12, 5, &host).unwrap(), None);
    let mut er = ExcReader::open(&view, 12, &host).unwrap();
    assert_eq!(er.tag_at(5), COLTAG_JNULL);
    assert_eq!(er.tag_at(17), COLTAG_OBJECT);
    assert_eq!(er.payload_at(17), Some(b"{\"overflow\":true}".as_slice()));

    let s13 = view.decode_strs(13, &host).unwrap();
    for (i, cell) in s13.iter().enumerate() {
        assert_eq!(cell.bytes.as_deref(), Some(uuid_refs[i]));
    }

    // Array lengths + elements
    assert_eq!(view.chunk_len(15, &host).unwrap(), elem_vals.len());
    let (dec_elems, _) = view.decode_ints(15, &host).unwrap();
    assert_eq!(dec_elems, elem_vals);

    // Point decode parity across ints, floats, strings
    let probe_rows: Vec<u16> = vec![0, 5, 10, 17, 20, 30, 128, 511, 777, 1023];
    let (p_i, p_inl) = view.point_ints(1, &probe_rows, &host).unwrap();
    for (j, &r) in probe_rows.iter().enumerate() {
        assert_eq!(p_inl[j], nl_sparse[usize::from(r)]);
        if !p_inl[j] {
            assert_eq!(p_i[j], ints_sparse_null[usize::from(r)]);
        }
    }
    let (p_f, p_fnl) = view.point_f8(8, &probe_rows, &host).unwrap();
    for (j, &r) in probe_rows.iter().enumerate() {
        assert_eq!(p_fnl[j], nl_sparse[usize::from(r)]);
        if !p_fnl[j] {
            assert_eq!(p_f[j].to_bits(), floats_alp[usize::from(r)].to_bits());
        }
    }
    let p_s = view.point_strs(11, &probe_rows, &host).unwrap();
    for (j, &r) in probe_rows.iter().enumerate() {
        let exp = (!nl_sparse[usize::from(r)]).then(|| strs_view[usize::from(r)].to_vec());
        assert_eq!(p_s[j].bytes, exp);
    }
    assert_eq!(
        view.point_str(11, 10, &host).unwrap().as_deref(),
        Some(strs_view[10])
    );

    // Nonnull row listing
    let nn2 = view.nonnull_rows(2, 100, &host).unwrap().unwrap();
    let expected_nn2: Vec<u16> = (0..n as u16)
        .filter(|&r| !nl_mostly_null[usize::from(r)])
        .collect();
    assert_eq!(nn2, expected_nn2);
    assert!(view.nonnull_rows(0, 100, &host).unwrap().is_none());

    // Vector cursor dense fast path & key_present cursor
    let vec_i64 = decode_vec(&view, 0, 0, 512, VecType::I64, &host).unwrap();
    assert!(vec_i64.all_valid);
    assert_eq!(vec_i64.i64s, ints_all[..512]);

    let vec_i32 = decode_vec(&view, 0, 512, 512, VecType::I32, &host).unwrap();
    assert!(vec_i32.all_valid);
    for (i, &v) in vec_i32.i32s.iter().enumerate() {
        assert_eq!(v, ints_all[512 + i] as i32);
    }

    let mut cur_dict = VecCursor::open(&view, 10, VecType::Dict32, &host).unwrap();
    let mut vdst = VecData::new(VecType::Dict32);
    cur_dict.decode(0, 256, &mut vdst, &host).unwrap();
    let gdict = vdst.dict.as_ref().unwrap();
    for i in 0..256 {
        assert_eq!(vdst.is_valid(i), !nl_dense[i]);
        if vdst.is_valid(i) {
            assert_eq!(gdict.get(vdst.dict_codes[i]), Some(strs_dict[i]));
        }
    }

    let cur_kp = VecCursor::open_key_present(&view, 12, &host).unwrap();
    let mut kp_mask = [0u64; SIFT_VEC_WORDS];
    let st = cur_kp.key_present(0, 256, &mut kp_mask).unwrap();
    assert_eq!(st, MaskState::AllOne);
}

#[test]
fn part_dict_and_part_fsst_roundtrip() {
    let host = MemHost::new();
    let n = 600usize;
    let tids = make_tids(n, 5);

    let dict_vals: Vec<String> = (0..n).map(|i| format!("region-{:02}", i % 12)).collect();
    let dict_refs: Vec<&[u8]> = dict_vals.iter().map(|s| s.as_bytes()).collect();
    let col0 = ColIn::str(&dict_refs, None);
    let pdict_enc = DictEnc::build(&col0, n).unwrap();

    let fsst_vals: Vec<String> = (0..n)
        .map(|i| format!("https://analytics.datafq.example/v2/hotel/{i:05}/review"))
        .collect();
    let fsst_refs: Vec<&[u8]> = fsst_vals.iter().map(|s| s.as_bytes()).collect();
    let (fsst_table, _) = FsstTable::train(&fsst_refs);

    let cols = [col0, ColIn::str(&fsst_refs, None)];
    let dicts_opt = [Some(&pdict_enc), None];
    let fssts_opt = [None, Some(&fsst_table)];
    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::WarmL1;
    inp.dicts = Some(&dicts_opt);
    inp.part_fsst = Some(&fssts_opt);

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();

    let pdicts = PartDicts {
        dicts: vec![
            pdict_enc.to_part_dict(0),
            PartDict {
                col: 1,
                kind: DictKind::Fsst,
                off: Vec::new(),
                bytes: Vec::new(),
                fsst: Some(fsst_table),
            },
        ],
    };
    let view = GranuleView::open(&rec, Some(&desc), Some(&pdicts)).unwrap();
    assert_eq!(
        view.col_ref(0).unwrap().enc & (ENC_PART_DICT | 0xFF),
        ENC_PART_DICT | CENC_DICT_CODE
    );
    assert_eq!(
        view.col_ref(1).unwrap().enc & (ENC_PART_DICT | 0xFF),
        ENC_PART_DICT | CENC_STR_FSST
    );

    let s0 = view.decode_strs(0, &host).unwrap();
    let s1 = view.decode_strs(1, &host).unwrap();
    for i in 0..n {
        assert_eq!(s0[i].bytes.as_deref(), Some(dict_refs[i]));
        assert_eq!(s1[i].bytes.as_deref(), Some(fsst_refs[i]));
    }
    let slice = view.decode_strs_range(1, 100, 150, &host).unwrap();
    for (j, cell) in slice.iter().enumerate() {
        assert_eq!(cell.bytes.as_deref(), Some(fsst_refs[100 + j]));
    }

    // RangeZone 48B wire round-trip
    let rz = RangeZone {
        granule: 3,
        col: 1,
        pad: 0,
        rtype: 3904,
        nvalues: 600,
        min: [-100, 0],
        max: [500, 1],
    };
    let rz_rt = RangeZone::from_bytes(&rz.to_bytes()).unwrap();
    assert_eq!(rz_rt, rz);
    assert!(rz_rt.overlaps_i64(400, 600));
    assert!(!rz_rt.overlaps_i64(501, 900));
}

#[test]
fn tid_all_five_modes_roundtrip() {
    let host = TestCompHost::new();
    let n = 512usize;
    // Clustered sequential blocks (SEQ_DELTA / LINEAR)
    let tids_seq: Vec<u64> = (0..n as u64)
        .map(|i| ((i / 64) << 16) | ((i % 64) + 1))
        .collect();
    // Few distinct scattered blocks (BLK_DICT)
    let tids_dict: Vec<u64> = (0..n as u64)
        .map(|i| (((i % 7) * 50_000) << 16) | ((i % 30) + 1))
        .collect();
    // Dense block set with small gaps (BLK_BITMAP)
    let tids_bm: Vec<u64> = (0..n as u64)
        .map(|i| ((1000 + (i * 3) % 120) << 16) | ((i % 20) + 1))
        .collect();
    // Wide spread with outliers (PFOR_MINI + patches)
    let tids_pfor: Vec<u64> = (0..n as u64)
        .map(|i| {
            let blk = if i % 64 == 17 {
                9_000_000 + i
            } else {
                500 + (i * 19) % 3000
            };
            (blk << 16) | ((i % 100) + 1)
        })
        .collect();

    let dummy = vec![1i64; n];
    let cols = [ColIn::int(&dummy, None)];

    for (tids, tier) in [
        (&tids_seq, CompressTier::HotL0),
        (&tids_seq, CompressTier::ColdL2),
        (&tids_dict, CompressTier::WarmL1),
        (&tids_bm, CompressTier::ColdL2),
        (&tids_pfor, CompressTier::ColdL2),
    ] {
        let mut inp = GranuleIn::new(tids, &cols);
        inp.tier = tier;
        let mut rec = Vec::new();
        let desc = encode_granule(&mut rec, &inp, &host).unwrap();
        let view = GranuleView::open(&rec, Some(&desc), None).unwrap();
        assert_eq!(view.decode_tids(&host).unwrap(), *tids);
        let mut head = vec![0u64; 150];
        view.decode_tids_head(150, &mut head, &host).unwrap();
        assert_eq!(head, tids[..150]);
    }
    let _ = ENC_FRAMED;
}

#[test]
fn linear_tid_boundaries() {
    use sift_codec::{CcKind, CcPolicy, encode_chunk};
    use sift_granule::{CENC_TID_BLOCK, TID_MODE_LINEAR, TidBlockHeader, tid::decode_tids_head};

    let host = MemHost::new();
    for max_offset in 0..=u16::MAX {
        let stride = i64::from(max_offset) + 1;
        let limit = stride << 32;
        let slots = [
            0,
            stride - 1,
            stride,
            limit - stride,
            limit - 2,
            limit - 1,
            limit,
        ];
        let header = TidBlockHeader {
            mode: TID_MODE_LINEAR,
            param0: max_offset,
            ..Default::default()
        };
        let mut body = header.to_bytes().to_vec();
        let mut blob = Vec::new();
        encode_chunk(
            &mut blob,
            CcKind::Int,
            &slots,
            None,
            &CcPolicy::none(),
            &host,
        )
        .unwrap();
        body.extend_from_slice(&(blob.len() as u64).to_le_bytes());
        body.extend_from_slice(&blob);
        body.resize(body.len().next_multiple_of(8), 0);
        let mut out = [0; 7];
        decode_tids_head(CENC_TID_BLOCK, &body, 7, 6, &mut out, &host).unwrap();
        for (&tid, &slot) in out[..6].iter().zip(&slots) {
            assert_eq!(tid, (((slot / stride) << 16) | (slot % stride)) as u64);
        }
        assert!(decode_tids_head(CENC_TID_BLOCK, &body, 7, 7, &mut out, &host).is_err());
    }
}
