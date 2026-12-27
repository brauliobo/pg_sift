#![forbid(unsafe_code)]

//! Pure Format 1 analytical engine helpers drained from
//! `src/col/f1_engine/{pg_preagg_a.c,pg_preagg_b.c,pg_misc_a.c}`.

use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};

/// Calendar cell grain flags (`SIFT_AGG_CELL_*` in `src/agg/expr/pg.h`).
pub use sift_abi::agg::CELL_DAY as SIFT_AGG_CELL_DAY;
pub use sift_abi::agg::CELL_MONTH as SIFT_AGG_CELL_MONTH;
pub use sift_abi::agg::CELL_YEAR as SIFT_AGG_CELL_YEAR;

const SDB_OK: i32 = 0;
const SIFT_DATEBIN_MONTH: i64 = -1;
const SIFT_DATEBIN_WEEK: i64 = -2;
const SIFT_DATEBIN_QUARTER: i64 = -3;
const SIFT_DATEBIN_YEAR: i64 = -4;
use sift_abi::pg::USECS_PER_DAY;

/// Maps a `SiftAggBin` stride/origin/status to calendar cell flags (`pg_preagg_a.c:cal_bin_cells`).
#[must_use]
pub const fn cal_bin_cells(status: i32, stride_us: i64, origin: i64) -> i32 {
    if status != SDB_OK {
        return 0;
    }
    if stride_us == SIFT_DATEBIN_MONTH || stride_us == SIFT_DATEBIN_QUARTER {
        return SIFT_AGG_CELL_DAY | SIFT_AGG_CELL_MONTH;
    }
    if stride_us == SIFT_DATEBIN_YEAR {
        return SIFT_AGG_CELL_DAY | SIFT_AGG_CELL_MONTH | SIFT_AGG_CELL_YEAR;
    }
    if stride_us == SIFT_DATEBIN_WEEK {
        return SIFT_AGG_CELL_DAY;
    }
    if stride_us % USECS_PER_DAY == 0 && origin % USECS_PER_DAY == 0 {
        SIFT_AGG_CELL_DAY
    } else {
        0
    }
}

/// Maps SQL operator name bytes (`<`, `<=`, `=`, `>=`, `>`, `<>`) to `SiftF1CmpOp` (`1..=6`, or `0`).
#[must_use]
pub fn pred_cmp_op_name(name: &[u8]) -> i32 {
    match name {
        b"<" => 1,
        b"<=" => 2,
        b"=" => 3,
        b">=" => 4,
        b">" => 5,
        b"<>" => 6,
        _ => 0,
    }
}

/// Maps SQL operator name bytes to `SiftColOp` for `dc_bind` (`pg_preagg_b.c:dc_bind`).
#[must_use]
pub fn dict_count_cmp_op(name: &[u8], is_c_collate: bool) -> i32 {
    let op = match name {
        b"=" => SIFT_COL_CMP_EQ,
        b"<" => SIFT_COL_CMP_LT,
        b"<=" => SIFT_COL_CMP_LE,
        b">" => SIFT_COL_CMP_GT,
        b">=" => SIFT_COL_CMP_GE,
        _ => 0,
    };
    if op == SIFT_COL_CMP_EQ || is_c_collate {
        op as i32
    } else {
        0
    }
}

/// Checks if `needle` is a contiguous substring of `haystack` (`pg_preagg_b.c:dc_bind` implication).
#[must_use]
pub(crate) fn bytes_contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Filters `bits` by keeping rows whose `tags[r]` satisfy `test_mask[tags[r]] & types != 0`
/// (`pg_misc_a.c:sift_f1_src_filter_types`), returning whether any bit remains set.
pub fn filter_json_type_bits(
    bits: &mut [u64],
    tags: &[u8],
    test_masks: &[u32],
    types: u32,
) -> bool {
    let mut left = false;
    for (r, &tag) in tags.iter().enumerate() {
        let w = r >> 6;
        let mask = 1u64 << (r & 63);
        if (bits[w] & mask) != 0 {
            let tm = test_masks.get(usize::from(tag)).copied().unwrap_or(0);
            if (tm & types) == 0 {
                bits[w] &= !mask;
            } else {
                left = true;
            }
        }
    }
    left
}

/// Scatters type tag `tag_val` into `jtag[r]` for every set bit `r` in `bits`
/// (`pg_misc_a.c:sift_f1_src_read_types`).
pub fn scatter_json_type_tag(bits: &[u64], jtag: &mut [u8], tag_val: u8) {
    for (w, &word) in bits.iter().enumerate() {
        let mut b = word;
        while b != 0 {
            let idx = w * 64 + (b.trailing_zeros() as usize);
            if idx < jtag.len() {
                jtag[idx] = tag_val;
            }
            b &= b - 1;
        }
    }
}

/// Initializes a batch selection mask of `n` rows, intersecting with optional `prev_mask`
/// (`pg_misc_a.c:sift_f1_src_tid_narrow`).
pub fn init_batch_mask(mask: &mut [u64], n: usize, prev_mask: Option<&[u64]>) {
    let words = n.div_ceil(64);
    for w in mask.iter_mut().take(words) {
        *w = u64::MAX;
    }
    if n & 63 != 0 && words > 0 {
        mask[words - 1] = (1u64 << (n & 63)) - 1;
    }
    if let Some(prev) = prev_mask {
        for (dst, &src) in mask.iter_mut().take(words).zip(prev) {
            *dst &= src;
        }
    }
}

/// Evaluates rollup spec coverage against query key/pred leaves and needed measures
/// (`pg_preagg_b.c:sift_f1_rollup_coverage`).
#[derive(Debug)]
pub struct RollupMetaRef<'a> {
    pub list: i32,
    pub dims: &'a [i32],
    pub meas: &'a [i32],
}

/// Returns true iff some rollup in `rollups` covers all `query_leaves` and `need_meas`.
#[must_use]
pub fn rollup_spec_covers(
    rollups: &[RollupMetaRef<'_>],
    need_all: bool,
    need_meas: &[(i32, bool)],
    query_leaves: &[i32],
) -> bool {
    for r in rollups {
        let mut ok = r.list < 0 && !need_all;
        for &(leaf, needs_minmax) in need_meas {
            if !ok {
                break;
            }
            if needs_minmax || !r.meas.contains(&leaf) {
                ok = false;
            }
        }
        for &ql in query_leaves {
            if !ok {
                break;
            }
            if !r.dims.contains(&ql) {
                ok = false;
            }
        }
        if ok {
            return true;
        }
    }
    false
}
