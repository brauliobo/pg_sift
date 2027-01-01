#![cfg(feature = "host-pg")]

use sift_pg_agg_exec::win::stream_abi::{CSiftWinVal, sift_win_avg_integer};

#[test]
fn signed_average_packs_the_coefficient_and_scale() {
    for sign in [-1i128, 1] {
        let mut value = CSiftWinVal::default();
        assert!(sift_win_avg_integer(sign * 10, 3, &mut value));
        let coefficient = sign * 33_333_333_333_333_333;
        assert_eq!(value.raw, [coefficient as u64, (16 << 32) | ((coefficient >> 64) as u32 as u64)]);
    }
}

#[test]
fn average_preserves_output_on_failure() {
    for (sum, count) in [(1, 0), (1 << 95, 1), (i128::MIN, 1)] {
        let mut value = CSiftWinVal::from_i64(17);
        assert!(!sift_win_avg_integer(sum, count, &mut value));
        assert_eq!(value.raw, [17, 0]);
    }
}
