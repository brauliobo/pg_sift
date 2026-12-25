//! Unit tests for `winvar` and `par_compute` in `sift-vec`.

use sift_vec::VEC_WORDS;
use sift_vec::par_compute::{
    BOUND_BYTES, PAR_CMP_EQ, PAR_CMP_GE, PAR_CMP_GT, PAR_CMP_LE, PAR_CMP_LT, PAR_CMP_NE,
    ParArenaSizes, decode_lead_int_bound, decode_lead_int_range, pack_valid_from_isnull,
    par_affine_holds, par_arenas_state_size, par_cmp_commute, par_distinct_sizes, par_group_sizes,
    par_int_holds, par_rows_sizes, pin_arenas_fit, pin_fit_threads, slice_active_mask,
};
use sift_vec::winvar::{
    SWV_STDDEV_POP, SWV_STDDEV_SAMP, SWV_VAR_POP, SWV_VAR_SAMP, u256_add_u128, u256_cmp,
    u256_mul_u64, u256_mul_u128, u256_sub_assign, winvar_f64_add, winvar_f64_final, winvar_int_add,
    winvar_int_final,
};

#[test]
fn winvar_f64_and_int_exact() {
    let (mut n, mut sx, mut sxx) = (0u64, 0.0f64, 0.0f64);
    assert!(winvar_f64_add(&mut n, &mut sx, &mut sxx, 2.0));
    assert_eq!(winvar_f64_final(n, sxx, SWV_VAR_SAMP), None);
    assert_eq!(winvar_f64_final(n, sxx, SWV_VAR_POP), Some(0.0));
    assert!(winvar_f64_add(&mut n, &mut sx, &mut sxx, 4.0));
    assert!(winvar_f64_add(&mut n, &mut sx, &mut sxx, 6.0));
    assert!((winvar_f64_final(n, sxx, SWV_VAR_SAMP).unwrap() - 4.0).abs() < 1e-12);
    assert!((winvar_f64_final(n, sxx, SWV_STDDEV_SAMP).unwrap() - 2.0).abs() < 1e-12);
    assert!(
        (winvar_f64_final(n, sxx, SWV_STDDEV_POP).unwrap() - (8.0f64 / 3.0).sqrt()).abs() < 1e-12
    );

    // Infinite input produces NaN sxx without false overflow error.
    let (mut ni, mut sxi, mut sxxi) = (0u64, 0.0, 0.0);
    assert!(winvar_f64_add(&mut ni, &mut sxi, &mut sxxi, f64::INFINITY));
    assert!(sxxi.is_nan());

    // Exact 256-bit integer variance.
    let (mut in_, mut isx, mut isxx) = (0u64, 0i128, [0u64; 4]);
    for v in [10i64, 20, 30] {
        assert!(winvar_int_add(&mut in_, &mut isx, &mut isxx, v));
    }
    let (is_null, num, den) = winvar_int_final(in_, isx, &isxx, SWV_VAR_SAMP).unwrap();
    assert!(!is_null);
    // n*sxx - sx^2 = 3*1400 - 3600 = 600, den = 3*2 = 6 -> var_samp = 100.
    assert_eq!(num, [600, 0, 0, 0]);
    assert_eq!(den, 6);

    let (is_null_pop, num_pop, den_pop) = winvar_int_final(in_, isx, &isxx, SWV_VAR_POP).unwrap();
    assert!(!is_null_pop);
    assert_eq!(num_pop, [600, 0, 0, 0]);
    assert_eq!(den_pop, 9);

    // U256 arithmetic helpers.
    let mut a = [u64::MAX, 0, 0, 0];
    assert!(u256_add_u128(&mut a, 2));
    assert_eq!(a, [1, 1, 0, 0]);
    let prod = u256_mul_u128(1u128 << 64, 1u128 << 64);
    assert_eq!(prod, [0, 0, 1, 0]);
    let scaled = u256_mul_u64(&prod, 5).unwrap();
    assert_eq!(scaled, [0, 0, 5, 0]);
    assert_eq!(u256_cmp(&scaled, &prod), 1);
    let mut diff = scaled;
    u256_sub_assign(&mut diff, &prod);
    assert_eq!(diff, [0, 0, 4, 0]);
}

#[test]
fn par_compute_masks_sizing_and_bounds() {
    let mut valid = [0u64; VEC_WORDS];
    assert!(pack_valid_from_isnull(
        &[false, true, false, false],
        &mut valid
    ));
    assert_eq!(valid[0], 0b1101);
    assert!(!pack_valid_from_isnull(&[false, false], &mut valid));
    assert_eq!(valid[0], 0b11);

    let mut dst = [0u64; VEC_WORDS];
    let na = slice_active_mask(&[0b1010_1111u64, 0b1111u64], 64, 3, &mut dst);
    assert_eq!(na, 3);
    assert_eq!(dst[0], 0b111);

    assert_eq!(par_cmp_commute(PAR_CMP_LT), PAR_CMP_GT);
    assert_eq!(par_cmp_commute(PAR_CMP_LE), PAR_CMP_GE);
    assert_eq!(par_cmp_commute(PAR_CMP_EQ), PAR_CMP_EQ);
    assert!(par_int_holds(PAR_CMP_NE, 3, 4));
    assert!(par_int_holds(PAR_CMP_LE, 4, 4));

    assert_eq!(pin_fit_threads(64 << 20, 1 << 20, 4), 4);
    assert_eq!(pin_fit_threads(64 << 20, 1 << 20, 1), 0);
    assert!(pin_arenas_fit(32 << 20, false, 1, 100_000, 16, 1 << 20, 2).is_some());
    assert!(pin_arenas_fit(1 << 20, false, 1, 100_000, 16, 1 << 20, 2).is_none());

    let sz = ParArenaSizes {
        scratch: 1 << 20,
        work: 1 << 20,
        state_min: 1 << 20,
        state_want: 8 << 20,
    };
    assert_eq!(par_arenas_state_size(16 << 20, sz), Some(8 << 20));
    assert_eq!(par_arenas_state_size(2 << 20, sz), None);

    let gs = par_group_sizes(32 << 20, 2, 1, 0, 2, 0, 32, 4, 1000, 100_000, 4);
    assert!(gs.state_want >= gs.state_min);
    let ds = par_distinct_sizes(32 << 20, 1, false, false, 1, 0, 1000, 100_000, 4);
    assert!(ds.state_want >= ds.state_min);
    let rs = par_rows_sizes(100, 65_536, 4, 8);
    assert!(rs.state_want >= rs.state_min);

    let keys = [
        (10i64 as u64) ^ (1u64 << 63),
        ((-5i64) as u64) ^ (1u64 << 63),
    ];
    assert!(par_affine_holds(-10, 20, &keys, None));
    assert!(!par_affine_holds(0, 20, &keys, None));
    assert!(par_affine_holds(0, 20, &keys, Some(&[0, 1])));

    let mut lo = [0u8; BOUND_BYTES];
    let mut hi = [0u8; BOUND_BYTES];
    lo[0] = 1;
    lo[1..9].copy_from_slice(&(((100i64 as u64) ^ (1u64 << 63)).to_be_bytes()));
    hi[0] = 1;
    hi[1..9].copy_from_slice(&(((500i64 as u64) ^ (1u64 << 63)).to_be_bytes()));
    assert_eq!(decode_lead_int_bound(&lo, 0), Some(100));
    assert_eq!(decode_lead_int_range(&lo, &hi, 0), Some((100, 500)));
    // Descending bit flips bitwise complement so range reverses cleanly.
    assert_eq!(decode_lead_int_range(&lo, &hi, 1), Some((!500, !100)));
}
