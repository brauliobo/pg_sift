//! Direct C-ABI Rust implementations replacing `src/agg/cube.c` predicates,
//! `src/agg/stats.c` rollup-miss wrappers, and `src/agg/approx.c` vectorized HLL folding.

use core::ffi::{c_char, c_int, c_void};
use core::slice;

use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32,
    SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GEN_PG, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT, SVEC_DICT32,
    SVEC_I32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID,
};
use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_agg_vexpr::agg_root::{linear_fits_type, linear_transform_sum};
use sift_agg_vexpr::approx_ops::approx_i64_uses_i32_hash;
use sift_sketches::hll::{hash_bytes, hash_i32, hash_i64};

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::{CSiftI128, CSiftStrView, CSiftVec};
use crate::agg1_exec_ffi::CAggAcc;
use crate::c_host::CAbiHost;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::hll_ffi::{SiftHll, sift_hll_add};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggCall, CSiftAggSpec, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};

const SAGG_SRC_ATTR: u32 = 0;
const SAGG_SRC_DIM: u32 = 1;
const SAGG_J_INNER_EQUI: u32 = 1;
const SAGG_J_LEFT_EQUI: u32 = 2;
const SAGG_J_SEMI_EQUI: u32 = 3;
const SAGG_J_RANGE_SMALL: u32 = 5;
const SIFT_AGG_SCORE_ATTNO: c_int = -1;
const AGGGEN_INIT: i64 = 1;
const AGGGEN_NULL: i64 = 2;

/// C-ABI mirror of `SiftAggLinear` (`src/agg/cube.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLinear {
    pub mul: i64,
    pub add: i64,
    pub r#type: u32,
}

/// C-ABI mirror of `SiftUuid16` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
struct CSiftUuid16 {
    hi: u64,
    lo: u64,
}

use crate::agg_core_b_ffi::sql_exec::{approx_hash_simple_datum, sift_agg_agg_sketch};

#[inline]
unsafe fn sift_agg_agg_linear(
    spec: *const CSiftAggSpec,
    a: *const CSiftAggCall,
    lin: *mut CSiftAggLinear,
) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::misc::sift_agg_agg_linear(spec, a, lin) }
}

#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec, c) }
}

unsafe extern "C" {
    fn sift_host_approx_ensure_acc(ga: *mut c_void, acc: *mut CAggAcc) -> *mut SiftHll;
    fn sift_host_approx_arg0_typid(ga: *const c_void) -> u32;
}

// ---- 1. Direct stats.h exports (replaces C bounce wrappers in src/agg/stats.c) ----

/// Checks whether a rollup miss needs index advice (`sift_stats_rollup_needs_advice`).
///
/// # Safety
/// `slug` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stats_rollup_needs_advice(rel: u32, slug: *const c_char) -> bool {
    // SAFETY: caller passes a valid NUL-terminated `slug`.
    unsafe { crate::r3_apv_ffi::agg_root_ffi::sift_rs_stats_rollup_needs_advice(rel, slug) }
}

/// Attaches DDL advice to a recorded rollup miss (`sift_stats_rollup_advice`).
///
/// # Safety
/// `slug` and `advice` must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stats_rollup_advice(
    rel: u32,
    slug: *const c_char,
    table: u32,
    advice: *const c_char,
) {
    // SAFETY: caller passes valid NUL-terminated C strings.
    unsafe {
        crate::r3_apv_ffi::agg_root_ffi::sift_rs_stats_rollup_advice(rel, slug, table, advice);
    }
}

/// Records index-only DDL advice (`sift_stats_index_advice`).
///
/// # Safety
/// `slug` and `ddl` must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stats_index_advice(
    rel: u32,
    slug: *const c_char,
    units: i64,
    ddl: *const c_char,
) {
    // SAFETY: caller passes valid NUL-terminated C strings.
    unsafe {
        crate::r3_apv_ffi::agg_root_ffi::sift_rs_stats_index_advice(rel, slug, units, ddl);
    }
}

// ---- 2. Direct cube.h exports (replaces domain predicates in src/agg/cube.c) ----

#[inline]
const fn agg_class(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

#[inline]
const fn agg_kind_base(kind: u32) -> u32 {
    match kind {
        SAGG_SUM_DISTINCT => SAGG_SUM,
        SAGG_AVG_DISTINCT => SAGG_AVG,
        _ => kind,
    }
}

#[inline]
const fn kind_reads_column(kind: u32) -> bool {
    kind != SAGG_COUNT_STAR && kind != SAGG_GROUPING
}

#[inline]
fn key_has_bin(spec: &CSiftAggSpec, key_idx: c_int) -> bool {
    let nb = spec.nbins.clamp(0, spec.bin.len() as c_int) as usize;
    spec.bin[..nb].iter().any(|b| b.key == key_idx)
}

unsafe fn spec_reads_score(spec: &CSiftAggSpec) -> bool {
    if spec.nkeys > 0 && !spec.key.is_null() {
        // SAFETY: `spec.key` covers `spec.nkeys` entries.
        let keys = unsafe { slice::from_raw_parts(spec.key, spec.nkeys as usize) };
        if keys.iter().any(|k| k.attno == SIFT_AGG_SCORE_ATTNO) {
            return true;
        }
    }
    if spec.naggs > 0 && !spec.agg.is_null() {
        // SAFETY: `spec.agg` covers `spec.naggs` entries.
        let aggs = unsafe { slice::from_raw_parts(spec.agg, spec.naggs as usize) };
        if aggs
            .iter()
            .any(|a| kind_reads_column(a.kind) && a.arg.attno == SIFT_AGG_SCORE_ATTNO)
        {
            return true;
        }
    }
    false
}

/// Checks whether `lin->mul * x + lin->add` stays in `lin->type` over `[lo, hi]`.
///
/// # Safety
/// `lin` must point to a valid `CSiftAggLinear`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_linear_fits(
    lin: *const CSiftAggLinear,
    lo: i64,
    hi: i64,
) -> bool {
    // SAFETY: caller guarantees `lin` is valid.
    let Some(l) = (unsafe { lin.as_ref() }) else {
        return false;
    };
    linear_fits_type(l.mul, l.add, l.r#type, lo, hi)
}

/// Computes `lin->mul * sum + lin->add * n` in 128-bit arithmetic.
///
/// # Safety
/// `lin` and `out` must point to valid structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_linear_sum(
    lin: *const CSiftAggLinear,
    sum: CSiftI128,
    n: i64,
    out: *mut CSiftI128,
) -> bool {
    // SAFETY: caller guarantees `lin` and `out` are valid.
    let (Some(l), Some(dst)) = (unsafe { lin.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some((lo, hi)) = linear_transform_sum(l.mul, l.add, sum.lo, sum.hi, n) else {
        return false;
    };
    dst.lo = lo;
    dst.hi = hi;
    true
}

/// Returns true if the spec references any JSONB numeric leaf paths.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_has_numeric_paths(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: caller guarantees `spec` is valid.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    if !sp.exact_numeric_paths.is_null() {
        return true;
    }
    if sp.naggs <= 0 || sp.agg.is_null() {
        return false;
    }
    // SAFETY: `sp.agg` covers `sp.naggs` entries.
    let aggs = unsafe { slice::from_raw_parts(sp.agg, sp.naggs as usize) };
    aggs.iter()
        .any(|a| a.arg.typid == NUMERICOID && a.arg.jleaf > 0)
}

/// Returns true if an aggregate call is a JSONB float8 `AVG` requiring path check.
///
/// # Safety
/// `a` must point to a valid `CSiftAggCall`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_path_avg_needs_check(a: *const CSiftAggCall) -> bool {
    // SAFETY: caller guarantees `a` is valid.
    let Some(call) = (unsafe { a.as_ref() }) else {
        return false;
    };
    call.arg.jleaf > 0 && call.arg.typid == FLOAT8OID && agg_kind_base(call.kind) == SAGG_AVG
}

/// Counts aggregate calls in `spec` needing JSONB float8 `AVG` path checks.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_path_avgs(spec: *const CSiftAggSpec) -> c_int {
    // SAFETY: caller guarantees `spec` is valid.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return 0;
    };
    if sp.naggs <= 0 || sp.agg.is_null() {
        return 0;
    }
    // SAFETY: `sp.agg` covers `sp.naggs` entries.
    let aggs = unsafe { slice::from_raw_parts(sp.agg, sp.naggs as usize) };
    aggs.iter()
        .filter(|a| {
            a.arg.jleaf > 0 && a.arg.typid == FLOAT8OID && agg_kind_base(a.kind) == SAGG_AVG
        })
        .count() as c_int
}

unsafe fn agg_cubeable(
    spec: *const CSiftAggSpec,
    a: &CSiftAggCall,
    sketches: bool,
    paths: bool,
) -> bool {
    let cls = agg_class(a.arg.typid);
    if a.kind == SAGG_GROUPING {
        return true;
    }
    if a.nxcols != 0 || a.arg.src != SAGG_SRC_ATTR || (!paths && a.arg.jleaf > 0) {
        return false;
    }
    if a.arg.derive > 0 {
        let mut lin = CSiftAggLinear {
            mul: 0,
            add: 0,
            r#type: 0,
        };
        // SAFETY: `spec`, `a`, and `lin` are valid pointers.
        return unsafe { sift_agg_agg_linear(spec, a, &mut lin) };
    }
    match a.kind {
        SAGG_COUNT_STAR => true,
        SAGG_COUNT => a.arg.attno > 0,
        SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX => {
            cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64
        }
        SAGG_BOOL_OR | SAGG_BOOL_AND => {
            cls == SAGG_C_BOOL
                && if a.arg.jleaf == 0 {
                    a.arg.attno > 0
                } else {
                    paths
                }
        }
        SAGG_COUNT_DISTINCT => {
            cls == SAGG_C_I32
                || cls == SAGG_C_I64
                || cls == SAGG_C_TEXT
                || a.arg.typid == UUIDOID
                || a.arg.typid == BYTEAOID
                || cls == SAGG_C_BOOL
        }
        SAGG_GEN_PG => {
            // SAFETY: `spec` and `a` are valid pointers.
            sketches && unsafe { sift_agg_agg_sketch(spec, a) }
        }
        _ => false,
    }
}

/// Checks whether a star-join spec is eligible for pre-aggregated cube execution.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
pub(crate) unsafe fn agg_preagg_star_ok_inner(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: caller guarantees `spec` is valid.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    // SAFETY: `sp.ext` is null or valid `CSiftAggExt`.
    let Some(ext) = (unsafe { sp.ext.as_ref() }) else {
        return false;
    };
    if ext.unnest
        || ext.ntests != 0
        || ext.ndims < 1
        || ext.ndims as usize > SIFT_STAR_MAX_DIMS
        || !ext.resid.is_null()
        || ext.series.lo != 0
        || !ext.kexpr.is_null()
        || !ext.jexpr.is_null()
    {
        return false;
    }
    if sp.naggs > 0 && !sp.agg.is_null() {
        // SAFETY: `sp.agg` covers `sp.naggs` entries.
        let aggs = unsafe { slice::from_raw_parts(sp.agg, sp.naggs as usize) };
        for a in aggs {
            // SAFETY: `spec` and `a` are valid.
            if a.kind == SAGG_COUNT_DISTINCT && !unsafe { agg_cubeable(spec, a, false, false) } {
                return false;
            }
        }
    }
    for d in 0..(ext.ndims as usize) {
        let xd = &ext.dim[d];
        if !ext.on[d].is_null() {
            return false;
        }
        if xd.mode != SAGG_J_INNER_EQUI
            && xd.mode != SAGG_J_LEFT_EQUI
            && xd.mode != SAGG_J_SEMI_EQUI
            && xd.mode != SAGG_J_RANGE_SMALL
        {
            return false;
        }
        if xd.null_safe != 0
            || xd.guard_dims != 0
            || (xd.nkeys < 1 && xd.mode != SAGG_J_SEMI_EQUI)
            || xd.nkeys as usize > SIFT_STAR_MAX_KEYS
        {
            return false;
        }
        for k in 0..(xd.nkeys.max(0) as usize) {
            if xd.fsrc[k] != SAGG_SRC_ATTR || xd.kx[k] != 0 || xd.fatt[k] <= 0 {
                return false;
            }
        }
    }
    true
}

unsafe fn key_cubeable(spec: *const CSiftAggSpec, i: c_int, paths: bool, sets: bool) -> bool {
    // SAFETY: caller guarantees `spec` and `spec.key[i]` are valid.
    let sp = unsafe { &*spec };
    if i < 0 || i >= sp.nkeys || sp.key.is_null() {
        return false;
    }
    // SAFETY: `0 <= i < sp.nkeys`.
    let k = unsafe { &*sp.key.add(i as usize) };
    let cls = agg_class(k.typid);
    if !sets && key_has_bin(sp, i) {
        return false;
    }
    let plain_cls =
        cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT;
    if k.src == SAGG_SRC_DIM {
        // SAFETY: `spec` is valid; if `preagg_star_ok`, `sp.ext` is non-null.
        if !sets || !unsafe { agg_preagg_star_ok_inner(spec) } {
            return false;
        }
        // SAFETY: `sift_agg_preagg_star_ok` verified `sp.ext` is non-null.
        let ndims = unsafe { (*sp.ext).ndims };
        return k.dim >= 0
            && k.dim < ndims
            && k.derive == 0
            && plain_cls
            // SAFETY: `spec` and `k` are valid.
            && !unsafe { sift_agg_key_generic(spec, k) };
    }
    if k.src != SAGG_SRC_ATTR
        || (k.jleaf != 0 && !(paths && k.jmember == 0 && !k.jtype))
        || k.derive != 0
    {
        return false;
    }
    if paths && (k.typid == NUMERICOID || k.typid == UUIDOID || k.typid == BYTEAOID) {
        return true;
    }
    // SAFETY: `spec` and `k` are valid.
    plain_cls && !unsafe { sift_agg_key_generic(spec, k) }
}

/// Checks whether key `i` of `spec` is directly cubeable.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_cubeable(spec: *const CSiftAggSpec, i: c_int) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `spec` is non-null and valid per caller contract.
    unsafe { key_cubeable(spec, i, false, false) }
}

unsafe fn spec_cube_aggs(
    spec: *const CSiftAggSpec,
    sketches: bool,
    paths: bool,
    sets: bool,
    allow_text_covered: bool,
) -> bool {
    // SAFETY: caller guarantees `spec` is valid.
    let sp = unsafe { &*spec };
    if ((sp.nsets != 0 || sp.nfuncs != 0) && !sets)
        || (!sp.ext.is_null() && (!sets || !unsafe { agg_preagg_star_ok_inner(spec) }))
        || (!sp.text_queries.is_null() && (!allow_text_covered || unsafe { spec_reads_score(sp) }))
        || !sp.jsonqual.is_null()
        || sp.lock_k != 0
        || sp.rows
        || sp.affine
        || !sp.scope_weights.is_null()
    {
        return false;
    }
    if sp.naggs > 0 && !sp.agg.is_null() {
        // SAFETY: `sp.agg` covers `sp.naggs` entries.
        let aggs = unsafe { slice::from_raw_parts(sp.agg, sp.naggs as usize) };
        for a in aggs {
            // SAFETY: `spec` and `a` are valid.
            if !unsafe { agg_cubeable(spec, a, sketches, paths) } {
                return false;
            }
        }
    }
    true
}

/// Checks whether `spec`'s aggregates alone are cubeable.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_cube_aggs(
    spec: *const CSiftAggSpec,
    sketches: bool,
) -> bool {
    // SAFETY: caller guarantees `spec` is valid.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    sp.naggs != 0 && unsafe { spec_cube_aggs(spec, sketches, false, false, false) }
}

/// Checks whether `spec` (keys and aggregates) is cubeable.
///
/// # Safety
/// `spec` must point to a valid `CSiftAggSpec`.
pub(crate) unsafe fn agg_spec_cubeable_inner(
    spec: *const CSiftAggSpec,
    sketches: bool,
    paths: bool,
    sets: bool,
) -> bool {
    // SAFETY: caller guarantees `spec` is valid.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    if sp.naggs == 0 && (!sets || sp.nkeys == 0) {
        return false;
    }
    for i in 0..sp.nkeys {
        // SAFETY: `spec` is valid and `0 <= i < sp.nkeys`.
        if !unsafe { key_cubeable(spec, i, paths, sets) } {
            return false;
        }
    }
    // SAFETY: `spec` is valid.
    unsafe { spec_cube_aggs(spec, sketches, paths, sets, false) }
}

// ---- 3. Direct approx.h vectorized HLL folding (replaces loops in src/agg/approx.c) ----

#[inline]
unsafe fn ensure_hll_acc(ga: *mut c_void, acc: *mut CAggAcc) -> *mut SiftHll {
    // SAFETY: `acc` is valid per caller contract.
    let a = unsafe { &*acc };
    if (a.n & AGGGEN_INIT) != 0 && (a.n & AGGGEN_NULL) == 0 {
        return a.v0 as usize as *mut SiftHll;
    }
    // SAFETY: `ga` and `acc` are valid; C leaf allocates `SiftHll` in `ga->cx->ecxt_per_tuple_memory`.
    unsafe { sift_host_approx_ensure_acc(ga, acc) }
}

#[inline]
unsafe fn hash_vec_row(v: &CSiftVec, typid: u32, r: usize) -> u64 {
    match v.r#type {
        SVEC_I32 => {
            // SAFETY: `v.data` holds `i32` elements covering index `r`.
            let x = unsafe { *v.data.cast::<i32>().add(r) };
            hash_i32(&CAbiHost, x)
        }
        SVEC_I64 => {
            // SAFETY: `v.data` holds `i64` elements covering index `r`.
            let x = unsafe { *v.data.cast::<i64>().add(r) };
            if approx_i64_uses_i32_hash(typid) {
                hash_i32(&CAbiHost, x as i32)
            } else {
                hash_i64(&CAbiHost, x)
            }
        }
        SVEC_STRVIEW => {
            // SAFETY: `v.data` holds `CSiftStrView` elements covering index `r`.
            let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(r) };
            // SAFETY: `sv` points to valid string bytes.
            hash_bytes(&CAbiHost, unsafe { sv.as_bytes() })
        }
        SVEC_DICT32 => {
            // SAFETY: `v.dict` is a valid `CSiftGranuleDict` and `v.data` holds `u32` codes.
            let d = unsafe { &*v.dict.cast::<CSiftGranuleDict>() };
            // SAFETY: `r` is in bounds of `v.data`.
            let code = unsafe { *v.data.cast::<u32>().add(r) } as usize;
            // SAFETY: `code + 1` is in bounds of `d.off`.
            let start = unsafe { *d.off.add(code) } as usize;
            // SAFETY: `code + 1` is in bounds of `d.off`.
            let end = unsafe { *d.off.add(code + 1) } as usize;
            let len = end.saturating_sub(start);
            if len == 0 || d.bytes.is_null() {
                hash_bytes(&CAbiHost, &[])
            } else {
                // SAFETY: `d.bytes[start..end]` is readable.
                let slice = unsafe { slice::from_raw_parts(d.bytes.cast::<u8>().add(start), len) };
                hash_bytes(&CAbiHost, slice)
            }
        }
        SVEC_UUID => {
            // SAFETY: `v.data` holds `CSiftUuid16` elements covering index `r`.
            let u = unsafe { &*v.data.cast::<CSiftUuid16>().add(r) };
            let mut buf = [0u8; 16];
            buf[..8].copy_from_slice(&u.hi.to_be_bytes());
            buf[8..].copy_from_slice(&u.lo.to_be_bytes());
            hash_bytes(&CAbiHost, &buf)
        }
        _ => {
            // SAFETY: `v.data` holds `Datum` (`u64`) elements covering index `r`.
            let d = unsafe { *v.data.cast::<u64>().add(r) };
            approx_hash_simple_datum(typid, d)
        }
    }
}

/// Folds a single valid row `r` from `v` into an `approx_count_distinct` HLL accumulator.
///
/// # Safety
/// `ga`, `acc`, and `v` must be valid pointers with `r` in bounds of `v`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_approx_fold_vec_row(
    ga: *mut c_void,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    r: u16,
) {
    // SAFETY: caller guarantees `v` is valid.
    let vec = unsafe { &*v };
    let idx = r as usize;
    // SAFETY: `idx` is in bounds of `vec`.
    if !unsafe { vec.valid_at(idx) } {
        return;
    }
    // SAFETY: `ga` is valid.
    let typid = unsafe { sift_host_approx_arg0_typid(ga) };
    // SAFETY: `ga`, `acc`, and `vec` are valid.
    let h = unsafe { ensure_hll_acc(ga, acc) };
    // SAFETY: `idx` is valid and in bounds.
    let hash = unsafe { hash_vec_row(vec, typid, idx) };
    // SAFETY: `h` is a valid initialized `SiftHll`.
    unsafe { sift_hll_add(h, hash) };
}

/// Folds `n` rows of `v` (filtered by optional bitmap `mk`) into a plain HLL accumulator.
///
/// # Safety
/// `ga`, `acc`, and `v` must be valid pointers; `mk` if non-null must cover `(n + 63) / 64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_approx_fold_vec_plain(
    ga: *mut c_void,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    mk: *const u64,
    n: u16,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v` and `ga` are valid.
    let vec = unsafe { &*v };
    // SAFETY: `ga` is valid.
    let typid = unsafe { sift_host_approx_arg0_typid(ga) };
    let mut h: *mut SiftHll = core::ptr::null_mut();

    if mk.is_null() && vec.all_valid {
        // SAFETY: `ga` and `acc` are valid.
        h = unsafe { ensure_hll_acc(ga, acc) };
        for r in 0..(n as usize) {
            // SAFETY: `r < n` is in bounds of `vec` and `h` is valid.
            let hash = unsafe { hash_vec_row(vec, typid, r) };
            // SAFETY: `h` is a valid initialized `SiftHll`.
            unsafe { sift_hll_add(h, hash) };
        }
        return;
    }

    let nwords = (n as usize).div_ceil(64);
    for w in 0..nwords {
        // SAFETY: `w < nwords` is in bounds of `mk` when non-null.
        let mut bits = if mk.is_null() {
            u64::MAX
        } else {
            unsafe { *mk.add(w) }
        };
        if !vec.all_valid && !vec.valid.is_null() {
            // SAFETY: `w < nwords` is in bounds of `vec.valid`.
            bits &= unsafe { *vec.valid.add(w) };
        }
        if (w + 1) * 64 > n as usize {
            bits &= (1u64 << (n & 63)) - 1;
        }
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if h.is_null() {
                // SAFETY: `ga` and `acc` are valid.
                h = unsafe { ensure_hll_acc(ga, acc) };
            }
            // SAFETY: `r < n` is in bounds and `h` is valid.
            let hash = unsafe { hash_vec_row(vec, typid, r) };
            // SAFETY: `h` is a valid initialized `SiftHll`.
            unsafe { sift_hll_add(h, hash) };
        }
    }
}
