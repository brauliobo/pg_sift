//! Order-preserving integer keys for `float8` values.

/// Sign bit flipped to map signed `i64` / IEEE-754 `f64` into unsigned ascending order.
const ORD_SIGN64: u64 = 1u64 << 63;

/// Canonical quiet NaN payload used for float8 order keys (sorts above `+Infinity`).
const F8_CANON_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Maps an `f64` to an order-preserving `u64` in PostgreSQL `float8` total order
/// (`sift_ord_u64_of_f64`): `-0.0` and `+0.0` map to the same key, and every NaN
/// maps to the maximum key above `+Infinity`.
#[inline]
pub fn ord_u64_of_f64(v: f64) -> u64 {
    let bits = if v.is_nan() {
        F8_CANON_NAN_BITS
    } else if v == 0.0 {
        0u64
    } else {
        v.to_bits()
    };
    if (bits & ORD_SIGN64) != 0 { !bits } else { bits | ORD_SIGN64 }
}
