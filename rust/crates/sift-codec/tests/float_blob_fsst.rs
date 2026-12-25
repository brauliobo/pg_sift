#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{MockCompressHost, Rng};
use sift_abi::SiftStatus;
use sift_codec::kernels::bit_words;
use sift_codec::*;
use sift_host::MemHost;

#[test]
fn granule_alp_nan_payload_patches() {
    let host = MemHost::new();
    let mut rng = Rng::new(0xA1B2_C3D4);
    let custom_nan_1 = f64::from_bits(0x7FF8_0000_0000_1234);
    let custom_nan_2 = f64::from_bits(0xFFF8_1234_5678_9ABC);
    let canonical_nan = f64::from_bits(0x7FF8_0000_0000_0000);

    let mut vals: Vec<f64> = (0..512)
        .map(|i| ((i as i64 - 256) as f64) / 100.0)
        .collect();
    vals[0] = custom_nan_1;
    vals[17] = -0.0;
    vals[128] = canonical_nan;
    vals[255] = custom_nan_2;
    vals[300] = f64::INFINITY;
    vals[301] = f64::NEG_INFINITY;
    vals[511] = f64::from_bits(0x7FF0_0000_0000_0001);

    let mut body = Vec::new();
    let npatch = encode_alp_chunk(&mut body, &vals, false, &CcPolicy::auto(), &host).unwrap();
    assert_eq!(npatch, 3);

    let alp = AlpChunk::open(&body, vals.len() as u32, true, &host).unwrap();
    assert_eq!(alp.npatch(), 3);

    let mut got = vec![0.0; vals.len()];
    alp.decode_all(&mut got).unwrap();
    for i in 0..vals.len() {
        assert_eq!(
            got[i].to_bits(),
            vals[i].to_bits(),
            "ALP bit mismatch at {i}"
        );
    }

    let mut range_out = vec![0.0; 150];
    alp.decode_range(120, &mut range_out).unwrap();
    for i in 0..150 {
        assert_eq!(range_out[i].to_bits(), vals[120 + i].to_bits());
    }

    let sel_idx = [511u32, 0, 17, 255, 128, 300, 301, 42];
    let mut sel_out = vec![0.0; sel_idx.len()];
    alp.decode_sel(&sel_idx, &mut sel_out).unwrap();
    for (k, &r) in sel_idx.iter().enumerate() {
        assert_eq!(sel_out[k].to_bits(), vals[r as usize].to_bits());
    }

    let decimal_samp: Vec<f64> = (0..128).map(|i| (i as f64) * 0.25).collect();
    assert!(est_alp(&decimal_samp, 1024, false) < u64::MAX);
    let rand_samp: Vec<f64> = (0..128).map(|_| rng.unit() * 1e12).collect();
    assert_eq!(est_alp(&rand_samp, 1024, false), u64::MAX);
}

#[test]
fn granule_alprd_roundtrip_exceptions_and_specials() {
    let mut rng = Rng::new(0x55AA_33CC);
    // 8 frequent exponent clusters fill all 8 dictionary slots so injected specials become exceptions.
    let bases = [1.0, 4.0, 16.0, 64.0, 256.0, 1024.0, -1.0, -64.0];
    let mut vals: Vec<f64> = (0..1024)
        .map(|i| bases[i % bases.len()] * (1.0 + rng.unit() * 0.5))
        .collect();
    vals[0] = -0.0;
    vals[1] = 0.0;
    vals[7] = f64::from_bits(0x7FF8_DEAD_BEEF_CAFE);
    vals[63] = f64::from_bits(0xFFF8_0000_0000_0001);
    vals[256] = f64::INFINITY;
    vals[257] = f64::NEG_INFINITY;
    vals[512] = f64::from_bits(1);
    vals[1023] = -f64::from_bits(1);

    let mut body = Vec::new();
    let ok = encode_alprd(&mut body, &vals, u64::MAX).unwrap();
    assert!(ok);

    let rd = AlpRd::open(&body, vals.len() as u32).unwrap();
    assert_eq!(rd.n_exc(), 8);

    let mut got = vec![0.0; vals.len()];
    rd.decode_all(&mut got).unwrap();
    for i in 0..vals.len() {
        assert_eq!(
            got[i].to_bits(),
            vals[i].to_bits(),
            "ALP-RD mismatch at {i}"
        );
    }

    let mut rbuf = vec![0.0; 100];
    rd.decode_range(200, &mut rbuf).unwrap();
    for i in 0..100 {
        assert_eq!(rbuf[i].to_bits(), vals[200 + i].to_bits());
    }

    let sel = [0u32, 1, 7, 63, 256, 257, 512, 1023, 10, 500];
    let mut sbuf = vec![0.0; sel.len()];
    rd.decode_sel(&sel, &mut sbuf).unwrap();
    for (k, &r) in sel.iter().enumerate() {
        assert_eq!(sbuf[k].to_bits(), vals[r as usize].to_bits());
    }

    let f32_vals: Vec<f64> = (0..512)
        .map(|i| f64::from(1000.0f32 + (i as f32) * 0.125f32))
        .collect();
    assert!(alprd_trailing_zeros(&f32_vals) >= 29);
    let mut tz_body = Vec::new();
    assert!(encode_alprd(&mut tz_body, &f32_vals, u64::MAX).unwrap());
    assert!(tz_body.len() < f32_vals.len() * 8 / 2);
    let rd_tz = AlpRd::open(&tz_body, f32_vals.len() as u32).unwrap();
    let mut tz_got = vec![0.0; f32_vals.len()];
    rd_tz.decode_all(&mut tz_got).unwrap();
    for i in 0..f32_vals.len() {
        assert_eq!(tz_got[i].to_bits(), f32_vals[i].to_bits());
    }

    let tz = alprd_trailing_zeros(&f32_vals);
    assert!(est_alprd(&f32_vals[..128], 512, tz) < (512 * 8));
}

#[test]
fn granule_float_bss_raw_and_compressed() {
    let comp_host = MockCompressHost::new(true, true);
    let vals = vec![
        0.0,
        -0.0,
        1.5,
        -3.25,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::from_bits(0x7FF8_1122_3344_5566),
        f64::from_bits(0xFFF8_99AA_BBCC_DDEE),
        f64::from_bits(1),
        f64::MAX,
    ];
    let mut planes = Vec::new();
    encode_float_bss(&vals, &mut planes);
    assert_eq!(planes.len(), vals.len() * 8);

    for (i, &v) in vals.iter().enumerate() {
        let bytes = v.to_le_bytes();
        for b in 0..8 {
            assert_eq!(planes[b * vals.len() + i], bytes[b]);
        }
    }

    let mut out = vec![0.0; vals.len()];
    decode_float_bss(&planes, vals.len(), &mut out).unwrap();
    for i in 0..vals.len() {
        assert_eq!(out[i].to_bits(), vals[i].to_bits());
    }

    let mut range = vec![0.0; 4];
    decode_float_bss_range(&planes, vals.len(), 3, &mut range).unwrap();
    for i in 0..4 {
        assert_eq!(range[i].to_bits(), vals[3 + i].to_bits());
    }

    let sel = [9u32, 0, 6, 1, 7];
    let mut sel_out = vec![0.0; sel.len()];
    decode_float_bss_sel(&planes, vals.len(), &sel, &mut sel_out).unwrap();
    for (k, &r) in sel.iter().enumerate() {
        assert_eq!(sel_out[k].to_bits(), vals[r as usize].to_bits());
    }

    for alg in [CcAlg::Lz4, CcAlg::Zstd] {
        let comp = encode_float_bss_compressed(&vals, alg, 0, &comp_host).unwrap();
        let mut dec = vec![0.0; vals.len()];
        decode_float_bss_compressed(&comp, vals.len(), alg, &comp_host, &mut dec).unwrap();
        for i in 0..vals.len() {
            assert_eq!(dec[i].to_bits(), vals[i].to_bits());
        }
    }
}

#[test]
fn blob_0xc6_strs_and_0xc7_bits() {
    let mem_host = MemHost::new();
    let comp_host = MockCompressHost::new(true, true);

    for n in [0usize, 1, 7, 256, 600] {
        let mut offsets = vec![0u32];
        let mut bytes = Vec::new();
        for i in 0..n {
            let s = format!("hotel-review-category-{:04}-payload-aaaaaaaaaaaa", i % 13);
            bytes.extend_from_slice(s.as_bytes());
            offsets.push(bytes.len() as u32);
        }

        let mut blob = Vec::new();
        encode_strs(
            &mut blob,
            &offsets,
            &bytes,
            &CcPolicy::auto(),
            None,
            &mem_host,
        )
        .unwrap();
        assert_eq!(blob[0], CC_STRS_MAGIC);
        assert_eq!(blob[1], CC_VERSION);
        assert_eq!(blob.len() % 8, 0);
        assert_eq!(
            strs_total_bytes(&blob, n as u32).unwrap(),
            bytes.len() as u32
        );
        let (got_off, got_bytes) = decode_strs(&blob, n as u32, &mem_host).unwrap();
        assert_eq!(got_off, offsets);
        assert_eq!(got_bytes, bytes);

        let mut blob_z = Vec::new();
        let mut scan = CcScan::default();
        encode_strs(
            &mut blob_z,
            &offsets,
            &bytes,
            &CcPolicy::auto(),
            Some(&mut scan),
            &comp_host,
        )
        .unwrap();
        let (got_off_z, got_bytes_z) = decode_strs(&blob_z, n as u32, &comp_host).unwrap();
        assert_eq!(got_off_z, offsets);
        assert_eq!(got_bytes_z, bytes);
    }

    for &nbits in &[0u32, 1, 7, 8, 63, 64, 65, 256, 1025, 2048] {
        let nw = bit_words(nbits);

        let zeros = vec![0u64; nw];
        let mut b = Vec::new();
        let f = encode_bits(&mut b, &zeros, nbits, &CcPolicy::auto(), &mem_host).unwrap();
        assert_eq!(f, BitVecForm::Zeros);
        assert_eq!(b.len(), 8);
        let mut out = vec![u64::MAX; nw];
        decode_bits(&b, nbits, &mut out, &mem_host).unwrap();
        assert_eq!(out, zeros);

        if nbits == 0 {
            continue;
        }

        let mut ones = vec![u64::MAX; nw];
        if !nbits.is_multiple_of(64) {
            ones[nw - 1] = (1u64 << (nbits % 64)) - 1;
        }
        let mut b = Vec::new();
        let f = encode_bits(&mut b, &ones, nbits, &CcPolicy::auto(), &mem_host).unwrap();
        assert_eq!(f, BitVecForm::Ones);
        assert_eq!(b.len(), 8);
        let mut out = vec![0u64; nw];
        decode_bits(&b, nbits, &mut out, &mem_host).unwrap();
        assert_eq!(out, ones);

        let mut half = vec![0u64; nw];
        for i in (0..nbits).step_by(2) {
            half[(i / 64) as usize] |= 1u64 << (i % 64);
        }
        let mut b = Vec::new();
        let f = encode_bits(&mut b, &half, nbits, &CcPolicy::auto(), &mem_host).unwrap();
        assert_eq!(
            f,
            if nbits == 1 {
                BitVecForm::Ones
            } else {
                BitVecForm::Raw
            }
        );
        let mut out = vec![0u64; nw];
        decode_bits(&b, nbits, &mut out, &mem_host).unwrap();
        assert_eq!(out, half);

        if nbits >= 1024 {
            let mut sparse_set = vec![0u64; nw];
            for &pos in &[3u32, 100, 511, 1020] {
                sparse_set[(pos / 64) as usize] |= 1u64 << (pos % 64);
            }
            let mut b = Vec::new();
            let f = encode_bits(&mut b, &sparse_set, nbits, &CcPolicy::auto(), &mem_host).unwrap();
            assert_eq!(f, BitVecForm::Set);
            let mut out = vec![0u64; nw];
            decode_bits(&b, nbits, &mut out, &mem_host).unwrap();
            assert_eq!(out, sparse_set);

            let mut sparse_clear = ones.clone();
            for &pos in &[5u32, 200, 777, 1021] {
                sparse_clear[(pos / 64) as usize] &= !(1u64 << (pos % 64));
            }
            let mut b = Vec::new();
            let f =
                encode_bits(&mut b, &sparse_clear, nbits, &CcPolicy::auto(), &mem_host).unwrap();
            assert_eq!(f, BitVecForm::Clear);
            let mut out = vec![0u64; nw];
            decode_bits(&b, nbits, &mut out, &mem_host).unwrap();
            assert_eq!(out, sparse_clear);
        }
    }
}

#[test]
fn fsst_table_training_safe_prefix_and_sparse_checkpoints() {
    let host = MemHost::new();
    let owned: Vec<String> = (0..1100)
        .map(|i| match i % 5 {
            0 => format!("https://api.datafq.com/v2/hotels/{i:05}/reviews?lang=en"),
            1 => format!("https://api.datafq.com/v2/restaurants/{i:05}/summary"),
            2 => format!("booking-com:property:{:04}:guest-feedback", i % 37),
            3 => String::new(),
            _ => format!("utf8-caf\u{00e9}-na\u{00ef}ve-\u{1f600}-{i}"),
        })
        .collect();
    let refs: Vec<&[u8]> = owned.iter().map(String::as_bytes).collect();

    let (table, permille) = FsstTable::train(&refs);
    assert!(table.nsym() > 0 && table.nsym() <= FSST_MAX_SYMBOLS);
    assert!(
        permille < 800,
        "FSST should compress URLs, got {permille}/1000"
    );

    let mut tbuf = Vec::new();
    table.write_table(&mut tbuf);
    assert_eq!(tbuf.len() % 8, 0);
    let (table2, consumed) = FsstTable::read_table(&tbuf).unwrap();
    assert_eq!(consumed, tbuf.len());
    assert_eq!(table2.nsym(), table.nsym());

    let mut enc_buf = Vec::new();
    let mut dec_buf = Vec::new();
    let (safe_pref, raw_cov) = table2.encode_safe_prefix(b"https://api.datafq.com/v2/hotels/");
    assert!(raw_cov > 0);
    for &s in &refs {
        enc_buf.clear();
        dec_buf.clear();
        table2.encode(s, &mut enc_buf);
        table2.decode(&enc_buf, &mut dec_buf).unwrap();
        assert_eq!(dec_buf.as_slice(), s);
        if s.starts_with(b"https://api.datafq.com/v2/hotels/") {
            assert!(enc_buf.starts_with(&safe_pref));
        }
    }

    for use_external in [false, true] {
        let mut chunk_body = Vec::new();
        let ext = if use_external { Some(&table) } else { None };
        encode_fsst_chunk(&mut chunk_body, &refs, ext, &CcPolicy::auto(), &host).unwrap();
        assert_eq!(chunk_body.len() % 8, 0);

        let chunk = FsstChunk::open(&chunk_body, refs.len() as u32, ext, true, &host).unwrap();
        assert!(chunk.has_checkpoints());

        let (all_b, all_o) = chunk.decode_all().unwrap();
        assert_eq!(all_o.len(), refs.len() + 1);
        for (i, &exp) in refs.iter().enumerate() {
            assert_eq!(&all_b[all_o[i] as usize..all_o[i + 1] as usize], exp);
        }

        let (rb, ro) = chunk.decode_range(250, 520).unwrap();
        assert_eq!(ro.len(), 271);
        for i in 0..270 {
            assert_eq!(&rb[ro[i] as usize..ro[i + 1] as usize], refs[250 + i]);
        }

        let sel = [1099u32, 0, 255, 256, 257, 512, 768, 1024, 3];
        let (sb, so) = chunk.decode_sel(&sel).unwrap();
        for (k, &row) in sel.iter().enumerate() {
            assert_eq!(&sb[so[k] as usize..so[k + 1] as usize], refs[row as usize]);
        }

        let nw = bit_words(refs.len() as u32);
        let mut bits = vec![0u64; nw];
        for needle in [
            b"".as_slice(),
            b"https://api.datafq.com/v2/hotels/00515/reviews?lang=en",
            b"booking-com:property:0005:guest-feedback",
            b"nonexistent-needle",
        ] {
            chunk.filter_eq(needle, None, &mut bits).unwrap();
            for (i, &s) in refs.iter().enumerate() {
                let got = ((bits[i / 64] >> (i % 64)) & 1) != 0;
                assert_eq!(got, s == needle);
            }
        }

        let needles: &[&[u8]] = &[
            b"",
            b"https://api.datafq.com/v2/hotels/00000/reviews?lang=en",
            b"https://api.datafq.com/v2/restaurants/00771/summary",
            b"booking-com:property:0002:guest-feedback",
            b"missing",
        ];
        chunk.filter_in(needles, None, &mut bits).unwrap();
        for (i, &s) in refs.iter().enumerate() {
            let got = ((bits[i / 64] >> (i % 64)) & 1) != 0;
            assert_eq!(got, needles.contains(&s));
        }

        let mut live = vec![0u64; nw];
        for i in (0..refs.len()).step_by(3) {
            live[i / 64] |= 1u64 << (i % 64);
        }
        for prefix in [
            b"".as_slice(),
            b"https://api.datafq.com/v2/hotels/",
            b"https://api.datafq.com/v2/hotels/005",
            b"booking-com:property:001",
            "utf8-caf\u{00e9}".as_bytes(),
            b"zzz-no-match",
        ] {
            chunk.filter_prefix(prefix, None, &mut bits).unwrap();
            for (i, &s) in refs.iter().enumerate() {
                let got = ((bits[i / 64] >> (i % 64)) & 1) != 0;
                assert_eq!(got, s.starts_with(prefix));
            }
            chunk.filter_prefix(prefix, Some(&live), &mut bits).unwrap();
            for (i, &s) in refs.iter().enumerate() {
                let got = ((bits[i / 64] >> (i % 64)) & 1) != 0;
                let exp = ((live[i / 64] >> (i % 64)) & 1) != 0 && s.starts_with(prefix);
                assert_eq!(got, exp);
            }
        }
    }

    let small = &refs[..100];
    let mut small_body = Vec::new();
    encode_fsst_chunk(&mut small_body, small, None, &CcPolicy::auto(), &host).unwrap();
    let sc = FsstChunk::open(&small_body, small.len() as u32, None, true, &host).unwrap();
    assert!(!sc.has_checkpoints());
    let (sb, so) = sc.decode_all().unwrap();
    for (i, &exp) in small.iter().enumerate() {
        assert_eq!(&sb[so[i] as usize..so[i + 1] as usize], exp);
    }
}

#[test]
fn corrupt_and_fuzzed_inputs_never_panic() {
    let host = MemHost::new();
    let comp_host = MockCompressHost::new(true, true);
    let mut rng = Rng::new(0xF00D_F00D);

    let mut cc_seeds: Vec<Vec<u8>> = Vec::new();
    let sample_sets: Vec<(CcKind, Vec<i64>, CcPolicy)> = vec![
        (CcKind::Int, vec![7; 64], CcPolicy::auto()),
        (
            CcKind::Int,
            (0..200).map(|i| i * 3).collect(),
            CcPolicy::parse("delta").unwrap(),
        ),
        (
            CcKind::Int,
            (0..200).map(|i| i % 5).collect(),
            CcPolicy::auto(),
        ),
        (
            CcKind::Int,
            (0..200).map(|i| (i / 25) * 1000).collect(),
            CcPolicy::auto(),
        ),
        (
            CcKind::Int,
            (0..200).map(|i| i * 1_000_000).collect(),
            CcPolicy::auto(),
        ),
        (
            CcKind::F8,
            (0..200)
                .map(|i| f8_key(if i == 10 { f64::NAN } else { (i as f64) / 10.0 }))
                .collect(),
            CcPolicy::auto(),
        ),
    ];
    for (kind, vals, pol) in &sample_sets {
        let mut b = Vec::new();
        encode_chunk(&mut b, *kind, vals, None, pol, &comp_host).unwrap();
        cc_seeds.push(b);
    }

    for seed in &cc_seeds {
        for cut in 0..seed.len() {
            let _ = CcChunk::open(&seed[..cut], false, &comp_host);
            let _ = CcChunk::open(&seed[..cut], true, &comp_host);
        }
        for pos in 0..seed.len() {
            let mut mutated = seed.clone();
            mutated[pos] ^= 0xFF;
            if let Ok(cc) = CcChunk::open(&mutated, false, &comp_host) {
                let mut out = vec![0i64; cc.nrows() as usize];
                let _ = cc.decode(&mut out);
                let mut bits = vec![0u64; bit_words(cc.nrows())];
                let _ = cc.filter(i64::MIN / 2, i64::MAX / 2, &mut bits);
                let _ = cc.sum(None);
                if cc.nrows() > 0 {
                    let _ = cc.get(0);
                    let _ = cc.get(cc.nrows() - 1);
                }
            }
            if pos < seed.len() - 4 {
                assert!(CcChunk::open(&mutated, true, &comp_host).is_err());
            }
        }
    }

    let mut bad_ver = cc_seeds[0].clone();
    bad_ver[1] = 99;
    assert_eq!(
        CcChunk::open(&bad_ver, false, &host).unwrap_err().status(),
        SiftStatus::ErrUnsupported
    );

    let mut bad_tag = cc_seeds[0].clone();
    bad_tag[CC_HDRLEN] = 15;
    assert_eq!(
        CcChunk::open(&bad_tag, false, &host).unwrap_err().status(),
        SiftStatus::ErrUnsupported
    );

    for bad_w in [0u8, 33, 64, 65, 255] {
        let mut b = cc_seeds[0].clone();
        b[CC_HDRLEN] = CcTag::ForBit as u8;
        b[CC_HDRLEN + 1] = bad_w;
        assert!(CcChunk::open(&b, false, &host).is_err());
    }

    for bad_b in [0u8, 9, 255] {
        let mut b = cc_seeds[0].clone();
        b[CC_HDRLEN] = CcTag::ForByte as u8;
        b[CC_HDRLEN + 1] = bad_b;
        assert!(CcChunk::open(&b, false, &host).is_err());
    }

    for _ in 0..400 {
        let len = (rng.below(128) as usize) * 8;
        let mut buf = vec![0u8; len];
        for byte in &mut buf {
            *byte = rng.next() as u8;
        }
        if !buf.is_empty() && rng.below(3) == 0 {
            buf[0] = CC_MAGIC;
            if buf.len() > 2 {
                buf[1] = CC_VERSION;
                buf[2] = rng.below(3) as u8;
            }
        }
        if let Ok(cc) = CcChunk::open(&buf, false, &host)
            && cc.nrows() <= 4096
        {
            let _ = cc.decode_vec();
        }
        let _ = AlpChunk::open(&buf, 32, false, &host);
        if let Ok(rd) = AlpRd::open(&buf, 32) {
            let mut out = [0.0; 32];
            let _ = rd.decode_all(&mut out);
        }
        let mut fbuf = [0.0; 16];
        let _ = decode_float_bss(&buf, 16, &mut fbuf);
        let _ = decode_strs(&buf, 16, &host);
        let mut bwords = [0u64; 4];
        let _ = decode_bits(&buf, 200, &mut bwords, &host);
        if let Ok((t, _)) = FsstTable::read_table(&buf) {
            let mut out = Vec::new();
            let _ = t.decode(&buf, &mut out);
        }
        if let Ok(fc) = FsstChunk::open(&buf, 300, None, false, &host) {
            let _ = fc.decode_all();
        }
    }

    let t = FsstTable::default();
    let mut out = Vec::new();
    assert!(t.decode(&[FSST_ESCAPE], &mut out).is_err());
    assert!(
        t.decode(&[FSST_ESCAPE, b'a', FSST_ESCAPE], &mut out)
            .is_err()
    );
    assert!(t.decode(&[0], &mut out).is_err());
}
