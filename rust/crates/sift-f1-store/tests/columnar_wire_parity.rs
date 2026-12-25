#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT};
use sift_abi::hash::fmix64;
use sift_codec::CcPolicy;
use sift_f1_store::dict::{
    DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT, DICT_PLAIN, DICT_REF, DICT_STRS,
    DictSerializeOpts, F1Dict,
};
use sift_f1_store::enc::{
    ChunkMeta, ColStore, ColWbufKeyPageHead, DltaRowRec, DltaWbufHeader, SIFT_COL_FORMAT_MAX_READ,
    SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_WBUFKEY, SIFT_COLENC_CC, SIFT_COLENC_CONST,
    SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_PACK, SIFT_COLENC_STRS, SIFT_TBL_PAGE_OVFDATA,
    SIFT_TBL_REC_OVF, SiftCZone, col_format_supported, decode_f1_unit, encode_colk_unit,
    encode_colu_unit, encode_i64_chunk, encode_str_chunk, parse_f1_chunk,
};
use sift_f1_store::f1_preagg::{
    ColpHeader, CubeMeasureData, F1CubeBlob, F1CubeDim, F1LeafAgg, F1RollupBlob, HLL_MAGIC,
    RUNS_MAGIC, SETS_EXACT, SETS_MAGIC, SIFT_CAGG_SUMSQ_OVF, SetsLeafRecord, SetsSectionHeader,
    decode_colh_hll, encode_colh_hll, encode_colt_bloom, pagg_version_for_minor,
};
use sift_f1_store::f1_scope::{
    ConnStamp, SIFT_SUPER_LEAF_OK, ScopeSuperBlock, SegmentScopeMeta, SuperLeaf, decode_dsets_blob,
    encode_dsets_blob, super_x_dsets, super_x_extra, super_x_has_rollup, super_x_merged,
    super_x_pack, valrun_seg_entry,
};
use sift_f1_store::gorder::{
    CogdBlock, CogdBuildOpts, CogdGroupEntry, CogdTrailer, SIFT_CGORD_ROWS, SIFT_CGORD_ROWS_FINE,
    SIFT_CGORD_VERSION, SIFT_CGORD_VERSION_COMPACT, SIFT_CGORD_VERSION_GROUP,
    SIFT_CGORD_VERSION_GROUPQ, SIFT_CGORD_VERSION_TEXT, SIFT_CGORD_VERSION_TEXTPERM,
    build_cogd_block,
};
use sift_f1_store::seg::{
    F1SegmentBuildInput, F1SegmentReader, F1UnitInput, LstLeaf, decode_cver, decode_lst1,
    decode_mirror, encode_cver, encode_lst1, encode_mirror, write_f1_segment,
};
use sift_f1_store::wire::{SiftLanePageHead, SiftPageType, SiftSegKind, sift_key_make};
use sift_host::{
    BlockNo, BlockOwnerKind, MemHost, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard,
    init_sift_page,
};
use sift_sketches::{Hll, Sbbf};

fn alloc_live_block(disk: &ShadowDisk) -> BlockNo {
    let ext = disk.alloc_extent(1).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(3), 0);
    blk
}

#[test]
fn format_minors_chunks_units_dlta_and_wbufkey_roundtrip() {
    assert!(!col_format_supported(2));
    for m in SIFT_COL_FORMAT_MIN_READ..=SIFT_COL_FORMAT_MAX_READ {
        assert!(col_format_supported(m));
    }
    assert!(!col_format_supported(56));

    let host = MemHost::new();

    // 1. CONST, PACK, FOR, and CC (`sift-codec`) chunks with NULLS + OVF + nibble TAGS + KINDS.
    let const_blob = encode_i64_chunk(&host, &[42; 16], &ChunkMeta::default(), None).unwrap();
    let c_const = parse_f1_chunk(&const_blob).unwrap();
    assert_eq!(c_const.enc, SIFT_COLENC_CONST);
    assert_eq!(c_const.decode_i64(&host).unwrap(), vec![42; 16]);

    let pack_vals: Vec<i64> = (0..20).map(|i| 1000 + (i % 7)).collect();
    let nulls = [0b0000_0110u64]; // slots 1 (JNULL) and 2 (OVF object)
    let ovf = [0b0000_0100u64]; // slot 2 is overflow
    let ovf_tags = [SIFT_COLTAG_OBJECT];
    let jnull_bm = [0b0000_0010u64]; // slot 1 is JSON null
    let num_bm = [0b0000_0001u64]; // slot 0 is astext number
    let mut kinds: [Option<&[u64]>; 8] = Default::default();
    kinds[SIFT_COLTAG_JNULL as usize] = Some(&jnull_bm);
    kinds[SIFT_COLTAG_NUMBER as usize] = Some(&num_bm);
    let meta = ChunkMeta {
        nulls: Some(&nulls),
        ovf: Some(&ovf),
        ovf_tags: Some(&ovf_tags),
        kinds,
    };

    let pack_blob = encode_i64_chunk(&host, &pack_vals, &meta, None).unwrap();
    let c_pack = parse_f1_chunk(&pack_blob).unwrap();
    assert_eq!(c_pack.enc, SIFT_COLENC_PACK);
    let dec_pack = c_pack.decode_i64(&host).unwrap();
    assert_eq!(dec_pack[0], 1000);
    assert_eq!(dec_pack[1], 0);
    assert_eq!(dec_pack[2], 0);
    assert_eq!(dec_pack[3], 1003);
    assert_eq!(c_pack.slot_tag(0), SIFT_COLTAG_NUMBER);
    assert_eq!(c_pack.slot_tag(1), SIFT_COLTAG_JNULL);
    assert_eq!(c_pack.slot_tag(2), SIFT_COLTAG_OBJECT);

    // FOR 64-bit chunk.
    let wide_vals = vec![i64::MIN / 2, i64::MAX / 2, 0, 123_456_789_012];
    let for_blob = encode_i64_chunk(&host, &wide_vals, &ChunkMeta::default(), None).unwrap();
    let c_for = parse_f1_chunk(&for_blob).unwrap();
    assert_eq!(c_for.enc, SIFT_COLENC_FOR);
    assert_eq!(c_for.decode_i64(&host).unwrap(), wide_vals);

    // CC (`sift-codec`) chunk.
    let cc_blob = encode_i64_chunk(&host, &pack_vals, &meta, Some(&CcPolicy::default())).unwrap();
    let c_cc = parse_f1_chunk(&cc_blob).unwrap();
    assert_eq!(c_cc.enc, SIFT_COLENC_CC);
    assert_eq!(c_cc.decode_i64(&host).unwrap(), dec_pack);

    // STRS & ISTR chunks.
    let strs: Vec<&[u8]> = vec![b"alpha", b"", b"gamma", b"delta"];
    let str_meta = ChunkMeta {
        nulls: Some(&[0b0010u64]),
        ..ChunkMeta::default()
    };
    let strs_blob = encode_str_chunk(&host, &strs, &str_meta, &CcPolicy::default(), false).unwrap();
    let c_strs = parse_f1_chunk(&strs_blob).unwrap();
    assert_eq!(c_strs.enc, SIFT_COLENC_STRS);
    let (offs, raw_s) = c_strs.decode_strs(&host).unwrap();
    assert_eq!(&raw_s[offs[0] as usize..offs[1] as usize], b"alpha");
    assert_eq!(&raw_s[offs[2] as usize..offs[3] as usize], b"gamma");

    let istr_blob = encode_str_chunk(&host, &strs, &str_meta, &CcPolicy::default(), true).unwrap();
    let c_istr = parse_f1_chunk(&istr_blob).unwrap();
    assert_eq!(c_istr.enc, SIFT_COLENC_ISTR);
    let (ioffs, iraw) = c_istr.decode_strs(&host).unwrap();
    assert_eq!(&iraw[ioffs[3] as usize..ioffs[4] as usize], b"delta");

    // Malformed chunk rejection: ovf without nulls, bad flags, truncated.
    let mut bad = pack_blob;
    bad[2] = 0x02; // OVF without NULLS
    assert!(parse_f1_chunk(&bad).is_err());
    assert!(parse_f1_chunk(&[0u8; 8]).is_err());

    // 2. COLU (dense + sparse) and COLK (normal & TABFIRST minor 34) units.
    let sb = 2u32;
    let colu_keys = vec![
        sift_key_make(sb << 8, 1),
        sift_key_make(sb << 8, 2),
        sift_key_make((sb << 8) + 3, 1),
        sift_key_make((sb << 8) + 3, 5), // sparse page!
    ];
    let colu_raw = encode_colu_unit(sb, &colu_keys, &[Some(for_blob.clone()), None]).unwrap();
    let colu = decode_f1_unit(&colu_raw, 2, sb).unwrap();
    assert!(!colu.keyed);
    assert_eq!(colu.keys, colu_keys);
    assert_eq!(colu.chunks[0].as_deref(), Some(for_blob.as_slice()));
    assert!(colu.chunks[1].is_none());

    let colk_keys = vec![
        sift_key_make(10, 2),
        sift_key_make(10, 9),
        sift_key_make(500, 1),
        sift_key_make(1200, 7),
    ];
    for tabfirst in [false, true] {
        let raw = encode_colk_unit(&colk_keys, &[Some(for_blob.clone()), None], tabfirst).unwrap();
        let dec = decode_f1_unit(&raw, 2, 0).unwrap();
        assert!(dec.keyed);
        assert_eq!(dec.tabfirst, tabfirst);
        assert_eq!(dec.keys, colk_keys);
        assert_eq!(dec.chunks[0].as_deref(), Some(for_blob.as_slice()));
    }
    assert!(decode_f1_unit(&[0xDEu8; 32], 2, 0).is_err());

    // 3. DLTA write buffer & WBUFKEY (minor 55).
    let dlta_hdr = DltaWbufHeader {
        flags: 0,
        vbase: 1024,
        vcap: 1024,
        pages: vec![BlockNo::new(10), BlockNo::new(11)],
    };
    let mut dlta_bytes = dlta_hdr.encode().unwrap();
    assert_eq!(DltaWbufHeader::decode(&dlta_bytes).unwrap(), dlta_hdr);
    dlta_bytes[0] ^= 0xFF;
    assert!(DltaWbufHeader::decode(&dlta_bytes).is_err());

    let row_rec = DltaRowRec {
        len: 8192,
        xmin: 77,
        cmin: 1,
        flags: SIFT_TBL_REC_OVF,
        aux: 42,
        token: 0,
        payload: b"head_piece".to_vec(),
    };
    let mut rbuf = Vec::new();
    row_rec.encode(&mut rbuf);
    assert_eq!(DltaRowRec::decode(&rbuf).unwrap(), row_rec);

    let wk = ColWbufKeyPageHead {
        base: SiftLanePageHead {
            next: 15,
            nrecs: 30,
            flags: SIFT_TBL_PAGE_OVFDATA,
        },
        kmin: -500,
        kmax: 99_999,
    };
    assert_eq!(ColWbufKeyPageHead::decode(&wk.encode()).unwrap(), wk);
}

#[test]
fn dict_all_six_forms_hashed_packed_tsig_and_rejection() {
    let host = MemHost::new();
    let words: Vec<String> = (0..130)
        .map(|i| format!("hotel_review_{i:04}_clean"))
        .collect();
    let refs: Vec<&[u8]> = words.iter().map(|s| s.as_bytes()).collect();
    let counts: Vec<u32> = (0..130).map(|i| (i % 17) + 1).collect();

    // Form 0: DICT_PLAIN
    let mut d0 = F1Dict::from_strings(&refs).unwrap();
    let b0 = d0
        .serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_PLAIN,
                ..Default::default()
            },
        )
        .unwrap();
    let (p0, _) = F1Dict::parse(&host, &b0).unwrap();
    assert_eq!(p0.len(), 130);
    assert_eq!(p0.get(42), Some(b"hotel_review_0042_clean".as_slice()));

    // Form 1: DICT_STRS (via `sift-codec`)
    let b1 = d0
        .serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_STRS,
                ..Default::default()
            },
        )
        .unwrap();
    let (p1, _) = F1Dict::parse(&host, &b1).unwrap();
    assert_eq!(p1.len(), 130);
    assert_eq!(p1.get(129), Some(b"hotel_review_0129_clean".as_slice()));

    // Form 3: DICT_BLOCKS + DICT_HASHED + TSIG
    let b3 = d0
        .serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_BLOCKS,
                hashed: true,
                tsig: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (p3, _) = F1Dict::parse(&host, &b3).unwrap();
    assert_eq!(p3.find(&host, b"hotel_review_0099_clean"), Some(99));
    assert_eq!(p3.find(&host, b"nonexistent_value"), None);
    assert!(p3.tsig_may_match_block(0, b"review"));
    assert!(!p3.tsig_may_match_block(0, b"zzzz_impossible_trigram"));

    // Form 2 (DICT_LOOKUP) + DICT_PERM_PACKED
    let b2 = d0
        .serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_LOOKUP,
                pack_perm: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (p2, _) = F1Dict::parse(&host, &b2).unwrap();
    assert_eq!(p2.find(&host, b"hotel_review_0010_clean"), Some(10));

    // Form 4 (DICT_LOOKUP_COUNT) + DICT_HASHED + DICT_PERM_PACKED + TSIG
    let mut d4 = F1Dict::from_strings_with_counts(&refs, counts.clone()).unwrap();
    let b4 = d4
        .serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_LOOKUP_COUNT,
                hashed: true,
                pack_perm: true,
                tsig: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (p4, _) = F1Dict::parse(&host, &b4).unwrap();
    assert_eq!(p4.rows.as_deref(), Some(counts.as_slice()));
    assert_eq!(p4.find(&host, b"hotel_review_0005_clean"), Some(5));

    // Form 5 (DICT_REF) MUST be rejected as unsupported.
    assert!(
        d0.serialize(
            &host,
            &DictSerializeOpts {
                form: DICT_REF,
                ..Default::default()
            }
        )
        .is_err()
    );
    let ref_wire = [5u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
    assert!(F1Dict::parse(&host, &ref_wire).is_err());

    // Truncated/corrupt dictionary rejection.
    assert!(F1Dict::parse(&host, &b4[..12]).is_err());
}

#[test]
fn cogd_ver1_through_ver6_roundtrip_and_rejection() {
    let host = MemHost::new();
    let keys: Vec<i64> = (0..120).map(|i| (i / 3) * 10 - 50).collect();
    let addrs: Vec<u64> = (0..120)
        .map(|i| sift_key_make(10 + (i / 10) as u32, (i % 10) as u16 + 1))
        .collect();

    // v1 seekable (512-row fine chunk, minor 30/44) + ends-only metadata (minor 40).
    let opts_ver1 = CogdBuildOpts {
        version: SIFT_CGORD_VERSION,
        chunk_rows: SIFT_CGORD_ROWS_FINE,
        seekable: true,
        ends_head: 60,
        ends_vtotal: 1000,
        ..Default::default()
    };
    let blob_ver1 =
        build_cogd_block(&host, &keys, &addrs, 120, &opts_ver1, &CogdTrailer::None).unwrap();
    let dec_ver1 = CogdBlock::parse(&blob_ver1).unwrap();
    assert!(dec_ver1.header.is_ends_only());
    let (dk, da) = dec_ver1.decode_chunk(&host, 0).unwrap();
    assert_eq!(dk, keys);
    assert_eq!(da, addrs);

    // v1 plain 1024-row chunk (non-seekable) with trailing NULL rows.
    let mut keys_n = keys.clone();
    keys_n.extend_from_slice(&[0, 0, 0]);
    let mut addrs_n = addrs.clone();
    addrs_n.extend_from_slice(&[
        sift_key_make(99, 1),
        sift_key_make(99, 2),
        sift_key_make(99, 3),
    ]);
    let opts_ver1p = CogdBuildOpts {
        version: SIFT_CGORD_VERSION,
        chunk_rows: SIFT_CGORD_ROWS,
        seekable: false,
        ..Default::default()
    };
    let blob_ver1p = build_cogd_block(
        &host,
        &keys_n,
        &addrs_n,
        120,
        &opts_ver1p,
        &CogdTrailer::None,
    )
    .unwrap();
    let dec_ver1p = CogdBlock::parse(&blob_ver1p).unwrap();
    let (dkp, dap) = dec_ver1p.decode_chunk(&host, 0).unwrap();
    assert_eq!(dkp, keys_n);
    assert_eq!(dap, addrs_n);

    // v2 grouped (plain & packed group table).
    let grps = vec![
        CogdGroupEntry {
            group: 10,
            vstart: 0,
            vcount: 60,
            nstart: 120,
            ncount: 0,
        },
        CogdGroupEntry {
            group: 25,
            vstart: 60,
            vcount: 60,
            nstart: 120,
            ncount: 0,
        },
    ];
    for pack_groups in [false, true] {
        let opts_v2 = CogdBuildOpts {
            version: SIFT_CGORD_VERSION_GROUP,
            group_col: Some(2),
            pack_groups,
            seekable: true,
            ..Default::default()
        };
        let b2 = build_cogd_block(
            &host,
            &keys,
            &addrs,
            120,
            &opts_v2,
            &CogdTrailer::Groups(grps.clone()),
        )
        .unwrap();
        let d2 = CogdBlock::parse(&b2).unwrap();
        assert_eq!(d2.header.group_col(), Some(2));
        assert_eq!(d2.trailer, CogdTrailer::Groups(grps.clone()));
    }

    // v3 text front-coded strings.
    let tstrs: Vec<Vec<u8>> = (0..25)
        .map(|i| format!("prefix_item_{i:02}").into_bytes())
        .collect();
    let opts_v3 = CogdBuildOpts {
        version: SIFT_CGORD_VERSION_TEXT,
        collid: 100,
        ..Default::default()
    };
    let b3 = build_cogd_block(
        &host,
        &keys,
        &addrs,
        120,
        &opts_v3,
        &CogdTrailer::TextStrings(tstrs.clone()),
    )
    .unwrap();
    let d3 = CogdBlock::parse(&b3).unwrap();
    assert_eq!(d3.trailer, CogdTrailer::TextStrings(tstrs));

    // v4 compact quantized.
    let opts_v4 = CogdBuildOpts {
        version: SIFT_CGORD_VERSION_COMPACT,
        seekable: false,
        quant_buckets: 8,
        ..Default::default()
    };
    let b4 = build_cogd_block(&host, &keys, &addrs, 120, &opts_v4, &CogdTrailer::None).unwrap();
    let d4 = CogdBlock::parse(&b4).unwrap();
    let (bk4, ba4) = d4.decode_chunk(&host, 0).unwrap();
    assert_eq!(ba4, addrs);
    assert_eq!(bk4.len(), keys.len());

    // v5 textperm.
    let perm_codes: Vec<u32> = (0..25).rev().collect();
    let opts_v5 = CogdBuildOpts {
        version: SIFT_CGORD_VERSION_TEXTPERM,
        collid: 100,
        ..Default::default()
    };
    let b5 = build_cogd_block(
        &host,
        &keys,
        &addrs,
        120,
        &opts_v5,
        &CogdTrailer::TextPerm {
            bits: 5,
            codes: perm_codes.clone(),
        },
    )
    .unwrap();
    let d5 = CogdBlock::parse(&b5).unwrap();
    assert_eq!(
        d5.trailer,
        CogdTrailer::TextPerm {
            bits: 5,
            codes: perm_codes
        }
    );

    // ver 6 grouped + compact.
    let opts_ver6 = CogdBuildOpts {
        version: SIFT_CGORD_VERSION_GROUPQ,
        seekable: false,
        group_col: Some(1),
        ..Default::default()
    };
    let b6 = build_cogd_block(
        &host,
        &keys,
        &addrs,
        120,
        &opts_ver6,
        &CogdTrailer::Groups(grps.clone()),
    )
    .unwrap();
    let d6 = CogdBlock::parse(&b6).unwrap();
    assert_eq!(d6.trailer, CogdTrailer::Groups(grps));

    // Malformed COGD rejection.
    let mut bad = blob_ver1.clone();
    bad[0] ^= 0xFF;
    assert!(CogdBlock::parse(&bad).is_err());
    assert!(CogdBlock::parse(&blob_ver1[..16]).is_err());
}

#[test]
fn colp_ver1_to_ver8_cubes_rollups_cups_cupk_and_full_segment_on_shadow_disk() {
    // 1. COLP v1..=8 headers + minor mapping.
    assert_eq!(pagg_version_for_minor(3), 1);
    assert_eq!(pagg_version_for_minor(4), 2);
    assert_eq!(pagg_version_for_minor(10), 3);
    assert_eq!(pagg_version_for_minor(12), 4);
    assert_eq!(pagg_version_for_minor(13), 5);
    assert_eq!(pagg_version_for_minor(19), 6);
    assert_eq!(pagg_version_for_minor(20), 7);
    assert_eq!(pagg_version_for_minor(22), 8);
    for ver in 1..=8 {
        let h = ColpHeader {
            version: ver,
            ncols: 3,
            nsb: 2,
            cubedir_off: 128,
            cube_bytes: 64,
            lagg_off: vec![64, 96, 0],
            ktab_off: if ver == 8 { 512 } else { 0 },
            ktab_bytes: if ver == 8 { 32 } else { 0 },
            ..ColpHeader::default()
        };
        let raw = h.encode().unwrap();
        assert_eq!(ColpHeader::decode(&raw).unwrap(), h);
    }

    // 128-bit leaf sums & sumsq overflow check.
    let la = F1LeafAgg::compute(&[10, -3, 7], None);
    assert_eq!(la.sum, 14);
    assert_eq!(la.sumsq, 158);
    assert_eq!(la.flags, 0);
    let la_ovf = F1LeafAgg::compute(&[i64::MAX, i64::MAX, i64::MAX, i64::MAX], None);
    assert_ne!(la_ovf.flags & SIFT_CAGG_SUMSQ_OVF, 0);

    // 2. Mini-cube (INT + Float + NULL group + minmax) & Rollup (`PAGG_MEASLEN` minor 36).
    let stores = vec![ColStore::Int, ColStore::Float, ColStore::Str];
    let cube = F1CubeBlob {
        dims: vec![F1CubeDim {
            leaf: 0,
            has_null: true,
            minmax: true,
            keys: vec![1, 5, 0],
            counts: vec![3, 2, 1],
            measures: vec![
                CubeMeasureData::Int {
                    leaf: 0,
                    nn: vec![3, 2, 0],
                    sum: vec![30, 100, 0],
                    min: Some(vec![5, 40, 0]),
                    max: Some(vec![15, 60, 0]),
                },
                CubeMeasureData::Float {
                    leaf: 1,
                    nn: vec![3, 2, 1],
                    sum: vec![1.5, 2.25, 0.5],
                    min: None,
                    max: None,
                },
            ],
        }],
    };
    let cube_bytes = cube.encode().unwrap();
    assert_eq!(F1CubeBlob::decode(&cube_bytes, &stores).unwrap(), cube);
    assert!(F1CubeBlob::decode(&cube_bytes[..cube_bytes.len() - 2], &stores).is_err());

    for measlen in [false, true] {
        let rollup = F1RollupBlob {
            dims: vec![0, 2],
            dim_keys: vec![vec![1, 2], vec![0, 0]],
            dim_nulls: vec![None, Some(vec![false, true])],
            counts: vec![4, 2],
            measlen,
            measures: vec![CubeMeasureData::Int {
                leaf: 0,
                nn: vec![4, 2],
                sum: vec![40, 20],
                min: Some(vec![5, 8]),
                max: Some(vec![15, 12]),
            }],
        };
        let rb = rollup.encode().unwrap();
        assert_eq!(F1RollupBlob::decode(&rb, &stores).unwrap(), rollup);
    }

    // COLT / COLR / COLH / SBBF / HLL summaries.
    for magic in [SETS_MAGIC, RUNS_MAGIC, HLL_MAGIC] {
        let sh = SetsSectionHeader {
            magic,
            version: 1,
            nsb: 4,
            leaves: vec![SetsLeafRecord {
                leaf: 0,
                flags: SETS_EXACT,
                dir_off: 64,
                bytes: 128,
            }],
        };
        let raw = sh.encode();
        assert_eq!(SetsSectionHeader::decode(&raw, magic).unwrap(), sh);
        assert!(SetsSectionHeader::decode(&raw, magic ^ 1).is_err());
    }
    let mut hll = Hll::new();
    for i in 0u64..100 {
        hll.add_hash(fmix64(i));
    }
    let hll_blob = encode_colh_hll(&hll).unwrap();
    assert_eq!(
        decode_colh_hll(&hll_blob).unwrap().estimate(),
        hll.estimate()
    );
    let bf_blob = encode_colt_bloom(&[fmix64(7), fmix64(99)]);
    assert!(Sbbf::decode(&bf_blob).unwrap().contains_hash(fmix64(7)));

    // 3. CUPS & CUPK scope superunits + SUPER_X + dsets + CSTP/CSTJ/CCUT + VALRUN.
    let sx = super_x_pack(120, 45, true, 0b101);
    assert_eq!(super_x_merged(sx), 120);
    assert_eq!(super_x_extra(sx), 45);
    assert!(super_x_has_rollup(sx));
    assert_eq!(super_x_dsets(sx), 0b101);

    let dset = encode_dsets_blob(3, &[0, 2], b"month_bitmap");
    assert_eq!(
        decode_dsets_blob(&dset).unwrap(),
        (3, vec![0, 2], b"month_bitmap".to_vec())
    );

    let cups = ScopeSuperBlock {
        keyed: false,
        fan: 2,
        nsb: 2,
        nleaf: 1,
        key_groups: Vec::new(),
        unit_pagemasks: vec![[1, 0, 0, 0], [3, 0, 0, 0]],
        leaf_summaries: vec![SuperLeaf {
            min: 1,
            max: 100,
            nnull: 0,
            nvals: 8,
            sum: 250,
            sumsq: 10_000,
            flags: SIFT_SUPER_LEAF_OK,
            zflags: 0,
        }],
        group_cubes: vec![cube_bytes.clone()],
        group_dsets: Vec::new(),
    };
    let cups_raw = cups.encode().unwrap();
    assert_eq!(ScopeSuperBlock::decode(&cups_raw, 2).unwrap(), cups);

    let cupk = ScopeSuperBlock {
        keyed: true,
        fan: 2,
        nsb: 2,
        nleaf: 1,
        key_groups: vec![(0, 2, sx)],
        unit_pagemasks: vec![[1, 0, 0, 0], [2, 0, 0, 0]],
        leaf_summaries: cups.leaf_summaries.clone(),
        group_cubes: vec![cube_bytes.clone()],
        group_dsets: vec![dset],
    };
    let cupk_raw = cupk.encode().unwrap();
    assert_eq!(ScopeSuperBlock::decode(&cupk_raw, 2).unwrap(), cupk);
    assert!(ScopeSuperBlock::decode(&cupk_raw[..20], 2).is_err());

    let scope_meta = SegmentScopeMeta {
        cut_leaves: vec![0, 2],
        conn_stamps: vec![ConnStamp {
            lineage: 11,
            xmin: 500,
            reserved: 0,
        }],
        scope_stamps: vec![vec![
            ConnStamp {
                lineage: 21,
                xmin: 510,
                reserved: 0,
            },
            ConnStamp {
                lineage: 22,
                xmin: 520,
                reserved: 0,
            },
        ]],
    };
    let mut stail = b"schema_payload".to_vec();
    scope_meta.encode_tail(&mut stail).unwrap();
    let (dec_meta, _) = SegmentScopeMeta::decode_tail(&stail, 1, 1).unwrap();
    assert_eq!(dec_meta, scope_meta);

    let vr = valrun_seg_entry(9, 50, 12, 3, 1000, 250, 4096);
    assert_eq!(vr.seg_kind(), Some(SiftSegKind::ValRun));
    assert_eq!(vr.reserved, 3);
    assert_eq!(vr.sum_dl, 1000);

    // 4. COLV version vector + MRR1 mirror + LST1 leaf stats round-trip & corruption checks.
    assert_eq!(
        decode_cver(&encode_cver(&[500; 10]).unwrap(), 10).unwrap(),
        vec![500; 10]
    );
    let vx = vec![100, 101, 101, 105, 102, 110];
    assert_eq!(
        decode_cver(&encode_cver(&vx).unwrap(), vx.len()).unwrap(),
        vx
    );

    let mut mrr = encode_mirror(&[(0, b"first"), (16, b"second")]).unwrap();
    assert_eq!(decode_mirror(&mrr).unwrap().len(), 2);
    *mrr.last_mut().unwrap() ^= 0x55;
    assert!(decode_mirror(&mrr).is_err());

    let lst = encode_lst1(
        2,
        &[LstLeaf {
            nvals: 8.0,
            min: 1,
            max: 100,
            ..Default::default()
        }],
    );
    assert_eq!(decode_lst1(&lst).unwrap().0, 2);

    // 5. Complete end-to-end F1 segment write + open + verify on ShadowDisk!
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let u0_vals = vec![10i64, 20, 30, 40];
    let u1_vals = vec![50i64, 60, 70, 80];
    let u0_f: Vec<i64> = [1.0f64, 2.0, 3.0, 4.0]
        .iter()
        .map(|&f| sift_codec::f8_key(f))
        .collect();
    let u1_f: Vec<i64> = [5.0f64, 6.0, 7.0, 8.0]
        .iter()
        .map(|&f| sift_codec::f8_key(f))
        .collect();
    let u0_s = vec![0i64, 1, 0, 1];
    let u1_s = vec![1i64, 2, 2, 0];

    let build_unit = |sb: u32, iv: &[i64], fv: &[i64], sv: &[i64]| -> F1UnitInput {
        let keys: Vec<u64> = (1..=4).map(|o| sift_key_make(sb << 8, o)).collect();
        let c0 =
            encode_i64_chunk(&disk, iv, &ChunkMeta::default(), Some(&CcPolicy::default())).unwrap();
        let c1 = encode_i64_chunk(&disk, fv, &ChunkMeta::default(), None).unwrap();
        let c2 = encode_i64_chunk(&disk, sv, &ChunkMeta::default(), None).unwrap();
        let encoded_unit = encode_colu_unit(sb, &keys, &[Some(c0), Some(c1), Some(c2)]).unwrap();
        F1UnitInput {
            sb,
            nrows: 4,
            encoded_unit,
            zones: vec![
                SiftCZone::from_i64(iv, None, None, ColStore::Int),
                SiftCZone::from_i64(fv, None, None, ColStore::Float),
                SiftCZone::from_i64(sv, None, None, ColStore::Str),
            ],
            leaf_aggs: vec![Some(F1LeafAgg::compute(iv, None)), None, None],
            cube_blob: cube_bytes.clone(),
            vers: Some((vec![100, 100, 101, 102], vec![0, 1, 0, 2])),
        }
    };

    let dict_s = F1Dict::from_strings(&[b"bronze", b"silver", b"gold"]).unwrap();
    let seg_input = F1SegmentBuildInput {
        generation: 3,
        format_minor: SIFT_COL_FORMAT_WBUFKEY,
        stores,
        units: vec![
            build_unit(0, &u0_vals, &u0_f, &u0_s),
            build_unit(1, &u1_vals, &u1_f, &u1_s),
        ],
        dicts: vec![
            None,
            None,
            Some((
                dict_s,
                DictSerializeOpts {
                    form: DICT_LOOKUP,
                    hashed: true,
                    pack_perm: true,
                    tsig: true,
                    policy: None,
                },
            )),
        ],
        super_block: Some(cups),
        scope_meta,
        net_payload: Some(b"net_preagg_delta".to_vec()),
    };

    let live_blk = alloc_live_block(&disk);
    let hdr_blk = alloc_live_block(&disk);
    let (entry, _live) = write_f1_segment(
        &disk,
        rel,
        seg_input,
        || Ok(alloc_live_block(&disk)),
        live_blk,
        hdr_blk,
    )
    .unwrap();
    assert_eq!(entry.ndocs, 8);
    assert_eq!(entry.format, SIFT_COL_FORMAT_WBUFKEY);

    let mut reader = F1SegmentReader::open(&disk, rel, entry).unwrap();
    reader.verify(&disk).unwrap();

    let u0 = reader.read_unit(0).unwrap();
    let ch0 = parse_f1_chunk(u0.chunks[0].as_deref().unwrap()).unwrap();
    assert_eq!(ch0.decode_i64(&disk).unwrap(), u0_vals);

    let d2 = reader.read_dict(&disk, 2).unwrap().unwrap();
    assert_eq!(d2.find(&disk, b"gold"), Some(2));

    let (colp_h, cubes, super_opt) = reader.read_colp().unwrap();
    assert_eq!(colp_h.version, 8);
    assert_eq!(cubes.len(), 2);
    assert!(super_opt.is_some());

    let (lst_nsb, lst_leaves) = reader.read_lst1().unwrap().unwrap();
    assert_eq!(lst_nsb, 2);
    assert_eq!(lst_leaves[0].min, 10);
    assert_eq!(lst_leaves[0].max, 80);

    // Byte-flip corruption in segment stream must be caught by `verify` (mirror divergence!).
    let first_data_blk = reader.hdr.extents[0].start;
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let s = tx.register_delta(first_data_blk).unwrap();
    let docmap_off = reader.hdr.sections[0].off as usize;
    if docmap_off < 8152 {
        tx.page_mut(s)[24 + docmap_off] ^= 0xFF;
    }
    let _ = tx.commit(&SiftPageValidator).unwrap();
    let mut reader2 = F1SegmentReader::open(&disk, rel, entry).unwrap();
    assert!(reader2.verify(&disk).is_err());
}
