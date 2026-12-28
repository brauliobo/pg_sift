//! Safe window-frame bound, exclusion, ranking, function-classification, and spill
//! row-ordering primitives (`#![forbid(unsafe_code)]`).
//!
//! Shared between `sift-agg-exec`, `execution_kernels::{win_frame, win_frame_eval}`, and
//! the thin PG hooks in `src/agg/win/{frame_plan,func,spill}.c`.

use sift_simd::agg::f8_cmp;

/// Frame unit mode matching `SiftWinFrameMode` (`src/agg/vec.h`).
pub const FRAME_RANGE: u32 = 0;
pub const FRAME_ROWS: u32 = 1;

/// Frame endpoint kind matching `SiftWinBoundKind` (`src/agg/vec.h`).
pub const BND_UNBOUNDED_PRECEDING: u32 = 0;
pub const BND_OFFSET_PRECEDING: u32 = 1;
pub const BND_CURRENT_ROW: u32 = 2;
pub const BND_OFFSET_FOLLOWING: u32 = 3;
pub const BND_UNBOUNDED_FOLLOWING: u32 = 4;

/// Frame exclusion mode matching `SiftWinExcludeKind` (`src/agg/vec.h`).
pub const EXCL_NONE: u32 = 0;
pub const EXCL_CURRENT_ROW: u32 = 1;
pub const EXCL_GROUP: u32 = 2;
pub const EXCL_TIES: u32 = 3;

/// Window function kind constants matching `SiftWinFuncKind` (`src/agg/vec.h`).
pub const FUNC_ROW_NUMBER: u32 = 0;
pub(crate) const FUNC_RANK: u32 = 1;
pub(crate) const FUNC_DENSE_RANK: u32 = 2;
pub(crate) const FUNC_LAG: u32 = 3;
pub(crate) const FUNC_LEAD: u32 = 4;
pub(crate) const FUNC_FIRST_VALUE: u32 = 5;
pub const FUNC_LAST_VALUE: u32 = 6;
pub(crate) const FUNC_NTH_VALUE: u32 = 7;
pub const FUNC_NTILE: u32 = 8;
pub(crate) const FUNC_PERCENT_RANK: u32 = 9;
pub(crate) const FUNC_CUME_DIST: u32 = 10;
pub const FUNC_COUNT_STAR: u32 = 11;
pub const FUNC_COUNT: u32 = 12;
pub const FUNC_SUM: u32 = 13;
pub const FUNC_AVG: u32 = 14;
pub const FUNC_MIN: u32 = 15;
pub(crate) const FUNC_MAX: u32 = 16;

/// Window execution mode matching `SWIN_MODE_WINDOW`.
pub const MODE_WINDOW: u32 = 0;

/// Inclusive peer-group row span `[start, end]`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeerRange {
    pub start: u64,
    pub end: u64,
}

/// Safe descriptor of a window frame specification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameDesc {
    pub mode: u32,
    pub start_kind: u32,
    pub end_kind: u32,
    pub exclude: u32,
    pub start_off: i64,
    pub end_off: i64,
}

/// Resolves the effective frame for a function given window-level and per-function flags.
#[must_use]
pub const fn effective_frame(
    spec_has_frame: bool,
    spec_frame: FrameDesc,
    fn_rows_frame: bool,
    fn_range_frame: bool,
    fn_frame_start: i32,
    fn_frame_end: i32,
) -> FrameDesc {
    if spec_has_frame {
        return spec_frame;
    }
    if fn_rows_frame {
        return FrameDesc {
            mode: FRAME_ROWS,
            start_kind: if fn_frame_start < 0 {
                BND_OFFSET_PRECEDING
            } else {
                BND_OFFSET_FOLLOWING
            },
            end_kind: if fn_frame_end < 0 {
                BND_OFFSET_PRECEDING
            } else {
                BND_OFFSET_FOLLOWING
            },
            exclude: EXCL_NONE,
            start_off: (fn_frame_start as i64).abs(),
            end_off: (fn_frame_end as i64).abs(),
        };
    }
    FrameDesc {
        mode: if fn_range_frame {
            FRAME_RANGE
        } else {
            FRAME_ROWS
        },
        start_kind: BND_UNBOUNDED_PRECEDING,
        end_kind: BND_CURRENT_ROW,
        exclude: EXCL_NONE,
        start_off: 0,
        end_off: 0,
    }
}

/// Returns whether a window spec requires the partition-buffered frame evaluator.
#[must_use]
pub fn needs_frame_buf(
    mode: u32,
    has_frame: bool,
    func_kinds: &[u32],
    arg_is_fast_scalar: &[bool],
) -> bool {
    if mode != MODE_WINDOW {
        return false;
    }
    if has_frame {
        return true;
    }
    for (&kind, &fast_scalar) in func_kinds.iter().zip(arg_is_fast_scalar.iter()) {
        if matches!(
            kind,
            FUNC_LAST_VALUE | FUNC_NTH_VALUE | FUNC_NTILE | FUNC_PERCENT_RANK | FUNC_CUME_DIST
        ) {
            return true;
        }
        if !matches!(
            kind,
            FUNC_ROW_NUMBER | FUNC_RANK | FUNC_DENSE_RANK | FUNC_COUNT_STAR
        ) && !fast_scalar
        {
            return true;
        }
    }
    false
}

/// Returns whether a function evaluates an unexcluded full-partition aggregate.
#[inline]
#[must_use]
pub const fn is_full_partition_agg(fr: FrameDesc, kind: u32) -> bool {
    kind >= FUNC_COUNT_STAR
        && fr.exclude == EXCL_NONE
        && fr.start_kind == BND_UNBOUNDED_PRECEDING
        && fr.end_kind == BND_UNBOUNDED_FOLLOWING
}

pub(crate) struct ResolveFrameBoundArgs<'a0> {
    pub(crate) nrows: u64,
    pub(crate) peers: &'a0 [PeerRange],
    pub(crate) mode: u32,
    pub(crate) kind: u32,
    pub(crate) off: i64,
    pub(crate) r: u64,
    pub(crate) g: u64,
    pub(crate) is_end: bool,
}
/// Resolves a single frame bound (`is_end == false` for start, `true` for end) in `i128` row space.
#[must_use]
pub(crate) fn resolve_frame_bound(
    ResolveFrameBoundArgs {
        nrows,
        peers,
        mode,
        kind,
        off,
        r,
        g,
        is_end,
    }: ResolveFrameBoundArgs<'_>,
) -> i128 {
    let p = i128::from(nrows);
    let ng = peers.len() as i128;
    let peer_val = |idx: usize| -> i128 {
        let pr = peers[idx];
        i128::from(if is_end { pr.end } else { pr.start })
    };
    match kind {
        BND_UNBOUNDED_PRECEDING if is_end => -1,
        BND_UNBOUNDED_FOLLOWING if !is_end => p,
        BND_CURRENT_ROW => {
            if mode == FRAME_ROWS {
                i128::from(r)
            } else {
                peer_val(g as usize)
            }
        }
        BND_OFFSET_PRECEDING => {
            if mode == FRAME_ROWS {
                i128::from(r) - i128::from(off)
            } else {
                let tg = i128::from(g) - i128::from(off);
                if is_end {
                    if tg < 0 { -1 } else { peer_val(tg as usize) }
                } else if tg <= 0 {
                    0
                } else {
                    peer_val(tg as usize)
                }
            }
        }
        BND_OFFSET_FOLLOWING => {
            if mode == FRAME_ROWS {
                i128::from(r) + i128::from(off)
            } else {
                let tg = i128::from(g) + i128::from(off);
                if tg >= ng {
                    if is_end { p - 1 } else { p }
                } else {
                    peer_val(tg as usize)
                }
            }
        }
        _ => {
            if is_end {
                p - 1
            } else {
                0
            }
        }
    }
}

/// Computes clamped inclusive `(start, end)` frame row indices for row `r` in peer group `g`.
#[must_use]
pub fn frame_bounds(nrows: u64, peers: &[PeerRange], fr: FrameDesc, r: u64, g: u64) -> (i64, i64) {
    let p = i128::from(nrows);
    let s = resolve_frame_bound(ResolveFrameBoundArgs {
        nrows,
        peers,
        mode: fr.mode,
        kind: fr.start_kind,
        off: fr.start_off,
        r,
        g,
        is_end: false,
    })
    .clamp(0, p);
    let e = resolve_frame_bound(ResolveFrameBoundArgs {
        nrows,
        peers,
        mode: fr.mode,
        kind: fr.end_kind,
        off: fr.end_off,
        r,
        g,
        is_end: true,
    })
    .clamp(-1, p - 1);
    (s as i64, e as i64)
}

/// Returns whether candidate row `j` is excluded from row `r`'s frame under exclusion `ex`.
#[inline]
#[must_use]
pub const fn row_excluded(ex: u32, peer: PeerRange, j: u64, r: u64) -> bool {
    match ex {
        EXCL_CURRENT_ROW => j == r,
        EXCL_GROUP => j >= peer.start && j <= peer.end,
        EXCL_TIES => j >= peer.start && j <= peer.end && j != r,
        _ => false,
    }
}

/// Returns the 0-based `k`-th non-excluded row index in `[s, e]`, or `-1` if out of bounds.
#[must_use]
pub const fn kth_included(ex: u32, peer: PeerRange, s: i64, e: i64, r: u64, k: u64) -> i64 {
    if s > e {
        return -1;
    }
    if ex == EXCL_NONE {
        return if k <= (e - s) as u64 {
            s + (k as i64)
        } else {
            -1
        };
    }
    if ex == EXCL_CURRENT_ROW || ex == EXCL_GROUP {
        let ex_lo = if ex == EXCL_CURRENT_ROW {
            r as i64
        } else {
            peer.start as i64
        };
        let ex_hi = if ex == EXCL_CURRENT_ROW {
            r as i64
        } else {
            peer.end as i64
        };
        if ex_hi < s || ex_lo > e {
            return if k <= (e - s) as u64 {
                s + (k as i64)
            } else {
                -1
            };
        }
        let c_lo = if s > ex_lo { s } else { ex_lo };
        let c_hi = if e < ex_hi { e } else { ex_hi };
        let before = (c_lo - s) as u64;
        let after = (e - c_hi) as u64;
        if k < before {
            return s + (k as i64);
        }
        if k - before < after {
            return c_hi + 1 + ((k - before) as i64);
        }
        return -1;
    }
    // EXCL_TIES
    let ps = if s > peer.start as i64 {
        s
    } else {
        peer.start as i64
    };
    let pe = if e < peer.end as i64 {
        e
    } else {
        peer.end as i64
    };
    let mut rem = k;
    let ri = r as i64;
    if ps > pe || ri < ps || ri > pe {
        if ps <= pe {
            let before = (ps - s) as u64;
            let after = (e - pe) as u64;
            if rem < before {
                return s + (rem as i64);
            }
            rem -= before;
            return if rem < after {
                pe + 1 + (rem as i64)
            } else {
                -1
            };
        }
        return if rem <= (e - s) as u64 {
            s + (rem as i64)
        } else {
            -1
        };
    }
    if ps > s {
        let before = (ps - s) as u64;
        if rem < before {
            return s + (rem as i64);
        }
        rem -= before;
    }
    if rem == 0 {
        return ri;
    }
    rem -= 1;
    if pe < e {
        let after = (e - pe) as u64;
        if rem < after {
            return pe + 1 + (rem as i64);
        }
    }
    -1
}

/// Returns the last non-excluded row index in `[s, e]`, or `-1` if the frame is empty.
#[must_use]
pub const fn last_included(ex: u32, peer: PeerRange, s: i64, e: i64, r: u64) -> i64 {
    if s > e {
        return -1;
    }
    if ex == EXCL_NONE {
        return e;
    }
    let ri = r as i64;
    if ex == EXCL_CURRENT_ROW {
        return if e == ri {
            if e > s { e - 1 } else { -1 }
        } else {
            e
        };
    }
    let gs = peer.start as i64;
    let ge = peer.end as i64;
    if ex == EXCL_GROUP {
        return if e >= gs && e <= ge {
            if gs > s { gs - 1 } else { -1 }
        } else {
            e
        };
    }
    if e > ri && e <= ge {
        return if ri >= s {
            ri
        } else if gs > s {
            gs - 1
        } else {
            -1
        };
    }
    if e < ri && e >= gs {
        return if gs > s { gs - 1 } else { -1 };
    }
    e
}

/// Computes `NTILE(nb)` bucket number (1-based) for row offset `k` in a partition of `p` rows.
#[inline]
#[must_use]
pub const fn ntile_bucket(p: u64, nb: u64, k: u64) -> i64 {
    let q = p / nb;
    let rem = p % nb;
    let cutoff = if q == 0 { rem } else { rem * (q + 1) };
    let bkt = if k < cutoff {
        1 + k / (q + 1)
    } else {
        1 + rem + (k - cutoff) / q
    };
    bkt as i64
}

/// Computes `PERCENT_RANK()` for a peer group starting at `peer_start` in a `p`-row partition.
#[inline]
#[must_use]
pub fn percent_rank(p: u64, peer_start: u64) -> f64 {
    if p <= 1 {
        0.0
    } else {
        (peer_start as f64) / ((p - 1) as f64)
    }
}

/// Computes `CUME_DIST()` for a peer group ending at `peer_end` (inclusive) in a `p`-row partition.
#[inline]
#[must_use]
pub fn cume_dist(p: u64, peer_end: u64) -> f64 {
    ((peer_end + 1) as f64) / (p as f64)
}

/// Maps a PostgreSQL `pg_catalog` window function name to its `SiftWinFuncKind` discriminant.
#[must_use]
pub fn win_func_kind_by_name(name: &[u8]) -> Option<u32> {
    match name {
        b"row_number" => Some(FUNC_ROW_NUMBER),
        b"rank" => Some(FUNC_RANK),
        b"dense_rank" => Some(FUNC_DENSE_RANK),
        b"lag" => Some(FUNC_LAG),
        b"lead" => Some(FUNC_LEAD),
        b"first_value" => Some(FUNC_FIRST_VALUE),
        b"last_value" => Some(FUNC_LAST_VALUE),
        b"nth_value" => Some(FUNC_NTH_VALUE),
        b"ntile" => Some(FUNC_NTILE),
        b"percent_rank" => Some(FUNC_PERCENT_RANK),
        b"cume_dist" => Some(FUNC_CUME_DIST),
        b"count" => Some(FUNC_COUNT),
        b"sum" => Some(FUNC_SUM),
        b"avg" => Some(FUNC_AVG),
        b"min" => Some(FUNC_MIN),
        b"max" => Some(FUNC_MAX),
        _ => None,
    }
}

/// Returns PostgreSQL's result type OID for a window function over `arg_oid`.
#[must_use]
pub const fn win_func_result_oid(kind: u32, arg_oid: u32) -> u32 {
    use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};

    match kind {
        FUNC_ROW_NUMBER | FUNC_RANK | FUNC_DENSE_RANK | FUNC_COUNT_STAR | FUNC_COUNT => INT8OID,
        FUNC_NTILE => INT4OID,
        FUNC_PERCENT_RANK | FUNC_CUME_DIST => FLOAT8OID,
        FUNC_SUM => match arg_oid {
            INT2OID | INT4OID => INT8OID,
            INT8OID => NUMERICOID,
            _ => FLOAT8OID,
        },
        FUNC_AVG => {
            if arg_oid == FLOAT8OID {
                FLOAT8OID
            } else {
                NUMERICOID
            }
        }
        _ => arg_oid,
    }
}

/// Returns whether a window function kind is a value/navigation or count kind (`is_value_kind`).
#[inline]
#[must_use]
pub const fn win_func_is_value_kind(kind: u32) -> bool {
    matches!(
        kind,
        FUNC_FIRST_VALUE | FUNC_LAST_VALUE | FUNC_NTH_VALUE | FUNC_LAG | FUNC_LEAD | FUNC_COUNT
    )
}

/// Validates PostgreSQL argument type OID for a window function kind (`arg_type_ok`).
#[must_use]
pub const fn win_func_arg_type_ok(kind: u32, typid: u32) -> bool {
    use sift_abi::pg::{
        BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
        TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
    };

    if kind == FUNC_NTILE {
        return typid == INT4OID;
    }
    match typid {
        INT2OID | INT4OID | INT8OID | FLOAT8OID => true,
        FLOAT4OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID => kind != FUNC_SUM && kind != FUNC_AVG,
        BOOLOID | TEXTOID | VARCHAROID | NUMERICOID | UUIDOID => win_func_is_value_kind(kind),
        _ => false,
    }
}

/// Returns whether a window frame does not depend on intra-peer row order (`frame_order_free`).
#[inline]
#[must_use]
pub(crate) const fn win_frame_order_free(has_frame: bool, fr: FrameDesc) -> bool {
    if !has_frame {
        return true;
    }
    fr.mode != FRAME_ROWS
        && fr.exclude == EXCL_NONE
        && (fr.start_kind == BND_UNBOUNDED_PRECEDING || fr.start_kind == BND_CURRENT_ROW)
        && (fr.end_kind == BND_CURRENT_ROW || fr.end_kind == BND_UNBOUNDED_FOLLOWING)
}

/// Returns whether every function in a window spec is invariant to intra-peer row order
/// (`sift_agg_win_order_free`).
#[must_use]
pub fn win_spec_order_free(
    has_frame: bool,
    fr: FrameDesc,
    func_kinds: &[u32],
    func_range_frames: &[bool],
) -> bool {
    let f_free = win_frame_order_free(has_frame, fr);
    for (&k, &range_frame) in func_kinds.iter().zip(func_range_frames.iter()) {
        if matches!(
            k,
            FUNC_RANK | FUNC_DENSE_RANK | FUNC_PERCENT_RANK | FUNC_CUME_DIST
        ) {
            continue;
        }
        if k >= FUNC_COUNT_STAR && if has_frame { f_free } else { range_frame } {
            continue;
        }
        return false;
    }
    true
}

/// Validates and converts a custom `ROWS` frame to signed rolling offsets `(start, end)`
/// (`sift_agg_win_rolling_frame`).
#[must_use]
pub const fn validate_rolling_frame(fr: FrameDesc, limit: i32) -> Option<(i32, i32)> {
    if fr.mode != FRAME_ROWS
        || fr.exclude != EXCL_NONE
        || fr.start_kind == BND_UNBOUNDED_PRECEDING
        || fr.end_kind == BND_UNBOUNDED_FOLLOWING
        || fr.start_off > (limit as i64)
        || fr.end_off > (limit as i64)
    {
        return None;
    }
    let start = if fr.start_kind == BND_OFFSET_PRECEDING {
        -(fr.start_off as i32)
    } else {
        fr.start_off as i32
    };
    let end = if fr.end_kind == BND_OFFSET_PRECEDING {
        -(fr.end_off as i32)
    } else {
        fr.end_off as i32
    };
    Some((start, end))
}

/// Computes the spill sort state-code for `SiftWinSpill` (`src/agg/win/spill.c`).
#[inline]
#[must_use]
pub const fn spill_state_code(desc: bool, nulls_first: bool, state: u8) -> i16 {
    const SIFT_CELL_STATE_NULL: u8 = 0;
    const SIFT_CELL_STATE_NAN: u8 = 2;
    if state == SIFT_CELL_STATE_NULL {
        if nulls_first { -2 } else { 2 }
    } else if (state == SIFT_CELL_STATE_NAN) != desc {
        1
    } else {
        0
    }
}

/// Computes power-of-two ring-buffer capacity required for a rolling `ROWS BETWEEN` frame.
#[inline]
#[must_use]
pub const fn rolling_ring_cap(frame_start: i32, frame_end: i32, unbounded_sentinel: i32) -> u32 {
    let need = if frame_start == unbounded_sentinel {
        let end_back = if frame_end < 0 {
            (-frame_end) as u32
        } else {
            0
        };
        end_back + 4
    } else {
        let end_pos = if frame_end > 0 { frame_end } else { 0 };
        let span = end_pos - frame_start;
        (if span > 0 { span as u32 } else { 0 }) + 4
    };
    let mut cap = 8u32;
    while cap < need {
        cap *= 2;
    }
    cap
}

/// Computes memory bytes needed for a rolling window state (`rolling_bytes`).
#[inline]
#[must_use]
pub const fn rolling_ring_bytes(
    kind: u32,
    frame_start: i32,
    frame_end: i32,
    unbounded_sentinel: i32,
    val_size: u64,
) -> u64 {
    let cap = rolling_ring_cap(frame_start, frame_end, unbounded_sentinel) as u64;
    let mut b = cap * (val_size + 1);
    if kind == FUNC_MIN || kind == FUNC_MAX {
        b += cap * 8;
    }
    b
}

/// Compares two fixed-key spilled window rows encoded as `(i64 code, i64/f64 val)` pairs.
#[must_use]
pub fn spill_compare_fixed_rows(
    a: &[u8],
    ak0: u64,
    b: &[u8],
    bk0: u64,
    is_float: &[bool],
    desc: &[bool],
) -> i32 {
    for k in 0..is_float.len() {
        let off = k * 16;
        if off + 16 > a.len() || off + 16 > b.len() {
            break;
        }
        let ac = i64::from_ne_bytes([
            a[off],
            a[off + 1],
            a[off + 2],
            a[off + 3],
            a[off + 4],
            a[off + 5],
            a[off + 6],
            a[off + 7],
        ]) as i16;
        let bc = i64::from_ne_bytes([
            b[off],
            b[off + 1],
            b[off + 2],
            b[off + 3],
            b[off + 4],
            b[off + 5],
            b[off + 6],
            b[off + 7],
        ]) as i16;
        let c0 = i32::from(ac) - i32::from(bc);
        if c0 != 0 {
            return c0;
        }
        let val_code = i16::from(desc[k]);
        if ac != val_code {
            continue;
        }
        let ab = [
            a[off + 8],
            a[off + 9],
            a[off + 10],
            a[off + 11],
            a[off + 12],
            a[off + 13],
            a[off + 14],
            a[off + 15],
        ];
        let bb = [
            b[off + 8],
            b[off + 9],
            b[off + 10],
            b[off + 11],
            b[off + 12],
            b[off + 13],
            b[off + 14],
            b[off + 15],
        ];
        let cmp = if is_float[k] {
            f8_cmp(f64::from_ne_bytes(ab), f64::from_ne_bytes(bb))
        } else {
            let av = i64::from_ne_bytes(ab);
            let bv = i64::from_ne_bytes(bb);
            i32::from(av > bv) - i32::from(av < bv)
        };
        if cmp != 0 {
            return if desc[k] { -cmp } else { cmp };
        }
    }
    i32::from(ak0 > bk0) - i32::from(ak0 < bk0)
}
