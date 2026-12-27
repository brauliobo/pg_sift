//! C-ABI FFI exports for Format 2 projection IN-seek, row predicate evaluation,
//! key-range seek planning, and leading-key partition bounds, replacing:
//! - `src/col/f2/agg/proj/in_seek.c`
//! - `src/col/f2/agg/proj/pred.c`
//! - `src/col/f2/agg/proj/seek.c`
//! - `src/col/f2/agg/lead.c`

use core::cmp::Ordering;
use core::ffi::{c_int, c_uint};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_vec::f8_cmp;
use sift_vec::par_compute::decode_lead_int_range;

use crate::abi::vec::host_alloc_in;
use crate::f2::proj::*;

// ============================================================================
// 1. `in_seek.c` (`src/col/f2/agg/proj/in_seek.h`)
// ============================================================================

#[inline]
unsafe fn cmp_proj_const(kind: u32, a: &CSiftProjConst, b: &CSiftProjConst) -> Ordering {
    if kind == SIFT_CELL_STR {
        // SAFETY: caller guarantees `a.s`/`b.s` hold `a.len`/`b.len` readable bytes when non-null.
        // SAFETY: caller guarantees `b.s` holds `b.len` readable bytes when non-null.
        let (sa, sb) = unsafe {
            (
                crate::guard::opt_slice(a.s.cast::<u8>(), a.len as usize),
                crate::guard::opt_slice(b.s.cast::<u8>(), b.len as usize),
            )
        };
        return sa.cmp(sb);
    }
    if kind == SIFT_CELL_F8 {
        return match f8_cmp(a.f, b.f) {
            c if c < 0 => Ordering::Less,
            c if c > 0 => Ordering::Greater,
            _ => Ordering::Equal,
        };
    }
    a.i.cmp(&b.i)
}

/// Copies sorted distinct values of `in_pred` into `out`; returns distinct count.
///
/// # Safety
/// `in_pred` must be valid; `out` must have room for `in_pred.nvals` `CSiftProjConst`s.
pub unsafe extern "C" fn sift_agg_in_seek_values(
    in_pred: *const CSiftProjPred,
    out: *mut CSiftProjConst,
) -> c_int {
    if in_pred.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `in_pred`.
    let p = unsafe { &*in_pred };
    if p.nvals <= 0 || p.vals.is_null() {
        return 0;
    }
    let nvals = p.nvals as usize;
    // SAFETY: `p.vals` holds `nvals` readable items; `out` holds `nvals` writable items.
    // SAFETY: `out` holds `nvals` writable items.
    let (src, dst) = unsafe {
        (
            slice::from_raw_parts(p.vals, nvals),
            slice::from_raw_parts_mut(out, nvals),
        )
    };
    dst.copy_from_slice(src);
    let kind = p.kind;
    // SAFETY: string pointers in `dst` are valid for the duration of the sort.
    dst.sort_by(|a, b| unsafe { cmp_proj_const(kind, a, b) });
    let mut n = 0usize;
    for i in 0..nvals {
        // SAFETY: `dst[n - 1]` and `dst[i]` are valid constants.
        if n == 0 || unsafe { cmp_proj_const(kind, &dst[n - 1], &dst[i]) } != Ordering::Equal {
            dst[n] = dst[i];
            n += 1;
        }
    }
    n as c_int
}

/// Copies `preds[0..n]` to `out[0..n]` and rewrites `out[in_idx]` to `SPO_EQ` against `val`.
///
/// # Safety
/// `preds` and `out` must hold `n` valid `CSiftProjPred`s; `0 <= in_idx < n`.
pub unsafe extern "C" fn sift_agg_in_seek_preds(
    preds: *const CSiftProjPred,
    n: c_int,
    in_idx: c_int,
    val: *const CSiftProjConst,
    out: *mut CSiftProjPred,
) {
    if preds.is_null() || out.is_null() || n <= 0 {
        return;
    }
    let len = n as usize;
    // SAFETY: `preds` and `out` hold `len` entries.
    // SAFETY: `out` holds `len` writable entries.
    let (src, dst) = unsafe {
        (
            slice::from_raw_parts(preds, len),
            slice::from_raw_parts_mut(out, len),
        )
    };
    dst.copy_from_slice(src);
    if in_idx >= 0 && (in_idx as usize) < len {
        let idx = in_idx as usize;
        dst[idx].op = SPO_EQ;
        dst[idx].nvals = 1;
        dst[idx].vals = val;
    }
}

/// Returns index of the `SPO_IN` predicate matching `order.key[use.in_key_idx].leaf`, or `-1`.
///
/// # Safety
/// `order`, `use_info`, and `preds` must be valid pointers.
pub unsafe extern "C" fn sift_agg_in_seek_pred_index(
    order: *const CSiftProjSpec,
    use_info: *const CSiftAggSortUse,
    preds: *const CSiftProjPred,
    n: c_int,
) -> c_int {
    if order.is_null() || use_info.is_null() || preds.is_null() || n <= 0 {
        return -1;
    }
    // SAFETY: caller guarantees valid pointers.
    let u = unsafe { &*use_info };
    if !u.in_merge || u.in_key_idx < 0 || (u.in_key_idx as usize) >= SIFT_PROJ_MAX_COLS {
        return -1;
    }
    // SAFETY: caller guarantees valid `order` and `preds`.
    // SAFETY: `preds` holds `n` readable entries.
    let (leaf, ps) = unsafe {
        (
            (*order).key[u.in_key_idx as usize].leaf,
            slice::from_raw_parts(preds, n as usize),
        )
    };
    for (i, p) in ps.iter().enumerate() {
        if p.op == SPO_IN && p.leaf == leaf {
            return i as c_int;
        }
    }
    -1
}

/// Builds a `SiftProjSpec` containing `q.order[0..q.norder]`.
///
/// # Safety
/// `q` must be a valid readable pointer.
pub unsafe extern "C" fn sift_agg_in_seek_order(q: *const CSiftAggProjQuery) -> CSiftProjSpec {
    let mut s = CSiftProjSpec {
        nkeys: 0,
        key: [CSiftProjKey::default(); SIFT_PROJ_MAX_COLS],
        all_columns: false,
        ninclude: 0,
        include: [0i16; SIFT_PROJ_MAX_COLS],
    };
    if q.is_null() {
        return s;
    }
    // SAFETY: caller guarantees valid `q`.
    let qr = unsafe { &*q };
    let n = qr.norder.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    s.nkeys = n as c_int;
    s.key[..n].copy_from_slice(&qr.order[..n]);
    s
}

// ============================================================================
// 2. `pred.c` (`src/col/f2/agg/proj/ffi.h`)
// ============================================================================

#[inline]
unsafe fn compare_cell(p: &CSiftProjPred, c: &CSiftCell, k: &CSiftProjConst) -> i32 {
    if p.kind == SIFT_CELL_INT {
        return i32::from(c.i > k.i) - i32::from(c.i < k.i);
    }
    if p.kind == SIFT_CELL_F8 {
        return f8_cmp(c.f, k.f);
    }
    // SAFETY: cell `c` holds `c.slen` readable bytes when non-null.
    // SAFETY: constant `k` holds `k.len` readable bytes when non-null.
    let (sc, sk) = unsafe {
        (
            crate::guard::opt_slice(c.s.cast::<u8>(), c.slen as usize),
            crate::guard::opt_slice(k.s.cast::<u8>(), k.len as usize),
        )
    };
    match sc.cmp(sk) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[inline]
const fn op_holds(op: u8, cmp: i32) -> bool {
    match op {
        SPO_LT => cmp < 0,
        SPO_LE => cmp <= 0,
        SPO_EQ | SPO_IN => cmp == 0,
        SPO_IS_NULL | SPO_IS_NOT_NULL => false,
        SPO_GE => cmp >= 0,
        SPO_GT => cmp > 0,
        _ => cmp != 0,
    }
}

/// Evaluates a single projection predicate on `row` (`sift_proj_pred_pass`).
///
/// # Safety
/// `p` and `row` must be valid pointers with `row[p.leaf]` in bounds.
pub unsafe extern "C" fn sift_proj_pred_pass(
    p: *const CSiftProjPred,
    row: *const CSiftCell,
) -> bool {
    if p.is_null() || row.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `p` and `row[p.leaf]`.
    let pr = unsafe { &*p };
    // SAFETY: `pr.leaf` is a valid column index in `row`.
    let c = unsafe { &*row.offset(isize::from(pr.leaf)) };
    if pr.op == SPO_IS_NULL || pr.op == SPO_IS_NOT_NULL {
        return c.isnull == (pr.op == SPO_IS_NULL);
    }
    if c.isnull || pr.nvals <= 0 || pr.vals.is_null() {
        return false;
    }
    // SAFETY: `pr.vals` holds `pr.nvals` readable constants.
    let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
    for k in vals {
        // SAFETY: `c` and `k` have valid data for `pr.kind`.
        if op_holds(pr.op, unsafe { compare_cell(pr, c, k) }) {
            return true;
        }
    }
    false
}

/// Evaluates all `n` predicates on `row` (`sift_proj_preds_pass`).
///
/// # Safety
/// `p` must hold `n` valid predicates and `row` must cover every referenced leaf.
pub unsafe fn sift_proj_preds_pass(
    p: *const CSiftProjPred,
    n: c_int,
    row: *const CSiftCell,
) -> bool {
    if n <= 0 {
        return true;
    }
    if p.is_null() || row.is_null() {
        return false;
    }
    for i in 0..n as usize {
        // SAFETY: `i < n` within `p`.
        if !unsafe { sift_proj_pred_pass(p.add(i), row) } {
            return false;
        }
    }
    true
}

/// Returns `false` if any predicate references a cell carrying an exception tag.
///
/// # Safety
/// `p` must hold `n` valid predicates and `row` must cover every referenced leaf.
pub unsafe extern "C" fn sift_proj_preds_decidable(
    p: *const CSiftProjPred,
    n: c_int,
    row: *const CSiftCell,
) -> bool {
    if n <= 0 {
        return true;
    }
    if p.is_null() || row.is_null() {
        return false;
    }
    // SAFETY: `p` holds `n` readable predicates.
    let ps = unsafe { slice::from_raw_parts(p, n as usize) };
    for pred in ps {
        // SAFETY: `pred.leaf` is a valid column index in `row`.
        let cell = unsafe { &*row.offset(isize::from(pred.leaf)) };
        if cell.tag != 0 {
            return false;
        }
    }
    true
}

unsafe fn pred_past_end(
    first: &CSiftProjKey,
    p: *const CSiftProjPred,
    n: c_int,
    row: *const CSiftCell,
) -> bool {
    if first.desc || first.nulls_first || n <= 0 || p.is_null() {
        return false;
    }
    // SAFETY: `p` holds `n` readable predicates.
    let ps = unsafe { slice::from_raw_parts(p, n as usize) };
    for (i, pred) in ps.iter().enumerate() {
        if pred.leaf != first.leaf
            || pred.nvals != 1
            || (pred.op != SPO_LT && pred.op != SPO_LE && pred.op != SPO_EQ)
        {
            continue;
        }
        // SAFETY: `pred.leaf` is a valid column index in `row`.
        let cell = unsafe { &*row.offset(isize::from(pred.leaf)) };
        if cell.tag != 0 {
            continue;
        }
        if cell.isnull {
            return true;
        }
        if pred.op == SPO_EQ {
            if !pred.vals.is_null() {
                // SAFETY: `pred.vals` holds 1 constant.
                if unsafe { compare_cell(pred, cell, &*pred.vals) } > 0 {
                    return true;
                }
            }
        } else {
            // SAFETY: `p.add(i)` is a valid predicate.
            if !unsafe { sift_proj_pred_pass(p.add(i), row) } {
                return true;
            }
        }
    }
    false
}

/// Returns `SRV_TAKE`, `SRV_SKIP`, or `SRV_END` for a row of a sorted projection stream.
///
/// # Safety
/// `first`, `p` (for `n > 0`), and `row` must be valid pointers.
pub unsafe extern "C" fn sift_proj_row_verdict(
    first: *const CSiftProjKey,
    p: *const CSiftProjPred,
    n: c_int,
    row: *const CSiftCell,
) -> u32 {
    if !first.is_null() && !row.is_null() {
        // SAFETY: caller guarantees valid `first`, `p`, and `row`.
        if unsafe { pred_past_end(&*first, p, n, row) } {
            return SRV_END;
        }
    }
    // SAFETY: forwards valid pointers.
    if unsafe { sift_proj_preds_pass(p, n, row) || !sift_proj_preds_decidable(p, n, row) } {
        SRV_TAKE
    } else {
        SRV_SKIP
    }
}

// ============================================================================
// 4. `seek.c` (`src/col/f2/agg/proj/ffi.h`)
// ============================================================================

#[inline]
const fn seek_key_kind(kind: u32, hint: u8) -> u8 {
    if kind == SIFT_CELL_INT {
        SIFT_KK_INT8
    } else if kind == SIFT_CELL_F8 {
        SIFT_KK_FLOAT8
    } else if (hint & !SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID {
        SIFT_KK_UUID
    } else {
        SIFT_KK_TEXT
    }
}

#[inline]
const fn seek_key_op(op: u8, nvals: c_int) -> Option<u8> {
    match op {
        SPO_LT => Some(SIFT_KOP_LT),
        SPO_LE => Some(SIFT_KOP_LE),
        SPO_EQ => Some(SIFT_KOP_EQ),
        SPO_GE => Some(SIFT_KOP_GE),
        SPO_GT => Some(SIFT_KOP_GT),
        SPO_IN if nvals > 0 => Some(SIFT_KOP_IN),
        _ => None,
    }
}

fn seek_key_col(spec: &CSiftProjSpec, ks: &CSiftKeySpec, p: &CSiftProjPred) -> Option<u8> {
    let ncols = usize::from(ks.ncols).min(SIFT_KEY_COLS_MAX);
    for k in 0..ncols {
        let kind = ks.cols[k].kind;
        let kind_ok = (p.kind == SIFT_CELL_STR && (kind == SIFT_KK_TEXT || kind == SIFT_KK_UUID))
            || (p.kind == SIFT_CELL_INT && kind == SIFT_KK_INT8)
            || (p.kind == SIFT_CELL_F8 && kind == SIFT_KK_FLOAT8);
        if spec.key[k].leaf == p.leaf && kind_ok {
            return Some(k as u8);
        }
    }
    None
}

/// Builds `SiftKeySpec` and host-allocated `SiftKeyPred[]` for `sift_agg_proj_seek_plan`.
/// Returns `nkp` (number of key predicates; `0` means no sort column is bound).
///
/// # Safety
/// `pps`, `spec`, `p` (for `n > 0`), `ks_out`, and `kp_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_seek_prepare(
    pps: *const CSiftProjPartSpec,
    spec: *const CSiftProjSpec,
    p: *const CSiftProjPred,
    n: c_int,
    ks_out: *mut CSiftKeySpec,
    kp_out: *mut *mut CSiftKeyPred,
) -> c_int {
    if pps.is_null() || spec.is_null() || ks_out.is_null() || kp_out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid pointers.
    // SAFETY: caller guarantees valid pointer.
    let (pps_ref, spec_ref) = unsafe { (&*pps, &*spec) };
    let mut ks = CSiftKeySpec {
        ncols: 0,
        key_bytes: SIFT_KEY_BYTES_MAX,
        cols: [CSiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    let nkeys = spec_ref.nkeys.clamp(0, SIFT_KEY_COLS_MAX as c_int) as usize;
    for k in 0..nkeys {
        ks.cols[k] = CSiftKeyCol {
            kind: seek_key_kind(pps_ref.kinds[k], pps_ref.hints[k]),
            flags: pps_ref.spec.sort_flags[k],
        };
        ks.ncols += 1;
    }
    // SAFETY: `ks_out` is valid writable storage.
    unsafe { *ks_out = ks };
    if n <= 0 || p.is_null() || ks.ncols == 0 {
        // SAFETY: `kp_out` is valid writable storage.
        unsafe { *kp_out = ptr::null_mut() };
        return 0;
    }
    let count = n.max(1) as usize;
    // SAFETY: allocates in `CurrentMemoryContext` via `SIFT_HOST_TRY`.
    let kp = unsafe { host_alloc_in(ptr::null_mut(), count * size_of::<CSiftKeyPred>(), 8, true) }
        .cast::<CSiftKeyPred>();
    if kp.is_null() {
        // SAFETY: `kp_out` is valid writable storage.
        unsafe { *kp_out = ptr::null_mut() };
        return 0;
    }
    // SAFETY: `p` holds `n` readable predicates.
    let preds = unsafe { slice::from_raw_parts(p, n as usize) };
    let mut nkp = 0usize;
    for pred in preds {
        let Some(col) = seek_key_col(spec_ref, &ks, pred) else {
            continue;
        };
        let Some(op) = seek_key_op(pred.op, pred.nvals) else {
            continue;
        };
        let nv = pred.nvals.max(1) as usize;
        // SAFETY: allocates key value array in `CurrentMemoryContext` via `SIFT_HOST_TRY`.
        let vals =
            unsafe { host_alloc_in(ptr::null_mut(), nv * size_of::<CSiftKeyVal>(), 8, true) }
                .cast::<CSiftKeyVal>();
        if vals.is_null() {
            break;
        }
        if pred.nvals > 0 && !pred.vals.is_null() {
            // SAFETY: `pred.vals` holds `pred.nvals` readable constants.
            // SAFETY: `vals` holds `nv >= pred.nvals` writable `CSiftKeyVal`s.
            let (src_vals, dst_vals) = unsafe {
                (
                    slice::from_raw_parts(pred.vals, pred.nvals as usize),
                    slice::from_raw_parts_mut(vals, pred.nvals as usize),
                )
            };
            for (dst, src) in dst_vals.iter_mut().zip(src_vals.iter()) {
                *dst = if pred.kind == SIFT_CELL_STR {
                    CSiftKeyVal {
                        isnull: false,
                        i: 0,
                        f: 0.0,
                        p: src.s.cast::<u8>(),
                        len: src.len,
                    }
                } else if pred.kind == SIFT_CELL_F8 {
                    CSiftKeyVal {
                        isnull: false,
                        i: 0,
                        f: src.f,
                        p: ptr::null(),
                        len: 0,
                    }
                } else {
                    CSiftKeyVal {
                        isnull: false,
                        i: src.i,
                        f: 0.0,
                        p: ptr::null(),
                        len: 0,
                    }
                };
            }
        }
        // SAFETY: `nkp < count` within `kp`.
        unsafe {
            *kp.add(nkp) = CSiftKeyPred {
                col,
                op,
                nan: false,
                nvals: pred.nvals,
                vals,
            };
        }
        nkp += 1;
    }
    // SAFETY: `kp_out` is valid writable storage.
    unsafe { *kp_out = kp };
    nkp as c_int
}

// ============================================================================
// 5. `lead.c` (`src/col/f2/agg/ffi.h`)
// ============================================================================

/// Extracts the leading integer key range `[min, max]` from packed partition bounds
/// (`sift_f2_agg_lead_range` in `src/col/f2/agg/ffi.h`).
///
/// # Safety
/// `lo` and `hi` must point to at least `40` readable bytes; `min` and `max` must be valid.
pub unsafe extern "C" fn sift_f2_agg_lead_range(
    lo: *const u8,
    hi: *const u8,
    flags: c_uint,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    if lo.is_null() || hi.is_null() || min.is_null() || max.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `lo` and `hi` point to 40-byte packed bounds.
    let (lo_arr, hi_arr) = unsafe {
        (
            &*lo.cast::<[u8; SIFT_BOUND_BYTES]>(),
            &*hi.cast::<[u8; SIFT_BOUND_BYTES]>(),
        )
    };
    let Some((lo_v, hi_v)) = decode_lead_int_range(lo_arr, hi_arr, flags) else {
        return false;
    };
    // SAFETY: `min` and `max` are valid writable pointers.
    unsafe {
        *min = lo_v;
        *max = hi_v;
    }
    true
}
