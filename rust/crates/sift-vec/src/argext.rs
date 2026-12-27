//! `sift.arg_max(val, cmp)` and `sift.arg_min(val, cmp)` accumulators & order keys.
//!
//! Mirrors `src/agg/argext/argext.h`:
//! - Rows whose `cmp` is NULL are ignored.
//! - A NULL `val` on the winning row yields NULL (tracked explicitly).
//! - On a tie in `cmp`, the **first** row offered wins (strict `>` for `Max`, `<` for `Min`).
//! - `cmp` values are mapped to order-preserving `u64` keys matching PostgreSQL's
//!   total order (`-Inf < -1.0 < -0.0 == +0.0 < +1.0 < +Inf < NaN`).

use crate::vec::{ColData, ColVec, ConstVal};

/// Direction of an arg-extremum aggregate (`SiftArgDir`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ArgDir {
    Max = 0,
    Min = 1,
}

/// Sign bit flipped to map signed `i64` / IEEE-754 `f64` into unsigned ascending order.
pub(crate) const ORD_SIGN64: u64 = 1u64 << 63;

/// Canonical quiet NaN payload used for float8 order keys (sorts above `+Infinity`).
const F8_CANON_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Maps an `i64` to an order-preserving `u64` (`sift_ord_u64_of_i64`).
#[inline]
pub(crate) const fn ord_u64_of_i64(v: i64) -> u64 {
    (v as u64) ^ ORD_SIGN64
}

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
    if (bits & ORD_SIGN64) != 0 {
        !bits
    } else {
        bits | ORD_SIGN64
    }
}

/// Strict comparison for `ArgDir`: returns `true` only when `cmp_key` strictly beats `best_key`.
/// Ties return `false` so the first offered winner stays.
#[inline]
pub(crate) const fn argext_better(dir: ArgDir, cmp_key: u64, best_key: u64) -> bool {
    match dir {
        ArgDir::Max => cmp_key > best_key,
        ArgDir::Min => cmp_key < best_key,
    }
}

/// Extracts the order-preserving `u64` key for row `row` of `cmp`, or `None` if
/// the cell is NULL or not an order-key-supported numeric/integer column.
#[inline]
pub fn argext_cmp_key(cmp: &ColVec<'_>, row: usize) -> Option<u64> {
    if cmp.nan_at(row) {
        return Some(ord_u64_of_f64(f64::NAN));
    }
    if !cmp.valid_at(row) {
        return None;
    }
    match cmp.data {
        ColData::Bool(v) => v.get(row).map(|&b| ord_u64_of_i64(i64::from(b != 0))),
        ColData::I32(v) => v.get(row).map(|&x| ord_u64_of_i64(i64::from(x))),
        ColData::I64(v) => v.get(row).map(|&x| ord_u64_of_i64(x)),
        ColData::Num64 { vals, .. } => vals.get(row).map(|&x| ord_u64_of_i64(x)),
        ColData::F64(v) => v.get(row).map(|&x| ord_u64_of_f64(x)),
        ColData::Const(ConstVal::Bool(b)) => Some(ord_u64_of_i64(i64::from(b))),
        ColData::Const(ConstVal::I32(x)) => Some(ord_u64_of_i64(i64::from(x))),
        ColData::Const(ConstVal::I64(x)) => Some(ord_u64_of_i64(x)),
        ColData::Const(ConstVal::Num64 {
            val, is_nan: false, ..
        }) => Some(ord_u64_of_i64(val)),
        ColData::Const(ConstVal::F64(x)) => Some(ord_u64_of_f64(x)),
        _ => None,
    }
}

/// Compact 32-byte `arg_max`/`arg_min` accumulator for 64-bit scalar payloads
/// (`sift_argacc_offer` / `sift_argacc_merge`).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ArgExtI64Acc {
    pub n: i64,
    pub key: u64,
    pub val: i64,
    pub val_null: i64,
}

const _: () = assert!(core::mem::size_of::<ArgExtI64Acc>() == 32);

impl ArgExtI64Acc {}

/// Winning payload captured by `ArgExt`.
#[derive(Clone, Debug, PartialEq)]
pub enum ArgExtVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

/// General typed `arg_min` / `arg_max` accumulator supporting integer, float, bool, and text values.
#[derive(Clone, Debug, PartialEq)]
pub struct ArgExt {
    pub dir: ArgDir,
    pub count: i64,
    pub best_key: u64,
    pub best_val: ArgExtVal,
}

impl ArgExt {
    pub const fn new(dir: ArgDir) -> Self {
        Self {
            dir,
            count: 0,
            best_key: 0,
            best_val: ArgExtVal::Null,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Offers a single `(val, cmp_key)` pair. First row wins on `cmp_key` ties.
    #[inline]
    pub fn offer(&mut self, cmp_key: u64, val: ArgExtVal) {
        if self.count == 0 || argext_better(self.dir, cmp_key, self.best_key) {
            self.best_key = cmp_key;
            self.best_val = val;
        }
        self.count += 1;
    }

    /// Combines another `ArgExt` partial state into `self` (first state wins on ties).
    pub fn merge(&mut self, other: &Self) {
        debug_assert_eq!(self.dir, other.dir);
        if other.count == 0 {
            return;
        }
        if self.count == 0 || argext_better(self.dir, other.best_key, self.best_key) {
            self.best_key = other.best_key;
            self.best_val = other.best_val.clone();
        }
        self.count += other.count;
    }

    /// Returns the winning value, or `None` if no non-NULL `cmp` was offered or the winner was NULL.
    pub fn result(&self) -> Option<&ArgExtVal> {
        if self.count == 0 || matches!(self.best_val, ArgExtVal::Null) {
            None
        } else {
            Some(&self.best_val)
        }
    }
}
