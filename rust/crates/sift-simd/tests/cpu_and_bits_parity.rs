use sift_abi::{
    SIFT_CPU_AVX2, SIFT_CPU_BMI2, SIFT_CPU_BMI2_FAST, SIFT_CPU_POPCNT, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512,
    SIFT_SIMD_SCALAR, SiftRsCpu,
};
use sift_simd::bits;
use sift_simd::cpu::{self, CpuState, SimdMode, detect_cpu, is_amd_slow_pdep, rebind, rebind_mode};
use sift_simd::{popcount_slice, popcount_u64};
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

fn gen_u64s(len: usize, seed: u64) -> Vec<u64> {
    let mut s = seed;
    (0..len).map(|_| rng_u64(&mut s)).collect()
}

fn gen_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|i| {
            let r = rng_u64(&mut s);
            if i % 3 == 0 { 0 } else { (r & 0xFF) as u8 }
        })
        .collect()
}

#[test]
fn cpu_state_rebind_and_clamp() {
    let st = CpuState::new();
    assert_eq!(st.active_level(), SIFT_SIMD_SCALAR);

    st.rebind(&SiftRsCpu { flags: SIFT_CPU_AVX2, detected: SIFT_SIMD_AVX2, active: SIFT_SIMD_AVX512 });
    let snap = st.snapshot();
    if cfg!(feature = "simd-none") {
        assert_eq!(snap.active, SIFT_SIMD_SCALAR);
        assert_eq!(snap.detected, SIFT_SIMD_SCALAR);
    } else {
        assert_eq!(snap.active, SIFT_SIMD_AVX2);
        assert_eq!(snap.detected, SIFT_SIMD_AVX2);
    }
    assert!(st.has_flag(SIFT_CPU_AVX2));
}

#[test]
fn cpu_mode_parsing_and_amd_slow_pdep() {
    assert_eq!(SimdMode::parse("scalar"), Some(SimdMode::Scalar));
    assert_eq!(SimdMode::parse("sse42"), Some(SimdMode::Sse42));
    assert_eq!(SimdMode::parse("avx2"), Some(SimdMode::Avx2));
    assert_eq!(SimdMode::parse("avx512"), Some(SimdMode::Avx512));
    assert_eq!(SimdMode::parse("neon"), Some(SimdMode::Neon));
    assert_eq!(SimdMode::parse("auto"), Some(SimdMode::Auto));
    assert_eq!(SimdMode::parse("AUTO"), Some(SimdMode::Auto));
    assert_eq!(SimdMode::parse("unknown"), None);

    assert_eq!(SimdMode::Scalar.as_str(), "scalar");
    assert_eq!(SimdMode::Sse42.as_str(), "sse42");

    // AMD Zen 1 / Zen 2: AuthenticAMD, base family 0xF, ext family 0x08 => 0x17
    const AMD_EBX: u32 = 0x6874_7541;
    const AMD_EDX: u32 = 0x6974_6E65;
    const AMD_ECX: u32 = 0x444D_4163;
    let zen2_eax = (0x0Fu32 << 8) | (0x08u32 << 20);
    let zen3_eax = (0x0Fu32 << 8) | (0x0Au32 << 20); // family 0x19
    assert!(is_amd_slow_pdep(AMD_EBX, AMD_ECX, AMD_EDX, zen2_eax));
    assert!(!is_amd_slow_pdep(AMD_EBX, AMD_ECX, AMD_EDX, zen3_eax));
    // Intel vendor should never trigger AMD Zen1/2 slow PDEP
    assert!(!is_amd_slow_pdep(0x756E_6547, 0x6C65_746E, 0x4965_6E69, zen2_eax));

    let det = detect_cpu();
    assert_eq!(det.active, det.detected);
    if cfg!(feature = "simd-none") {
        assert_eq!(det.flags, 0);
        assert_eq!(det.detected, SIFT_SIMD_SCALAR);
    }
}

#[test]
fn popcount_matches_reference() {
    assert_eq!(popcount_u64(0), 0);
    assert_eq!(popcount_u64(u64::MAX), 64);
    assert_eq!(popcount_u64(0x5555_5555_5555_5555), 32);
    assert_eq!(popcount_u64(0x8000_0000_0000_0001), 2);
    assert_eq!(popcount_slice(&[0, 1, 0xFF, 0xFFFF_FFFF_FFFF_FFFF]), 1 + 8 + 64);
}

#[test]
fn bits_logic_and_popcount_parity() {
    let det = detect_cpu();
    for &len in EDGE_LENS {
        let a = gen_u64s(len, 0x1111 + len as u64);
        let b = gen_u64s(len, 0x2222 + len as u64);

        let mut and_sc = vec![0u64; len];
        let mut or_sc = vec![0u64; len];
        let mut andn_sc = vec![0u64; len];
        bits::bits_and_scalar(&mut and_sc, &a, &b);
        bits::bits_or_scalar(&mut or_sc, &a, &b);
        bits::bits_andnot_scalar(&mut andn_sc, &a, &b);
        let cnt_sc = bits::bits_count_scalar(&a);
        let and_cnt_sc = bits::bits_and_count_scalar(&a, &b);
        assert_eq!(bits::bits_count(&a), cnt_sc);
        assert_eq!(bits::bits_and_count(&a, &b), and_cnt_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut and_v = vec![0u64; len];
                let mut or_v = vec![0u64; len];
                let mut andn_v = vec![0u64; len];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2` verified CPU support.
                unsafe {
                    bits::bits_and_avx2(&mut and_v, &a, &b);
                    bits::bits_or_avx2(&mut or_v, &a, &b);
                    bits::bits_andnot_avx2(&mut andn_v, &a, &b);
                    assert_eq!(bits::bits_count_avx2(&a), cnt_sc);
                    assert_eq!(bits::bits_and_count_avx2(&a, &b), and_cnt_sc);
                }
                assert_eq!(and_v, and_sc, "bits_and avx2 len={len}");
                assert_eq!(or_v, or_sc, "bits_or avx2 len={len}");
                assert_eq!(andn_v, andn_sc, "bits_andnot avx2 len={len}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut and_v = vec![0u64; len];
                let mut or_v = vec![0u64; len];
                let mut andn_v = vec![0u64; len];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512` verified CPU support.
                unsafe {
                    bits::bits_and_avx512(&mut and_v, &a, &b);
                    bits::bits_or_avx512(&mut or_v, &a, &b);
                    bits::bits_andnot_avx512(&mut andn_v, &a, &b);
                    assert_eq!(bits::bits_count_avx512(&a), cnt_sc);
                    assert_eq!(bits::bits_and_count_avx512(&a, &b), and_cnt_sc);
                }
                assert_eq!(and_v, and_sc, "bits_and avx512 len={len}");
                assert_eq!(or_v, or_sc, "bits_or avx512 len={len}");
                assert_eq!(andn_v, andn_sc, "bits_andnot avx512 len={len}");
            }
        }
        let _ = det;
    }
}

#[test]
fn bits_conversion_and_sel_parity() {
    let det = detect_cpu();
    for &n in EDGE_LENS {
        let nw = n.div_ceil(64);
        let mut bm = gen_u64s(nw, 0x3333 + n as u64);
        if nw >= 2 {
            bm[0] = u64::MAX; // test all-ones fast path
            bm[1] = 0x0001_0000_0000_0010; // test sparse <= 4 bits fast path
        }

        let mut idx_sc = vec![0u32; nw * 64];
        let n_idx_sc = bits::bits_to_idx_scalar(&bm, 100, &mut idx_sc);
        let mut idx_disp = vec![0u32; nw * 64];
        assert_eq!(bits::bits_to_idx(&bm, 100, &mut idx_disp), n_idx_sc);
        assert_eq!(idx_disp[..n_idx_sc], idx_sc[..n_idx_sc]);

        let mut flags_sc = vec![0xAAu8; n];
        bits::bits_to_flags_scalar(&bm, n, &mut flags_sc);

        let raw_flags = gen_bytes(n, 0x4444 + n as u64);
        let mut packed_sc = vec![0xFFu8; n.div_ceil(8)];
        let mut packed_inv_sc = vec![0xFFu8; n.div_ceil(8)];
        bits::bytes_to_bits_scalar(&raw_flags, false, &mut packed_sc);
        bits::bytes_to_bits_scalar(&raw_flags, true, &mut packed_inv_sc);
        let nz_sc = bits::count_nonzero_u8_scalar(&raw_flags);
        assert_eq!(bits::count_nonzero_u8(&raw_flags), nz_sc);

        let mut sel_sc = vec![0u16; n];
        let n_sel_sc = bits::mask_to_sel16_scalar(&mut sel_sc, &bm, n as u16);
        let mut sel_disp = vec![0u16; n];
        assert_eq!(bits::mask_to_sel16(&mut sel_disp, &bm, n as u16), n_sel_sc);
        assert_eq!(sel_disp[..usize::from(n_sel_sc)], sel_sc[..usize::from(n_sel_sc)]);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            if det.detected >= SIFT_SIMD_AVX2 {
                let mut idx_v = vec![0u32; nw * 64];
                let mut flags_v = vec![0xAAu8; n];
                let mut packed_v = vec![0xFFu8; n.div_ceil(8)];
                let mut packed_inv_v = vec![0xFFu8; n.div_ceil(8)];
                let mut sel_v = vec![0u16; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX2` verified CPU support.
                let (n_idx_v, nz_v, n_sel_v) = unsafe {
                    let ni = bits::bits_to_idx_avx2(&bm, 100, &mut idx_v);
                    bits::bits_to_flags_avx2(&bm, n, &mut flags_v);
                    bits::bytes_to_bits_avx2(&raw_flags, false, &mut packed_v);
                    bits::bytes_to_bits_avx2(&raw_flags, true, &mut packed_inv_v);
                    let nz = bits::count_nonzero_u8_avx2(&raw_flags);
                    let ns = bits::mask_to_sel16_avx2(&mut sel_v, &bm, n as u16);
                    (ni, nz, ns)
                };
                assert_eq!(n_idx_v, n_idx_sc, "bits_to_idx count n={n}");
                assert_eq!(idx_v[..n_idx_v], idx_sc[..n_idx_sc], "bits_to_idx n={n}");
                assert_eq!(flags_v, flags_sc, "bits_to_flags n={n}");
                assert_eq!(packed_v, packed_sc, "bytes_to_bits n={n}");
                assert_eq!(packed_inv_v, packed_inv_sc, "bytes_to_bits inv n={n}");
                assert_eq!(nz_v, nz_sc, "count_nonzero_u8 n={n}");
                assert_eq!(n_sel_v, n_sel_sc, "mask_to_sel16 count n={n}");
                assert_eq!(sel_v[..usize::from(n_sel_v)], sel_sc[..usize::from(n_sel_sc)], "mask_to_sel16 n={n}");
            }
            if det.detected >= SIFT_SIMD_AVX512 {
                let mut idx_v = vec![0u32; nw * 64];
                let mut flags_v = vec![0xAAu8; n];
                let mut packed_v = vec![0xFFu8; n.div_ceil(8)];
                let mut packed_inv_v = vec![0xFFu8; n.div_ceil(8)];
                let mut sel_v = vec![0u16; n];
                // SAFETY: `det.detected >= SIFT_SIMD_AVX512` verified CPU support.
                let (n_idx_v, nz_v, n_sel_v) = unsafe {
                    let ni = bits::bits_to_idx_avx512(&bm, 100, &mut idx_v);
                    bits::bits_to_flags_avx512(&bm, n, &mut flags_v);
                    bits::bytes_to_bits_avx512(&raw_flags, false, &mut packed_v);
                    bits::bytes_to_bits_avx512(&raw_flags, true, &mut packed_inv_v);
                    let nz = bits::count_nonzero_u8_avx512(&raw_flags);
                    let ns = bits::mask_to_sel16_avx512(&mut sel_v, &bm, n as u16);
                    (ni, nz, ns)
                };
                assert_eq!(n_idx_v, n_idx_sc);
                assert_eq!(idx_v[..n_idx_v], idx_sc[..n_idx_sc]);
                assert_eq!(flags_v, flags_sc);
                assert_eq!(packed_v, packed_sc);
                assert_eq!(packed_inv_v, packed_inv_sc);
                assert_eq!(nz_v, nz_sc);
                assert_eq!(n_sel_v, n_sel_sc);
                assert_eq!(sel_v[..usize::from(n_sel_v)], sel_sc[..usize::from(n_sel_sc)]);
            }
        }
        let _ = det;
    }
}

#[test]
fn bitscatter_valid_parity_and_dynamic_rebind() {
    let _guard = match REBIND_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let det = detect_cpu();

    for &nrows in EDGE_LENS {
        let nw = nrows.div_ceil(64);
        let mut valid = gen_u64s(nw, 0x5555 + nrows as u64);
        if nw >= 3 {
            valid[0] = u64::MAX;
            valid[1] = 0;
        }
        let dense = gen_u64s(nw + 1, 0x6666 + nrows as u64);

        let mut row_sc = vec![0xDEAD_BEEF; nw];
        bits::bitscatter_valid_scalar(&mut row_sc, &dense, &valid, nrows as u32);

        // Dynamic rebind: Scalar vs Auto vs AVX2 without BMI2_FAST (Zen1/2 emulation)
        rebind_mode(SimdMode::Scalar);
        let mut row_dyn_sc = vec![0xDEAD_BEEF; nw];
        bits::bitscatter_valid(&mut row_dyn_sc, &dense, &valid, nrows as u32);
        assert_eq!(row_dyn_sc, row_sc);

        rebind_mode(SimdMode::Auto);
        let mut row_dyn_auto = vec![0xDEAD_BEEF; nw];
        bits::bitscatter_valid(&mut row_dyn_auto, &dense, &valid, nrows as u32);
        assert_eq!(row_dyn_auto, row_sc, "bitscatter auto nrows={nrows}");

        // Emulate Zen1/2 slow PDEP (BMI2 set, BMI2_FAST clear)
        let slow_pdep_cpu = SiftRsCpu {
            flags: (det.flags & !SIFT_CPU_BMI2_FAST) | (det.flags & (SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT)),
            detected: det.detected,
            active: det.detected,
        };
        rebind(&slow_pdep_cpu);
        assert!(!cpu::cpu_state().use_avx2_bmi2_fast());
        let mut row_slow = vec![0xDEAD_BEEF; nw];
        bits::bitscatter_valid(&mut row_slow, &dense, &valid, nrows as u32);
        assert_eq!(row_slow, row_sc);

        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        if det.detected >= SIFT_SIMD_AVX2 && (det.flags & SIFT_CPU_BMI2_FAST) != 0 {
            let mut row_avx2 = vec![0xDEAD_BEEF; nw];
            // SAFETY: CPU supports AVX2 + fast BMI2.
            unsafe {
                bits::bitscatter_valid_avx2(&mut row_avx2, &dense, &valid, nrows as u32);
            }
            assert_eq!(row_avx2, row_sc, "bitscatter avx2 nrows={nrows}");
        }
    }

    // Restore global state
    rebind_mode(SimdMode::Auto);
}

#[test]
fn bits_small_unaligned_and_extreme_parity() {
    let a_raw = gen_u64s(132, 0xA11A);
    let b_raw = gen_u64s(132, 0xB22B);
    let f_raw = gen_bytes(132, 0xC33C);
    for len in 0..=130usize {
        let a = &a_raw[1..1 + len];
        let b = &b_raw[1..1 + len];
        let (mut d_sc, mut d_v) = (vec![0u64; len], vec![0u64; len]);
        bits::bits_and_scalar(&mut d_sc, a, b);
        bits::bits_and(&mut d_v, a, b);
        assert_eq!(d_v, d_sc, "and len={len}");
        bits::bits_or_scalar(&mut d_sc, a, b);
        bits::bits_or(&mut d_v, a, b);
        assert_eq!(d_v, d_sc, "or len={len}");
        bits::bits_andnot_scalar(&mut d_sc, a, b);
        bits::bits_andnot(&mut d_v, a, b);
        assert_eq!(d_v, d_sc, "andnot len={len}");
        assert_eq!(bits::bits_count(a), bits::bits_count_scalar(a), "count len={len}");
        assert_eq!(bits::bits_and_count(a, b), bits::bits_and_count_scalar(a, b), "and_count len={len}");

        let f = &f_raw[1..1 + len];
        assert_eq!(bits::count_nonzero_u8(f), bits::count_nonzero_u8_scalar(f), "nz len={len}");
        let nw = len.div_ceil(64);
        let bm = &a_raw[1..1 + nw];
        let (mut i_sc, mut i_v) = (vec![0u32; nw * 64], vec![0u32; nw * 64]);
        let n_sc = bits::bits_to_idx_scalar(bm, u32::MAX - 5, &mut i_sc);
        let n_v = bits::bits_to_idx(bm, u32::MAX - 5, &mut i_v);
        assert_eq!((n_v, &i_v[..n_v]), (n_sc, &i_sc[..n_sc]), "idx len={len}");

        let (mut s_sc, mut s_v) = (vec![0u16; len], vec![0u16; len]);
        let ns_sc = bits::mask_to_sel16_scalar(&mut s_sc, bm, len as u16);
        let ns_v = bits::mask_to_sel16(&mut s_v, bm, len as u16);
        assert_eq!((ns_v, &s_v[..ns_v as usize]), (ns_sc, &s_sc[..ns_sc as usize]), "sel len={len}");
    }
    for word in [0u64, 1, 1 << 63, 0x0101_0101_0101_0101, 0x5555_5555_5555_5555, u64::MAX] {
        let bm = [word; 3];
        for cap in [0usize, 1, 7, 63, 64, 192] {
            let (mut i_sc, mut i_v) = (vec![0u32; cap], vec![0u32; cap]);
            let (n_sc, n_v) = (bits::bits_to_idx_scalar(&bm, 0, &mut i_sc), bits::bits_to_idx(&bm, 0, &mut i_v));
            assert_eq!((n_v, &i_v[..n_v]), (n_sc, &i_sc[..n_sc]), "idx word={word:#x} cap={cap}");
            let (mut s_sc, mut s_v) = (vec![0u16; cap], vec![0u16; cap]);
            let (ns_sc, ns_v) =
                (bits::mask_to_sel16_scalar(&mut s_sc, &bm, 192), bits::mask_to_sel16(&mut s_v, &bm, 192));
            assert_eq!((ns_v, &s_v[..ns_v as usize]), (ns_sc, &s_sc[..ns_sc as usize]), "sel word={word:#x} cap={cap}");
        }
    }
}
