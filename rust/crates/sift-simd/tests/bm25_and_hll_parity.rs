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
fn bm25_bmw128_and_tids_parity() {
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
        let ub_sc = bm25::bmw128_ub_scalar(&bmw, c0, c1, w);
        assert_eq!(bm25::bmw128_ub(&bmw, c0, c1, w).to_bits(), ub_sc.to_bits());
        let tb_sc = bm25::tids_below_scalar(&tids, lim);
        assert_eq!(bm25::tids_below(&tids, lim), tb_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let (ub_v, tb_v) = unsafe {
                    (
                        bm25::bmw128_ub_avx2(&bmw, c0, c1, w),
                        bm25::tids_below_avx2(&tids, lim),
                    )
                };
                assert_eq!(ub_v.to_bits(), ub_sc.to_bits(), "bmw128_ub avx2 n={n}");
                assert_eq!(tb_v, tb_sc, "tids_below avx2 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                let tb_v = unsafe { bm25::tids_below_avx512(&tids, lim) };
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
