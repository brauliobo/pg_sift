//! Safe stateful tables, classifiers, and numeric/interval/stats engines moved out of
//! `src/agg/{call_raises,call_raises_cache,cube,datum,vexpr,bounds,open_scan,stats,group/group,order/latest}.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use sift_vec::{VEC_WORDS, f8_is_signaling, f8_quiet};

// ============================================================================
// 1. Builtin raising-function classifier & generation-tagged proc cache
//    (`src/agg/call_raises.c`, `src/agg/call_raises_cache.c`)
// ============================================================================

pub const BUILTIN_NEVER_RAISES: u8 = 1;
pub const BUILTIN_ALWAYS_RAISES: u8 = 2;
pub const BUILTIN_CHECK_ARGS: u8 = 3;

const RAISING_NAMES: &[&str] = &[
    "acos",
    "acosh",
    "asin",
    "atanh",
    "bitoverlay",
    "bitoverlay_no_len",
    "byteaoverlay",
    "byteaoverlay_no_len",
    "chr",
    "currval",
    "date_bin",
    "date_mi",
    "date_mi_interval",
    "date_mii",
    "date_pl_interval",
    "date_pli",
    "date_timestamp",
    "date_timestamptz",
    "datetime_timestamp",
    "datetimetz_timestamptz",
    "dcbrt",
    "decode",
    "dexp",
    "dlog1",
    "dlog10",
    "dpow",
    "dsqrt",
    "dtof",
    "dtoi2",
    "dtoi4",
    "dtoi8",
    "float48div",
    "float48mi",
    "float48mul",
    "float48pl",
    "float4div",
    "float4mi",
    "float4mul",
    "float4pl",
    "float84div",
    "float84mi",
    "float84mul",
    "float84pl",
    "float8_timestamptz",
    "float8div",
    "float8mi",
    "float8mul",
    "float8pl",
    "ftoi2",
    "ftoi4",
    "ftoi8",
    "gamma",
    "get_bit",
    "get_byte",
    "i4toi2",
    "int24div",
    "int28div",
    "int2div",
    "int2mod",
    "int42div",
    "int48div",
    "int4div",
    "int4mod",
    "int82",
    "int82div",
    "int84",
    "int84div",
    "int8div",
    "int8mod",
    "integer_pl_date",
    "interval_div",
    "interval_justify_days",
    "interval_justify_hours",
    "interval_justify_interval",
    "interval_mi",
    "interval_mul",
    "interval_pl",
    "interval_pl_date",
    "interval_pl_time",
    "interval_pl_timestamp",
    "interval_pl_timestamptz",
    "interval_pl_timetz",
    "interval_time",
    "interval_um",
    "json_array_elements",
    "json_array_elements_text",
    "json_array_length",
    "json_each",
    "json_each_text",
    "json_object",
    "json_object_keys",
    "json_populate_record",
    "json_populate_recordset",
    "json_to_record",
    "json_to_recordset",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "jsonb_array_length",
    "jsonb_bool",
    "jsonb_each",
    "jsonb_each_text",
    "jsonb_float4",
    "jsonb_float8",
    "jsonb_insert",
    "jsonb_int2",
    "jsonb_int4",
    "jsonb_int8",
    "jsonb_numeric",
    "jsonb_object",
    "jsonb_object_keys",
    "jsonb_populate_record",
    "jsonb_populate_recordset",
    "jsonb_set",
    "jsonb_set_lax",
    "jsonb_to_record",
    "jsonb_to_recordset",
    "justify_days",
    "justify_hours",
    "justify_interval",
    "lastval",
    "lcm",
    "lgamma",
    "make_date",
    "make_interval",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "mul_d_interval",
    "multirange_constructor2",
    "nameicregexeq",
    "nameicregexne",
    "nameregexeq",
    "nameregexne",
    "nextval",
    "numeric_div",
    "numeric_div_trunc",
    "numeric_exp",
    "numeric_float4",
    "numeric_float8",
    "numeric_int2",
    "numeric_int4",
    "numeric_int8",
    "numeric_ln",
    "numeric_log",
    "numeric_mod",
    "numeric_power",
    "numeric_sqrt",
    "numeric_to_number",
    "overlaps_timestamp",
    "pg_convert",
    "pg_convert_from",
    "pg_convert_to",
    "pg_current_xact_id",
    "pg_notify",
    "pg_size_bytes",
    "range_constructor2",
    "range_constructor3",
    "range_minus",
    "range_union",
    "regexp_count",
    "regexp_instr",
    "regexp_like",
    "regexp_match",
    "regexp_matches",
    "regexp_replace",
    "regexp_split_to_array",
    "regexp_substr",
    "repeat",
    "set_bit",
    "set_byte",
    "set_config",
    "setval",
    "text_format",
    "text_format_nv",
    "texticregexeq",
    "texticregexne",
    "textoverlay",
    "textoverlay_no_len",
    "textregexeq",
    "textregexne",
    "textregexreplace",
    "textregexreplace_noopt",
    "textregexsubstr",
    "time_mi_interval",
    "time_pl_interval",
    "timedate_pl",
    "timestamp_at_local",
    "timestamp_bin",
    "timestamp_izone",
    "timestamp_mi",
    "timestamp_mi_interval",
    "timestamp_pl_interval",
    "timestamp_timestamptz",
    "timestamp_zone",
    "timestamptz_at_local",
    "timestamptz_bin",
    "timestamptz_izone",
    "timestamptz_mi",
    "timestamptz_mi_interval",
    "timestamptz_mi_interval_at_zone",
    "timestamptz_pl_interval",
    "timestamptz_pl_interval_at_zone",
    "timestamptz_timestamp",
    "timestamptz_zone",
    "timetz_mi_interval",
    "timetz_pl_interval",
    "timetz_zone",
    "timetzdate_pl",
    "to_date",
    "to_number",
    "to_timestamp",
    "to_tsquery",
    "txid_current",
    "width_bucket",
    "xpath",
];

const ARG_CHECKED_NAMES: &[&str] = &[
    "bytea_substr",
    "current_setting",
    "generate_series",
    "interval_part",
    "interval_trunc",
    "json_build_array",
    "json_build_object",
    "jsonb_build_array",
    "jsonb_build_object",
    "nameicregexeq",
    "nameicregexne",
    "nameregexeq",
    "nameregexne",
    "numeric",
    "split_part",
    "substring",
    "text_substr",
    "texticregexeq",
    "texticregexne",
    "textregexeq",
    "textregexne",
    "time_part",
    "timestamp_part",
    "timestamp_trunc",
    "timestamptz_part",
    "timestamptz_trunc",
    "timestamptz_trunc_zone",
    "timetz_part",
];

const VOLATILE_QUIET_NAMES: &[&str] = &[
    "clock_timestamp",
    "drandom",
    "gen_random_uuid",
    "timeofday",
    "uuidv7",
];

/// Returns `true` if `name` is in the known builtin raising-function registry.
pub fn is_raising_builtin_name(name: &str) -> bool {
    RAISING_NAMES.binary_search(&name).is_ok()
}

/// Returns `true` if `src` is a volatile 0-arg builtin that never raises.
pub fn is_volatile_quiet_name(src: &str) -> bool {
    VOLATILE_QUIET_NAMES.binary_search(&src).is_ok()
}

/// Classifies a PG builtin proname/prosrc into `BUILTIN_{NEVER,ALWAYS,CHECK_ARGS}`.
pub fn classify_builtin_name(name: &str) -> u8 {
    if name.starts_with("pg_advisory_") || name.starts_with("pg_try_advisory_") {
        return BUILTIN_ALWAYS_RAISES;
    }
    if let Some(rest) = name.strip_prefix("jsonb_path_") {
        if name.contains("_opr") {
            return BUILTIN_NEVER_RAISES;
        }
        return if rest.starts_with("match") {
            BUILTIN_ALWAYS_RAISES
        } else {
            BUILTIN_CHECK_ARGS
        };
    }
    if name == "numeric_int4" || ARG_CHECKED_NAMES.binary_search(&name).is_ok() {
        return BUILTIN_CHECK_ARGS;
    }
    if is_raising_builtin_name(name) {
        if (name.starts_with("int") && (name.contains("div") || name.contains("mod")))
            || name.starts_with("date")
            || name.starts_with("time")
            || name.starts_with("interval")
            || matches!(
                name,
                "integer_pl_date" | "overlaps_timestamp" | "mul_d_interval" | "float8_timestamptz"
            )
            || name.starts_with("justify_")
        {
            return BUILTIN_CHECK_ARGS;
        }
        return BUILTIN_ALWAYS_RAISES;
    }
    if let Some(rest) = name.strip_prefix("int") {
        let w = rest
            .bytes()
            .take_while(|b| matches!(b, b'2' | b'4' | b'8'))
            .count();
        if (1..=2).contains(&w) {
            let op = &rest[w..];
            if matches!(op, "pl" | "mi" | "mul" | "um" | "abs") {
                return BUILTIN_CHECK_ARGS;
            }
        }
    }
    BUILTIN_NEVER_RAISES
}

/// Combines proname and prosrc classifications (`CHECK_ARGS` > `ALWAYS_RAISES` > `NEVER_RAISES`).
pub fn classify_builtin_pair(proname: &str, prosrc: &str) -> u8 {
    let c1 = classify_builtin_name(proname);
    let c2 = if proname == prosrc {
        c1
    } else {
        classify_builtin_name(prosrc)
    };
    if c1 == BUILTIN_CHECK_ARGS || c2 == BUILTIN_CHECK_ARGS {
        BUILTIN_CHECK_ARGS
    } else if c1 == BUILTIN_ALWAYS_RAISES || c2 == BUILTIN_ALWAYS_RAISES {
        BUILTIN_ALWAYS_RAISES
    } else {
        BUILTIN_NEVER_RAISES
    }
}

/// Cached `pg_proc` classification record (`BuiltinProcCacheEntry`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BuiltinProcEntry {
    pub fid: u32,
    pub epoch: u64,
    pub prorettype: u32,
    pub cls: u8,
    pub provolatile: u8,
    pub proretset: bool,
    pub vol_quiet_noargs: bool,
}

pub(crate) const BUILTIN_PROC_CACHE_N: usize = 512;
const BUILTIN_PROC_CACHE_MASK: usize = BUILTIN_PROC_CACHE_N - 1;
const BUILTIN_PROC_CACHE_PROBES: usize = 8;

/// 512-slot generation-tagged open-addressed cache for builtin `pg_proc` raising classification.
#[derive(Debug)]
pub struct BuiltinProcCache {
    slots: Box<[BuiltinProcEntry; BUILTIN_PROC_CACHE_N]>,
}

impl Default for BuiltinProcCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinProcCache {
    pub fn new() -> Self {
        Self {
            slots: Box::new([BuiltinProcEntry::default(); BUILTIN_PROC_CACHE_N]),
        }
    }

    #[inline]
    fn hash_slot(fid: u32) -> usize {
        (fid.wrapping_mul(2_654_435_761) as usize) & BUILTIN_PROC_CACHE_MASK
    }

    /// Looks up `(fid, epoch)`. Returns `Ok(entry)` on hit, or `Err(slot_idx)` to populate on miss.
    pub fn lookup(&self, fid: u32, epoch: u64) -> Result<BuiltinProcEntry, usize> {
        let h = Self::hash_slot(fid);
        let mut free_slot = None;
        for i in 0..BUILTIN_PROC_CACHE_PROBES {
            let idx = (h + i) & BUILTIN_PROC_CACHE_MASK;
            let e = self.slots[idx];
            if e.epoch == epoch && e.fid == fid {
                return Ok(e);
            }
            if free_slot.is_none() && (e.epoch != epoch || e.fid == 0) {
                free_slot = Some(idx);
            }
        }
        Err(free_slot.unwrap_or(h))
    }

    /// Inserts `entry` into `slot_idx`.
    #[inline]
    pub fn store(&mut self, slot_idx: usize, entry: BuiltinProcEntry) {
        self.slots[slot_idx & BUILTIN_PROC_CACHE_MASK] = entry;
    }
}

// ============================================================================
// 2. Cube linear integer math (`src/agg/cube.c`)
// ============================================================================

pub(crate) const PG_INT2OID: u32 = 21;
pub(crate) const PG_INT4OID: u32 = 23;
pub(crate) const PG_INT8OID: u32 = 20;
pub(crate) const PG_BOOLOID: u32 = 16;
pub(crate) const PG_FLOAT4OID: u32 = 700;
pub(crate) const PG_FLOAT8OID: u32 = 701;
pub(crate) const PG_NUMERICOID: u32 = 1700;
pub(crate) const PG_DATEOID: u32 = 1082;
pub(crate) const PG_TIMESTAMPOID: u32 = 1114;
pub(crate) const PG_TIMESTAMPTZOID: u32 = 1184;
pub(crate) const PG_TEXTOID: u32 = 25;
pub(crate) const PG_VARCHAROID: u32 = 1043;
const PG_UNKNOWNOID: u32 = 705;
const PG_UUIDOID: u32 = 2950;
const PG_JSONOID: u32 = 114;
const PG_JSONBOID: u32 = 3802;
const PG_VARHDRSZ: i32 = 4;

/// Parses a PostgreSQL integer `+`/`-`/`*` function name (`int8pl`, `int48mi`, `int2mul`, ...).
/// Returns `b'+'`, `b'-'`, `b'*'`, or `0`.
pub fn parse_pg_int_op(fn_name: &str) -> u8 {
    let Some(rest) = fn_name.strip_prefix("int") else {
        return 0;
    };
    let w = rest
        .bytes()
        .take_while(|b| matches!(b, b'2' | b'4' | b'8'))
        .count();
    if !(1..=2).contains(&w) {
        return 0;
    }
    match &rest[w..] {
        "pl" => b'+',
        "mi" => b'-',
        "mul" => b'*',
        _ => 0,
    }
}

/// Checks whether `mul * x + add` stays within the signed integer type `typid` for all `x in [lo, hi]`.
#[inline]
pub fn linear_fits_type(mul: i64, add: i64, typid: u32, lo: i64, hi: i64) -> bool {
    let (tmin, tmax): (i128, i128) = match typid {
        PG_INT2OID => (i128::from(i16::MIN), i128::from(i16::MAX)),
        PG_INT4OID => (i128::from(i32::MIN), i128::from(i32::MAX)),
        _ => (i128::from(i64::MIN), i128::from(i64::MAX)),
    };
    let at_lo = i128::from(mul) * i128::from(lo) + i128::from(add);
    let at_hi = i128::from(mul) * i128::from(hi) + i128::from(add);
    at_lo >= tmin && at_lo <= tmax && at_hi >= tmin && at_hi <= tmax
}

/// Computes `mul * sum + add * n` in 128-bit signed arithmetic; returns `None` on overflow.
#[inline]
pub fn linear_transform_sum(
    mul: i64,
    add: i64,
    sum_lo: u64,
    sum_hi: i64,
    n: i64,
) -> Option<(u64, i64)> {
    let s = (((sum_hi as u64 as u128) << 64) | u128::from(sum_lo)) as i128;
    let p = s.checked_mul(i128::from(mul))?;
    let r = p.checked_add(i128::from(add) * i128::from(n))?;
    Some((r as u64, (r >> 64) as i64))
}

/// Returns whether `datum_to_json[b]_internal` on OID `t` never raises.
#[inline]
pub const fn agg_json_value_type_safe(t: u32, is_jsonb: bool) -> bool {
    matches!(
        t,
        PG_TEXTOID
            | PG_VARCHAROID
            | PG_UNKNOWNOID
            | PG_BOOLOID
            | PG_INT2OID
            | PG_INT4OID
            | PG_INT8OID
            | PG_FLOAT4OID
            | PG_FLOAT8OID
            | PG_NUMERICOID
            | PG_DATEOID
            | PG_TIMESTAMPOID
            | PG_TIMESTAMPTZOID
            | PG_UUIDOID
            | PG_JSONBOID
    ) || (!is_jsonb && t == PG_JSONOID)
}

// ============================================================================
// 3. Multi-limb numeric wire digits, NaN mask check, genkeys heuristics
//    (`src/agg/datum.c`)
// ============================================================================

/// Converts up to 4 little-endian `u64` magnitude words scaled by `10^-scale` into
/// PostgreSQL base-10000 wire digits (least-significant digit first), returning `(digits, len, weight)`.
pub fn numeric_words_to_pg_digits(words: &[u64], scale: i32) -> ([u16; 21], usize, i32) {
    const POWERS: [u32; 4] = [1, 10, 100, 1000];
    let pad = ((4 - (scale % 4)) % 4) as usize;
    let mut limbs = [0u64; 4];
    let mut nwords = words.len().min(4);
    limbs[..nwords].copy_from_slice(&words[..nwords]);

    let mut digits = [0u16; 21];
    let mut carry = 0u32;
    let mut n = 0usize;

    while nwords > 0 {
        let mut rem = 0u128;
        for i in (0..nwords).rev() {
            let part = (rem << 64) | u128::from(limbs[i]);
            limbs[i] = (part / 10_000) as u64;
            rem = part % 10_000;
        }
        let group = (rem as u32) * POWERS[pad] + carry;
        digits[n] = (group % 10_000) as u16;
        n += 1;
        carry = group / 10_000;
        while nwords > 0 && limbs[nwords - 1] == 0 {
            nwords -= 1;
        }
    }
    if carry != 0 {
        digits[n] = carry as u16;
        n += 1;
    }
    let weight = (n as i32) - 1 - (scale + pad as i32) / 4;
    (digits, n, weight)
}

/// Returns `true` if any active row in `mask` has its NaN bit set in `nan`.
#[inline]
pub fn mask_has_nan_overlap(nan: &[u64], mask: &[u64], n_raw: u16) -> bool {
    let nw = (n_raw as usize).div_ceil(64).min(nan.len()).min(mask.len());
    for w in 0..nw {
        if (nan[w] & mask[w]) != 0 {
            return true;
        }
    }
    false
}

/// Computes `sift_agg_genkeys_presize` target slot count (`0` means skip presizing).
#[inline]
pub fn genkeys_presize_target(est: u64, budget: u64, ng: i32) -> u32 {
    const VEC_LEN_4X: u64 = 4 * 2048;
    if ng <= 0 || est < VEC_LEN_4X || budget < 512 * 1024 {
        return 0;
    }
    let room = if budget == u64::MAX {
        65_536
    } else {
        (budget / 8 / (ng as u64)) / 64
    };
    if room <= 64 {
        return 0;
    }
    est.min(65_536).min(room) as u32
}

/// Updates raw-key cache adaptive bypass counters; returns `true` when raw cache should be bypassed.
#[inline]
pub fn genkeys_raw_probe_step(probes: &mut u16, misses: &mut u16, was_miss: bool) -> bool {
    *probes = probes.wrapping_add(1);
    if was_miss {
        *misses = misses.wrapping_add(1);
    }
    if *probes >= 1024 {
        if u32::from(*misses) * 4 > u32::from(*probes) * 3 {
            return true;
        }
        *probes = 0;
        *misses = 0;
    }
    false
}

// ============================================================================
// 4. Vexpr type decoding, Bounds merging, OpenScan selection mask, Order/Group helpers
//    (`src/agg/{vexpr,bounds,open_scan,order/latest,group/group}.c`)
// ============================================================================

use sift_abi::agg::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128};

/// Decodes `(typid, typmod)` for `sift_agg_vec_type`; returns `Some((vec_type, prec, scale))`.
#[inline]
pub fn agg_vec_type_decode(typid: u32, typmod: i32) -> Option<(u32, i32, i16)> {
    match typid {
        PG_INT2OID | PG_INT4OID | PG_DATEOID => Some((SVEC_I32, 0, 0)),
        PG_INT8OID | PG_TIMESTAMPOID | PG_TIMESTAMPTZOID => Some((SVEC_I64, 0, 0)),
        PG_FLOAT4OID | PG_FLOAT8OID => Some((SVEC_F64, 0, 0)),
        PG_NUMERICOID => {
            if typmod < PG_VARHDRSZ {
                return None;
            }
            let prec = ((typmod - PG_VARHDRSZ) >> 16) & 0xffff;
            let scale = ((((typmod - PG_VARHDRSZ) & 0x7ff) ^ 1024) - 1024) as i16;
            if (1..=38).contains(&prec) && scale >= 0 && i32::from(scale) <= prec {
                let vtype = if prec <= 18 { SVEC_NUM64 } else { SVEC_NUM128 };
                Some((vtype, prec, scale))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Checks whether a COALESCE fallback constant `d` fails `d <cmp> v` (making NULL unmatchable).
#[inline]
pub const fn coalesce_fallback_rejects(cmp: i32, d: i64, v: i64) -> bool {
    // Matches SiftCmpOp: 0=EQ, 1=NE, 2=LT, 3=LE, 4=GT, 5=GE.
    (cmp == 0 && d != v)
        || (cmp == 4 && d <= v)
        || (cmp == 5 && d < v)
        || (cmp == 2 && d >= v)
        || (cmp == 3 && d > v)
}

/// Bound entry used by `agg_bound_merge` and `agg_range_is_empty`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BoundSlot {
    pub slot: i32,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub isnull: bool,
}

/// Merges `(slot, has_lo, lo, has_hi, hi)` into `bounds[..*n]` (up to `bounds.len()`).
pub fn agg_bound_merge(
    bounds: &mut [BoundSlot],
    n: &mut usize,
    slot: i32,
    has_lo: bool,
    lo: i64,
    has_hi: bool,
    hi: i64,
) {
    let isnull = !has_lo && !has_hi;
    let cur_n = (*n).min(bounds.len());
    for b in &mut bounds[..cur_n] {
        if b.slot != slot || b.isnull != isnull {
            continue;
        }
        if has_lo {
            b.lo = if b.has_lo { b.lo.max(lo) } else { lo };
        }
        if has_hi {
            b.hi = if b.has_hi { b.hi.min(hi) } else { hi };
        }
        b.has_lo |= has_lo;
        b.has_hi |= has_hi;
        return;
    }
    if cur_n < bounds.len() {
        bounds[cur_n] = BoundSlot {
            slot,
            has_lo,
            has_hi,
            lo,
            hi,
            isnull,
        };
        *n = cur_n + 1;
    }
}

/// Returns `true` if any column in `bounds` has contradicting `lo > hi`.
pub fn agg_range_is_empty(bounds: &[BoundSlot]) -> bool {
    for a in bounds {
        if !a.has_lo {
            continue;
        }
        for b in bounds {
            if a.slot == b.slot && b.has_hi && a.lo > b.hi {
                return true;
            }
        }
    }
    false
}

/// Builds a `SiftBatchSel` bitmap from an optional source mask and row count `n_raw`.
/// Returns `(n_active, all_active)`.
pub fn build_batch_sel_mask(
    src_mask: Option<&[u64]>,
    n_raw: u16,
    dst_mask: &mut [u64; VEC_WORDS],
) -> (u16, bool) {
    let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
    *dst_mask = [0u64; VEC_WORDS];
    let mut n_active = 0u32;
    for (w, dst) in dst_mask.iter_mut().enumerate().take(nw) {
        let mut word = src_mask.and_then(|s| s.get(w).copied()).unwrap_or(!0u64);
        if w + 1 == nw && (n_raw & 63) != 0 {
            word &= (1u64 << (n_raw & 63)) - 1;
        }
        *dst = word;
        n_active += word.count_ones();
    }
    let na = n_active as u16;
    (na, na == n_raw)
}

/// Parses a `row_number() <op> n` bound (`=` / `<=` / `<`, optionally swapped).
#[inline]
pub fn order_row_bound(op_name: &str, swapped: bool, n: i64) -> i64 {
    if op_name == "=" {
        i64::from(n == 1)
    } else if op_name == if swapped { ">=" } else { "<=" } {
        n.max(0)
    } else if op_name == if swapped { ">" } else { "<" } {
        if n > 1 { n - 1 } else { 0 }
    } else {
        0
    }
}

/// Returns `(byte_width, signed)` for inline key packing (`pack_plan` in `src/agg/group/group.c`).
#[inline]
pub const fn group_pack_oid_width(typid: u32) -> (u8, bool) {
    let width = match typid {
        PG_BOOLOID => 1,
        PG_INT2OID => 2,
        PG_INT4OID | PG_DATEOID => 4,
        PG_INT8OID | PG_TIMESTAMPOID | PG_TIMESTAMPTZOID => 8,
        _ => 0,
    };
    (width, typid != PG_BOOLOID)
}

/// Folds `xs` selected by bitmap `mk` into `sum` using exact row-major `sift_f8_add` semantics.
/// Returns `None` if adding two finite values overflows to infinity.
pub fn group_sum_f64_exact_batch(
    mut sum: f64,
    xs: &[f64],
    mk: &[u64],
    n_raw: u16,
    nan_next_mask: u8,
) -> Option<f64> {
    let nr = (n_raw as usize).min(xs.len());
    let nw = nr.div_ceil(64).min(mk.len());
    for (w, &mw) in mk.iter().enumerate().take(nw) {
        let mut bits = mw;
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if r < nr {
                let next = xs[r];
                if sum.is_nan() || next.is_nan() {
                    let bit = 2 * u8::from(f8_is_signaling(sum)) + u8::from(f8_is_signaling(next));
                    let keep_prev =
                        sum.is_nan() && (!next.is_nan() || ((nan_next_mask >> bit) & 1) == 0);
                    sum = f8_quiet(if keep_prev { sum } else { next });
                } else {
                    let res = sum + next;
                    if res.is_infinite() && !sum.is_infinite() && !next.is_infinite() {
                        return None;
                    }
                    sum = res;
                }
            }
        }
    }
    Some(sum)
}

// ============================================================================
// 5. Session rollup/index miss registry (`src/agg/stats.c`)
// ============================================================================

pub(crate) const STATS_MISSES_CAP: usize = 256;
pub(crate) const STATS_ADVICE_MAX_LEN: usize = 4095;

/// One session rollup-miss / index-advice record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollupMissEntry {
    pub rel: u32,
    pub table: u32,
    pub slug: String,
    pub advice: String,
    pub fixable: bool,
    pub index_only: bool,
    pub scans: i64,
    pub units: i64,
}

/// Bounded 256-entry registry replacing static `Miss misses[256]` + `qsort` in `src/agg/stats.c`.
#[derive(Debug, Default)]
pub struct RollupMissTable {
    entries: Vec<RollupMissEntry>,
}

impl RollupMissTable {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn record_rollup_miss(
        &mut self,
        rel: u32,
        slug: &str,
        fixable: bool,
        scans: i64,
        units: i64,
    ) {
        if rel == 0 || slug.is_empty() || units <= 0 {
            return;
        }
        for e in &mut self.entries {
            if e.rel == rel && e.fixable == fixable && e.slug == slug {
                e.scans += scans;
                e.units += units;
                return;
            }
        }
        if self.entries.len() < STATS_MISSES_CAP {
            self.entries.push(RollupMissEntry {
                rel,
                table: 0,
                slug: slug.to_owned(),
                advice: String::new(),
                fixable,
                index_only: false,
                scans,
                units,
            });
        }
    }

    pub fn needs_rollup_advice(&self, rel: u32, slug: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.rel == rel && e.fixable && e.advice.is_empty() && e.slug == slug)
    }

    pub fn attach_rollup_advice(&mut self, rel: u32, slug: &str, table: u32, advice: &str) {
        if advice.len() > STATS_ADVICE_MAX_LEN {
            return;
        }
        for e in &mut self.entries {
            if e.rel == rel && e.fixable && e.advice.is_empty() && e.slug == slug {
                e.advice = advice.to_owned();
                e.table = table;
                return;
            }
        }
    }

    pub fn record_index_advice(&mut self, rel: u32, slug: &str, units: i64, ddl: &str) {
        if ddl.len() > STATS_ADVICE_MAX_LEN {
            return;
        }
        for e in &mut self.entries {
            if e.index_only && e.rel == rel && e.advice == ddl {
                e.scans += 1;
                e.units = e.units.max(units);
                return;
            }
        }
        if self.entries.len() < STATS_MISSES_CAP {
            self.entries.push(RollupMissEntry {
                rel,
                table: rel,
                slug: slug.to_owned(),
                advice: ddl.to_owned(),
                fixable: false,
                index_only: true,
                scans: 1,
                units,
            });
        }
    }

    pub fn get(&self, idx: usize) -> Option<&RollupMissEntry> {
        self.entries.get(idx)
    }

    /// Returns indices sorted by `(fixable desc, scans desc, rel asc, slug asc)`.
    pub fn sorted_indices(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        sift_host::sort::sort_by(&mut order[..], &mut |&ia, &ib| {
            let a = &self.entries[ia];
            let b = &self.entries[ib];
            b.fixable
                .cmp(&a.fixable)
                .then_with(|| b.scans.cmp(&a.scans))
                .then_with(|| a.rel.cmp(&b.rel))
                .then_with(|| a.slug.cmp(&b.slug))
        });
        order
    }
}
