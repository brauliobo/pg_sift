//! Pure-Rust analytical runtime decision & layout helpers.

/// Maximum gap between adjacent integer keys in a coalesced lazy B-tree range probe.
pub(crate) const LAZY_RANGE_MAX_GAP: u64 = 32;
/// Maximum total span of a coalesced lazy B-tree range probe.
pub(crate) const LAZY_RANGE_MAX_SPAN: u64 = 512;

/// Checks whether a candidate next key value `nv` can be coalesced into an active lazy B-tree
/// range probe starting at `start_v` with previous key `prev_v`.
#[inline]
pub const fn lazy_range_can_extend(start_v: i64, prev_v: i64, nv: i64) -> bool {
    if nv < prev_v {
        return false;
    }
    let gap = (nv as u64).wrapping_sub(prev_v as u64);
    let span = (nv as u64).wrapping_sub(start_v as u64);
    gap <= LAZY_RANGE_MAX_GAP && span <= LAZY_RANGE_MAX_SPAN
}

/// Computes whether a lazy memo table needs resetting before probing `chunk` rows.
#[inline]
pub const fn lazy_should_reset_budget(
    dim_bytes: u64,
    memo_cap: u32,
    memo_entry_size: u64,
    memo_arena_cap: u64,
    orig_budget: u64,
    init_cap: u64,
) -> bool {
    let half = orig_budget / 2;
    let floor = init_cap * memo_entry_size + 4096;
    let lim = if half > floor { half } else { floor };
    dim_bytes + (memo_cap as u64) * memo_entry_size + memo_arena_cap >= lim
}

/// Computes whether doubling the lazy memo table would exceed `orig_budget`.
#[inline]
pub const fn lazy_grow_exceeds_budget(
    dim_bytes: u64,
    memo_cap: u32,
    memo_entry_size: u64,
    memo_arena_cap: u64,
    orig_budget: u64,
) -> bool {
    dim_bytes + (memo_cap as u64) * 2 * memo_entry_size + memo_arena_cap > orig_budget
}

/// Returns whether a PostgreSQL type OID is an integer join key (`INT2OID`, `INT4OID`, `INT8OID`).
#[inline]
pub const fn is_int_key_oid(typid: u32) -> bool {
    matches!(typid, 20 | 21 | 23)
}

#[derive(Debug)]
pub struct FoundShapeEligibleArgs {
    pub mode: u32,
    pub nkeys: i32,
    pub null_safe: u32,
    pub fsrc0: u32,
    pub kx0: i32,
    pub kres0: i32,
    pub kvarno0: u32,
    pub has_on_quals: bool,
    pub ftype0: u32,
    pub ktype0: u32,
}
/// Checks whether a star-join dimension shape qualifies for connected-index found-flag proofs.
#[inline]
pub const fn found_shape_eligible(
    FoundShapeEligibleArgs {
        mode,
        nkeys,
        null_safe,
        fsrc0,
        kx0,
        kres0,
        kvarno0,
        has_on_quals,
        ftype0,
        ktype0,
    }: FoundShapeEligibleArgs,
) -> bool {
    // SAGG_J_INNER_EQUI=1, SAGG_J_SEMI_EQUI=3, SAGG_J_ANTI_EQUI=4; SAGG_SRC_ATTR=0
    let mode_ok = matches!(mode, 1 | 3 | 4);
    mode_ok
        && nkeys == 1
        && null_safe == 0
        && fsrc0 == 0
        && kx0 == 0
        && kres0 == 0
        && kvarno0 == 0
        && !has_on_quals
        && is_int_key_oid(ftype0)
        && is_int_key_oid(ktype0)
}

/// Computes `SiftUnMonths` open-addressing cache slot index (12-bit Knuth multiplicative hash).
#[inline]
pub const fn unnest_month_hash_slot(day: i32) -> usize {
    (((day as u32).wrapping_mul(2_654_435_761)) >> (32 - 12)) as usize
}

const SIFT_TS_MIN_VALID: i64 = -211_813_488_000_000_000;
const SIFT_TS_END_VALID: i64 = 9_223_371_331_200_000_000;
pub(crate) const SIFT_DATEBIN_DAY: i64 = 86_400_000_000;
const SIFT_DATEBIN_WEEK: i64 = -2;
const SIFT_DATEBIN_QUARTER: i64 = -3;
const SIFT_DATEBIN_YEAR: i64 = -4;

#[inline]
const fn pag_floor_div(a: i64, b: i64) -> i64 {
    let q = a / b;
    if a % b != 0 && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

#[inline]
const fn pag_date_month(day: i32) -> i32 {
    let z = day as i64 + 10957 + 719468;
    let era = pag_floor_div(z, 146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    ((y - 2000) * 12 + (m - 1)) as i32
}

#[inline]
const fn pag_month_first_day(month_id: i32) -> i32 {
    let fm = pag_floor_div(month_id as i64, 12);
    let mut y = 2000 + fm;
    let m = (month_id as i64 - fm * 12) + 1;
    if m <= 2 {
        y -= 1;
    }
    let era = pag_floor_div(y, 400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146097 + doe - 719468 - 10957) as i32
}

#[inline]
const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

/// Pure-Rust mirror of `sift_calendar_date_timestamp` (`src/core/runtime.h`).
#[inline]
pub const fn calendar_date_to_ts(day: i64) -> Option<i64> {
    if day == i32::MIN as i64 {
        Some(i64::MIN)
    } else if day == i32::MAX as i64 {
        Some(i64::MAX)
    } else if day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY
        || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY
    {
        None
    } else {
        Some(day * SIFT_DATEBIN_DAY)
    }
}

/// Pure-Rust mirror of `sift_calendar_trunc` (`src/core/runtime.h`).
#[inline]
pub const fn calendar_trunc(ts: i64, stride: i64) -> (i64, bool) {
    let out = if !ts_finite(ts) {
        ts
    } else if stride > 0 {
        pag_floor_div(ts, stride) * stride
    } else {
        let day = pag_floor_div(ts, SIFT_DATEBIN_DAY);
        let first = if stride == SIFT_DATEBIN_WEEK {
            pag_floor_div(day + 5, 7) * 7 - 5
        } else {
            let months: i64 = if stride == SIFT_DATEBIN_YEAR {
                12
            } else if stride == SIFT_DATEBIN_QUARTER {
                3
            } else {
                1
            };
            let month = (pag_floor_div(pag_date_month(day as i32) as i64, months) * months) as i32;
            pag_month_first_day(month) as i64
        };
        first * SIFT_DATEBIN_DAY
    };
    let ok = !ts_finite(out) || (out >= SIFT_TS_MIN_VALID && out < SIFT_TS_END_VALID);
    (out, ok)
}
