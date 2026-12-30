use sift_f2_cube::shape::{ext_add_one2_raw, ext_merge2_raw};
use std::hint::black_box;
use std::time::Instant;

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_i64(&mut self) -> i64 {
        self.next_u64() as i64
    }
}

fn assert_add_one_matches_merge(is_float: bool, seq: &[i64]) {
    let (mut a_min, mut a_max, mut a_mc, mut a_xc, mut a_m2, mut a_x2) = (0, 0, 0, 0, 0, 0);
    let (mut b_min, mut b_max, mut b_mc, mut b_xc, mut b_m2, mut b_x2) = (0, 0, 0, 0, 0, 0);
    for (idx, &v) in seq.iter().enumerate() {
        let first = idx == 0;
        ext_add_one2_raw(
            is_float, first, v, &mut a_min, &mut a_max, &mut a_mc, &mut a_xc, &mut a_m2, &mut a_x2,
        );
        ext_merge2_raw(
            is_float, !first, true, &mut b_min, &mut b_max, &mut b_mc, &mut b_xc, &mut b_m2,
            &mut b_x2, v, v, 1, 1, 0, 0,
        );
        assert_eq!(
            (a_min, a_max, a_mc, a_xc, a_m2, a_x2),
            (b_min, b_max, b_mc, b_xc, b_m2, b_x2),
            "mismatch at idx={idx} v={v:#x} is_float={is_float}"
        );
    }
}

#[test]
fn ext_add_one2_raw_matches_merge2_raw() {
    let int_seqs: &[&[i64]] = &[
        &[10, 10, 10, 12, 12, 11, 11, 9, 9, 100, 100, 50],
        &[100, 99, 98, 97, 98, 99, 100],
        &[0, 1, 2, 3, 2, 1, 0, -1, -2],
        &[i64::MIN, i64::MAX, 0, i64::MIN + 1, i64::MAX - 1, i64::MIN],
        &[0, 0x0100_000A, 5, 5, 0],
    ];
    for seq in int_seqs {
        assert_add_one_matches_merge(false, seq);
    }
    let float_vals: &[&[f64]] = &[
        &[1.5, 1.5, 0.5, 3.0, 2.0, 0.5, 3.0, -0.0, 0.0],
        &[
            f64::NEG_INFINITY,
            -1.0,
            0.0,
            1.0,
            f64::INFINITY,
            f64::NAN,
            f64::NAN,
        ],
        &[f64::NAN, 1.0, -1.0, f64::NEG_INFINITY, f64::INFINITY, 0.0],
    ];
    for seq in float_vals {
        let bits: Vec<i64> = seq.iter().map(|&f| f.to_bits() as i64).collect();
        assert_add_one_matches_merge(true, &bits);
    }
}

#[test]
fn ext_add_one2_raw_property_int_sequences() {
    // Monotonic ascending / descending, including overflow-delta steps (> 2^24 - 1).
    let asc: Vec<i64> = (-200..200).collect();
    let desc: Vec<i64> = (-200..200).rev().collect();
    let big_step: Vec<i64> = (0..64).map(|i| i * 0x0100_0010_i64).collect();
    let big_step_rev: Vec<i64> = big_step.iter().copied().rev().collect();
    assert_add_one_matches_merge(false, &asc);
    assert_add_one_matches_merge(false, &desc);
    assert_add_one_matches_merge(false, &big_step);
    assert_add_one_matches_merge(false, &big_step_rev);

    // Tie-heavy sequences exercising u8 runner count saturation (255+).
    let mut tie_heavy = Vec::with_capacity(700);
    tie_heavy.push(10);
    tie_heavy.push(20);
    for _ in 0..300 {
        tie_heavy.push(11);
        tie_heavy.push(19);
    }
    tie_heavy.extend_from_slice(&[15, 14, 16, 10, 20, 9, 21]);
    assert_add_one_matches_merge(false, &tie_heavy);

    // Extreme i64::MIN / i64::MAX boundary combinations.
    let extremes: &[&[i64]] = &[
        &[i64::MIN, i64::MIN, i64::MIN + 1, i64::MIN + 2, i64::MAX],
        &[i64::MAX, i64::MAX, i64::MAX - 1, i64::MAX - 2, i64::MIN],
        &[i64::MIN, i64::MAX, i64::MIN + 1, i64::MAX - 1, 0, -1, 1],
        &[0, i64::MIN, i64::MAX, 0, i64::MIN + 1, i64::MAX - 1, 0],
        &[
            i64::MIN + 5,
            i64::MIN,
            i64::MIN + 2,
            i64::MIN + 2,
            i64::MAX - 5,
            i64::MAX,
        ],
    ];
    for seq in extremes {
        assert_add_one_matches_merge(false, seq);
    }

    // Random sequences: narrow interior-heavy, medium, and full-width i64.
    let mut rng = SplitMix64(0xDEAD_BEEF_CAFE_BABE);
    for seed in 0..64u64 {
        let mut seq = Vec::with_capacity(128);
        match seed % 4 {
            0 => {
                // Interior-heavy in [0, 32]
                for _ in 0..128 {
                    seq.push((rng.next_u64() % 33) as i64);
                }
            }
            1 => {
                // Medium range [-5000, 5000]
                for _ in 0..128 {
                    seq.push((rng.next_u64() % 10_001) as i64 - 5000);
                }
            }
            2 => {
                // Sparse wide range exceeding 24-bit delta
                for _ in 0..128 {
                    seq.push((rng.next_i64() >> 30) * 1_000_000);
                }
            }
            _ => {
                // Full-width i64 including extremes
                for _ in 0..128 {
                    let v = match rng.next_u64() % 16 {
                        0 => i64::MIN,
                        1 => i64::MAX,
                        2 => i64::MIN + 1,
                        3 => i64::MAX - 1,
                        _ => rng.next_i64(),
                    };
                    seq.push(v);
                }
            }
        }
        assert_add_one_matches_merge(false, &seq);
    }
}

#[test]
fn ext_add_one2_raw_property_float_sequences() {
    let specials: &[f64] = &[
        f64::NEG_INFINITY,
        f64::MIN,
        -100.0,
        -1.0,
        -f64::MIN_POSITIVE,
        -f64::from_bits(1),
        -0.0,
        0.0,
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        1.0,
        100.0,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
        f64::from_bits(0xFFF8_0000_0000_0001), // negative signaling/quiet NaN payload
    ];

    // Monotonic ascending and descending over specials.
    let asc: Vec<i64> = specials.iter().map(|&f| f.to_bits() as i64).collect();
    let desc: Vec<i64> = specials.iter().rev().map(|&f| f.to_bits() as i64).collect();
    assert_add_one_matches_merge(true, &asc);
    assert_add_one_matches_merge(true, &desc);

    // Random combinations of specials and interior normal floats.
    let mut rng = SplitMix64(0x1234_5678_9ABC_DEF0);
    for _ in 0..64 {
        let mut seq = Vec::with_capacity(128);
        for _ in 0..128 {
            let f = if rng.next_u64() % 5 == 0 {
                specials[(rng.next_u64() as usize) % specials.len()]
            } else {
                ((rng.next_u64() % 10_000) as f64) * 0.01 - 50.0
            };
            seq.push(f.to_bits() as i64);
        }
        assert_add_one_matches_merge(true, &seq);
    }
}

#[test]
fn bench_ext_add_one2_raw_int_and_float() {
    const N: usize = 2_000_000;
    let mut rng = SplitMix64(0x0102_0304_0506_0708);

    // Interior-heavy integer workload: min=0, min2=1, max2=999, max=1000 established early.
    let mut int_vals = Vec::with_capacity(N);
    int_vals.extend_from_slice(&[0, 1000, 1, 999]);
    for _ in 4..N {
        int_vals.push(2 + (rng.next_u64() % 997) as i64);
    }

    let t0 = Instant::now();
    let (mut mn, mut mx, mut mc, mut xc, mut m2, mut x2) = (0, 0, 0, 0, 0, 0);
    for (idx, &v) in int_vals.iter().enumerate() {
        ext_add_one2_raw(
            false,
            idx == 0,
            black_box(v),
            &mut mn,
            &mut mx,
            &mut mc,
            &mut xc,
            &mut m2,
            &mut x2,
        );
    }
    let dt_int = t0.elapsed();
    assert_eq!((mn, mx, mc, xc), (0, 1000, 1, 1));
    assert_ne!(m2, 0);
    assert_ne!(x2, 0);

    // Interior-heavy float workload: min=0.0, max=1000.0 established early.
    let mut flt_vals = Vec::with_capacity(N);
    flt_vals.push(0.0_f64.to_bits() as i64);
    flt_vals.push(1000.0_f64.to_bits() as i64);
    for _ in 2..N {
        let f = 1.0 + (rng.next_u64() % 998_000) as f64 * 0.001;
        flt_vals.push(f.to_bits() as i64);
    }

    let t1 = Instant::now();
    let (mut fmn, mut fmx, mut fmc, mut fxc, mut fm2, mut fx2) = (0, 0, 0, 0, 0, 0);
    for (idx, &v) in flt_vals.iter().enumerate() {
        ext_add_one2_raw(
            true,
            idx == 0,
            black_box(v),
            &mut fmn,
            &mut fmx,
            &mut fmc,
            &mut fxc,
            &mut fm2,
            &mut fx2,
        );
    }
    let dt_flt = t1.elapsed();
    assert_eq!(
        (fmn, fmx, fmc, fxc, fm2, fx2),
        (
            0.0_f64.to_bits() as i64,
            1000.0_f64.to_bits() as i64,
            1,
            1,
            0,
            0
        )
    );

    eprintln!(
        "bench_ext_add_one2_raw (N={N}): int={:.2}ms ({:.2} ns/op), float={:.2}ms ({:.2} ns/op)",
        dt_int.as_secs_f64() * 1e3,
        dt_int.as_secs_f64() * 1e9 / (N as f64),
        dt_flt.as_secs_f64() * 1e3,
        dt_flt.as_secs_f64() * 1e9 / (N as f64),
    );
}
