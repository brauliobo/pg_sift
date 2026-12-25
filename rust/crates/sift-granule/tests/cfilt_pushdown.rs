#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TestCompHost, make_tids};
use sift_codec::{CcAlg, CcChunk, CcKind, CcPolicy, CcTag, encode_chunk as cc_encode};
use sift_granule::{
    CENC_INT_FOR, CENC_STR_FSST, CfResult, CfStats, CfTest, CfiltMask, CfiltResult, ColDef, ColIn,
    ColOp, ColPred, ColStore, CompressTier, ENC_FRAMED, GranuleIn, GranuleView, compile_cfilt,
    encode_granule, filter_cc_live, granule_filter_compressed, granule_filter_compressed_live,
    granule_filter_ex, set_i64_keys,
};
use sift_host::MemHost;

fn mask_to_bools(res: CfiltResult, mask: &CfiltMask, n: usize, live: Option<&[u64]>) -> Vec<bool> {
    (0..n)
        .map(|r| {
            let is_live = live.is_none_or(|l| ((l[r >> 6] >> (r & 63)) & 1) != 0);
            if !is_live {
                return false;
            }
            match res {
                CfiltResult::AllFalse => false,
                CfiltResult::AllTrue => true,
                CfiltResult::Bits => mask.get(r),
                CfiltResult::Unsupported => panic!("unexpected Unsupported"),
            }
        })
        .collect()
}

fn verify_int_pred(
    view: &GranuleView<'_>,
    col: usize,
    vals: &[i64],
    isnull: Option<&[bool]>,
    pred: &ColPred,
    live: Option<&[u64]>,
    host: &TestCompHost,
) {
    let cp = compile_cfilt(ColDef::simple(ColStore::Int), pred, None, None).unwrap();
    let mut mask = CfiltMask::new();
    let res = granule_filter_compressed_live(view, &cp, live, &mut mask, None, host).unwrap();
    let got = mask_to_bools(res, &mask, vals.len(), live);
    for (r, &g) in got.iter().enumerate() {
        let is_live = live.is_none_or(|l| ((l[r >> 6] >> (r & 63)) & 1) != 0);
        let nl = isnull.is_some_and(|m| m[r]);
        let exp = if !is_live {
            false
        } else {
            match pred.op {
                ColOp::IsNull => nl,
                ColOp::IsNotNull => !nl,
                _ if nl => false,
                ColOp::Eq => vals[r] == pred.vals[0].as_i64().unwrap(),
                ColOp::Ne => vals[r] != pred.vals[0].as_i64().unwrap(),
                ColOp::Lt => vals[r] < pred.vals[0].as_i64().unwrap(),
                ColOp::Le => vals[r] <= pred.vals[0].as_i64().unwrap(),
                ColOp::Gt => vals[r] > pred.vals[0].as_i64().unwrap(),
                ColOp::Ge => vals[r] >= pred.vals[0].as_i64().unwrap(),
                ColOp::In => pred.vals.iter().any(|v| v.as_i64() == Some(vals[r])),
                ColOp::NotIn => pred.vals.iter().all(|v| v.as_i64() != Some(vals[r])),
                _ => unreachable!(),
            }
        };
        assert_eq!(g, exp, "row {r} mismatch for col {col} op {:?}", pred.op);
    }
}

#[test]
fn cfilt_parity_across_ints_framed_ints_and_wide_in_sets() {
    let host = TestCompHost::new();
    let n = 8192usize; // Full GRANULE_ROWS exercises all 128 words of CfiltMask
    let tids = make_tids(n, 0);

    // 0: monotonic delta ints with nulls
    let c_delta: Vec<i64> = (0..n as i64).map(|i| 1_000_000 + i * 3).collect();
    let nl0: Vec<bool> = (0..n).map(|i| i % 19 == 0).collect();
    // 1: framed large ints (> 16 KiB) with wide 64-bit spread
    let c_framed: Vec<i64> = (0..n as u64)
        .map(|i| ((i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 10) as i64) - 1_000_000_000)
        .collect();
    // 2: RLE ints
    let c_rle: Vec<i64> = (0..n as i64).map(|i| (i / 128) * 10).collect();
    // 3: constant ints
    let c_const = vec![777i64; n];
    // 4: bools
    let c_bool: Vec<i64> = (0..n).map(|i| i64::from(i % 4 == 1)).collect();

    let cols = [
        ColIn::int(&c_delta, Some(&nl0)),
        ColIn::int(&c_framed, None),
        ColIn::int(&c_rle, None),
        ColIn::int(&c_const, None),
        ColIn::bool_col(&c_bool, Some(&nl0)),
    ];
    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::WarmL1;
    inp.framed = true;

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();
    let view = GranuleView::open(&rec, Some(&desc), None).unwrap();
    assert_eq!(view.col_ref(1).unwrap().enc, CENC_INT_FOR | ENC_FRAMED);

    // Build sparse live mask activating only 2 frames (rows 512..768 and 7936..8192)
    let mut live_mask = CfiltMask::new();
    for r in (512..768).chain(7936..8192) {
        live_mask.set(r);
    }

    // Small IN (<= 12 -> SIMD in_set_i64), medium IN (13..=512 -> 512-bit Bloom + HT), large IN (> 512 -> bsearch)
    let in_small: Vec<i64> = (0..8).map(|i| c_framed[i * 97]).collect();
    let in_medium: Vec<i64> = (0..80).map(|i| c_framed[i * 73]).collect();
    let in_large: Vec<i64> = (0..600).map(|i| c_framed[i * 11]).collect();

    for live in [None, Some(live_mask.as_slice())] {
        for pred in [
            ColPred::int_op(0, ColOp::Eq, c_delta[550]),
            ColPred::int_op(0, ColOp::Ne, c_delta[550]),
            ColPred::int_op(0, ColOp::Lt, c_delta[600]),
            ColPred::int_op(0, ColOp::Le, c_delta[600]),
            ColPred::int_op(0, ColOp::Gt, c_delta[7950]),
            ColPred::int_op(0, ColOp::Ge, c_delta[7950]),
            ColPred::is_null(0),
            ColPred::is_not_null(0),
        ] {
            verify_int_pred(&view, 0, &c_delta, Some(&nl0), &pred, live, &host);
        }
        for pred in [
            ColPred::int_op(1, ColOp::Eq, c_framed[600]),
            ColPred::int_op(1, ColOp::Ge, 0),
            ColPred::int_set(1, ColOp::In, &in_small),
            ColPred::int_set(1, ColOp::In, &in_medium),
            ColPred::int_set(1, ColOp::NotIn, &in_medium),
            ColPred::int_set(1, ColOp::In, &in_large),
        ] {
            verify_int_pred(&view, 1, &c_framed, None, &pred, live, &host);
        }
        verify_int_pred(
            &view,
            2,
            &c_rle,
            None,
            &ColPred::int_op(2, ColOp::Eq, 40),
            live,
            &host,
        );
        verify_int_pred(
            &view,
            3,
            &c_const,
            None,
            &ColPred::int_op(3, ColOp::Eq, 777),
            live,
            &host,
        );
        verify_int_pred(
            &view,
            3,
            &c_const,
            None,
            &ColPred::int_op(3, ColOp::Eq, 999),
            live,
            &host,
        );
        verify_int_pred(
            &view,
            4,
            &c_bool,
            Some(&nl0),
            &ColPred::int_op(4, ColOp::Eq, 1),
            live,
            &host,
        );
    }

    // Verify framed integer filter skips untouched frames (30 of 32 frames skipped!)
    let p_framed = ColPred::int_op(1, ColOp::Ge, 0);
    let cp_framed = compile_cfilt(ColDef::simple(ColStore::Int), &p_framed, None, None).unwrap();
    let mut out = CfiltMask::new();
    let mut stats = CfStats::default();
    let _ = granule_filter_compressed_live(
        &view,
        &cp_framed,
        Some(live_mask.as_slice()),
        &mut out,
        Some(&mut stats),
        &host,
    )
    .unwrap();
    assert_eq!(stats.blocks_skipped, 30);
}

#[test]
fn cfilt_cold_delta_byte_and_bss_skip_dead_blocks() {
    let host = TestCompHost::new();
    let n = 4096usize; // 4 blocks of 1024 rows

    // Create a cold-tier DELTA_BYTE or BSS chunk via CcPolicy::layer(Zstd)
    let mut vals_dbyte = Vec::with_capacity(n);
    let mut acc = 10_000_000i64;
    for i in 0..n {
        acc += ((i as i64 * 17) % 200) + 1;
        vals_dbyte.push(acc);
    }
    let pol = CcPolicy::layer(CcAlg::Zstd, 0);
    let mut blob = Vec::new();
    cc_encode(&mut blob, CcKind::Int, &vals_dbyte, None, &pol, &host).unwrap();
    let cc = CcChunk::open(&blob, true, &host).unwrap();

    // Activate only block 2 (rows 2048..3072) -> blocks 0, 1, 3 are dead!
    let mut live = CfiltMask::new();
    for r in 2048..3072 {
        live.set(r);
    }
    let mut set_targets: Vec<i64> = (0..40).map(|i| vals_dbyte[2048 + i * 20]).collect();
    set_targets.sort_unstable();
    let test = CfTest::in_set(&set_targets);

    let mut dense = CfiltMask::new();
    let mut stats = CfStats::default();
    let res = filter_cc_live(
        &cc,
        &test,
        Some(live.as_slice()),
        dense.as_mut_slice(),
        Some(&mut stats),
    )
    .unwrap();
    assert_eq!(res, CfResult::Bits);
    if matches!(cc.tag(), CcTag::DeltaByte | CcTag::Bss) {
        assert_eq!(stats.blocks_skipped, 3);
        assert_eq!(stats.blocks_decoded, 1);
    }
    for (r, &v) in vals_dbyte.iter().enumerate() {
        let exp = (2048..3072).contains(&r) && set_targets.binary_search(&v).is_ok();
        assert_eq!(dense.get(r), exp);
    }

    // Directly test set_i64_keys across all 3 tiers (<=12, <=512, >512)
    let keys: Vec<i64> = (0..1500i64).map(|i| i * 1_000_003 - 500_000).collect();
    for nset in [5usize, 64, 600] {
        let mut s: Vec<i64> = (0..nset).map(|i| keys[(i * 2) % keys.len()]).collect();
        s.sort_unstable();
        s.dedup();
        let mut out = CfiltMask::new();
        set_i64_keys(&keys, &s, None, out.as_mut_slice());
        for (i, &k) in keys.iter().enumerate() {
            assert_eq!(out.get(i), s.binary_search(&k).is_ok());
        }
    }
}

#[test]
fn cfilt_float_chunks_key_exists_and_rle_dict_kernels() {
    use sift_granule::{COLTAG_JNULL, COLTAG_NONE, CfKind, cf_dict_match_sorted, cf_rle};

    let host = TestCompHost::new();
    let n = 1024usize;
    let tids = make_tids(n, 0);

    // 0: ALP floats (no NaN) including -0.0 and +0.0
    let mut f_alp: Vec<f64> = (0..n).map(|i| ((i as i64) - 500) as f64 / 10.0).collect();
    f_alp[500] = -0.0;
    f_alp[501] = 0.0;
    // 1: ALP floats WITH NaN -> cfilt returns Unsupported for ALP
    let mut f_nan = f_alp.clone();
    f_nan[10] = f64::NAN;
    // 2: framed FLOAT_BSS
    let f_bss: Vec<f64> = (0..n)
        .map(|i| {
            let exp: u64 = 1000 + ((i as u64) % 32) * 3;
            let sign: u64 = ((i as u64) & 1) << 63;
            let mant: u64 = (((i as u64) * 7) & 0xFFFF) << 16;
            f64::from_bits(sign | (exp << 52) | mant)
        })
        .collect();
    // 3: key_leaf with ARRAY16 mask (few keys present via JSON null tag while column is null)
    let dummy = vec![0i64; n];
    let mut nl3 = vec![true; n];
    let mut tags3 = vec![COLTAG_NONE; n];
    for r in [3usize, 17, 250, 999] {
        tags3[r] = COLTAG_JNULL;
    }
    nl3[17] = false; // row 17 has a real value AND key is present

    let cols = [
        ColIn::float(&f_alp, None),
        ColIn::float(&f_nan, None),
        ColIn::float(&f_bss, None),
        ColIn::int(&dummy, Some(&nl3))
            .with_tags(&tags3, None)
            .with_key_leaf(true),
    ];
    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::ColdL2;
    inp.compress_alg = Some(CcAlg::Zstd);
    inp.framed = true;

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();
    let view = GranuleView::open(&rec, Some(&desc), None).unwrap();

    // ALP: Eq(0.0) matches both -0.0 (500) and +0.0 (501)!
    let p_zero = ColPred::float_op(0, ColOp::Eq, 0.0);
    let cp_zero = compile_cfilt(ColDef::simple(ColStore::F8), &p_zero, None, None).unwrap();
    let mut mask = CfiltMask::new();
    let res = granule_filter_compressed(&view, &cp_zero, &mut mask, None, &host).unwrap();
    assert_eq!(res, CfiltResult::Bits);
    for (r, &v) in f_alp.iter().enumerate() {
        assert_eq!(mask.get(r), v == 0.0);
    }

    // ALP with NaN returns Unsupported (so decoder handles it safely)
    let p_nan_col = ColPred::float_op(1, ColOp::Gt, 0.0);
    let cp_nan = compile_cfilt(ColDef::simple(ColStore::F8), &p_nan_col, None, None).unwrap();
    let res_nan = granule_filter_compressed(&view, &cp_nan, &mut mask, None, &host).unwrap();
    assert_eq!(res_nan, CfiltResult::Unsupported);

    // Framed FLOAT_BSS skips untouched frames when live mask covers only frame 0
    let mut live0 = CfiltMask::new();
    for r in 0..256 {
        live0.set(r);
    }
    let p_bss = ColPred::float_op(2, ColOp::Ge, 0.0);
    let cp_bss = compile_cfilt(ColDef::simple(ColStore::F8), &p_bss, None, None).unwrap();
    let mut st = CfStats::default();
    let res_bss = granule_filter_compressed_live(
        &view,
        &cp_bss,
        Some(live0.as_slice()),
        &mut mask,
        Some(&mut st),
        &host,
    )
    .unwrap();
    assert_eq!(st.blocks_skipped, 3);
    let got_bss = mask_to_bools(res_bss, &mask, n, Some(live0.as_slice()));
    for (r, &g) in got_bss.iter().enumerate() {
        assert_eq!(g, r < 256 && f_bss[r] >= 0.0);
    }

    // KeyExists on col 3 matches exact 4 rows {3, 17, 250, 999}
    let p_ke = ColPred::key_exists(3);
    let cp_ke = compile_cfilt(ColDef::simple(ColStore::Int), &p_ke, None, None).unwrap();
    let res_ke = granule_filter_compressed(&view, &cp_ke, &mut mask, None, &host).unwrap();
    assert_eq!(res_ke, CfiltResult::Bits);
    for r in 0..n {
        assert_eq!(mask.get(r), matches!(r, 3 | 17 | 250 | 999));
    }

    // Direct cf_rle & cf_dict_match_sorted unit checks
    let mut rle_out = CfiltMask::new();
    let rle_res = cf_rle(
        &[10, 20, 30],
        &[4, 5, 3],
        12,
        &CfTest::range(15, 25),
        rle_out.as_mut_slice(),
    );
    assert_eq!(rle_res, CfResult::Bits);
    for i in 0..12 {
        assert_eq!(rle_out.get(i), (4..9).contains(&i));
    }
    let mut dmatch = [0u64; 2];
    let matched = cf_dict_match_sorted(
        &[10, 20, 30, 40, 50],
        &CfTest {
            kind: CfKind::Set,
            lo: 0,
            hi: 0,
            set: &[20, 40, 99],
            member: &[],
            nmember: 0,
        },
        &mut dmatch,
    );
    assert_eq!(matched, 2);
    assert_eq!(dmatch[0], (1 << 1) | (1 << 3));
}

#[test]
fn cfilt_parity_strings_fsst_dict_like_and_utf8_recheck() {
    let host = MemHost::new();
    let n = 1024usize;
    let tids = make_tids(n, 0);

    // 0: FSST column (raw >= 4096, avg < 64)
    let fsst_owned: Vec<String> = (0..n)
        .map(|i| {
            format!(
                "hotel-{:03}/room-{:02}/status-{}",
                i % 200,
                i % 15,
                if i % 3 == 0 { "clean" } else { "dirty" }
            )
        })
        .collect();
    let fsst_refs: Vec<&[u8]> = fsst_owned.iter().map(|s| s.as_bytes()).collect();
    let nl0: Vec<bool> = (0..n).map(|i| i % 29 == 0).collect();

    // 1: DICT_CODE column with ASCII + non-ASCII UTF-8 strings
    let dict_pool: [&[u8]; 6] = [
        b"Alpha",
        b"alpha",
        b"Beta-test",
        "Café".as_bytes(),
        b"Gamma",
        b"hotel_deluxe",
    ];
    let dict_refs: Vec<&[u8]> = (0..n).map(|i| dict_pool[i % dict_pool.len()]).collect();

    let cols = [
        ColIn::str(&fsst_refs, Some(&nl0)),
        ColIn::str(&dict_refs, None),
    ];
    let mut inp = GranuleIn::new(&tids, &cols);
    inp.tier = CompressTier::WarmL1;

    let mut rec = Vec::new();
    let desc = encode_granule(&mut rec, &inp, &host).unwrap();
    let view = GranuleView::open(&rec, Some(&desc), None).unwrap();
    assert_eq!(view.col_ref(0).unwrap().base_enc(), CENC_STR_FSST);

    // Test FSST: Eq, Ne, In, NotIn, Prefix, Like, Contains
    let needles_in = [
        fsst_refs[1],
        fsst_refs[2],
        fsst_refs[3],
        fsst_refs[4],
        fsst_refs[5],
    ];
    for pred in [
        ColPred::str_op(0, ColOp::Eq, fsst_refs[7]),
        ColPred::str_op(0, ColOp::Ne, fsst_refs[7]),
        ColPred::str_set(0, ColOp::In, &needles_in),
        ColPred::str_set(0, ColOp::NotIn, &needles_in),
        ColPred::str_op(0, ColOp::Prefix, b"hotel-00"),
        ColPred::str_op(0, ColOp::Contains, b"status-clean"),
        ColPred::str_op(0, ColOp::Like, b"hotel-00_/room-%-clean"),
    ] {
        let cp = compile_cfilt(ColDef::simple(ColStore::Str), &pred, None, None).unwrap();
        let mut mask = CfiltMask::new();
        let res = granule_filter_compressed(&view, &cp, &mut mask, None, &host).unwrap();
        let got = mask_to_bools(res, &mask, n, None);
        for (r, &g) in got.iter().enumerate() {
            let exp = if nl0[r] {
                false
            } else {
                let s = fsst_refs[r];
                match pred.op {
                    ColOp::Eq => s == fsst_refs[7],
                    ColOp::Ne => s != fsst_refs[7],
                    ColOp::In => needles_in.contains(&s),
                    ColOp::NotIn => !needles_in.contains(&s),
                    ColOp::Prefix => s.starts_with(b"hotel-00"),
                    ColOp::Contains => s.windows(12).any(|w| w == b"status-clean"),
                    ColOp::Like => {
                        s.starts_with(b"hotel-00")
                            && s.get(9..15) == Some(b"/room-")
                            && s.ends_with(b"-clean")
                    }
                    _ => unreachable!(),
                }
            };
            assert_eq!(g, exp, "FSST mismatch at row {r} op {:?}", pred.op);
        }
    }

    // Test DICT_CODE with UTF-8 case-insensitive recheck_mask
    let mut pred_ieq = ColPred::str_op(1, ColOp::IEq, b"alpha");
    pred_ieq.utf8_ic = true;
    let cp_ieq = compile_cfilt(ColDef::simple(ColStore::Str), &pred_ieq, None, None).unwrap();
    let mut out = CfiltMask::new();
    let mut recheck = CfiltMask::new();
    let mut has_recheck = false;
    let mut stats = CfStats::default();
    let res = granule_filter_ex(
        &view,
        &cp_ieq,
        None,
        &mut out,
        Some(&mut recheck),
        &mut has_recheck,
        Some(&mut stats),
        &host,
    )
    .unwrap();
    assert_eq!(res, CfiltResult::Bits);
    assert!(has_recheck);
    assert_eq!(stats.dict_recheck_emitted, 1);
    for (r, &s) in dict_refs.iter().enumerate() {
        assert_eq!(out.get(r), s == b"Alpha" || s == b"alpha");
        assert_eq!(recheck.get(r), s == "Café".as_bytes());
    }
}
