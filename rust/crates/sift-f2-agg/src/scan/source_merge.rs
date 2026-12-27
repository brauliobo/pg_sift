//! Safe Rust helpers for `src/col/f2/agg/source.c`:
//! - Multi-column sort key comparator (`compare_sort_keys`)
//! - Batch timestamp min/max cover scan (`cover_zone_minmax`)
//! - Parallel granule-to-batch bitmask slicing (`slice_bitmask_words`)
//! - Parallel morsel ref lookup (`find_morsel_ref`).

const KEY_DESC: u8 = 1 << 0;
const KEY_NULLS_FIRST: u8 = 1 << 1;

/// Compares two sort keys across `sort_flags.len()` columns (`source.c:key_cmp`).
#[inline]
pub fn compare_sort_keys(
    sort_flags: &[u8],
    a_null: &[bool],
    a_val: &[i64],
    b_null: &[bool],
    b_val: &[i64],
) -> i32 {
    let n = sort_flags
        .len()
        .min(a_null.len())
        .min(a_val.len())
        .min(b_null.len())
        .min(b_val.len());
    for k in 0..n {
        let flags = sort_flags[k];
        let nx = a_null[k];
        let ny = b_null[k];
        if nx || ny {
            if nx == ny {
                continue;
            }
            let base = if nx { 1 } else { -1 };
            return if (flags & KEY_NULLS_FIRST) != 0 {
                -base
            } else {
                base
            };
        }
        let cmp = if a_val[k] < b_val[k] {
            -1
        } else if a_val[k] > b_val[k] {
            1
        } else {
            0
        };
        if cmp != 0 {
            return if (flags & KEY_DESC) != 0 { -cmp } else { cmp };
        }
    }
    0
}

/// Accumulates `[lo, hi]` over valid rows of an `i64` timestamp column (`source.c:cover_zone`).
pub fn cover_zone_update_minmax(valid: &[u64], data: &[i64], n: usize, lo: &mut i64, hi: &mut i64) {
    let limit = n.min(data.len());
    for (r, &v) in data.iter().enumerate().take(limit) {
        let w = r >> 6;
        if w < valid.len() && ((valid[w] >> (r & 63)) & 1) != 0 {
            *lo = (*lo).min(v);
            *hi = (*hi).max(v);
        }
    }
}

/// Copies `n` bits starting at bit offset `p0` from `src` into `dst` (starting at bit 0)
/// and returns `true` if any bit copied was 1 (`source.c:par_batch_fill`).
pub fn slice_bitmask_words(src: &[u64], p0: usize, n: usize, dst: &mut [u64]) -> bool {
    let mut any = false;
    for k in 0..n {
        let r = p0 + k;
        let sw = r >> 6;
        let dw = k >> 6;
        if sw < src.len() && dw < dst.len() && ((src[sw] >> (r & 63)) & 1) != 0 {
            dst[dw] |= 1u64 << (k & 63);
            any = true;
        }
    }
    any
}
