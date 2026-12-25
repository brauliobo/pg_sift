//! Safe Rust Top-N table batch scanning & order-preserving key conversion
//! (`src/agg/topn/tbl_src.c`, `#![forbid(unsafe_code)]`).

use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
pub const VEC_I32: u32 = 1;

/// Order-preserving `f64 -> i64` bijection matching `sift_f64_order_i64` (`src/agg/topn/tourn.h`).
#[inline]
#[must_use]
pub fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let d = if d == 0.0 { 0.0 } else { d };
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

/// Converts a raw PG `Datum` integer/date/float8 into an order-preserving `i64` (`datum_order_i64`).
#[inline]
#[must_use]
pub fn datum_order_i64(d: u64, typid: u32) -> i64 {
    match typid {
        INT2OID => i64::from(d as i16),
        INT4OID | DATEOID => i64::from(d as i32),
        FLOAT8OID => f64_order_i64(f64::from_bits(d)),
        _ => d as i64,
    }
}

/// Returns whether a leading key `(val, isnull)` can beat or tie theta `(th_val, th_null)`
/// (`lead_may_win` in `src/agg/topn/tbl_src.c`).
#[inline]
#[must_use]
pub const fn lead_may_win(
    desc: bool,
    nulls_first: bool,
    allow_tie: bool,
    val: i64,
    isnull: bool,
    th_val: i64,
    th_null: bool,
) -> bool {
    if isnull != th_null {
        return if isnull { nulls_first } else { !nulls_first };
    }
    if isnull || val == th_val {
        return allow_tie;
    }
    if desc { val > th_val } else { val < th_val }
}

/// Read-only view of one column vector for Top-N table scanning.
#[derive(Copy, Clone, Debug)]
pub enum TopnColData<'a> {
    I32(&'a [i32]),
    I64(&'a [i64]),
    F64(&'a [f64]),
}

/// One column vector in a Top-N table batch.
#[derive(Copy, Clone, Debug)]
pub struct TopnColView<'a> {
    pub all_valid: bool,
    pub valid: Option<&'a [u64]>,
    pub data: TopnColData<'a>,
}

impl TopnColView<'_> {
    #[inline]
    fn is_valid(&self, r: usize) -> bool {
        self.all_valid
            || self
                .valid
                .is_some_and(|v| ((v[r >> 6] >> (r & 63)) & 1) != 0)
    }

    #[inline]
    fn key_i64(&self, r: usize) -> i64 {
        match self.data {
            TopnColData::I32(s) => i64::from(s[r]),
            TopnColData::I64(s) => s[r],
            TopnColData::F64(s) => f64_order_i64(s[r]),
        }
    }
}

/// Scans one active batch of `n` rows against theta `(has_th, th_val, th_null)`, invoking
/// `offer(tid, keys, nulls)` for every surviving candidate and refreshing theta on acceptance.
#[allow(clippy::too_many_arguments)]
pub fn scan_table_batch<E, FOffer, FTheta>(
    n: usize,
    mask: Option<&[u64]>,
    tags: &[u64],
    cols: &[TopnColView<'_>],
    desc0: bool,
    nulls_first0: bool,
    allow_tie: bool,
    mut has_th: bool,
    mut th_val: i64,
    mut th_null: bool,
    mut offer: FOffer,
    mut read_theta: FTheta,
) -> Result<(), E>
where
    FOffer: FnMut(u64, &[i64], u8) -> Result<bool, E>,
    FTheta: FnMut() -> (bool, i64, bool),
{
    let nwords = n.div_ceil(64);
    let nk = cols.len().min(8);
    let mut keys = [0i64; 8];
    for w in 0..nwords {
        let mut bits = mask.map_or(u64::MAX, |m| m[w]);
        while bits != 0 {
            let r = w * 64 + (bits.trailing_zeros() as usize);
            bits &= bits - 1;
            if r >= n {
                break;
            }
            let null0 = !cols[0].is_valid(r);
            let val0 = if null0 { 0 } else { cols[0].key_i64(r) };
            if has_th && !lead_may_win(desc0, nulls_first0, allow_tie, val0, null0, th_val, th_null)
            {
                continue;
            }
            keys[0] = val0;
            let mut nulls = u8::from(null0);
            for (k, col) in cols.iter().enumerate().take(nk).skip(1) {
                if !col.is_valid(r) {
                    nulls |= 1u8 << k;
                    keys[k] = 0;
                } else {
                    keys[k] = col.key_i64(r);
                }
            }
            if offer(tags[r], &keys[..nk], nulls)? {
                (has_th, th_val, th_null) = read_theta();
            }
        }
    }
    Ok(())
}
