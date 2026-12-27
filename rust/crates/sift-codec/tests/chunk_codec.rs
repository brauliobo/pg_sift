#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{MockCompressHost, Rng, assert_chunk_parity};
use sift_abi::SiftStatus;
use sift_codec::kernels::{bytes_to_bits, cc_words, count_nonzero_u8, pack32, rows_for, unpack32};
use sift_codec::*;
use sift_host::MemHost;

fn pad8_vec(out: &mut Vec<u8>) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
}

fn build_raw_delta_byte_blob(out: &mut Vec<u8>, vals: &[i64], mn: i64, mx: i64, dmin: i64, b: u8) {
    let n = vals.len() as u32;
    let flags = if (mx as u64).wrapping_sub(mn as u64) <= u64::from(u32::MAX) {
        CCF_OFF32
    } else {
        0
    };
    let start = out.len();
    out.push(CC_MAGIC);
    out.push(CC_VERSION);
    out.push(CcKind::Int as u8);
    out.push(flags);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&mn.to_le_bytes());
    out.extend_from_slice(&mx.to_le_bytes());
    out.extend_from_slice(&[CcTag::DeltaByte as u8, b, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&vals[0].to_le_bytes());
    out.extend_from_slice(&dmin.to_le_bytes());
    let mut i = 1024usize;
    while i < vals.len() {
        out.extend_from_slice(&vals[i].to_le_bytes());
        i += 1024;
    }
    let bw = usize::from(b);
    out.extend_from_slice(&[0u8; 8][..bw]);
    for idx in 1..vals.len() {
        let r = (vals[idx] as u64)
            .wrapping_sub(vals[idx - 1] as u64)
            .wrapping_sub(dmin as u64)
            .to_le_bytes();
        out.extend_from_slice(&r[..bw]);
    }
    pad8_vec(out);
    let check = term_hash(&out[start..]);
    out.extend_from_slice(&check.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
}

fn build_raw_bss_blob(out: &mut Vec<u8>, vals: &[i64], mn: i64, mx: i64, b: u8) {
    let n = vals.len() as u32;
    let flags = if (mx as u64).wrapping_sub(mn as u64) <= u64::from(u32::MAX) {
        CCF_OFF32
    } else {
        0
    };
    let start = out.len();
    out.push(CC_MAGIC);
    out.push(CC_VERSION);
    out.push(CcKind::Int as u8);
    out.push(flags);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&mn.to_le_bytes());
    out.extend_from_slice(&mx.to_le_bytes());
    out.extend_from_slice(&[CcTag::Bss as u8, b, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&mn.to_le_bytes());
    let bw = usize::from(b);
    let pstart = out.len();
    out.resize(pstart + vals.len() * bw, 0);
    for (i, &v) in vals.iter().enumerate() {
        let x = (v as u64).wrapping_sub(mn as u64);
        for p in 0..bw {
            out[pstart + p * vals.len() + i] = (x >> (8 * p)) as u8;
        }
    }
    pad8_vec(out);
    let check = term_hash(&out[start..]);
    out.extend_from_slice(&check.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
}

#[test]
fn float_key_order_and_roundtrip() {
    let vals = [
        f64::NEG_INFINITY,
        -f64::MAX,
        -1e100,
        -1.0,
        -f64::MIN_POSITIVE,
        -f64::from_bits(1),
        -0.0,
        0.0,
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        1.0,
        1e100,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
    ];
    let keys: Vec<i64> = vals.iter().map(|&v| f8_key(v)).collect();
    for w in keys.windows(2) {
        assert!(
            w[0] < w[1],
            "keys not strictly ordered: {} >= {}",
            w[0],
            w[1]
        );
    }
    assert_eq!(f8_key(-0.0), -1);
    assert_eq!(f8_key(0.0), 0);
    for (&v, &k) in vals.iter().zip(keys.iter()) {
        let back = f8_from_key(k);
        if v.is_nan() {
            assert!(back.is_nan());
            assert_eq!(back.to_bits(), 0x7FF8_0000_0000_0000);
        } else {
            assert_eq!(back.to_bits(), v.to_bits());
        }
    }
}

#[test]
fn vertical_pack32_unpack32_all_widths() {
    let mut rng = Rng::new(0x1234_5678);
    for &n in &[0u32, 1, 31, 32, 33, 64, 100, 1023, 1024, 1025, 2500] {
        let rows = rows_for(n);
        for w in 0..=32u32 {
            let mask = if w == 0 {
                0
            } else if w == 32 {
                u32::MAX
            } else {
                (1u32 << w) - 1
            };
            let mut src = vec![0u32; (rows as usize) * 32];
            for slot in &mut src {
                *slot = (rng.next() as u32) & mask;
            }
            let nwords = cc_words(n, w);
            let mut packed = vec![0u32; nwords];
            pack32(&src, w, rows, &mut packed);

            let base = rng.next() as u32;
            let mut dst = vec![0u32; (rows as usize) * 32];
            unpack32(&packed, w, rows, base, &mut dst);
            for i in 0..src.len() {
                assert_eq!(
                    dst[i],
                    base.wrapping_add(src[i]),
                    "pack/unpack mismatch n={n} w={w} i={i}"
                );
            }
        }
    }
}

#[test]
fn chunk_all_eleven_tags_roundtrip_and_filters() {
    let mem_host = MemHost::new();
    let comp_host = MockCompressHost::new(true, true);
    let mut rng = Rng::new(0xCAFE_BABE);

    // 1. CONST (tag 1)
    let v_const = vec![-42_000_000_000i64; 500];
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_const,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Const as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_const, &mem_host, &mut rng);

    // 2. FORBIT (tag 2)
    let v_forbit: Vec<i64> = (0..1500)
        .map(|_| 10_000 + i64::from(rng.below(1000)))
        .collect();
    let mut blob = Vec::new();
    let pol_for = CcPolicy::parse("for").unwrap();
    let info = encode_chunk(&mut blob, CcKind::Int, &v_forbit, None, &pol_for, &mem_host).unwrap();
    assert_eq!(info.inner, CcTag::ForBit as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_forbit, &mem_host, &mut rng);

    // 3. FORBYTE (tag 3) — natural + odd widths (3, 5, 6, 7 bytes)
    let v_forbyte: Vec<i64> = (0..500).map(|_| rng.next() as i64).collect();
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_forbyte,
        None,
        &CcPolicy::none(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::ForByte as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_forbyte, &mem_host, &mut rng);

    for bits in [20u32, 36, 44, 52] {
        let mut vals = vec![0i64; 300];
        vals[0] = 0;
        vals[1] = (1i64 << bits) - 1;
        for slot in &mut vals[2..] {
            *slot = rng.bits(bits);
        }
        let mut b = Vec::new();
        let pol_raw = CcPolicy::auto().with_only_encs(0);
        let inf = encode_chunk(&mut b, CcKind::Int, &vals, None, &pol_raw, &mem_host).unwrap();
        assert_eq!(inf.inner, CcTag::ForByte as u8);
        assert_chunk_parity(&b, CcKind::Int, &vals, &mem_host, &mut rng);
    }

    // 4. DELTA (tag 4) — ascending, descending, W=0
    let v_delta_asc: Vec<i64> = (0..2500)
        .scan(1_000_000_000i64, |acc, _| {
            *acc += i64::from(rng.below(15));
            Some(*acc)
        })
        .collect();
    let mut blob = Vec::new();
    let pol_delta = CcPolicy::parse("delta").unwrap();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_delta_asc,
        None,
        &pol_delta,
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Delta as u8);
    let cc = CcChunk::open(&blob, true, &mem_host).unwrap();
    assert_eq!(cc.order(), CcOrder::Ascending);
    assert_chunk_parity(&blob, CcKind::Int, &v_delta_asc, &mem_host, &mut rng);

    let v_delta_desc: Vec<i64> = (0..1500).map(|i| 1_000_000 - i * 7 - (i % 3)).collect();
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_delta_desc,
        None,
        &pol_delta,
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Delta as u8);
    let cc = CcChunk::open(&blob, true, &mem_host).unwrap();
    assert_eq!(cc.order(), CcOrder::Descending);
    assert_chunk_parity(&blob, CcKind::Int, &v_delta_desc, &mem_host, &mut rng);

    let v_delta_w0: Vec<i64> = (0..2200).map(|i| -500 + i * 13).collect();
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_delta_w0,
        None,
        &pol_delta,
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Delta as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_delta_w0, &mem_host, &mut rng);

    // 5. RLE (tag 5)
    let mut v_rle = Vec::with_capacity(2000);
    for r in 0..20i64 {
        v_rle.extend(std::iter::repeat_n(r * 1_000_000_000 - 500_000, 100));
    }
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_rle,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Rle as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_rle, &mem_host, &mut rng);

    // 6. DICT (tag 6)
    let pool = [
        i64::MIN + 7,
        -1_000_000_000_000,
        0,
        42,
        9_999_999_999_999,
        i64::MAX - 5,
    ];
    let v_dict: Vec<i64> = (0..1500)
        .map(|_| pool[rng.below(pool.len() as u32) as usize])
        .collect();
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_dict,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Dict as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_dict, &mem_host, &mut rng);

    // 7. ALP (tag 7) — F8 with exceptions & F4
    let mut v_alp_f8 = Vec::with_capacity(1200);
    for i in 0..1200usize {
        let f = if i % 97 == 0 {
            match (i / 97) % 6 {
                0 => f64::NAN,
                1 => f64::INFINITY,
                2 => f64::NEG_INFINITY,
                3 => -0.0,
                4 => 5e-324,
                _ => std::f64::consts::PI,
            }
        } else {
            ((rng.below(200_000) as i64 - 100_000) as f64) / 100.0
        };
        v_alp_f8.push(f8_key(f));
    }
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::F8,
        &v_alp_f8,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Alp as u8);
    assert_chunk_parity(&blob, CcKind::F8, &v_alp_f8, &mem_host, &mut rng);

    let mut v_alp_f4 = Vec::with_capacity(600);
    for i in 0..600usize {
        let f: f32 = if i % 80 == 0 {
            -0.0f32
        } else {
            ((rng.below(50_000) as i32 - 25_000) as f32) / 100.0f32
        };
        v_alp_f4.push(f8_key(f64::from(f)));
    }
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::F4,
        &v_alp_f4,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Alp as u8);
    assert_chunk_parity(&blob, CcKind::F4, &v_alp_f4, &mem_host, &mut rng);

    // 8. WRAP (tag 8) — LZ4 via MockCompressHost
    let mut v_wrap = Vec::with_capacity(1024);
    for i in 0..1024i64 {
        v_wrap.push(if i % 64 < 60 {
            0
        } else {
            (i * 1_234_567) ^ (1i64 << 40)
        });
    }
    let pol_lz4 = CcPolicy::parse("for+lz4").unwrap();
    let mut blob = Vec::new();
    let info = encode_chunk(&mut blob, CcKind::Int, &v_wrap, None, &pol_lz4, &comp_host).unwrap();
    assert_eq!(info.tag, CcTag::Wrap as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_wrap, &comp_host, &mut rng);
    let err = CcChunk::open(&blob, true, &mem_host).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrUnsupported);

    // 9. SCALE (tag 9)
    let v_scale: Vec<i64> = (0..1000)
        .map(|_| 1_700_000_000_000_000i64 + i64::from(rng.below(50_000)) * 1_000_000)
        .collect();
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_scale,
        None,
        &CcPolicy::auto(),
        &mem_host,
    )
    .unwrap();
    assert_eq!(info.inner, CcTag::Scale as u8);
    assert_chunk_parity(&blob, CcKind::Int, &v_scale, &mem_host, &mut rng);

    // 10. DELTA_BYTE (tag 10) — cold-tier zstd + direct tag 10 wire check
    let mut v_dbyte = Vec::with_capacity(2048);
    let mut acc = 10_000i64;
    for i in 0..2048usize {
        acc += if i % 64 == 0 { 50_000 } else { 1 };
        v_dbyte.push(acc);
    }
    let pol_zstd = CcPolicy::layer(CcAlg::Zstd, 3);
    let mut blob = Vec::new();
    let _ = encode_chunk(
        &mut blob,
        CcKind::Int,
        &v_dbyte,
        None,
        &pol_zstd,
        &comp_host,
    )
    .unwrap();
    assert_chunk_parity(&blob, CcKind::Int, &v_dbyte, &comp_host, &mut rng);

    let mut raw_db = Vec::new();
    let mut db_vals = Vec::with_capacity(1100);
    let mut cur = -1_000_000i64;
    for i in 0..1100i64 {
        cur += (i % 5) * 100 - 50;
        db_vals.push(cur);
    }
    let db_min = *db_vals.iter().min().unwrap();
    let db_max = *db_vals.iter().max().unwrap();
    let db_dmin = db_vals.windows(2).map(|w| w[1] - w[0]).min().unwrap();
    build_raw_delta_byte_blob(&mut raw_db, &db_vals, db_min, db_max, db_dmin, 2);
    let cc_db = CcChunk::open(&raw_db, true, &mem_host).unwrap();
    assert_eq!(cc_db.tag(), CcTag::DeltaByte);
    assert_chunk_parity(&raw_db, CcKind::Int, &db_vals, &mem_host, &mut rng);

    // 11. BSS (tag 11) — cold-tier zstd + direct tag 11 wire check
    let v_bss: Vec<i64> = (0..1024u64)
        .map(|i| (0x1234_5678_0000_0000u64 | (i & 0xFF) | ((i & 3) << 16)) as i64)
        .collect();
    let mut blob = Vec::new();
    let info_bss =
        encode_chunk(&mut blob, CcKind::Int, &v_bss, None, &pol_zstd, &comp_host).unwrap();
    assert!(info_bss.bytes > 0);
    assert_chunk_parity(&blob, CcKind::Int, &v_bss, &comp_host, &mut rng);

    let mut raw_bss = Vec::new();
    let bss_vals: Vec<i64> = (0..500)
        .map(|i| -100_000i64 + (i * 0x0001_0003_0005i64) % (1i64 << 38))
        .collect();
    let b_min = *bss_vals.iter().min().unwrap();
    let b_max = *bss_vals.iter().max().unwrap();
    build_raw_bss_blob(&mut raw_bss, &bss_vals, b_min, b_max, 5);
    let cc_bss = CcChunk::open(&raw_bss, true, &mem_host).unwrap();
    assert_eq!(cc_bss.tag(), CcTag::Bss);
    assert_chunk_parity(&raw_bss, CcKind::Int, &bss_vals, &mem_host, &mut rng);
}

#[test]
fn chunk_edge_lengths_and_extreme_values() {
    let host = MemHost::new();
    let mut rng = Rng::new(0xDEAD_BEEF);

    let edge_lengths = [
        0usize, 1, 2, 3, 7, 8, 15, 16, 31, 32, 33, 63, 64, 65, 127, 128, 255, 256, 257, 511, 512,
        1023, 1024, 1025, 2048, 4096, 8192, 8193,
    ];

    for &n in &edge_lengths {
        let extreme: Vec<i64> = (0..n)
            .map(|i| match i % 5 {
                0 => i64::MIN,
                1 => i64::MAX,
                2 => -1,
                3 => 0,
                _ => 1,
            })
            .collect();
        let mut blob = Vec::new();
        encode_chunk(
            &mut blob,
            CcKind::Int,
            &extreme,
            None,
            &CcPolicy::auto(),
            &host,
        )
        .unwrap();
        assert_chunk_parity(&blob, CcKind::Int, &extreme, &host, &mut rng);

        if n >= 2 {
            let mut off32_yes = vec![-1_000_000i64; n];
            off32_yes[n - 1] = -1_000_000i64 + i64::from(u32::MAX);
            let mut b1 = Vec::new();
            encode_chunk(
                &mut b1,
                CcKind::Int,
                &off32_yes,
                None,
                &CcPolicy::auto(),
                &host,
            )
            .unwrap();
            let c1 = CcChunk::open(&b1, true, &host).unwrap();
            assert!(c1.is_off32());
            assert_chunk_parity(&b1, CcKind::Int, &off32_yes, &host, &mut rng);

            let mut off32_no = vec![-1_000_000i64; n];
            off32_no[n - 1] = -1_000_000i64 + i64::from(u32::MAX) + 1;
            let mut b2 = Vec::new();
            encode_chunk(
                &mut b2,
                CcKind::Int,
                &off32_no,
                None,
                &CcPolicy::auto(),
                &host,
            )
            .unwrap();
            let c2 = CcChunk::open(&b2, true, &host).unwrap();
            assert!(!c2.is_off32());
            assert_chunk_parity(&b2, CcKind::Int, &off32_no, &host, &mut rng);
        }
    }
}

#[test]
fn chunk_null_fill_behavior() {
    let host = MemHost::new();
    let keys = [999, 999, 10, 888, 20, 777, 30, 666];
    let nulls = [0b1010_1011u64];
    let mut blob = Vec::new();
    let info = encode_chunk(
        &mut blob,
        CcKind::Int,
        &keys,
        Some(&nulls),
        &CcPolicy::auto(),
        &host,
    )
    .unwrap();
    assert_eq!(info.nnull, 5);
    assert_eq!(info.min, 10);
    assert_eq!(info.max, 30);

    let cc = CcChunk::open(&blob, true, &host).unwrap();
    assert_eq!(
        cc.decode_vec().unwrap(),
        vec![10, 10, 10, 10, 20, 20, 30, 30]
    );

    let all_nulls = [0xFFu64];
    let mut blob2 = Vec::new();
    let info2 = encode_chunk(
        &mut blob2,
        CcKind::Int,
        &keys,
        Some(&all_nulls),
        &CcPolicy::auto(),
        &host,
    )
    .unwrap();
    assert_eq!(info2.nnull, 8);
    assert_eq!(info2.min, 0);
    assert_eq!(info2.max, 0);
    let cc2 = CcChunk::open(&blob2, true, &host).unwrap();
    assert_eq!(cc2.decode_vec().unwrap(), vec![0; 8]);
}

#[test]
fn policy_parse_format_and_columns() {
    let cases = [
        ("auto", "auto"),
        ("none", "none"),
        ("lz4", "lz4"),
        ("lz4:6", "lz4:6"),
        ("zstd:12", "zstd:12"),
        ("for+delta", "for+delta"),
        (
            "scale+alp+dict+rle+delta+for+zstd:3",
            "for+delta+rle+dict+alp+scale+zstd:3",
        ),
    ];
    for &(spec, canonical) in &cases {
        let p = CcPolicy::parse(spec).unwrap();
        assert_eq!(p.canonical_name(), canonical);
        let reparsed = CcPolicy::parse(&p.canonical_name()).unwrap();
        assert_eq!(p, reparsed);
    }

    for bad in [
        "", "bogus", "none+lz4", "lz4+zstd", "lz4:0", "lz4:13", "zstd:23", "zstd:abc",
    ] {
        assert!(CcPolicy::parse(bad).is_err(), "expected error for {bad:?}");
    }

    let list = "auto; price=alp+lz4:4; \"a;b=c\"\"d\"=none;;";
    validate_policy_list(list).unwrap();
    let cols = ["other", "price", "a;b=c\"d"];
    let (pols, def) = policy_for_columns(list, &cols).unwrap();
    assert_eq!(def, CcPolicy::auto());
    assert_eq!(pols[0], CcPolicy::auto());
    assert_eq!(pols[1].canonical_name(), "alp+lz4:4");
    assert_eq!(pols[2], CcPolicy::none());
    assert_eq!(policy_for_column(list, "price").unwrap(), pols[1]);

    assert!(validate_policy_list("auto; none").is_err());
    assert!(validate_policy_list("=lz4").is_err());
    assert!(validate_policy_list("\"\"=lz4").is_err());

    let terms = scan_terms(500.0, 600.0, 2000.0);
    assert!(terms.zipb > terms.lipb);
    assert!(terms.speedup > 1.0);
    assert!(scan_lz4(500, 600, 2000));
    assert!(!scan_lz4(500, 2000, 2000));
}

#[test]
fn kernel_bytes_to_bits_and_count_nonzero() {
    let flags = [1u8, 0, 2, 0, 0, 255, 1, 0, 1, 0, 3];
    assert_eq!(count_nonzero_u8(&flags), 6);
    let mut bits = [0u8; 2];
    bytes_to_bits(&flags, false, &mut bits);
    assert_eq!(bits[0], 0b0110_0101);
    assert_eq!(bits[1], 0b0000_0101);
    bytes_to_bits(&flags, true, &mut bits);
    assert_eq!(bits[0], 0b1001_1010);
    assert_eq!(bits[1], 0b0000_0010);
}

#[test]
fn all_gen_shapes_roundtrip_under_multiple_policies() {
    let comp_host = MockCompressHost::new(true, true);
    let mut rng = Rng::new(0x2026_1223);
    let policies = [
        CcPolicy::auto(),
        CcPolicy::none(),
        CcPolicy::parse("for").unwrap(),
        CcPolicy::parse("delta").unwrap(),
        CcPolicy::parse("lz4").unwrap(),
        CcPolicy::parse("zstd:3").unwrap(),
    ];

    let n = 1100usize;
    let shapes: Vec<(CcKind, Vec<i64>)> = vec![
        // CCG_CONST
        (CcKind::Int, vec![123_456_789; n]),
        // CCG_RAMP
        (
            CcKind::Int,
            (0..n).map(|i| -50_000 + (i as i64) * 37).collect(),
        ),
        // CCG_ARITH (daily micros)
        (
            CcKind::Int,
            (0..n).map(|i| (i as i64) * 86_400_000_000).collect(),
        ),
        // CCG_FULL64
        (CcKind::Int, (0..n).map(|_| rng.next() as i64).collect()),
        // CCG_RUNS
        (
            CcKind::Int,
            (0..n)
                .map(|i| ((i / 37) as i64) * 10_000 - 500_000)
                .collect(),
        ),
        // CCG_OUTLIER
        (
            CcKind::Int,
            (0..n)
                .map(|i| {
                    if i % 199 == 0 {
                        rng.bits(62)
                    } else {
                        (i % 97) as i64
                    }
                })
                .collect(),
        ),
        // CCG_NEGATIVE
        (
            CcKind::Int,
            (0..n)
                .map(|_| -(i64::from(rng.below(1 << 20))) - 1)
                .collect(),
        ),
        // CCG_STEP40
        (
            CcKind::Int,
            (0..n)
                .map(|_| i64::MIN + i64::from(rng.below(1 << 20)) * (1i64 << 40))
                .collect(),
        ),
        // CCG_JITTER
        (
            CcKind::Int,
            (0..n)
                .map(|i| (i as i64) * 1000 + i64::from(rng.below(900)))
                .collect(),
        ),
        // CCG_ALT
        (
            CcKind::Int,
            (0..n)
                .map(|i| if i > n / 2 { 1 } else { (i & 1) as i64 })
                .collect(),
        ),
        // CCG_DECIMAL_EXC
        (
            CcKind::F8,
            (0..n)
                .map(|i| {
                    let f = if i % 73 == 0 {
                        f64::NAN
                    } else if i % 89 == 0 {
                        -0.0
                    } else {
                        ((i as i64 - 500) as f64) / 1000.0
                    };
                    f8_key(f)
                })
                .collect(),
        ),
    ];

    for (kind, vals) in &shapes {
        for pol in &policies {
            let mut blob = Vec::new();
            encode_chunk(&mut blob, *kind, vals, None, pol, &comp_host).unwrap();
            comp_host.reset_compress_calls();
            assert_chunk_parity(&blob, *kind, vals, &comp_host, &mut rng);
            assert_eq!(
                comp_host.compress_calls(),
                0,
                "reading a chunk must not invoke host compress probes"
            );
        }
    }

    // Verify reading a zstd-wrapped chunk and compressed string list never invoke compress probes
    // and map ErrUnsupported cleanly with the upgrade error message.
    let zstd_pol = CcPolicy::parse("for+zstd").unwrap();
    let v_wrap: Vec<i64> = (0..1024i64)
        .map(|i| {
            if i % 64 < 60 {
                0
            } else {
                (i * 1_234_567) ^ (1i64 << 40)
            }
        })
        .collect();
    let mut zblob = Vec::new();
    let info = encode_chunk(
        &mut zblob,
        CcKind::Int,
        &v_wrap,
        None,
        &zstd_pol,
        &comp_host,
    )
    .unwrap();
    assert_eq!(info.tag, CcTag::Wrap as u8);
    comp_host.reset_compress_calls();
    assert_chunk_parity(&zblob, CcKind::Int, &v_wrap, &comp_host, &mut rng);
    assert_eq!(comp_host.compress_calls(), 0);
    let no_zstd = MockCompressHost::new(true, false);
    let err = CcChunk::open(&zblob, true, &no_zstd).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrUnsupported);
    assert_eq!(no_zstd.compress_calls(), 0);

    let payload = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut s_offs = Vec::with_capacity(257);
    let mut s_bytes = Vec::with_capacity(256 * payload.len());
    s_offs.push(0u32);
    for _ in 0..256 {
        s_bytes.extend_from_slice(payload);
        s_offs.push(s_bytes.len() as u32);
    }
    let mut sblob = Vec::new();
    sift_codec::encode_strs(&mut sblob, &s_offs, &s_bytes, &zstd_pol, None, &comp_host).unwrap();
    comp_host.reset_compress_calls();
    let (offs, raw) = sift_codec::decode_strs(&sblob, 256, &comp_host).unwrap();
    assert_eq!(comp_host.compress_calls(), 0);
    assert_eq!(offs, s_offs);
    assert_eq!(raw, s_bytes);
    let err = sift_codec::decode_strs(&sblob, 256, &no_zstd).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrUnsupported);
    assert_eq!(no_zstd.compress_calls(), 0);
}

#[test]
fn delta_byte_filters_across_mask_boundaries() {
    let host = MemHost::new();
    for b in 1..=4 {
        for n in [2, 7, 8, 63, 64, 65, 127, 128, 129, 1025] {
            let scale = 1i64 << (8 * (b - 1));
            let vals: Vec<_> = (0..n).map(|i| ((i * 17) % 31 - 15) * scale).collect();
            let mut blob = Vec::new();
            build_raw_delta_byte_blob(&mut blob, &vals, -15 * scale, 15 * scale, -14 * scale, b);
            let cc = CcChunk::open(&blob, true, &host).unwrap();
            let mut decoded = vec![0; vals.len()];
            cc.decode_u32(&mut decoded).unwrap();
            assert_eq!(decoded, vals.iter().map(|&v| v as u32).collect::<Vec<_>>());
            let mut bits = vec![u64::MAX; vals.len().div_ceil(64)];
            cc.filter(-scale, 7 * scale, &mut bits).unwrap();
            for (word, rows) in bits.iter().zip(vals.chunks(64)) {
                let expected = rows.iter().enumerate().fold(0, |m, (i, v)| {
                    m | (u64::from((-scale..=7 * scale).contains(v)) << i)
                });
                assert_eq!(*word, expected);
            }
        }
    }
}
