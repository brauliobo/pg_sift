//! C-ABI FFI exports for `src/agg/plan/shape.h` and `src/agg/refuse.h`
//! (`src/agg/plan/shape.c`, `src/agg/refuse/emit.c`), backed by
//! `sift_plan_ir::{shape, refusal}`.

use core::slice;

use crate::agg::plan::common::write_opt;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_plan_ir::expr::Interval16;
use sift_plan_ir::refusal::RefusalSlug;
use sift_plan_ir::shape::{
    AsofCmp, AsofDir, AsofShape, DateBinShape, FilterReg, GraceJoinType, JoinShape, ShapeVerdict,
    WinArgType, WinShape, WinShapeFunc, WinxKind, check_asof_shape, check_datebin_shape,
    check_join_shape, check_winx_shape, shape_build_bytes,
};
use sift_plan_ir::types::JoinType;

// ============================================================================
// 1. FILTER clause deduplicating registry (`SiftFilterReg`)
// ============================================================================

/// Rust backing state for opaque `SiftFilterReg`.
#[derive(Debug)]
pub struct SiftRsFilterReg {
    inner: FilterReg,
}

/// Creates a `SiftRsFilterReg` with upper bound `max_filters`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_freg_create(max_filters: u32) -> *mut SiftRsFilterReg {
    Box::into_raw(Box::new(SiftRsFilterReg {
        inner: FilterReg::with_limit(max_filters as usize),
    }))
}

/// Drops a `SiftRsFilterReg`.
///
/// # Safety
/// `r` must be null or returned by `sift_rs_freg_create` and not yet dropped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_freg_drop(r: *mut c_void) {
    if !r.is_null() {
        // SAFETY: `r` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(r.cast::<SiftRsFilterReg>())) };
    }
}

/// Registers canonical clause bytes, returning its bit index or `-1` on overflow.
///
/// # Safety
/// `r` must be valid; `canon` must hold `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_freg_add(
    r: *mut SiftRsFilterReg,
    canon: *const c_void,
    len: u32,
) -> c_int {
    // SAFETY: caller passes valid handle.
    let Some(reg) = (unsafe { r.as_mut() }) else {
        return -1;
    };
    let bytes = if len == 0 || canon.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `canon` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(canon.cast::<u8>(), len as usize) }
    };
    reg.inner.add(bytes).map_or(-1, |idx| idx as c_int)
}

/// Returns count of registered clauses (`sift_freg_count`).
///
/// # Safety
/// `r` must be null or a valid readable `SiftRsFilterReg`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_freg_count(r: *const SiftRsFilterReg) -> c_int {
    // SAFETY: caller passes valid handle.
    unsafe { r.as_ref() }.map_or(0, |reg| reg.inner.count() as c_int)
}

/// Truncates registered clauses to `n` (`sift_freg_truncate`).
///
/// # Safety
/// `r` must be null or a valid mutable `SiftRsFilterReg`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_freg_truncate(r: *mut SiftRsFilterReg, n: c_int) {
    // SAFETY: caller passes valid handle.
    if let Some(reg) = unsafe { r.as_mut() }
        && n >= 0
    {
        reg.inner.truncate(n as usize);
    }
}

// ============================================================================
// 2. Pure Operator Shape Validators (`src/agg/plan/shape.h`)
// ============================================================================

/// C-ABI mirror of `SiftJoinShape`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftJoinShape {
    pub join_type: c_int,
    pub nequi: c_int,
    pub nother: c_int,
    pub nunhashable: c_int,
    pub build_rows: f64,
    pub build_width: f64,
    pub hash_mem_bytes: u64,
}

/// C-ABI mirror of `SiftAsofShape`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftAsofShape {
    pub join_type: c_int,
    pub on_true: bool,
    pub single_table: bool,
    pub limit_one: bool,
    pub has_offset: bool,
    pub nsort: c_int,
    pub sort_on_ts: bool,
    pub sort_desc: bool,
    pub nkey_eq: c_int,
    pub nts_cmp: c_int,
    pub ts_cmp: c_int,
    pub nother: c_int,
    pub types_ok: bool,
}

/// C-ABI mirror of `SiftAsofSpec` (`src/agg/join/asof.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftAsofSpec {
    pub dir: c_int,
    pub strict: bool,
}

/// C-ABI mirror of `SiftInterval16` (`src/agg/vec.h`, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftInterval16 {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// C-ABI mirror of `SiftDateBinShape` (`src/agg/plan/shape.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftDateBinShape {
    pub stride_const: bool,
    pub stride_null: bool,
    pub origin_const: bool,
    pub origin_null: bool,
    pub source_ok: bool,
    pub stride: SiftInterval16,
    pub origin: i64,
}

/// C-ABI mirror of `SiftDateBin` (`src/agg/win/datebin.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftDateBin {
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub stride_status: c_int,
}

/// C-ABI mirror of `SiftWinShapeFunc`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftWinShapeFunc {
    pub kind: c_int,
    pub arg_type: c_int,
    pub has_filter: bool,
    pub known: bool,
}

/// C-ABI mirror of `SiftWinShape`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftWinShape {
    pub nfuncs: c_int,
    pub func: *const SiftWinShapeFunc,
    pub frame_from_start: bool,
    pub window_mode: bool,
    pub topk: bool,
}

#[inline]
const fn verdict_to_c(v: ShapeVerdict) -> c_int {
    match v {
        ShapeVerdict::Ok => 0,
        ShapeVerdict::FilterTooMany => 1,
        ShapeVerdict::JoinType => 2,
        ShapeVerdict::JoinNoEqui => 3,
        ShapeVerdict::JoinResidual => 4,
        ShapeVerdict::JoinUnhashable => 5,
        ShapeVerdict::JoinFits => 6,
        ShapeVerdict::AsofJoinType => 7,
        ShapeVerdict::AsofSubquery => 8,
        ShapeVerdict::AsofLimit => 9,
        ShapeVerdict::AsofOffset => 10,
        ShapeVerdict::AsofOrder => 11,
        ShapeVerdict::AsofNoKey => 12,
        ShapeVerdict::AsofKeys => 13,
        ShapeVerdict::AsofTsQual => 14,
        ShapeVerdict::AsofOtherQual => 15,
        ShapeVerdict::AsofOn => 16,
        ShapeVerdict::AsofType => 17,
        ShapeVerdict::DateBinArgs => 18,
        ShapeVerdict::DateBinStride => 19,
        ShapeVerdict::DateBinMonths => 20,
        ShapeVerdict::DateBinOrigin => 21,
        ShapeVerdict::DateBinType => 22,
        ShapeVerdict::WinFunc => 23,
        ShapeVerdict::WinType => 24,
        ShapeVerdict::WinFrame => 25,
        ShapeVerdict::WinNoNeed => 26,
    }
}

#[inline]
const fn ssj_to_ir(t: c_int) -> JoinType {
    match t {
        0 => JoinType::Inner,
        1 => JoinType::Left,
        2 => JoinType::Right,
        3 => JoinType::Full,
        4 => JoinType::Semi,
        5 => JoinType::Anti,
        _ => JoinType::Other,
    }
}

/// Estimated build-side hash table bytes (`sift_shape_build_bytes`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_shape_build_bytes(rows: f64, width: f64) -> u64 {
    shape_build_bytes(rows, width)
}

/// Validates Grace hash join shape (`sift_shape_join`).
///
/// # Safety
/// `s` and `join_type_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shape_join(
    s: *const SiftJoinShape,
    join_type_out: *mut c_int,
) -> c_int {
    // SAFETY: caller passes valid `s`.
    let Some(sh) = (unsafe { s.as_ref() }) else {
        return verdict_to_c(ShapeVerdict::JoinType);
    };
    let ir = JoinShape {
        join_type: ssj_to_ir(sh.join_type),
        nequi: sh.nequi.max(0) as u32,
        nother: sh.nother.max(0) as u32,
        nunhashable: sh.nunhashable.max(0) as u32,
        build_rows: sh.build_rows,
        build_width: sh.build_width,
        hash_mem_bytes: 0, // C `sift_shape_join` leaves budget comparison to caller
    };
    match check_join_shape(&ir) {
        Ok(jt) => {
            // C `SiftJoinType` order in `agg/join/grace.h`:
            // SGJ_INNER=0, SGJ_LEFT=1, SGJ_SEMI=2, SGJ_ANTI=3, SGJ_RIGHT=4, SGJ_FULL=5
            let c_jt = match jt {
                GraceJoinType::Inner => 0,
                GraceJoinType::Left => 1,
                GraceJoinType::Semi => 2,
                GraceJoinType::Anti => 3,
                GraceJoinType::Right => 4,
                GraceJoinType::Full => 5,
            };
            // SAFETY: caller passes valid writable `join_type_out`.
            if let Some(out) = unsafe { join_type_out.as_mut() } {
                *out = c_jt;
            }
            verdict_to_c(ShapeVerdict::Ok)
        }
        Err(v) => verdict_to_c(v),
    }
}

/// Validates lateral ASOF join shape (`sift_shape_asof`).
///
/// # Safety
/// `s` and `spec_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shape_asof(
    s: *const SiftAsofShape,
    spec_out: *mut SiftAsofSpec,
) -> c_int {
    // SAFETY: caller passes valid `s`.
    let Some(sh) = (unsafe { s.as_ref() }) else {
        return verdict_to_c(ShapeVerdict::AsofJoinType);
    };
    let ir = AsofShape {
        join_type: ssj_to_ir(sh.join_type),
        on_true: sh.on_true,
        single_table: sh.single_table,
        limit_one: sh.limit_one,
        has_offset: sh.has_offset,
        nsort: sh.nsort.max(0) as u32,
        sort_on_ts: sh.sort_on_ts,
        sort_desc: sh.sort_desc,
        nkey_eq: sh.nkey_eq.max(0) as u32,
        nts_cmp: sh.nts_cmp.max(0) as u32,
        ts_cmp: match sh.ts_cmp {
            0 => AsofCmp::Le,
            1 => AsofCmp::Lt,
            2 => AsofCmp::Ge,
            _ => AsofCmp::Gt,
        },
        nother: sh.nother.max(0) as u32,
        types_ok: sh.types_ok,
    };
    match check_asof_shape(&ir) {
        Ok(sp) => {
            // SAFETY: caller passes valid writable `spec_out`.
            if let Some(out) = unsafe { spec_out.as_mut() } {
                *out = SiftAsofSpec {
                    dir: match sp.dir {
                        AsofDir::Backward => 0,
                        AsofDir::Forward => 1,
                    },
                    strict: sp.strict,
                };
            }
            verdict_to_c(ShapeVerdict::Ok)
        }
        Err(v) => verdict_to_c(v),
    }
}

/// Validates `date_bin` shape and initializes `out` (`sift_shape_datebin`).
///
/// # Safety
/// `s` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shape_datebin(
    s: *const SiftDateBinShape,
    out: *mut SiftDateBin,
) -> c_int {
    // SAFETY: caller passes valid `s`.
    let Some(sh) = (unsafe { s.as_ref() }) else {
        return verdict_to_c(ShapeVerdict::DateBinArgs);
    };
    let ir = DateBinShape {
        stride_const: sh.stride_const,
        stride_null: sh.stride_null,
        origin_const: sh.origin_const,
        origin_null: sh.origin_null,
        source_ok: sh.source_ok,
        stride: Interval16 {
            time_us: sh.stride.time,
            days: sh.stride.day,
            months: sh.stride.month,
        },
        origin: sh.origin,
    };
    match check_datebin_shape(&ir) {
        Ok(spec) => {
            // SAFETY: caller passes valid writable `out`.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = SiftDateBin {
                    stride_us: spec.stride_us,
                    origin: spec.origin_us,
                    date_source: false,
                    out_date: false,
                    stride_status: 0, // SDB_OK
                };
            }
            verdict_to_c(ShapeVerdict::Ok)
        }
        Err(v) => {
            // SAFETY: caller passes valid writable `out` (or null).
            if let Some(o) = unsafe { out.as_mut() } {
                let st = match v {
                    ShapeVerdict::DateBinOrigin => 1, // SDB_ORIGIN_RANGE
                    ShapeVerdict::DateBinMonths => 2, // SDB_STRIDE_MONTHS
                    _ => 4,                           // SDB_STRIDE_NOT_POSITIVE
                };
                *o = SiftDateBin {
                    stride_us: 0,
                    origin: sh.origin,
                    date_source: false,
                    out_date: false,
                    stride_status: st,
                };
            }
            verdict_to_c(v)
        }
    }
}

/// Checks `SiftWinx` eligibility (`sift_shape_winx`).
///
/// # Safety
/// `s` must be valid; `s.func` must hold `s.nfuncs` items when `s.nfuncs > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shape_winx(s: *const SiftWinShape) -> c_int {
    // SAFETY: caller passes valid `s`.
    let Some(sh) = (unsafe { s.as_ref() }) else {
        return verdict_to_c(ShapeVerdict::WinFrame);
    };
    let n = sh.nfuncs.max(0) as usize;
    let c_funcs = if n > 0 && !sh.func.is_null() {
        // SAFETY: caller guarantees `sh.func` holds `n` readable elements.
        unsafe { slice::from_raw_parts(sh.func, n) }
    } else {
        &[][..]
    };
    let funcs: Vec<WinShapeFunc> = c_funcs
        .iter()
        .map(|f| {
            // Map all 16 `SiftWinxKind` values (`agg/win/datebin.h`) to `sift_plan_ir::shape::WinxKind`.
            // `SWX_COUNT_STAR` (3) takes no arg (like `RowNumber`); `SWX_LAG..FIRST_VALUE` (9..=11) take an arg (like `Min`).
            let kind = match f.kind {
                0 | 3 => WinxKind::RowNumber,
                1 => WinxKind::Rank,
                2 => WinxKind::DenseRank,
                4 => WinxKind::Count,
                5 => WinxKind::Sum,
                6 => WinxKind::Avg,
                7 | 9..=11 => WinxKind::Min,
                8 => WinxKind::Max,
                12 => WinxKind::VarPop,
                13 => WinxKind::VarSamp,
                14 => WinxKind::StddevPop,
                _ => WinxKind::StddevSamp,
            };
            // `SiftVecType`: SVEC_I32=1, SVEC_I64=2, SVEC_F64=3, SVEC_NUM64=4, SVEC_NUM128=5
            let arg_type = match f.arg_type {
                1 => WinArgType::I32,
                2 => WinArgType::I64,
                3 => WinArgType::F64,
                4 => WinArgType::Num64,
                5 => WinArgType::Num128,
                _ => WinArgType::Other,
            };
            WinShapeFunc {
                kind,
                arg_type,
                has_filter: f.has_filter,
                known: f.known,
            }
        })
        .collect();
    let ir = WinShape {
        funcs,
        frame_from_start: sh.frame_from_start,
        window_mode: sh.window_mode,
        topk: sh.topk,
    };
    verdict_to_c(check_winx_shape(&ir))
}

// ============================================================================
// 3. Refusal Registry & Labels (`src/agg/refuse/emit.c`)
// ============================================================================

struct RefusalCRow {
    slug: &'static CStr,
    text: &'static CStr,
    action: &'static CStr,
    limit: bool,
}

const REFUSAL_ROWS: [RefusalCRow; 25] = [
    RefusalCRow {
        slug: c"other",
        text: c"the shape is not one the aggregate pushdown proves, and no more specific reason is recorded",
        action: c"Try a simpler form of the statement (one table, a plain GROUP BY) to find the part that is refused, and report the statement if it should be accepted.",
        limit: false,
    },
    RefusalCRow {
        slug: c"no_source",
        text: c"no sift_col index or sift_table covers the table",
        action: c"Create a columnar index: CREATE INDEX ON <table> USING sift_col (<filter_and_group_cols>);",
        limit: false,
    },
    RefusalCRow {
        slug: c"where",
        text: c"a condition of the WHERE or ON clause is not one the scan can test",
        action: c"Test a column of the index with a comparison, IN, BETWEEN, LIKE or IS NULL, or add the column or expression the condition reads to the sift_col index.",
        limit: false,
    },
    RefusalCRow {
        slug: c"aggregate",
        text: c"an aggregate, or its FILTER, DISTINCT or ORDER BY, is not one the scan computes",
        action: c"Use aggregates supported by SiftAgg (see docs/AGG.md) without the unsupported clause, or compute the remaining aggregates in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"key",
        text: c"a GROUP BY key, a grouping set or an output of the statement is not one the scan computes",
        action: c"Group by columns of the index or expressions of them (date_trunc, date_bin, arithmetic), and compute the other outputs in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"jsonb",
        text: c"the statement reads both the JSON type and the value of a key, and the leaf of the key cannot hold the values of the other types its type test leaves out",
        action: c"Test the type in the WHERE clause (jsonb_typeof(doc -> 'k') = 'number'), whose scan keys drop the other rows before the value is read.",
        limit: false,
    },
    RefusalCRow {
        slug: c"json_order",
        text: c"a cast of a JSON value that can raise would run for a row the normal plan tests first and drops",
        action: c"Guard the cast with a type test of the same key (jsonb_typeof(doc -> 'k') = 'number'), or declare the path with the type it is cast to.",
        limit: false,
    },
    RefusalCRow {
        slug: c"format",
        text: c"the format of the index or sift_table lacks a capability the statement needs",
        action: c"Rebuild the index or sift_table in the current format (REINDEX, VACUUM FULL), or compute the part the detail names in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"scope",
        text: c"a join to the scope relation of a scope index is not one the scope read proves equal to the join: the join runs as written",
        action: c"Join the scope relation by its declared member column to the declared column of the table, bind its scope key with an equality or an IN list of constants or parameters, and read no other column of it; the detail names what differs.",
        limit: false,
    },
    RefusalCRow {
        slug: c"topn_shape",
        text: c"the ORDER BY with LIMIT is not over the scanned table's columns with a condition the scan tests",
        action: c"ORDER BY columns of the scanned table with a WHERE filter the scan tests, followed by LIMIT; compute DISTINCT, set operations and windows that are not aggregates over the whole set in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"cost",
        text: c"the normal plan is estimated cheaper than the scan",
        action: c"None needed, the normal plan is estimated cheaper (compare scan_cost vs normal_cost); run ANALYZE <table> if row estimates are stale.",
        limit: false,
    },
    RefusalCRow {
        slug: c"join",
        text: c"the statement joins more tables than the scan looks up, or joins them in a way it does not",
        action: c"Join the fact table to at most 16 small tables, each on equalities of its keys, or aggregate the rest of the join in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"two_arms",
        text: c"the arms of the two level aggregate are not UNION ALL branches of aggregates over one scan, each grouped by a unique row id",
        action: c"Write the arms as UNION ALL branches of aggregates over one scan, each grouped by a unique row id.",
        limit: false,
    },
    RefusalCRow {
        slug: c"window_first",
        text: c"the first rows of each group, asked with a window function (rn = 1, rn <= N), are not the one window of a sub-select the scan computes",
        action: c"Ask the first rows of each group with one window (row_number(), rank() or dense_rank() OVER (PARTITION BY .. ORDER BY ..)) in the sub-select, and compute the others in an outer query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"predicate",
        text: c"the query does not imply the predicate of the derived or base index",
        action: c"Include the partial index predicate in the query's WHERE clause, or build an index that covers the rows requested.",
        limit: false,
    },
    RefusalCRow {
        slug: c"unlinked",
        text: c"the derived index has no usable stored parts for its base",
        action: c"Run sift.maintain on the derived index to populate or refresh it.",
        limit: false,
    },
    RefusalCRow {
        slug: c"detached",
        text: c"the derived index has no usable columnar base",
        action: c"Create or identify a covering Format 2 sift_col index, bind it with ALTER INDEX SET (base = ...), and run sift.maintain.",
        limit: false,
    },
    RefusalCRow {
        slug: c"stale",
        text: c"the stored parts belong to an earlier base or index definition",
        action: c"Run sift.maintain on the derived index to rebuild its stored parts.",
        limit: false,
    },
    RefusalCRow {
        slug: c"serializable",
        text: c"the stored summary cannot cover the scan under SERIALIZABLE",
        action: c"Keep SERIALIZABLE to use the regular plan, or use READ COMMITTED if the query can use that isolation level.",
        limit: false,
    },
    RefusalCRow {
        slug: c"tracking_unsealed",
        text: c"the base index has no current delete tracking seal",
        action: c"Enable track_changes on the base index and run sift.maintain on it.",
        limit: false,
    },
    RefusalCRow {
        slug: c"snapshot",
        text: c"the stored summary is unavailable to this snapshot",
        action: c"Start a new transaction to use a newer snapshot.",
        limit: false,
    },
    RefusalCRow {
        slug: c"staged",
        text: c"the stored summary cannot cover this transaction's staged writes",
        action: c"Commit the writes before reading the stored summary.",
        limit: false,
    },
    RefusalCRow {
        slug: c"derived_shape",
        text: c"the query does not match the stored order, grouping, measures or lookup keys",
        action: c"Inspect the index definition and use its ordering, grouping, measures or lookup keys, or build a derived index for the query.",
        limit: false,
    },
    RefusalCRow {
        slug: c"no_matching_cube",
        text: c"no stored cube covers the requested window or grain",
        action: c"Add a derived summary matching the query window or grain.",
        limit: false,
    },
    RefusalCRow {
        slug: c"group_memory",
        text: c"the groups do not fit the memory of a hash aggregate, and the spill of their partial states makes the scan dearer than the normal plan",
        action: c"None needed, the normal plan spills for less; raise work_mem or hash_mem_multiplier to hold the groups in memory.",
        limit: false,
    },
];

const _: () = assert!(REFUSAL_ROWS.len() == RefusalSlug::ALL.len());

/// Looks up the 1-based refusal registry row (`sift_agg_refusal_row`).
///
/// # Safety
/// `slug`, `text`, `action`, `limit` must be valid writable pointers (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_refusal_row(
    i: c_int,
    slug: *mut *const c_char,
    text: *mut *const c_char,
    action: *mut *const c_char,
    limit: *mut bool,
) -> bool {
    if i < 1 || (i as usize) > REFUSAL_ROWS.len() {
        return false;
    }
    let idx = (i - 1) as usize;
    let meta = RefusalSlug::ALL[idx].meta();
    let row = &REFUSAL_ROWS[idx];
    debug_assert_eq!(row.slug.to_str().ok(), Some(meta.slug));
    // SAFETY: each output pointer is null or valid writable per caller contract.
    unsafe {
        write_opt(slug, row.slug.as_ptr());
        write_opt(text, row.text.as_ptr());
        write_opt(action, row.action.as_ptr());
        write_opt(limit, row.limit || meta.is_limit);
    }
    true
}

/// Maps an arm identifier to its user-facing EXPLAIN label (`candidate_label`).
///
/// # Safety
/// `arm` must be null or a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_refuse_candidate_label(arm: *const c_char) -> *const c_char {
    if arm.is_null() {
        return ptr::null();
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    let Ok(name) = (unsafe { CStr::from_ptr(arm) }).to_str() else {
        return arm;
    };
    match name {
        "single" => c"Aggregate".as_ptr(),
        "two_level" => c"Two-Level Aggregate".as_ptr(),
        "scope" => c"Scope".as_ptr(),
        "topn" => c"Top-N".as_ptr(),
        "window" => c"Window".as_ptr(),
        "search" => c"Search".as_ptr(),
        "index" => c"Index scan".as_ptr(),
        "sift_proj" => c"Projection".as_ptr(),
        "sift_preagg" => c"Preaggregate".as_ptr(),
        "sift_scope" => c"Scope index".as_ptr(),
        _ => arm,
    }
}
