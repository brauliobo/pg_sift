#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
use sift_simd::bm25::{self, Bmw128};
use sift_simd::cpu::{SimdMode, detect_cpu, rebind_mode};
use sift_simd::hll;
use std::sync::Mutex;

static REBIND_LOCK: Mutex<()> = Mutex::new(());

const EDGE_LENS: &[usize] = &[0, 1, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 1025];

fn rng_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn bm25_text_and_like_parity() {
    let det = detect_cpu();
    for &n in EDGE_LENS {
        let mut s = 0x40000 + n as u64;
        let ascii: Vec<u8> = (0..n).map(|_| (rng_u64(&mut s) & 0x7F) as u8).collect();
        let mixed: Vec<u8> = (0..n).map(|_| rng_u64(&mut s) as u8).collect();

        for input in [&ascii, &mixed] {
            let mut lo_sc = vec![0u8; n];
            let hi_sc = bm25::ascii_fold_lower_scalar(input, &mut lo_sc);
            let mut up_sc = vec![0u8; n];
            bm25::ascii_fold_upper_scalar(input, &mut up_sc);
            let ulen_sc = bm25::utf8_len_scalar(input);
            let sum_sc = bm25::sum_u8_scalar(input);
            let mut lo_disp = vec![0u8; n];
            assert_eq!(bm25::ascii_fold_lower(input, &mut lo_disp), hi_sc);
            assert_eq!(lo_disp, lo_sc);
            assert_eq!(bm25::utf8_len(input), ulen_sc);
            assert_eq!(bm25::sum_u8(input), sum_sc);

            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    let mut lo_v = vec![0u8; n];
                    let mut up_v = vec![0u8; n];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    let (hi_v, ulen_v, sum_v) = unsafe {
                        let h = bm25::ascii_fold_lower_avx2(input, &mut lo_v);
                        bm25::ascii_fold_upper_avx2(input, &mut up_v);
                        let u = bm25::utf8_len_avx2(input);
                        let sm = bm25::sum_u8_avx2(input);
                        (h, u, sm)
                    };
                    assert_eq!(hi_v, hi_sc, "ascii_fold_lower hi n={n}");
                    assert_eq!(lo_v, lo_sc, "ascii_fold_lower bytes n={n}");
                    assert_eq!(up_v, up_sc, "ascii_fold_upper n={n}");
                    assert_eq!(ulen_v, ulen_sc, "utf8_len n={n}");
                    assert_eq!(sum_v, sum_sc, "sum_u8 n={n}");
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    let mut lo_v = vec![0u8; n];
                    let mut up_v = vec![0u8; n];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    let (hi_v, ulen_v) = unsafe {
                        let h = bm25::ascii_fold_lower_avx512(input, &mut lo_v);
                        bm25::ascii_fold_upper_avx512(input, &mut up_v);
                        let u = bm25::utf8_len_avx512(input);
                        (h, u)
                    };
                    assert_eq!(hi_v, hi_sc);
                    assert_eq!(lo_v, lo_sc);
                    assert_eq!(up_v, up_sc);
                    assert_eq!(ulen_v, ulen_sc);
                }
            }
        }

        // like_find_byte & like_match_prefix parity
        for &fold in &[false, true] {
            for &needle in &[b'a', b'Z', b'@', b'0', 0xFF] {
                let fb_sc = bm25::like_find_byte_scalar(&mixed, needle, fold);
                assert_eq!(bm25::like_find_byte(&mixed, needle, fold), fb_sc);
                #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
                {
                    if det.detected >= SIFT_SIMD_AVX2 {
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                        let got = unsafe { bm25::like_find_byte_avx2(&mixed, needle, fold) };
                        assert_eq!(got, fb_sc, "like_find_byte avx2 n={n} fold={fold}");
                    }
                    if det.detected >= SIFT_SIMD_AVX512 {
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                        let got = unsafe { bm25::like_find_byte_avx512(&mixed, needle, fold) };
                        assert_eq!(got, fb_sc);
                    }
                }
            }

            let mut pfx = ascii.clone();
            if fold {
                for b in &mut pfx {
                    if b.is_ascii_lowercase() {
                        *b -= 32;
                    }
                }
            }
            let mp_sc = bm25::like_match_prefix_scalar(&ascii, &pfx, fold);
            assert!(mp_sc);
            let mut bad_pfx = pfx.clone();
            if let Some(last) = bad_pfx.last_mut() {
                *last ^= 0x01;
            }
            let mp_bad_sc = bm25::like_match_prefix_scalar(&ascii, &bad_pfx, fold);
            assert_eq!(bm25::like_match_prefix(&ascii, &bad_pfx, fold), mp_bad_sc);
            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            if det.detected >= SIFT_SIMD_AVX2 {
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                unsafe {
                    assert_eq!(bm25::like_match_prefix_avx2(&ascii, &pfx, fold), mp_sc);
                    assert_eq!(
                        bm25::like_match_prefix_avx2(&ascii, &bad_pfx, fold),
                        mp_bad_sc
                    );
                }
            }
        }
        let _ = det;
    }

    // Valid multi-byte UTF-8 check: "café🚀日本語" => 8 codepoints
    let utf8 = "café🚀日本語".as_bytes();
    assert_eq!(bm25::utf8_len_scalar(utf8), 8);
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if det.detected >= SIFT_SIMD_AVX2 {
        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
        assert_eq!(unsafe { bm25::utf8_len_avx2(utf8) }, 8);
    }
}

#[test]
fn bm25_scoring_bmw128_dl_and_tids_parity() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();
    let k1 = 1.2f32;
    let b = 0.75f32;
    let avgdl = 42.5f32;
    let c0 = k1 * (1.0 - b);
    let c1 = (k1 * b) / avgdl;
    let w = 2.7182817f32;

    for &n in EDGE_LENS {
        let mut s = 0x50000 + n as u64;
        let dl8: Vec<u8> = (0..n).map(|_| rng_u64(&mut s) as u8).collect();
        let dl4: Vec<u8> = (0..n.div_ceil(2)).map(|_| rng_u64(&mut s) as u8).collect();
        let tf: Vec<u8> = (0..n)
            .map(|_| ((rng_u64(&mut s) % 255) + 1) as u8)
            .collect();
        let init_scores: Vec<f32> = (0..n)
            .map(|_| ((rng_u64(&mut s) & 0x3FF) as f32) * 0.03125)
            .collect();
        let bmw: Vec<Bmw128> = (0..n)
            .map(|i| Bmw128 {
                max_tf: if i == 0 {
                    0
                } else {
                    ((rng_u64(&mut s) % 255) + 1) as u8
                },
                flags: 0,
                min_dl: (rng_u64(&mut s) & 0x0FFF) as u16,
            })
            .collect();
        let mut tids = Vec::with_capacity(n);
        let mut cur_tid = 10u64;
        for _ in 0..n {
            cur_tid = cur_tid.wrapping_add((rng_u64(&mut s) & 31) + 1);
            tids.push(cur_tid);
        }
        let lim = if n == 0 { 0 } else { tids[n / 2] };

        let mut xdl8_sc = vec![0u16; n];
        let mut xdl4_sc = vec![0u16; n];
        bm25::expand_dl_scalar(&mut xdl8_sc, &dl8, n, 8);
        bm25::expand_dl_scalar(&mut xdl4_sc, &dl4, n, 4);

        let mut knorm_sc = vec![0.0f32; n];
        bm25::bm25_knorm_batch_scalar(&mut knorm_sc, &xdl8_sc, c0, c1);
        let mut scores_sc = init_scores.clone();
        bm25::bm25_score_batch_scalar(&mut scores_sc, &tf, &knorm_sc, w);
        let ub_sc = bm25::bmw128_ub_scalar(&bmw, c0, c1, w);
        assert_eq!(bm25::bmw128_ub(&bmw, c0, c1, w).to_bits(), ub_sc.to_bits());
        let tb_sc = bm25::tids_below_scalar(&tids, lim);

        // Gallop search must agree with linear `tids_below` on ascending slices
        assert_eq!(bm25::gallop_tid(&tids, 0, lim), tb_sc as usize);
        if n > 0 {
            assert_eq!(bm25::gallop_tid(&tids, 0, 0), 0);
            assert_eq!(bm25::gallop_tid(&tids, 0, u64::MAX), n);
        }

        // Dynamic rebind Scalar vs Auto bit-for-bit float parity
        rebind_mode(SimdMode::Scalar);
        let mut sc_dyn_scalar = init_scores.clone();
        bm25::bm25_score_batch(&mut sc_dyn_scalar, &tf, &knorm_sc, w);
        rebind_mode(SimdMode::Auto);
        let mut sc_dyn_auto = init_scores.clone();
        bm25::bm25_score_batch(&mut sc_dyn_auto, &tf, &knorm_sc, w);
        for i in 0..n {
            assert_eq!(sc_dyn_scalar[i].to_bits(), scores_sc[i].to_bits());
            assert_eq!(
                sc_dyn_auto[i].to_bits(),
                scores_sc[i].to_bits(),
                "bm25_score_batch bit parity failed at i={i}, n={n}"
            );
        }

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut xdl8 = vec![0u16; n];
                let mut xdl4 = vec![0u16; n];
                let mut knorm = vec![0.0f32; n];
                let mut scores = init_scores.clone();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let (ub_v, tb_v) = unsafe {
                    bm25::expand_dl_avx2(&mut xdl8, &dl8, n, 8);
                    bm25::expand_dl_avx2(&mut xdl4, &dl4, n, 4);
                    bm25::bm25_knorm_batch_avx2(&mut knorm, &xdl8, c0, c1);
                    bm25::bm25_score_batch_avx2(&mut scores, &tf, &knorm, w);
                    let ub = bm25::bmw128_ub_avx2(&bmw, c0, c1, w);
                    let tb = bm25::tids_below_avx2(&tids, lim);
                    (ub, tb)
                };
                assert_eq!(xdl8, xdl8_sc);
                assert_eq!(xdl4, xdl4_sc);
                for i in 0..n {
                    assert_eq!(knorm[i].to_bits(), knorm_sc[i].to_bits());
                    assert_eq!(scores[i].to_bits(), scores_sc[i].to_bits());
                }
                assert_eq!(ub_v.to_bits(), ub_sc.to_bits(), "bmw128_ub avx2 n={n}");
                assert_eq!(tb_v, tb_sc, "tids_below avx2 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut knorm = vec![0.0f32; n];
                let mut scores = init_scores.clone();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                let tb_v = unsafe {
                    bm25::bm25_knorm_batch_avx512(&mut knorm, &xdl8_sc, c0, c1);
                    bm25::bm25_score_batch_avx512(&mut scores, &tf, &knorm, w);
                    bm25::tids_below_avx512(&tids, lim)
                };
                for i in 0..n {
                    assert_eq!(knorm[i].to_bits(), knorm_sc[i].to_bits());
                    assert_eq!(scores[i].to_bits(), scores_sc[i].to_bits());
                }
                assert_eq!(tb_v, tb_sc);
            }
        }
        let _ = det;
    }
    rebind_mode(SimdMode::Auto);
}

#[test]
fn hll_kernels_parity_and_roundtrip() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();
    let mut lens: Vec<usize> = EDGE_LENS.to_vec();
    lens.push(16384); // HLL p=14 dense register size

    for n in lens {
        let mut s = 0x60000 + n as u64;
        let a: Vec<u8> = (0..n)
            .map(|i| {
                if i % 4 == 0 {
                    0
                } else {
                    (rng_u64(&mut s) % 52) as u8
                }
            })
            .collect();
        let b: Vec<u8> = (0..n)
            .map(|i| {
                if i % 5 == 0 {
                    0
                } else {
                    (rng_u64(&mut s) % 52) as u8
                }
            })
            .collect();

        let mut merged_sc = a.clone();
        hll::hll_merge_max_scalar(&mut merged_sc, &b);
        let zeros_sc = hll::hll_count_zeros_scalar(&a);

        let plen = (n * 6).div_ceil(8);
        let mut packed_sc = vec![0xAAu8; plen];
        hll::hll_pack_6bit_scalar(&mut packed_sc, &a);
        let mut unpacked_sc = vec![0xFFu8; n];
        hll::hll_unpack_6bit_scalar(&mut unpacked_sc, &packed_sc);
        assert_eq!(unpacked_sc, a, "hll pack/unpack roundtrip n={n}");

        let mut mp6_sc = b.clone();
        hll::hll_merge_packed6_scalar(&mut mp6_sc, &packed_sc);
        assert_eq!(mp6_sc, merged_sc, "hll_merge_packed6 vs merge_max n={n}");

        // Dynamic rebind Scalar vs Auto
        rebind_mode(SimdMode::Scalar);
        let mut dyn_sc = a.clone();
        hll::hll_merge_max(&mut dyn_sc, &b);
        assert_eq!(dyn_sc, merged_sc);
        assert_eq!(hll::hll_count_zeros(&a), zeros_sc);

        rebind_mode(SimdMode::Auto);
        let mut dyn_auto = a.clone();
        hll::hll_merge_max(&mut dyn_auto, &b);
        assert_eq!(dyn_auto, merged_sc);
        assert_eq!(hll::hll_count_zeros(&a), zeros_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut merged_v = a.clone();
                let mut packed_v = vec![0xAAu8; plen];
                let mut unpacked_v = vec![0xFFu8; n];
                let mut mp6_v = b.clone();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let zeros_v = unsafe {
                    hll::hll_merge_max_avx2(&mut merged_v, &b);
                    let z = hll::hll_count_zeros_avx2(&a);
                    hll::hll_pack_6bit_avx2(&mut packed_v, &a);
                    hll::hll_unpack_6bit_avx2(&mut unpacked_v, &packed_v);
                    hll::hll_merge_packed6_avx2(&mut mp6_v, &packed_v);
                    z
                };
                assert_eq!(merged_v, merged_sc, "hll_merge_max avx2 n={n}");
                assert_eq!(zeros_v, zeros_sc, "hll_count_zeros avx2 n={n}");
                assert_eq!(packed_v, packed_sc, "hll_pack_6bit avx2 n={n}");
                assert_eq!(unpacked_v, unpacked_sc, "hll_unpack_6bit avx2 n={n}");
                assert_eq!(mp6_v, mp6_sc, "hll_merge_packed6 avx2 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut merged_v = a.clone();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                let zeros_v = unsafe {
                    hll::hll_merge_max_avx512(&mut merged_v, &b);
                    hll::hll_count_zeros_avx512(&a)
                };
                assert_eq!(merged_v, merged_sc);
                assert_eq!(zeros_v, zeros_sc);
            }
        }
        let _ = det;
    }
    rebind_mode(SimdMode::Auto);
}
