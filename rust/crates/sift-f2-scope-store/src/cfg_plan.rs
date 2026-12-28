//! Safe scope configuration classification, option parsing, auto-selection, and
//! null-predicate filtering replacing algorithmic C logic in
//! `src/col/f2/scope/f2b_pg_hooks13.c`.

use sift_f2_preagg::decl::parse_cuts;

pub use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR};

pub use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2,
    SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};

pub use sift_abi::col::{
    SIFT_COLD_CODED, SIFT_COLD_DERIVED, SIFT_COLD_FOUND, SIFT_COLD_LOSSY, SIFT_COLD_SCOPE,
};

pub const SIFT_RING_KIND_TIMESTAMP: i32 = 1;
pub const SIFT_RING_KIND_DATE: i32 = 2;
pub const SIFT_RING_KIND_ORDINAL: i32 = 3;

pub use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
pub const SIFT_CHUNK_ALL_VALID: u16 = 1 << 0;
pub const SIFT_CHUNK_ALL_NULL: u16 = 1 << 1;
pub(crate) const SIFT_CHUNK_HAS_KINDS: u16 = 1 << 2;
pub const SIFT_CHUNK_HAS_OVERFLOW: u16 = 1 << 4;

/// Compact per-column metadata for scope config classification (`f2b_pg_hooks13.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CfgColMeta {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub has_path: bool,
    pub kept: bool,
    pub is_key_order: bool,
}

#[inline]
pub const fn is_plain_leaf(d: &CfgColMeta) -> bool {
    d.parent < 0
        && d.lane == 0
        && d.lanes < 2
        && d.kind == SIFT_COLK_SCALAR
        && !d.has_path
        && (d.flags & SIFT_COLD_DERIVED as u32) == 0
}

#[inline]
pub const fn is_path_leaf(d: &CfgColMeta) -> bool {
    d.parent < 0
        && d.lane == 0
        && d.lanes < 2
        && d.kind == SIFT_COLK_SCALAR
        && d.has_path
        && (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_LOSSY) as u32) == 0
        && (d.col_type == SIFT_COLT_FLOAT4
            || d.col_type == SIFT_COLT_FLOAT8
            || (d.col_type >= SIFT_COLT_INT2 && d.col_type <= SIFT_COLT_INT8))
}

#[inline]
pub const fn classify_ring_kind(d: &CfgColMeta) -> i32 {
    if !is_plain_leaf(d) || d.store != SIFT_COLS_INT {
        return 0;
    }
    match d.col_type {
        SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => SIFT_RING_KIND_TIMESTAMP,
        SIFT_COLT_DATE => SIFT_RING_KIND_DATE,
        SIFT_COLT_INT2 | SIFT_COLT_INT4 | SIFT_COLT_INT8 => SIFT_RING_KIND_ORDINAL,
        _ => 0,
    }
}

#[inline]
pub const fn is_measure_leaf(d: &CfgColMeta) -> bool {
    is_path_leaf(d)
        || (is_plain_leaf(d)
            && (d.col_type == SIFT_COLT_INT2
                || d.col_type == SIFT_COLT_INT4
                || d.col_type == SIFT_COLT_INT8
                || d.col_type == SIFT_COLT_FLOAT4
                || d.col_type == SIFT_COLT_FLOAT8
                || (d.col_type == SIFT_COLT_NUMERIC && d.store == SIFT_COLS_INT)))
}

#[inline]
pub const fn is_mem_leaf(d: &CfgColMeta) -> bool {
    is_plain_leaf(d)
        && d.store == SIFT_COLS_STR
        && (d.flags & SIFT_COLD_CODED as u32) == 0
        && (d.col_type == SIFT_COLT_TEXT || d.col_type == SIFT_COLT_UUID)
}

#[inline]
pub const fn is_member_ok(is_table: bool, d: &CfgColMeta) -> bool {
    (d.store == SIFT_COLS_INT
        && (d.flags & SIFT_COLD_CODED as u32) == 0
        && d.lanes <= 1
        && d.col_type >= SIFT_COLT_INT2
        && d.col_type <= SIFT_COLT_INT8)
        || (!is_table && is_mem_leaf(d))
}

/// Parsed measure entry from a comma-separated `measures = '...'` option string.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ParsedMeasureToken {
    pub name_start: usize,
    pub name_len: usize,
    pub next_pos: usize,
    pub has_bins: bool,
    pub cut: [f64; 2],
}

/// Parses one token `name[:c0,c1][,...]` starting at `bytes[start..]` (`f2b_meas_nm`).
pub fn parse_measure_token(bytes: &[u8], start: usize) -> Option<ParsedMeasureToken> {
    if start >= bytes.len() {
        return None;
    }
    let mut end = start;
    while end < bytes.len() && bytes[end] != b',' && bytes[end] != b':' {
        end += 1;
    }
    let mut beg = start;
    while beg < end && bytes[beg].is_ascii_whitespace() {
        beg += 1;
    }
    let mut pos = end;
    let has_bins = pos < bytes.len() && bytes[pos] == b':';
    while beg < end && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if beg == end {
        return None;
    }
    let mut cut = [0.0f64; 2];
    if has_bins {
        pos += 1;
        let vals = parse_cuts(bytes, &mut pos).ok()?;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        cut = vals;
    }
    if pos < bytes.len() {
        if bytes[pos] == b',' {
            pos += 1;
            if pos >= bytes.len() {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(ParsedMeasureToken {
        name_start: beg,
        name_len: end - beg,
        next_pos: pos,
        has_bins,
        cut,
    })
}

/// Validates a `measures` option string (`auto` or `<= max_meas` valid measure tokens).
pub fn validate_measures_option(val: Option<&[u8]>, max_meas: usize) -> bool {
    let Some(bytes) = val else {
        return true;
    };
    if bytes.eq_ignore_ascii_case(b"auto") {
        return true;
    }
    let mut pos = 0usize;
    let mut count = 0usize;
    while pos < bytes.len() {
        let Some(tok) = parse_measure_token(bytes, pos) else {
            return false;
        };
        count += 1;
        if count > max_meas {
            return false;
        }
        pos = tok.next_pos;
    }
    true
}

/// Result of auto-selecting measures and boolean dimensions (`f2b_cfg_auto`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AutoCfgSelection {
    pub meas_leaves: Vec<i32>,
    pub bool_dim_leaves: Vec<i32>,
}

#[derive(Debug)]
pub struct SelectAutoCfgColsArgs<'a0> {
    pub cols: &'a0 [CfgColMeta],
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub auto_dims: bool,
    pub auto_meas: bool,
    pub cur_nmeas: usize,
    pub cur_ndims: usize,
    pub meas_cap: usize,
    pub dims_cap: usize,
}
/// Selects auto measures (plain first, then non-float4 path leaves, then float4 path leaves)
/// and auto boolean dimensions up to `meas_cap` and `dims_cap` (`f2b_cfg_auto`).
pub fn select_auto_cfg_cols(
    SelectAutoCfgColsArgs {
        cols,
        member_leaf,
        time_leaf,
        auto_dims,
        auto_meas,
        cur_nmeas,
        cur_ndims,
        meas_cap,
        dims_cap,
    }: SelectAutoCfgColsArgs<'_>,
) -> AutoCfgSelection {
    let mut out = AutoCfgSelection::default();
    let mut nmeas = cur_nmeas;
    let mut ndims = cur_ndims;

    for (i, d) in cols.iter().enumerate() {
        let li = i as i32;
        if li == member_leaf || li == time_leaf || d.is_key_order || !d.kept {
            continue;
        }
        if auto_meas && is_plain_leaf(d) && is_measure_leaf(d) && nmeas < meas_cap {
            out.meas_leaves.push(li);
            nmeas += 1;
        } else if auto_dims && is_plain_leaf(d) && d.col_type == SIFT_COLT_BOOL && ndims < dims_cap
        {
            out.bool_dim_leaves.push(li);
            ndims += 1;
        }
    }

    if auto_meas {
        for want_f4 in [false, true] {
            for (i, d) in cols.iter().enumerate() {
                if nmeas >= meas_cap {
                    break;
                }
                if is_path_leaf(d) && (d.col_type == SIFT_COLT_FLOAT4) == want_f4 && d.kept {
                    out.meas_leaves.push(i as i32);
                    nmeas += 1;
                }
            }
        }
    }
    out
}

/// Fast-path chunk-flag evaluation for a `WHERE col IS [NOT] NULL` predicate
/// (`sift_f2b_hook_cfg_predicate_filter`). Returns `Some(any_match)` when chunk
/// flags decide the whole granule without opening the chunk.
#[inline]
pub const fn eval_null_filter_chunk_fast(chunk_flags: u16, want_null: bool) -> Option<bool> {
    if (chunk_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0
        && (chunk_flags & (SIFT_CHUNK_ALL_NULL | SIFT_CHUNK_ALL_VALID)) != 0
    {
        Some(((chunk_flags & SIFT_CHUNK_ALL_NULL) != 0) == want_null)
    } else {
        None
    }
}

/// Error returned when an unsupported exception tag is seen during null-filter evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedNullTag;

/// Evaluates `f2b_null_match` for one cell. Returns `Err(UnsupportedNullTag)` if an unsupported
/// exception tag is encountered.
#[inline]
pub const fn eval_null_match(
    col_type: u8,
    is_table: bool,
    want_null: bool,
    is_null: bool,
    tag: u8,
) -> Result<bool, UnsupportedNullTag> {
    if tag != 0 && col_type != SIFT_COLT_NUMERIC && !(tag == SIFT_COLTAG_WIDE_BLOB && is_table) {
        return Err(UnsupportedNullTag);
    }
    Ok((is_null && tag == 0) == want_null)
}

/// Evaluates a `WHERE col IS [NOT] NULL` predicate over `nrows` rows, writing
/// `excluded_out[i] = 1` when excluded and returning `Ok(any_live)` or `Err(UnsupportedNullTag)`
/// on an unsupported exception tag.
pub fn apply_null_filter_rows(
    col_type: u8,
    is_table: bool,
    want_null: bool,
    prev_excluded: Option<&[u8]>,
    row_valid: &[bool],
    row_tags: Option<&[u8]>,
    excluded_out: &mut [u8],
) -> Result<bool, UnsupportedNullTag> {
    let mut any = false;
    for i in 0..row_valid.len() {
        let tag = row_tags.map_or(0, |t| t[i]);
        let matched = eval_null_match(col_type, is_table, want_null, !row_valid[i], tag)?;
        let prev = prev_excluded.is_some_and(|ex| ex[i] != 0);
        let ex = prev || !matched;
        excluded_out[i] = u8::from(ex);
        if !ex {
            any = true;
        }
    }
    Ok(any)
}
