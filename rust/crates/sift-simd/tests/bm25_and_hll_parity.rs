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
        let bmw: Vec<[u8; 4]> = (0..n)
            .map(|i| {
                Bmw128 {
                    max_tf: if i == 0 { 0 } else { ((rng_u64(&mut s) % 255) + 1) as u8 },
                    flags: 0,
                    min_dl: (rng_u64(&mut s) & 0x0FFF) as u16,
                }
                .to_le_bytes()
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
                let (ub_v, tb_v) =
                    unsafe { (bm25::bmw128_ub_avx2(&bmw, c0, c1, w), bm25::tids_below_avx2(&tids, lim)) };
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
fn bm25_posting_and_scoring_parity() {
    let mut s = 0x517C_C1B7u64;
    let bytes: Vec<u8> = (0..132).map(|_| rng_u64(&mut s) as u8).collect();
    let words: Vec<u64> = (0..132).map(|i| if i % 5 == 0 { 0 } else { rng_u64(&mut s) }).collect();
    let words2: Vec<u64> = (0..132).map(|_| rng_u64(&mut s)).collect();
    let words3: Vec<u64> = (0..132).map(|_| rng_u64(&mut s)).collect();
    let bytes2: Vec<u8> = (0..132).map(|_| rng_u64(&mut s) as u8).collect();
    for len in 0..=130usize {
        let bs = &bytes[1..1 + len];
        let bs2 = &bytes2[1..1 + len];
        assert_eq!(sift_simd::bits::bits_count_bytes(bs), sift_simd::bits::bits_count_bytes_scalar(bs));

        let ws = &words[1..1 + len];
        let ws2 = &words2[1..1 + len];
        let (mut a1, mut a2) = (ws.to_vec(), ws.to_vec());
        sift_simd::bits::bits_and_assign_scalar(&mut a1, ws2);
        sift_simd::bits::bits_and_assign(&mut a2, ws2);
        assert_eq!(a2, a1, "bits_and_assign len={len}");
        let (mut o1, mut o2) = (ws.to_vec(), ws.to_vec());
        sift_simd::bits::bits_or_assign_scalar(&mut o1, ws2);
        sift_simd::bits::bits_or_assign(&mut o2, ws2);
        assert_eq!(o2, o1, "bits_or_assign len={len}");
        let (mut n1, mut n2) = (ws.to_vec(), ws.to_vec());
        sift_simd::bits::bits_andnot_assign_scalar(&mut n1, ws2);
        sift_simd::bits::bits_andnot_assign(&mut n2, ws2);
        assert_eq!(n2, n1, "bits_andnot_assign len={len}");

        assert_eq!(bm25::om_scan(ws), bm25::om_scan_scalar(ws), "om_scan len={len}");

        let (mut d_sc, mut d_v) = (vec![0u8; len], vec![0u8; len]);
        assert_eq!(bm25::and_wide(&mut d_v, bs, bs2), bm25::and_wide_scalar(&mut d_sc, bs, bs2));
        assert_eq!(d_v, d_sc, "and_wide len={len}");

        let (mut u_sc, mut u_v) = (vec![0.25f32; len], vec![0.25f32; len]);
        bm25::ub_accum_scalar(&mut u_sc, bs, 1.375);
        bm25::ub_accum(&mut u_v, bs, 1.375);
        for (a, b) in u_sc.iter().zip(&u_v) {
            assert_eq!(a.to_bits(), b.to_bits(), "ub_accum len={len}");
        }

        let (mut e_sc, mut e_v) = (vec![0u64; len], vec![0u64; len]);
        let inp = bm25::ExpandPdep { mask: ws2, base: ws, rankbits: &words3, pos: (len as u32) % 64 };
        let r_sc = bm25::expand_pdep_scalar(&mut e_sc, &inp);
        let r_v = bm25::expand_pdep(&mut e_v, &inp);
        assert_eq!((r_v, e_v), (r_sc, e_sc), "expand_pdep len={len}");
    }
    for pos in [0u32, 1, 63, 64, 129] {
        for base in [&[0u64; 4][..], &[u64::MAX; 4], &[u64::MAX, 0, 1 << 63, u64::MAX]] {
            for rb in [&[][..], &words3[..1], &words3[..5]] {
                let (mut e_sc, mut e_v) = ([0u64; 4], [0u64; 4]);
                let inp = bm25::ExpandPdep { mask: &words2[..4], base, rankbits: rb, pos };
                assert_eq!(bm25::expand_pdep(&mut e_v, &inp), bm25::expand_pdep_scalar(&mut e_sc, &inp));
                assert_eq!(e_v, e_sc, "expand_pdep edge pos={pos} rb_len={}", rb.len());
            }
        }
    }
}

#[test]
fn hll_kernels_parity_and_roundtrip() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();
    let mut lens: Vec<usize> = (0..=130).collect();
    lens.extend_from_slice(&[255, 256, 1025, 16384]); // includes HLL p=14 dense register size

    for n in lens {
        let mut s = 0x60000 + n as u64;
        let off = n % 7;
        let mut a_buf = vec![0xFFu8; n + off];
        let mut b_buf = vec![0xFFu8; n + off];
        for i in 0..n {
            a_buf[off + i] = if i % 4 == 0 {
                0
            } else if i % 17 == 1 {
                0xFF // exercises high-bit masking in pack_6bit
            } else {
                (rng_u64(&mut s) % 64) as u8
            };
            b_buf[off + i] = if i % 5 == 0 { 0 } else { (rng_u64(&mut s) % 64) as u8 };
        }
        let a = &a_buf[off..];
        let b = &b_buf[off..];
        let a_masked: Vec<u8> = a.iter().map(|&x| x & 0x3F).collect();

        let mut merged_sc = a.to_vec();
        hll::hll_merge_max_scalar(&mut merged_sc, b);
        let zeros_sc = hll::hll_count_zeros_scalar(a);

        let plen = (n * 6).div_ceil(8);
        let mut packed_sc_buf = vec![0xAAu8; plen + off];
        let packed_sc = &mut packed_sc_buf[off..];
        hll::hll_pack_6bit_scalar(packed_sc, a);
        let mut unpacked_sc = vec![0xFFu8; n];
        hll::hll_unpack_6bit_scalar(&mut unpacked_sc, packed_sc);
        assert_eq!(unpacked_sc, a_masked, "hll pack/unpack roundtrip n={n}");

        let mut mp6_sc = b.to_vec();
        hll::hll_merge_packed6_scalar(&mut mp6_sc, packed_sc);
        let mut merged_masked_sc = a_masked.clone();
        hll::hll_merge_max_scalar(&mut merged_masked_sc, b);
        assert_eq!(mp6_sc, merged_masked_sc, "hll_merge_packed6 vs merge_max n={n}");

        // Dynamic rebind Scalar vs Auto
        rebind_mode(SimdMode::Scalar);
        let mut dyn_sc = a.to_vec();
        hll::hll_merge_max(&mut dyn_sc, b);
        assert_eq!(dyn_sc, merged_sc);
        assert_eq!(hll::hll_count_zeros(a), zeros_sc);

        rebind_mode(SimdMode::Auto);
        let mut dyn_auto = a.to_vec();
        hll::hll_merge_max(&mut dyn_auto, b);
        assert_eq!(dyn_auto, merged_sc);
        assert_eq!(hll::hll_count_zeros(a), zeros_sc);
        let mut packed_auto = vec![0xAAu8; plen];
        hll::hll_pack_6bit(&mut packed_auto, a);
        assert_eq!(packed_auto, packed_sc);
        let mut mp6_auto = b.to_vec();
        hll::hll_merge_packed6(&mut mp6_auto, packed_sc);
        assert_eq!(mp6_auto, mp6_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut merged_v = a.to_vec();
                let mut packed_v_buf = vec![0xAAu8; plen + off];
                let packed_v = &mut packed_v_buf[off..];
                let mut unpacked_v = vec![0xFFu8; n];
                let mut mp6_v = b.to_vec();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let zeros_v = unsafe {
                    hll::hll_merge_max_avx2(&mut merged_v, b);
                    let z = hll::hll_count_zeros_avx2(a);
                    hll::hll_pack_6bit_avx2(packed_v, a);
                    hll::hll_unpack_6bit_avx2(&mut unpacked_v, packed_v);
                    hll::hll_merge_packed6_avx2(&mut mp6_v, packed_v);
                    z
                };
                assert_eq!(merged_v, merged_sc, "hll_merge_max avx2 n={n}");
                assert_eq!(zeros_v, zeros_sc, "hll_count_zeros avx2 n={n}");
                assert_eq!(packed_v, packed_sc, "hll_pack_6bit avx2 n={n}");
                assert_eq!(unpacked_v, unpacked_sc, "hll_unpack_6bit avx2 n={n}");
                assert_eq!(mp6_v, mp6_sc, "hll_merge_packed6 avx2 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut merged_v = a.to_vec();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                let zeros_v = unsafe {
                    hll::hll_merge_max_avx512(&mut merged_v, b);
                    hll::hll_count_zeros_avx512(a)
                };
                assert_eq!(merged_v, merged_sc);
                assert_eq!(zeros_v, zeros_sc);
            }
        }
        let _ = det;
    }
    rebind_mode(SimdMode::Auto);
}
