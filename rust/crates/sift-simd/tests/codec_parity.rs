#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
use sift_simd::codec;
use sift_simd::cpu::{SimdMode, detect_cpu, rebind_mode};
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
fn for_i64_and_sel_parity() {
    let det = detect_cpu();
    for &n in EDGE_LENS {
        let mut s = 0xA001 + n as u64;
        let u8s: Vec<u8> = (0..n).map(|_| rng_u64(&mut s) as u8).collect();
        let u16s: Vec<u16> = (0..n).map(|_| rng_u64(&mut s) as u16).collect();
        let u32s: Vec<u32> = (0..n).map(|_| rng_u64(&mut s) as u32).collect();
        let u64s: Vec<u64> = (0..n).map(|_| rng_u64(&mut s)).collect();
        let idx: Vec<u32> =
            if n == 0 { Vec::new() } else { (0..n).map(|_| (rng_u64(&mut s) as usize % n) as u32).collect() };
        let base = -1_000_000_000_000i64;

        let mut d8_sc = vec![0i64; n];
        let mut d16_sc = vec![0i64; n];
        let mut d32_sc = vec![0i64; n];
        let mut d64_sc = vec![0i64; n];
        let mut sel64_sc = vec![0i64; n];
        codec::for_i64_u8_scalar(&u8s, base, &mut d8_sc);
        codec::for_i64_u16_scalar(&u16s, base, &mut d16_sc);
        codec::for_i64_u32_scalar(&u32s, base, &mut d32_sc);
        codec::for_i64_u64_scalar(&u64s, base, &mut d64_sc);
        codec::for_i64_sel_u64_scalar(&u64s, &idx, base, &mut sel64_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut d8 = vec![0i64; n];
                let mut d16 = vec![0i64; n];
                let mut d32 = vec![0i64; n];
                let mut d64 = vec![0i64; n];
                let mut sel64 = vec![0i64; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                unsafe {
                    codec::for_i64_u8_avx2(&u8s, base, &mut d8);
                    codec::for_i64_u16_avx2(&u16s, base, &mut d16);
                    codec::for_i64_u32_avx2(&u32s, base, &mut d32);
                    codec::for_i64_u64_avx2(&u64s, base, &mut d64);
                    codec::for_i64_sel_u64_avx2(&u64s, &idx, base, &mut sel64);
                }
                assert_eq!(d8, d8_sc);
                assert_eq!(d16, d16_sc);
                assert_eq!(d32, d32_sc);
                assert_eq!(d64, d64_sc);
                assert_eq!(sel64, sel64_sc);
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut d8 = vec![0i64; n];
                let mut d16 = vec![0i64; n];
                let mut d32 = vec![0i64; n];
                let mut d64 = vec![0i64; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                unsafe {
                    codec::for_i64_u8_avx512(&u8s, base, &mut d8);
                    codec::for_i64_u16_avx512(&u16s, base, &mut d16);
                    codec::for_i64_u32_avx512(&u32s, base, &mut d32);
                    codec::for_i64_u64_avx512(&u64s, base, &mut d64);
                }
                assert_eq!(d8, d8_sc);
                assert_eq!(d16, d16_sc);
                assert_eq!(d32, d32_sc);
                assert_eq!(d64, d64_sc);
            }
        }
        let _ = det;
    }
}

#[test]
fn pack32_unpack32_roundtrip_and_parity() {
    let det = detect_cpu();
    for width in [0u32, 1, 2, 5, 7, 8, 11, 16, 23, 31, 32] {
        let mask = if width >= 32 {
            u32::MAX
        } else if width == 0 {
            0
        } else {
            (1u32 << width) - 1
        };
        for &rows in &[0u32, 1, 2, 7, 15, 16, 31, 32, 33, 65] {
            let mut s = 0xB000 + u64::from(width) * 1000 + u64::from(rows);
            let vals: Vec<u32> = (0..(rows as usize * 32)).map(|_| (rng_u64(&mut s) as u32) & mask).collect();
            let base = 42_000u32;
            let plen = codec::packed_u32_len(rows, width);

            let mut packed_sc = vec![0xDEAD_BEEFu32; plen];
            codec::pack32_scalar(&vals, width, rows, &mut packed_sc);
            let mut unpacked_sc = vec![0u32; vals.len()];
            codec::unpack32_scalar(&packed_sc, width, rows, base, &mut unpacked_sc);
            for (i, &v) in vals.iter().enumerate() {
                assert_eq!(unpacked_sc[i], base.wrapping_add(v));
            }

            #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
            {
                if det.detected >= SIFT_SIMD_AVX2 {
                    let mut packed_v = vec![0xDEAD_BEEFu32; plen];
                    let mut unpacked_v = vec![0u32; vals.len()];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                    unsafe {
                        codec::pack32_avx2(&vals, width, rows, &mut packed_v);
                        codec::unpack32_avx2(&packed_v, width, rows, base, &mut unpacked_v);
                    }
                    assert_eq!(packed_v, packed_sc, "pack32 avx2 w={width} rows={rows}");
                    assert_eq!(unpacked_v, unpacked_sc, "unpack32 avx2 w={width} rows={rows}");
                }
                if det.detected >= SIFT_SIMD_AVX512 {
                    let mut packed_v = vec![0xDEAD_BEEFu32; plen];
                    let mut unpacked_v = vec![0u32; vals.len()];
                    // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                    unsafe {
                        codec::pack32_avx512(&vals, width, rows, &mut packed_v);
                        codec::unpack32_avx512(&packed_v, width, rows, base, &mut unpacked_v);
                    }
                    assert_eq!(packed_v, packed_sc);
                    assert_eq!(unpacked_v, unpacked_sc);
                }
            }
            let _ = det;
        }
    }
}

#[test]
fn prefix_max_stats_delta_parity() {
    let det = detect_cpu();
    for &n in EDGE_LENS {
        let mut s = 0xC000 + n as u64;
        let a32: Vec<u32> = (0..n).map(|_| (rng_u64(&mut s) & 0xFFFF) as u32).collect();
        let v64: Vec<i64> = (0..n)
            .map(|i| {
                if i % 7 == 0 && i > 0 {
                    // Create repeated runs
                    ((rng_u64(&mut s) as i64) >> 50) & !7
                } else {
                    (rng_u64(&mut s) as i64) >> 32
                }
            })
            .collect();

        let mut p32_sc = vec![0u32; n];
        let mut p64_sc = vec![0i64; n];
        codec::prefix32_scalar(&a32, &mut p32_sc, 12345, 7);
        codec::prefix64_scalar(&a32, &mut p64_sc, -999_999, -5);
        let max_sc = codec::max32_scalar(&a32);
        assert_eq!(codec::max32(&a32), max_sc);
        let st_sc = codec::i64_stats_delta_scalar(&v64);
        let mut sb_sc = vec![0u32; n];
        let mut du_sc = vec![0u32; n];
        codec::sub_base_u32_scalar(&v64, st_sc.min, &mut sb_sc);
        codec::delta_u32_scalar(&v64, st_sc.dmin, &mut du_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut p32_v = vec![0u32; n];
                let mut p64_v = vec![0i64; n];
                let mut sb_v = vec![0u32; n];
                let mut du_v = vec![0u32; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let (max_v, st_v) = unsafe {
                    codec::prefix32_avx2(&a32, &mut p32_v, 12345, 7);
                    codec::prefix64_avx2(&a32, &mut p64_v, -999_999, -5);
                    let mx = codec::max32_avx2(&a32);
                    let st = codec::i64_stats_delta_avx2(&v64);
                    codec::sub_base_u32_avx2(&v64, st_sc.min, &mut sb_v);
                    codec::delta_u32_avx2(&v64, st_sc.dmin, &mut du_v);
                    (mx, st)
                };
                assert_eq!(p32_v, p32_sc, "prefix32 n={n}");
                assert_eq!(p64_v, p64_sc, "prefix64 n={n}");
                assert_eq!(max_v, max_sc, "max32 n={n}");
                assert_eq!(st_v, st_sc, "i64_stats_delta n={n}");
                assert_eq!(sb_v, sb_sc, "sub_base_u32 n={n}");
                assert_eq!(du_v, du_sc, "delta_u32 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                assert_eq!(unsafe { codec::max32_avx512(&a32) }, max_sc);
            }
        }
        let _ = det;
    }
}

#[test]
fn bss_alprd_and_alp_keys_parity() {
    let det = detect_cpu();
    let specials: [f64; 8] = [
        -f64::INFINITY,
        -12345.6789,
        -0.0,
        0.0,
        f64::MIN_POSITIVE,
        12345.6789,
        f64::INFINITY,
        f64::from_bits(0x7FF8_0000_0000_1234),
    ];

    for &n in EDGE_LENS {
        let mut s = 0xD000 + n as u64;
        let vals: Vec<f64> =
            (0..n).map(|i| if i < specials.len() { specials[i] } else { f64::from_bits(rng_u64(&mut s)) }).collect();

        // BSS encode / decode roundtrip and parity
        let mut planes_sc = vec![0u8; n * 8];
        codec::bss_encode_f8_scalar(&vals, &mut planes_sc);
        let mut dec_sc = vec![0.0f64; n];
        codec::bss_decode_f8_scalar(&planes_sc, n, 0, &mut dec_sc);
        for i in 0..n {
            assert_eq!(dec_sc[i].to_bits(), vals[i].to_bits());
        }

        // ALP f8_from_keys parity
        let mut keys_sc: Vec<i64> = vals.iter().map(|&v| codec::f8_to_key(v)).collect();
        let orig_keys = keys_sc.clone();
        codec::alp_f8_from_keys_scalar(&mut keys_sc);
        for i in 0..n {
            if !vals[i].is_nan() {
                assert_eq!(keys_sc[i] as u64, vals[i].to_bits());
            }
        }

        // ALP-RD decode parity (lb=12, tz=4 => rb=48, nd=6)
        let dict: [u16; 8] = [0x400, 0x401, 0xBFF, 0x3FF, 0x000, 0x7FF, 0, 0];
        let nd = 6u8;
        let rb = 48u8;
        let tz = 4u8;
        let mut codes = vec![0u8; (n * 3).div_ceil(8) + 8];
        let mut rights = vec![0u8; (n * usize::from(rb)).div_ceil(8) + 8];
        for i in 0..n {
            let code = rng_u64(&mut s) % u64::from(nd);
            let cbit = i * 3;
            let cbyte = cbit >> 3;
            let shifted = code << (cbit & 7);
            codes[cbyte] |= shifted as u8;
            codes[cbyte + 1] |= (shifted >> 8) as u8;

            let rval = rng_u64(&mut s) & ((1u64 << rb) - 1);
            let rbit = i * usize::from(rb);
            let rbyte = rbit >> 3;
            let mut cur = [0u8; 8];
            cur.copy_from_slice(&rights[rbyte..rbyte + 8]);
            let merged = u64::from_le_bytes(cur) | (rval << (rbit & 7));
            rights[rbyte..rbyte + 8].copy_from_slice(&merged.to_le_bytes());
        }
        let mut rd_sc = vec![0.0f64; n];
        assert!(codec::alprd_decode_f8_scalar(&codes, &rights, &dict, nd, rb, tz, 0, &mut rd_sc));

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut planes_v = vec![0u8; n * 8];
                let mut dec_v = vec![0.0f64; n];
                let mut keys_v = orig_keys.clone();
                let mut rd_v = vec![0.0f64; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                let ok = unsafe {
                    codec::bss_encode_f8_avx2(&vals, &mut planes_v);
                    codec::bss_decode_f8_avx2(&planes_v, n, 0, &mut dec_v);
                    codec::alp_f8_from_keys_avx2(&mut keys_v);
                    codec::alprd_decode_f8_avx2(&codes, &rights, &dict, nd, rb, tz, 0, &mut rd_v)
                };
                assert!(ok);
                assert_eq!(planes_v, planes_sc, "bss_encode n={n}");
                for i in 0..n {
                    assert_eq!(dec_v[i].to_bits(), dec_sc[i].to_bits(), "bss_decode n={n}");
                    assert_eq!(rd_v[i].to_bits(), rd_sc[i].to_bits(), "alprd n={n}");
                }
                assert_eq!(keys_v, keys_sc, "alp_f8_from_keys n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut keys_v = orig_keys.clone();
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                unsafe {
                    codec::alp_f8_from_keys_avx512(&mut keys_v);
                }
                assert_eq!(keys_v, keys_sc);
            }
        }
        let _ = (det, orig_keys);
    }

    // Invalid dictionary code must return false on both scalar and AVX2
    let dict = [0u16; 8];
    let bad_codes = [0xFFu8; 16];
    let rights = [0u8; 64];
    let mut out = [0.0f64; 16];
    assert!(!codec::alprd_decode_f8_scalar(&bad_codes, &rights, &dict, 3, 16, 0, 0, &mut out));
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if det.detected >= SIFT_SIMD_AVX2 {
        // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
        assert!(!unsafe { codec::alprd_decode_f8_avx2(&bad_codes, &rights, &dict, 3, 16, 0, 0, &mut out) });
    }
}

#[test]
fn range_lut_and_zone_parity() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();

    for &n in EDGE_LENS {
        let nw = n.div_ceil(64);
        let mut s = 0xE000 + n as u64;
        let a8: Vec<u8> = (0..n).map(|_| rng_u64(&mut s) as u8).collect();
        let a16: Vec<u16> = (0..n).map(|_| rng_u64(&mut s) as u16).collect();
        let a32: Vec<u32> = (0..n).map(|_| rng_u64(&mut s) as u32).collect();
        let a64: Vec<u64> = (0..n).map(|_| rng_u64(&mut s)).collect();
        let lut_idx: Vec<u32> = (0..n).map(|_| (rng_u64(&mut s) % 512) as u32).collect();
        let lutbits: Vec<u64> = (0..8).map(|_| rng_u64(&mut s)).collect();
        let mn: Vec<i64> = (0..n).map(|_| (rng_u64(&mut s) as i64) >> 48).collect();
        let mx: Vec<i64> = mn.iter().map(|&v| v + ((rng_u64(&mut s) & 63) as i64)).collect();
        let nvals: Vec<u32> = (0..n).map(|_| (rng_u64(&mut s) & 7) as u32).collect();
        let nnull: Vec<u32> =
            nvals.iter().enumerate().map(|(i, &v)| if i % 3 == 0 { v } else { v.saturating_sub(1) }).collect();

        let mut b8_sc = vec![0u64; nw];
        let mut b16_sc = vec![0u64; nw];
        let mut b32_sc = vec![0u64; nw];
        let mut b64_sc = vec![0u64; nw];
        let mut blut_sc = vec![0u64; nw];
        let mut zr_sc = vec![0u64; nw];
        let mut zn_sc = vec![u64::MAX; nw];

        codec::range_u8_scalar(&a8, 200, 100, &mut b8_sc);
        codec::range_u16_scalar(&a16, 40_000, 30_000, &mut b16_sc);
        codec::range_u32_scalar(&a32, 0x8000_0000, 0x4000_0000, &mut b32_sc);
        codec::range_u64_scalar(&a64, 1u64 << 62, 1u64 << 63, &mut b64_sc);
        codec::lut_u32_scalar(&lut_idx, &lutbits, &mut blut_sc);
        codec::zone_range_scalar(&mn, &mx, -50, 50, &mut zr_sc);
        codec::zone_notnull_scalar(&nnull, &nvals, &mut zn_sc);

        // Verify dynamic rebind Scalar vs Auto
        rebind_mode(SimdMode::Scalar);
        let mut b32_dyn_sc = vec![0u64; nw];
        codec::range_u32(&a32, 0x8000_0000, 0x4000_0000, &mut b32_dyn_sc);
        assert_eq!(b32_dyn_sc, b32_sc);

        rebind_mode(SimdMode::Auto);
        let mut b32_dyn_auto = vec![0u64; nw];
        codec::range_u32(&a32, 0x8000_0000, 0x4000_0000, &mut b32_dyn_auto);
        assert_eq!(b32_dyn_auto, b32_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut b8 = vec![0u64; nw];
                let mut b16 = vec![0u64; nw];
                let mut b32 = vec![0u64; nw];
                let mut b64 = vec![0u64; nw];
                let mut blut = vec![0u64; nw];
                let mut zr = vec![0u64; nw];
                let mut zn = vec![u64::MAX; nw];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2`.
                unsafe {
                    codec::range_u8_avx2(&a8, 200, 100, &mut b8);
                    codec::range_u16_avx2(&a16, 40_000, 30_000, &mut b16);
                    codec::range_u32_avx2(&a32, 0x8000_0000, 0x4000_0000, &mut b32);
                    codec::range_u64_avx2(&a64, 1u64 << 62, 1u64 << 63, &mut b64);
                    codec::lut_u32_avx2(&lut_idx, &lutbits, &mut blut);
                    codec::zone_range_avx2(&mn, &mx, -50, 50, &mut zr);
                    codec::zone_notnull_avx2(&nnull, &nvals, &mut zn);
                }
                assert_eq!(b8, b8_sc, "range_u8 n={n}");
                assert_eq!(b16, b16_sc, "range_u16 n={n}");
                assert_eq!(b32, b32_sc, "range_u32 n={n}");
                assert_eq!(b64, b64_sc, "range_u64 n={n}");
                assert_eq!(blut, blut_sc, "lut_u32 n={n}");
                assert_eq!(zr, zr_sc, "zone_range n={n}");
                assert_eq!(zn, zn_sc, "zone_notnull n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut b8 = vec![0u64; nw];
                let mut b16 = vec![0u64; nw];
                let mut b32 = vec![0u64; nw];
                let mut b64 = vec![0u64; nw];
                let mut zr = vec![0u64; nw];
                let mut zn = vec![u64::MAX; nw];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512`.
                unsafe {
                    codec::range_u8_avx512(&a8, 200, 100, &mut b8);
                    codec::range_u16_avx512(&a16, 40_000, 30_000, &mut b16);
                    codec::range_u32_avx512(&a32, 0x8000_0000, 0x4000_0000, &mut b32);
                    codec::range_u64_avx512(&a64, 1u64 << 62, 1u64 << 63, &mut b64);
                    codec::zone_range_avx512(&mn, &mx, -50, 50, &mut zr);
                    codec::zone_notnull_avx512(&nnull, &nvals, &mut zn);
                }
                assert_eq!(b8, b8_sc);
                assert_eq!(b16, b16_sc);
                assert_eq!(b32, b32_sc);
                assert_eq!(b64, b64_sc);
                assert_eq!(zr, zr_sc);
                assert_eq!(zn, zn_sc);
            }
        }
        let _ = det;
    }
    rebind_mode(SimdMode::Auto);
}

#[test]
fn zone_set_keeps_zones_that_share_a_bit_with_the_probe() {
    let _guard = REBIND_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    for n in [0usize, 1, 2, 63, 64, 65, 127, 200, 1025] {
        let sets: Vec<[u64; 4]> = (0..n)
            .map(|_| core::array::from_fn(|_| rng_u64(&mut rng) & rng_u64(&mut rng) & rng_u64(&mut rng)))
            .collect();
        let probe = core::array::from_fn(|_| rng_u64(&mut rng) & rng_u64(&mut rng) & rng_u64(&mut rng));
        let before: Vec<u64> = (0..n.div_ceil(64) + 1).map(|_| rng_u64(&mut rng)).collect();
        let mut want = before.clone();
        for (i, set) in sets.iter().enumerate() {
            if set.iter().zip(&probe).all(|(a, b)| a & b == 0) {
                want[i / 64] &= !(1 << (i % 64));
            }
        }
        for mode in [SimdMode::Scalar, SimdMode::Auto] {
            rebind_mode(mode);
            let mut keep = before.clone();
            codec::zone_set(&sets, &probe, &mut keep);
            assert_eq!(keep, want, "n={n}");
        }
    }
    rebind_mode(SimdMode::Auto);
}

#[test]
fn hpack_range_bitmap_and_set_parity() {
    let mut rng = 0xCAFE_BABE_1234_5678u64;
    let unpack_one = |p: &[u8], bits: u32, idx: usize| -> u32 {
        let bp = idx * bits as usize;
        let mut buf = [0u8; 8];
        let byte = bp >> 3;
        let avail = p.len().saturating_sub(byte).min(8);
        buf[..avail].copy_from_slice(&p[byte..byte + avail]);
        let mask = if bits == 32 { u64::MAX } else { (1u64 << bits) - 1 };
        ((u64::from_le_bytes(buf) >> (bp & 7)) & mask) as u32
    };
    let bm: Vec<u64> = (0..16).map(|_| rng_u64(&mut rng)).collect();
    for bits in 1..=32u32 {
        for &n in &[0usize, 1, 63, 64, 128, 192, 260] {
            let total = (n * bits as usize).div_ceil(8);
            let raw: Vec<u8> = (0..total + 1).map(|_| rng_u64(&mut rng) as u8).collect();
            let packed = &raw[1..1 + total];
            let nw = n.div_ceil(64);
            let mask = if bits == 32 { u32::MAX } else { (1u32 << bits) - 1 };
            let a = (rng_u64(&mut rng) as u32) & mask;
            let span = (rng_u64(&mut rng) as u32) & (mask >> 1);

            let mut out = vec![0u64; nw];
            let done = codec::hpack_range(packed, bits, n as u32, a, span, &mut out);
            assert_eq!(done % 64, 0);
            for i in 0..done as usize {
                let v = unpack_one(packed, bits, i);
                let want = v.wrapping_sub(a) <= span;
                assert_eq!((out[i / 64] >> (i % 64)) & 1 != 0, want, "range b={bits} n={n} i={i}");
            }

            let lim = ((bm.len() * 64) as u64).min(u64::from(mask));
            out.fill(0);
            let done = codec::hpack_bitmap(packed, bits, n as u32, &bm, lim + 100, &mut out);
            for i in 0..done as usize {
                let v = unpack_one(packed, bits, i) as usize;
                let want = v < bm.len() * 64 && ((bm[v >> 6] >> (v & 63)) & 1 != 0);
                assert_eq!((out[i / 64] >> (i % 64)) & 1 != 0, want, "bitmap b={bits} n={n} i={i}");
            }

            let vals: Vec<u32> = (0..7).map(|_| (rng_u64(&mut rng) as u32) & mask).collect();
            out.fill(0);
            let done = codec::hpack_set(packed, bits, n as u32, &vals, &mut out);
            for i in 0..done as usize {
                let v = unpack_one(packed, bits, i);
                assert_eq!((out[i / 64] >> (i % 64)) & 1 != 0, vals.contains(&v), "set b={bits} n={n} i={i}");
            }
        }
    }
    // Edge cases: empty bitmap, 0/17 vals, invalid bit widths.
    let mut out = [0u64; 4];
    let raw = [0xAAu8; 256];
    assert_eq!(codec::hpack_range(&raw, 0, 256, 0, 1, &mut out), 0);
    assert_eq!(codec::hpack_range(&raw, 33, 256, 0, 1, &mut out), 0);
    assert_eq!(codec::hpack_set(&raw, 8, 256, &[], &mut out), 0);
    assert_eq!(codec::hpack_set(&raw, 8, 256, &[0u32; 17], &mut out), 0);
    let done = codec::hpack_bitmap(&raw, 8, 256, &[], 100, &mut out);
    assert_eq!(&out[..(done / 64) as usize], &vec![0u64; (done / 64) as usize][..]);
}
