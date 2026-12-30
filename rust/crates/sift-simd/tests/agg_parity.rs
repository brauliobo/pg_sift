#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_CPU_SSE42, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
use sift_simd::agg::{self, CmpOp};
use sift_simd::cpu::{SimdMode, detect_cpu, rebind_mode};
use std::sync::Mutex;

static REBIND_LOCK: Mutex<()> = Mutex::new(());

const EDGE_LENS: &[usize] = &[0, 1, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 1025];

const ALL_OPS: &[CmpOp] = &[CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge];

fn rng_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn cmp_and_in_set_parity() {
    let det = detect_cpu();
    let f64_targets = [-f64::INFINITY, -1.5, -0.0, 0.0, 1.5, f64::INFINITY, f64::NAN];

    for &n in EDGE_LENS {
        let nw = n.div_ceil(64);
        let mut s = 0x10000 + n as u64;
        let v32: Vec<i32> = (0..n)
            .map(|i| match i {
                0 => i32::MIN,
                1 => i32::MAX,
                2 => 0,
                _ => (rng_u64(&mut s) as i32) >> 24,
            })
            .collect();
        let v64: Vec<i64> = (0..n)
            .map(|i| match i {
                0 => i64::MIN,
                1 => i64::MAX,
                2 => 0,
                _ => (rng_u64(&mut s) as i64) >> 56,
            })
            .collect();
        let vf64: Vec<f64> = (0..n)
            .map(|i| match i % 9 {
                0 => -f64::INFINITY,
                1 => -0.0,
                2 => 0.0,
                3 => f64::INFINITY,
                4 => f64::from_bits(0x7FF8_0000_0000_0001),
                5 => f64::from_bits(0xFFF8_0000_0000_0002),
                _ => ((rng_u64(&mut s) as i64) >> 56) as f64 * 0.5,
            })
            .collect();

        for &op in ALL_OPS {
            let mut o32_sc = vec![0u64; nw];
            let mut o64_sc = vec![0u64; nw];
            agg::cmp_i32_scalar(&mut o32_sc, &v32, op, 0);
            agg::cmp_i64_scalar(&mut o64_sc, &v64, op, 0);

            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    let mut o32 = vec![0u64; nw];
                    let mut o64 = vec![0u64; nw];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    unsafe {
                        agg::cmp_i32_avx2(&mut o32, &v32, op, 0);
                        agg::cmp_i64_avx2(&mut o64, &v64, op, 0);
                    }
                    assert_eq!(o32, o32_sc, "cmp_i32 avx2 op={op:?} n={n}");
                    assert_eq!(o64, o64_sc, "cmp_i64 avx2 op={op:?} n={n}");
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    let mut o32 = vec![0u64; nw];
                    let mut o64 = vec![0u64; nw];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    unsafe {
                        agg::cmp_i32_avx512(&mut o32, &v32, op, 0);
                        agg::cmp_i64_avx512(&mut o64, &v64, op, 0);
                    }
                    assert_eq!(o32, o32_sc);
                    assert_eq!(o64, o64_sc);
                }
            }

            for &target in &f64_targets {
                let mut of_sc = vec![0u64; nw];
                agg::cmp_f64_scalar(&mut of_sc, &vf64, op, target);
                #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
                {
                    if det.detected >= SIFT_SIMD_AVX2 {
                        let mut of = vec![0u64; nw];
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                        unsafe { agg::cmp_f64_avx2(&mut of, &vf64, op, target) };
                        assert_eq!(of, of_sc, "cmp_f64 avx2 op={op:?} c={target} n={n}");
                    }
                    if det.detected >= SIFT_SIMD_AVX512 {
                        let mut of = vec![0u64; nw];
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                        unsafe { agg::cmp_f64_avx512(&mut of, &vf64, op, target) };
                        assert_eq!(of, of_sc);
                    }
                }
            }
        }

        // in_set_i64
        for set in [&[][..], &[0i64][..], &[i64::MIN, -3, 0, 5, i64::MAX][..]] {
            let mut os_sc = vec![0u64; nw];
            agg::in_set_i64_scalar(&mut os_sc, &v64, set);
            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    let mut os = vec![0u64; nw];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    unsafe { agg::in_set_i64_avx2(&mut os, &v64, set) };
                    assert_eq!(os, os_sc, "in_set_i64 avx2 n={n}");
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    let mut os = vec![0u64; nw];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    unsafe { agg::in_set_i64_avx512(&mut os, &v64, set) };
                    assert_eq!(os, os_sc);
                }
            }
        }
        let _ = det;
    }
}

#[test]
fn sum_and_minmax_parity() {
    let det = detect_cpu();
    for &n in EDGE_LENS {
        let nw = n.div_ceil(64);
        let mut s = 0x20000 + n as u64;
        // Include extreme i64 values that overflow i64 when summed
        let v64: Vec<i64> = (0..n)
            .map(|i| match i % 5 {
                0 => i64::MAX / 2,
                1 => i64::MIN / 2,
                _ => rng_u64(&mut s) as i64,
            })
            .collect();
        let vf64: Vec<f64> = (0..n)
            .map(|i| match i % 11 {
                0 => -0.0,
                1 => 0.0,
                2 => -12.345,
                3 => 98.765,
                _ => ((rng_u64(&mut s) & 0xFFFF) as f64) * 0.01 - 300.0,
            })
            .collect();
        let mask: Vec<u64> = (0..nw).map(|_| rng_u64(&mut s)).collect();
        let zero_mask = vec![0u64; nw];

        for m in [None, Some(mask.as_slice()), Some(zero_mask.as_slice())] {
            let si_sc = agg::sum_i64_scalar(&v64, m);
            let sf_sc = agg::sum_f64_scalar(&vf64, m, 1.25);
            let mmi_sc = agg::minmax_i64_scalar(&v64, m);
            let mmf_sc = agg::minmax_f64_scalar(&vf64, m);
            assert_eq!(agg::sum_i64(&v64, m), si_sc);
            assert_eq!(agg::sum_f64(&vf64, m, 1.25).to_bits(), sf_sc.to_bits());
            assert_eq!(agg::minmax_i64(&v64, m), mmi_sc);
            match (agg::minmax_f64(&vf64, m), mmf_sc) {
                (None, None) => {}
                (Some((a0, a1)), Some((b0, b1))) => {
                    assert_eq!(a0.to_bits(), b0.to_bits());
                    assert_eq!(a1.to_bits(), b1.to_bits());
                }
                _ => panic!("minmax_f64 dispatched mismatch n={n}"),
            }

            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    unsafe {
                        assert_eq!(agg::sum_i64_avx2(&v64, m), si_sc, "sum_i64 avx2 n={n}");
                        assert_eq!(agg::sum_f64_avx2(&vf64, m, 1.25).to_bits(), sf_sc.to_bits(), "sum_f64 avx2 n={n}");
                        assert_eq!(agg::minmax_i64_avx2(&v64, m), mmi_sc, "minmax_i64 avx2 n={n}");
                        let mmf_v = agg::minmax_f64_avx2(&vf64, m);
                        match (mmf_v, mmf_sc) {
                            (None, None) => {}
                            (Some((a0, a1)), Some((b0, b1))) => {
                                assert_eq!(a0.to_bits(), b0.to_bits(), "minmax_f64 lo n={n}");
                                assert_eq!(a1.to_bits(), b1.to_bits(), "minmax_f64 hi n={n}");
                            }
                            _ => panic!("minmax_f64 presence mismatch n={n}"),
                        }
                    }
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    unsafe {
                        assert_eq!(agg::sum_i64_avx512(&v64, m), si_sc);
                        assert_eq!(agg::sum_f64_avx512(&vf64, m, 1.25).to_bits(), sf_sc.to_bits());
                        assert_eq!(agg::minmax_i64_avx512(&v64, m), mmi_sc);
                    }
                }
            }
        }
        let _ = det;
    }

    // Explicit -0.0 / +0.0 and NaN payload last-wins tie-breaking check
    let nan1 = f64::from_bits(0x7FF8_0000_0000_0001);
    let nan2 = f64::from_bits(0xFFF8_0000_0000_0002);
    let tricky = [0.0, -0.0, nan1, nan2, -0.0, 0.0];
    let sc = agg::minmax_f64_scalar(&tricky, None);
    assert!(sc.is_some());
    if let Some((mn, mx)) = sc {
        assert_eq!(mn.to_bits(), 0.0f64.to_bits()); // last zero wins
        assert_eq!(mx.to_bits(), nan2.to_bits()); // last NaN wins
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if det.detected >= SIFT_SIMD_AVX2 {
        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
        let v = unsafe { agg::minmax_f64_avx2(&tricky, None) };
        if let (Some((a0, a1)), Some((b0, b1))) = (v, sc) {
            assert_eq!(a0.to_bits(), b0.to_bits());
            assert_eq!(a1.to_bits(), b1.to_bits());
        } else {
            panic!("expected Some for tricky minmax_f64");
        }
    }
}

#[test]
fn hash_crc32c_and_ht_parity() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();

    // Standard iSCSI Castagnoli CRC32C check value
    assert_eq!(agg::crc32c_scalar(b"123456789"), 0xE306_9283);

    for &n in EDGE_LENS {
        let mut s = 0x30000 + n as u64;
        let v64: Vec<i64> = (0..n).map(|_| rng_u64(&mut s) as i64).collect();
        let sel: Vec<u16> =
            if n == 0 { Vec::new() } else { (0..n).map(|_| (rng_u64(&mut s) as usize % n) as u16).collect() };
        let bytes: Vec<u8> = (0..n).map(|_| rng_u64(&mut s) as u8).collect();
        let ctrl: Vec<u8> =
            (0..n).map(|i| if i == n.saturating_sub(1) { 0x85 } else { (rng_u64(&mut s) & 0x7F) as u8 }).collect();

        for mix in [false, true] {
            for use_sel in [false, true] {
                let mut h_sc: Vec<u64> = (0..n).map(|i| 0x1234_5678 ^ i as u64).collect();
                let init_h = h_sc.clone();
                let s_opt = if use_sel { Some(sel.as_slice()) } else { None };
                agg::hash_i64_scalar(&mut h_sc, &v64, s_opt, mix);

                #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
                {
                    if det.detected >= SIFT_SIMD_AVX2 {
                        let mut h_v = init_h.clone();
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                        unsafe { agg::hash_i64_avx2(&mut h_v, &v64, s_opt, mix) };
                        assert_eq!(h_v, h_sc, "hash_i64 avx2 mix={mix} sel={use_sel} n={n}");
                    }
                    if det.detected >= SIFT_SIMD_AVX512 {
                        let mut h_v = init_h.clone();
                        // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                        unsafe { agg::hash_i64_avx512(&mut h_v, &v64, s_opt, mix) };
                        assert_eq!(h_v, h_sc);
                    }
                }
                let _ = init_h;
            }
        }

        // CRC32C parity across Scalar / SSE4.2 / Auto
        let crc_sc = agg::crc32c_scalar(&bytes);
        rebind_mode(SimdMode::Scalar);
        assert_eq!(agg::crc32c(&bytes), crc_sc);
        rebind_mode(SimdMode::Sse42);
        assert_eq!(agg::crc32c(&bytes), crc_sc);
        rebind_mode(SimdMode::Auto);
        assert_eq!(agg::crc32c(&bytes), crc_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        if (det.flags & SIFT_CPU_SSE42) != 0 {
            // SAFETY: CPU supports SSE4.2.
            let crc_hw = !unsafe { agg::crc32c_update_sse42(!0u32, &bytes) };
            assert_eq!(crc_hw, crc_sc, "crc32c sse42 n={n}");
        }

        // ht_next_occupied parity
        for start in [0, n / 2, n] {
            let occ_sc = agg::ht_next_occupied_scalar(&ctrl, start);
            assert_eq!(agg::ht_next_occupied(&ctrl, start), occ_sc);
            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    assert_eq!(unsafe { agg::ht_next_occupied_avx2(&ctrl, start) }, occ_sc);
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    let occ = unsafe { agg::ht_next_occupied_avx512(&ctrl, start) };
                    assert_eq!(occ, occ_sc);
                }
            }
        }
    }

    // ht_match16 parity
    let group: [u8; 16] =
        [0x00, 0x81, 0x82, 0x00, 0xFF, 0x81, 0x7F, 0x80, 0x00, 0x81, 0xAA, 0xBB, 0xCC, 0x81, 0x00, 0xFF];
    for needle in [0x00u8, 0x81, 0xFF, 0x42] {
        let sc = agg::ht_match16_scalar(&group, needle);
        rebind_mode(SimdMode::Scalar);
        assert_eq!(agg::ht_match16(&group, needle), sc);
        rebind_mode(SimdMode::Auto);
        assert_eq!(agg::ht_match16(&group, needle), sc);
        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        if det.detected >= SIFT_SIMD_AVX2 {
            // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
            assert_eq!(unsafe { agg::ht_match16_avx2(&group, needle) }, sc);
        }
    }
    let _ = det;
}

fn crc32c_ref_bytewise(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    crc
}

#[test]
fn crc32c_exhaustive_lengths_alignment_and_incremental() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();
    let mut s = 0xC3C3_2C2C_u64;
    let buf: Vec<u8> = (0..(4096 + 32)).map(|_| rng_u64(&mut s) as u8).collect();

    for n in 0..=97 {
        let seeds = [11, 22, 33];
        let mut expected = seeds;
        for (i, chunk) in buf[1..9 + n].chunks(8).enumerate() {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            expected[i % 3] = crc32c_ref_bytewise(expected[i % 3], &word);
        }
        let first = sift_abi::bytes::u64_at(&buf, 1);
        assert_eq!(agg::crc32c_key_lanes(seeds, first, &buf[9..9 + n]), expected);
    }

    // Exhaustive lengths 0..=4096 with varying unaligned start offsets 0..16
    for len in 0..=4096usize {
        let align = len & 15;
        let slice = &buf[align..align + len];
        let seed = (len as u32).wrapping_mul(0x9E37_79B1) ^ !0u32;
        let expected = crc32c_ref_bytewise(seed, slice);

        assert_eq!(agg::crc32c_update_scalar(seed, slice), expected, "scalar mismatch len={len} align={align}");

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        if (det.flags & SIFT_CPU_SSE42) != 0 {
            // SAFETY: CPU supports SSE4.2.
            let hw = unsafe { agg::crc32c_update_sse42(seed, slice) };
            assert_eq!(hw, expected, "sse42 mismatch len={len} align={align}");
        }
    }

    // Large 64 KiB + unaligned blocks (matching SIFT_SEC_BLOCK_SIZE) and multi-chunk updates
    let big: Vec<u8> = (0..(65536 + 19)).map(|_| rng_u64(&mut s) as u8).collect();
    for &(off, len) in &[(0, 1535), (0, 1536), (0, 1537), (3, 3072), (7, 8192), (5, 65536)] {
        let slice = &big[off..off + len];
        let expected = !crc32c_ref_bytewise(!0u32, slice);
        for mode in [SimdMode::Scalar, SimdMode::Sse42, SimdMode::Auto] {
            rebind_mode(mode);
            assert_eq!(agg::crc32c(slice), expected, "mode={mode:?} len={len}");

            // Incremental chunking with irregular split sizes
            let mut state = !0u32;
            let mut pos = 0usize;
            let splits = [1usize, 3, 7, 8, 15, 63, 511, 512, 1535, 1536, 1537, 4096];
            let mut si = 0usize;
            while pos < slice.len() {
                let take = splits[si % splits.len()].min(slice.len() - pos);
                state = agg::crc32c_update(state, &slice[pos..pos + take]);
                pos += take;
                si += 1;
            }
            assert_eq!(!state, expected, "incremental mode={mode:?} len={len}");
        }
    }
    rebind_mode(SimdMode::Auto);
    let _ = det;
}

#[test]
fn agg_hash_core_and_wide_batch_match_scalar() {
    use sift_simd::agg::{agg_hash_core_hw, crc32c_key_lanes, hash1, wide_batch_hash_hw};
    const HASH_S0: u32 = 0x9E37_79B9;
    const HASH_S1: u32 = 0x85EB_CA6B;
    const HASH_S2: u32 = 0xC2B2_AE35;
    const FIB64: u64 = 0x9E37_79B9_7F4A_7C15;

    let mut buf = Vec::new();
    let mut offs = Vec::new();
    let mut lens = Vec::new();
    let mut nulls = Vec::new();
    let mut want_hashes = Vec::new();
    for len in 0usize..=96 {
        let start = buf.len() as u32;
        let bytes: Vec<u8> = (0..len).map(|i| ((i * 37 + len * 13 + 7) & 0xFF) as u8).collect();
        buf.extend_from_slice(&bytes);
        let null_mask = (len as u64) * 0x101;
        let mut w0_arr = [0u8; 8];
        let take = len.min(8);
        w0_arr[..take].copy_from_slice(&bytes[..take]);
        let w0 = u64::from_le_bytes(w0_arr);
        let rest = if len > 8 { &bytes[8..] } else { &[] };
        let [c0, c1, c2] = crc32c_key_lanes([HASH_S0, HASH_S1, HASH_S2], w0, rest);
        let expected_core = hash1((((c1 as u64) << 32) | (c0 as u64)) ^ (c2 as u64).wrapping_mul(FIB64) ^ (len as u64));
        if let Some(hw) = agg_hash_core_hw(w0, rest, len as u32) {
            assert_eq!(hw, expected_core, "agg_hash_core_hw mismatch at len={len}");
        }
        offs.push(start);
        lens.push(len as u32);
        nulls.push(null_mask);
        want_hashes.push(hash1(expected_core ^ null_mask));
    }
    let mut got_hashes = vec![0u64; offs.len()];
    // SAFETY: all slices have equal length and all (off, len) spans are in bounds of `buf`.
    if unsafe {
        wide_batch_hash_hw(
            buf.as_ptr(),
            offs.as_ptr(),
            lens.as_ptr(),
            nulls.as_ptr(),
            got_hashes.as_mut_ptr(),
            offs.len(),
        )
    } {
        assert_eq!(got_hashes, want_hashes, "wide_batch_hash_hw mismatch");
    }
}

#[test]
fn pair_comparisons_follow_the_order_of_the_type() {
    let floats = [f64::NEG_INFINITY, -1.0, -0.0, 0.0, 2.5, f64::INFINITY, f64::NAN, -f64::NAN];
    let ints = [i64::MIN, -7, -1, 0, 0, 3, 7, i64::MAX];
    for n in [0usize, 1, 63, 64, 65, 200] {
        let (left, right): (Vec<usize>, Vec<usize>) = (0..n).map(|i| (i % 8, (i / 8 + i) % 8)).unzip();
        let (fa, fb): (Vec<f64>, Vec<f64>) = left.iter().zip(&right).map(|(&a, &b)| (floats[a], floats[b])).unzip();
        let (ia, ib): (Vec<i64>, Vec<i64>) = left.iter().zip(&right).map(|(&a, &b)| (ints[a], ints[b])).unzip();
        for &op in ALL_OPS {
            let holds = |order: core::cmp::Ordering| match op {
                CmpOp::Eq => order.is_eq(),
                CmpOp::Ne => order.is_ne(),
                CmpOp::Lt => order.is_lt(),
                CmpOp::Le => order.is_le(),
                CmpOp::Gt => order.is_gt(),
                CmpOp::Ge => order.is_ge(),
            };
            let mut out = vec![0u64; n.div_ceil(64)];
            agg::cmp_pairs_f64(&mut out, &fa, &fb, op);
            for i in 0..n {
                assert_eq!((out[i / 64] >> (i % 64)) & 1 != 0, holds(sift_abi::float::f8_order(fa[i], fb[i])), "{i}");
            }
            agg::cmp_pairs_i64(&mut out, &ia, &ib, op);
            for i in 0..n {
                assert_eq!((out[i / 64] >> (i % 64)) & 1 != 0, holds(ia[i].cmp(&ib[i])), "{i}");
            }
        }
    }
}

#[test]
fn extrema_of_equal_floats_keep_the_later_value() {
    for (first, later) in [(-0.0, 0.0), (0.0, -0.0), (f64::NAN, -f64::NAN), (-f64::NAN, f64::NAN)] {
        let mut values = [5.0; 16];
        (values[3], values[11]) = (first, later);
        let kept = agg::minmax_f64(&values, Some(&[0xFFFF])).map(|(lo, hi)| if later == 0.0 { lo } else { hi });
        assert_eq!(kept.map(f64::to_bits), Some(later.to_bits()));
    }
}

#[test]
fn mask_and_counts_and_clears_past_the_last_row() {
    let mut rng = 11u64;
    for rows in [0usize, 1, 63, 64, 65, 1000, 1024, 8192] {
        let words = rows.div_ceil(64);
        let left: Vec<u64> = (0..words + 1).map(|_| rng_u64(&mut rng)).collect();
        let right: Vec<u64> = (0..words + 1).map(|_| rng_u64(&mut rng)).collect();
        let mut both = left.clone();
        let count = sift_simd::bits::mask_and(&mut both, &right, rows);
        let bit = |words: &[u64], i: usize| (words[i / 64] >> (i % 64)) & 1 != 0;
        assert!((0..words * 64).all(|i| bit(&both, i) == (i < rows && bit(&left, i) && bit(&right, i))));
        assert_eq!(count, (0..rows).filter(|&i| bit(&both, i)).count() as u64);
        assert_eq!(both[words], left[words]);
    }
}
