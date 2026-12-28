//! Safe `column = ANY(array)` integer set indexing, filtering, and BM25 text-bridge helpers
//! (`#![forbid(unsafe_code)]`).
//!

/// Sentinel empty slot for open-addressed integer `InSet` tables.
pub const INSET_EMPTY: i64 = i64::MIN;
/// Small-set threshold below which sorted binary search is used instead of bloom+hash.
pub const INSET_PLAIN_LIMIT: i32 = 16;

#[inline(always)]
const fn inset_mix(v: i64) -> u64 {
    let mut z = (v as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline(always)]
const fn inset_bloom_bits(h: u64) -> u64 {
    (1u64 << (h >> 58)) | (1u64 << ((h >> 52) & 63))
}

#[inline(always)]
const fn inset_table_slot(h: u64, mask: u32) -> usize {
    ((h >> 16) as u32 & mask) as usize
}

/// Computes `(bloom_words, table_cap)` for an `InSet` of `n` distinct keys.
#[must_use]
pub const fn inset_table_dims(n: u32) -> (u32, u32) {
    let mut words = 64u32;
    let mut cap = 32u32;
    while words < n / 4 && words < 2048 {
        words *= 2;
    }
    while cap < 2 * n {
        cap *= 2;
    }
    (words, cap)
}

/// Populates blocked bloom filter and open-addressed hash table from sorted distinct `vals`.
/// Returns whether `INSET_EMPTY` (`i64::MIN`) appeared in `vals`.
pub fn inset_populate(vals: &[i64], bloom: &mut [u64], table: &mut [i64]) -> bool {
    bloom.fill(0);
    table.fill(INSET_EMPTY);
    let bmask = bloom.len() - 1;
    let tmask = (table.len() - 1) as u32;
    let mut has_empty = false;
    for &v in vals {
        let h = inset_mix(v);
        bloom[(h as usize) & bmask] |= inset_bloom_bits(h);
        if v == INSET_EMPTY {
            has_empty = true;
            continue;
        }
        let mut at = inset_table_slot(h, tmask);
        loop {
            if table[at] == INSET_EMPTY {
                table[at] = v;
                break;
            }
            at = (at + 1) & (tmask as usize);
        }
    }
    has_empty
}

/// Tests whether `v` belongs to an indexed or sorted `InSet`.
#[inline(always)]
#[must_use]
pub fn inset_member(
    vmin: i64,
    vmax: i64,
    has_empty: bool,
    vals: &[i64],
    bloom: Option<&[u64]>,
    table: Option<&[i64]>,
    v: i64,
) -> bool {
    if v < vmin || v > vmax {
        return false;
    }
    let (Some(bloom_s), Some(table_s)) = (bloom, table) else {
        return !vals.is_empty() && vals.binary_search(&v).is_ok();
    };
    let h = inset_mix(v);
    let m = inset_bloom_bits(h);
    if (bloom_s[(h as usize) & (bloom_s.len() - 1)] & m) != m {
        return false;
    }
    if v == INSET_EMPTY {
        return has_empty;
    }
    let tmask = (table_s.len() - 1) as u32;
    let mut at = inset_table_slot(h, tmask);
    loop {
        let cur = table_s[at];
        if cur == INSET_EMPTY {
            return false;
        }
        if cur == v {
            return true;
        }
        at = (at + 1) & (tmask as usize);
    }
}

#[derive(Debug)]
pub struct InsetFilterBitmapArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub vmin: i64,
    pub vmax: i64,
    pub has_empty: bool,
    pub vals: &'a0 [i64],
    pub bloom: Option<&'a1 [u64]>,
    pub table: Option<&'a2 [i64]>,
    pub valid: Option<&'a3 [u64]>,
    pub data_i32: Option<&'a4 [i32]>,
    pub data_i64: Option<&'a5 [i64]>,
    pub out: &'a6 mut [u64],
    pub left: u16,
}
/// Filters active row bitmap `out` over `i32` or `i64` column values by membership in `InSet`.
pub fn inset_filter_bitmap(
    InsetFilterBitmapArgs {
        vmin,
        vmax,
        has_empty,
        vals,
        bloom,
        table,
        valid,
        data_i32,
        data_i64,
        out,
        mut left,
    }: InsetFilterBitmapArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> u16 {
    for (w, out_word) in out.iter_mut().enumerate() {
        let mut bits = *out_word;
        while bits != 0 {
            let bit_idx = bits.trailing_zeros() as usize;
            let row = w * 64 + bit_idx;
            let bit = 1u64 << bit_idx;
            bits ^= bit;
            let valid_row = valid.is_none_or(|v| (v[w] & bit) != 0);
            let keep = if valid_row {
                let val = if let Some(d32) = data_i32 {
                    i64::from(d32[row])
                } else if let Some(d64) = data_i64 {
                    d64[row]
                } else {
                    0
                };
                inset_member(vmin, vmax, has_empty, vals, bloom, table, val)
            } else {
                false
            };
            if !keep {
                *out_word &= !bit;
                left = left.wrapping_sub(1);
            }
        }
    }
    left
}

/// Sorts and deduplicates `vals` in place, returning the distinct element count.
pub fn inset_sort_dedup(vals: &mut [i64]) -> usize {
    if vals.len() <= 1 {
        return vals.len();
    }
    vals.sort_unstable();
    let mut out = 0usize;
    for i in 0..vals.len() {
        if out == 0 || vals[i] != vals[out - 1] {
            vals[out] = vals[i];
            out += 1;
        }
    }
    out
}

/// Validates whether `arr_elem` and `vartype` are compatible integer/date/timestamp OIDs.
#[must_use]
pub const fn inset_types_ok(arr_elem: u32, vartype: u32) -> bool {
    use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

    const fn is_int(t: u32) -> bool {
        matches!(t, INT2OID | INT4OID | INT8OID)
    }
    const fn is_col(t: u32) -> bool {
        is_int(t) || matches!(t, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    }
    is_col(vartype)
        && is_col(arr_elem)
        && (arr_elem == vartype || (is_int(arr_elem) && is_int(vartype)))
}

// ---- BM25 text-bridge & periodic calendar helpers ----

const SEARCH_BRIDGE_OPS: f64 = 6.0;
const SEARCH_POSTING_OPS: f64 = 320.0;
const SEARCH_KEY_ROW_OPS: f64 = 530.0;

/// Computes `(total_cost, granule_touch_fraction)` for BM25-bridge search scans.
#[must_use]
pub fn text_bridge_cost(
    tuples: f64,
    granule_rows: f64,
    sel: f64,
    dict_cost: f64,
    cpu_op_cost: f64,
) -> (f64, f64) {
    let rows = tuples.max(1.0);
    let granules = (rows / granule_rows).ceil().max(1.0);
    let rpg = rows / granules;
    let touch = if sel <= 0.0 {
        0.0
    } else if sel >= 1.0 {
        1.0
    } else {
        -((-sel).ln_1p() * rpg).exp_m1()
    };
    (
        dict_cost + rows * sel * SEARCH_BRIDGE_OPS * cpu_op_cost,
        touch,
    )
}

/// Decides whether a key index scan beats walking BM25 postings.
#[inline]
#[must_use]
pub fn search_key_first(tuples: f64, sel: f64, postings: f64) -> bool {
    tuples.max(1.0) * sel * SEARCH_KEY_ROW_OPS < postings * SEARCH_POSTING_OPS
}

/// Picks the smallest active block across multi-arm page matches, ORs their `offmask`s,
/// and records matching arm indices into `matched_indices`. Returns `Some((min_blk, nmatched))`.
pub fn text_union_pick_arms(
    has: &[bool],
    blks: &[u32],
    offmasks: &[[u64; 8]],
    out_offmask: &mut [u64; 8],
    matched_indices: &mut [i32],
) -> Option<(u32, usize)> {
    let mut min_blk: Option<u32> = None;
    for (&active, &blk) in has.iter().zip(blks.iter()) {
        if active {
            min_blk = Some(min_blk.map_or(blk, |cur| cur.min(blk)));
        }
    }
    let min_b = min_blk?;
    *out_offmask = [0; 8];
    let mut nm = 0usize;
    for i in 0..has.len() {
        if has[i] && blks[i] == min_b {
            for w in 0..8 {
                out_offmask[w] |= offmasks[i][w];
            }
            matched_indices[nm] = i as i32;
            nm += 1;
        }
    }
    Some((min_b, nm))
}

/// Parses `to_char` format bytes into `(window_kind, is_year4)`.
#[must_use]
pub fn periodic_to_char_window(bytes: &[u8]) -> (i32, bool) {
    const TOK: [&[u8]; 6] = [b"YYYY", b"MM", b"DD", b"HH24", b"MI", b"SS"];
    const WIN: [i32; 6] = [0, 1, 2, 3, 4, 5];
    let mut last: i32 = -1;
    let mut first: i32 = -1;
    let mut i = 0usize;
    while i < bytes.len() {
        let mut found = None;
        for (t, tok) in TOK.iter().enumerate() {
            if bytes[i..].starts_with(tok) {
                found = Some((t as i32, tok.len()));
                break;
            }
        }
        if let Some((t, len)) = found {
            if t <= last {
                return (-1, false);
            }
            if first < 0 {
                first = t;
            }
            last = t;
            i += len;
        } else if matches!(bytes[i], b'-' | b'/' | b':' | b'.' | b' ') {
            i += 1;
        } else {
            return (-1, false);
        }
    }
    (if first < 0 { -1 } else { WIN[first as usize] }, first == 0)
}

/// Maps `extract`/`date_part` field name (ASCII case-insensitive) to periodic window kind (`0` if unsupported).
#[must_use]
pub fn periodic_field_window(s: &str) -> i32 {
    if s.eq_ignore_ascii_case("minute") {
        4
    } else if s.eq_ignore_ascii_case("hour") {
        3
    } else if s.eq_ignore_ascii_case("day") {
        2
    } else if s.eq_ignore_ascii_case("doy") || s.eq_ignore_ascii_case("month") {
        1
    } else {
        0
    }
}
