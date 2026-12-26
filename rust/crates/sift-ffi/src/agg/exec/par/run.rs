//! Direct C-ABI exports and worker-thread runners for `src/agg/par/threads_pg.c` and
//! `src/agg/par/threads_pg_ext.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::par::{exec_helpers, threads_pack}`.

use crate::agg::exec::abi::misc::sift_agg_exact_float;
use crate::agg::exec::par::derive::SVD_URL_HOST;
use crate::agg::exec::par::distinct::SIFT_PAR_DISTINCT_MM_MAX;
use crate::agg::exec::par::group::SIFT_ARENA_ALIGN;
use crate::agg::exec::par::group::SIFT_PAR_GROUP_MAX_KEYS;
use crate::agg::exec::par::pin_workers::SIFT_PIN_ACTIVE_WORDS;
use crate::agg::exec::par::pin_workers::SIFT_PIN_POINT_ROWS_MAX;
use crate::agg::exec::par::rows::SIFT_PAR_ROWS_MAX_KEYS;
use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::agg::exec::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::r3_apv_ffi::par_compute::{par_arena_full, par_rows_array, par_serial};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::agg::SAGG_AVG_DISTINCT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_STDDEV_POP;
use sift_abi::agg::SAGG_SUM_DISTINCT;
use sift_abi::agg::SAGG_VAR_SAMP;

use sift_agg_exec::par::exec_helpers::extract_active_u16;
use sift_agg_exec::par::threads_pack::{grp_agg_words, is_par_plain_col, pack_nonnull_flags};

use crate::agg::exec::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::derive::{CColView, CParLoad, CParSrc, par_fill_int_src};
use crate::agg::exec::par::distinct::CSiftParDistinctSpec;
use crate::agg::exec::par::group_key::CSiftParGroupSpec;
use crate::agg::exec::par::pin_workers::{arena_alloc, colview_align};
use crate::agg::exec::par::rows::CSiftParRowsSpec;
use crate::agg::exec::par::tseries::CSiftErr;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::{
    common::agg_class_of_oid,
    consts::{
        FLOAT8OID, INT2OID, INT4OID, INT8OID, SAGG_AVG, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64,
        SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    },
};
use crate::c_host::sift_host_limit_get;

use crate::agg::exec::abi::par::SIFT_AGG_IXPR_VATT;
use crate::agg::exec::consts::SVD_CASE_STR;

/// C-ABI mirror of `ParShape` (`src/agg/par/run_int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CParShape {
    pub kind: *const c_void,
    pub table: bool,
    pub nleaves: c_int,
    pub leaf_cap: c_int,
    pub leaf: *mut c_int,
    pub codes: *mut bool,
    pub nk: c_int,
    pub key_src: [CParSrc; SIFT_PAR_GROUP_MAX_KEYS],
    pub nsum: c_int,
    pub sum_src: [CParSrc; SIFT_PAR_GROUP_MAX_SUM as usize],
    pub gs: CSiftParGroupSpec,
    pub ds: CSiftParDistinctSpec,
    pub val_at: c_int,
    pub mm_at: [c_int; SIFT_PAR_DISTINCT_MM_MAX],
    pub ktext: [bool; SIFT_PAR_GROUP_MAX_KEYS],
    pub dist_knulls: bool,
    pub nq: c_int,
    pub q: *const c_void,
    pub rs: CSiftParRowsSpec,
    pub rkey_at: [c_int; SIFT_PAR_ROWS_MAX_KEYS],
}

use crate::agg::exec::par::pin::par_quals_apply;
use crate::agg::exec::par::threads_run::par_add_leaf;
use crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::{
    sift_pin_memo_new, sift_pin_slot_filter_a, sift_pin_slot_nrows, sift_pin_slot_view_a,
};

#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec.cast(), c.cast()) }
}

#[inline]
unsafe fn par_leaf_of(first: *const c_int, c: &CSiftAggCol) -> c_int {
    if first.is_null() {
        0
    } else {
        // SAFETY: `first` covers `c.attno`.
        unsafe { *first.add(c.attno as usize) }
    }
}

#[inline]
fn agg_folds_overflow(a: &CSiftAggCall) -> bool {
    let base = match a.kind {
        SAGG_SUM_DISTINCT => SAGG_SUM,
        SAGG_AVG_DISTINCT => SAGG_AVG,
        other => other,
    };
    (base == SAGG_SUM || base == SAGG_AVG || (a.kind >= SAGG_STDDEV_POP && a.kind <= SAGG_VAR_SAMP))
        && agg_class_of_oid(a.arg.typid) == SAGG_C_F64
}

/* ---- 1. Direct exports for threads_pg.c shared helpers (0 C lines!) ---- */

/// Direct C-ABI export of `par_plain_col` (`src/agg/par/run_int.h`).
///
/// # Safety
/// `c` must point to a valid `SiftAggCol`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_plain_col(c: *const CSiftAggCol) -> bool {
    if c.is_null() {
        return false;
    }
    // SAFETY: `c` is valid.
    let col = unsafe { &*c };
    is_par_plain_col(
        col.src,
        col.derive,
        col.jleaf,
        col.scale,
        col.attno,
        SIFT_AGG_IXPR_VATT as i32,
        col.typid,
    )
}

/// Direct C-ABI export of `par_src_of` (`src/agg/par/run_int.h`).
///
/// # Safety
/// `sh`, `sp`, `c`, `s` must be valid; `first` may be null.
pub unsafe extern "C" fn par_src_of(
    sh: *mut CParShape,
    sp: *const CSiftAggSpec,
    first: *const c_int,
    c: *const CSiftAggCol,
    s: *mut CParSrc,
) -> bool {
    // SAFETY: `sh`, `sp`, `c`, and `s` are valid pointers.
    unsafe {
        let col = &*c;
        let spec = &*sp;
        let text = agg_class_of_oid(col.typid) == SAGG_C_TEXT;
        let d = if col.derive > 0 {
            spec.derive.as_ptr().add((col.derive - 1) as usize)
        } else {
            ptr::null()
        };
        ptr::write_bytes(s, 0, 1);
        (*s).d = d.cast();
        if d.is_null() {
            let at = if par_plain_col(c) {
                par_add_leaf(sh, par_leaf_of(first, col), text)
            } else {
                -1
            };
            (*s).at = at;
            return at >= 0;
        }
        let drv = &*d;
        let is_str_drv = drv.kind == SVD_URL_HOST || drv.kind == SVD_CASE_STR;
        if col.src != SAGG_SRC_ATTR
            || col.jleaf != 0
            || col.scale != 0
            || text != is_str_drv
            || !par_plain_col(&drv.src)
        {
            return false;
        }
        (*s).at = par_add_leaf(sh, par_leaf_of(first, &drv.src), true);
        if (*s).at < 0 {
            return false;
        }
        for i in 0..(drv.ncond.max(0) as usize) {
            if !par_plain_col(&drv.cond[i]) {
                return false;
            }
            (*s).cond[i] = par_add_leaf(sh, par_leaf_of(first, &drv.cond[i]), false);
            if (*s).cond[i] < 0 {
                return false;
            }
        }
        true
    }
}

/// Direct C-ABI export of `par_keys_of` (`src/agg/par/run_int.h`).
///
/// # Safety
/// `sp` and `sh` must be valid; `first` may be null.
pub unsafe extern "C" fn par_keys_of(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    // SAFETY: `sp` and `sh` are valid.
    unsafe {
        let spec = &*sp;
        let shape = &mut *sh;
        shape.nk = spec.nkeys;
        let max_keys =
            sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64)
                as c_int;
        if spec.nkeys > max_keys {
            return false;
        }
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for (i, k) in keys.iter().enumerate() {
            let cls = agg_class_of_oid(k.typid);
            shape.ktext[i] = cls == SAGG_C_TEXT;
            if !(shape.ktext[i] || cls == SAGG_C_I32 || cls == SAGG_C_I64)
                || sift_agg_key_generic(sp, k)
                || !par_src_of(sh, sp, first, k, ptr::addr_of_mut!(shape.key_src[i]))
            {
                return false;
            }
        }
        true
    }
}

/// Direct C-ABI export of `par_nonnull_flags` (`src/agg/par/run_int.h`).
///
/// # Safety
/// `ld`, `cv`, `sc`, `err` must be valid.
pub unsafe extern "C" fn par_nonnull_flags(
    ld: *const CParLoad,
    cv: *const CColView,
    sc: *mut CSiftArena,
    err: *mut CSiftErr,
) -> *mut u64 {
    // SAFETY: worker-thread bump allocation + bitset pack.
    unsafe {
        let l = &*ld;
        let fl = par_rows_array(sc, l.nact, 8, err).cast::<u64>();
        if !fl.is_null() {
            let nw = (l.n as usize).div_ceil(64);
            let act = slice::from_raw_parts(l.active, nw);
            let nul = slice::from_raw_parts((*cv).isnull.cast::<bool>(), l.n as usize);
            let dst = slice::from_raw_parts_mut(fl, l.nact as usize);
            pack_nonnull_flags(l.n, act, nul, dst);
        }
        fl
    }
}

/// Direct C-ABI export of `par_load` (`src/agg/par/run_int.h`).
///
/// # Safety
/// `sh`, `sl`, `sc`, `err`, `ld` must be valid.
pub unsafe extern "C" fn par_load(
    sh: *const CParShape,
    sl: *const c_void,
    sc: *mut CSiftArena,
    err: *mut CSiftErr,
    ld: *mut CParLoad,
) -> bool {
    // SAFETY: worker-thread granule filter & decode into bump arena `sc`.
    unsafe {
        let shape = &*sh;
        let l = &mut *ld;
        let memo = sift_pin_memo_new(sc.cast());
        l.n = sift_pin_slot_nrows(sl);
        l.table = shape.table;
        l.active = arena_alloc(sc, SIFT_PIN_ACTIVE_WORDS * 8, SIFT_ARENA_ALIGN).cast::<u64>();
        if memo.is_null() || l.active.is_null() {
            return par_arena_full(sc, err);
        }
        if !sift_pin_slot_filter_a(sl, sc.cast(), err.cast(), memo, l.active, &mut l.nact) {
            return false;
        }
        if l.nact == 0 {
            return true;
        }
        let mut rows: *mut u16 = ptr::null_mut();
        let mut nrows: c_int = 0;
        if l.nact.saturating_mul(4) < l.n && l.nact <= SIFT_PIN_POINT_ROWS_MAX {
            rows = par_rows_array(sc, l.nact, size_of::<u16>(), err).cast::<u16>();
            if rows.is_null() {
                return false;
            }
            let act_s = slice::from_raw_parts(l.active, (l.n as usize).div_ceil(64));
            let rows_s = slice::from_raw_parts_mut(rows, l.nact as usize);
            nrows = extract_active_u16(l.n, act_s, rows_s) as c_int;
        }
        l.cv = arena_alloc(
            sc,
            (shape.nleaves.max(0) as usize) * size_of::<CColView>(),
            colview_align(),
        )
        .cast::<CColView>();
        if l.cv.is_null() {
            return par_arena_full(sc, err);
        }
        for i in 0..(shape.nleaves.max(0) as usize) {
            if !sift_pin_slot_view_a(
                sl,
                sc.cast(),
                err.cast(),
                memo,
                *shape.leaf.add(i),
                *shape.codes.add(i),
                rows,
                nrows,
                l.cv.add(i).cast(),
            ) {
                return false;
            }
        }
        par_quals_apply(sh, ld, sc, err)
    }
}

/// Direct C-ABI export of `par_fill_count_arg` (`src/agg/par/threads_pg.c`).
///
/// # Safety
/// `src`, `ld`, `sc`, `out`, `err` must be valid.
pub unsafe extern "C" fn par_fill_count_arg(
    src: *const CParSrc,
    ld: *const CParLoad,
    sc: *mut CSiftArena,
    out: *mut *const u64,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `src`, `ld`, `sc`, `out`, `err` are valid.
    unsafe {
        let cnt = par_nonnull_flags(ld, (*ld).cv.add((*src).at as usize), sc, err);
        if cnt.is_null() {
            return false;
        }
        *out = cnt;
        true
    }
}

/// Direct C-ABI export of `par_fill_sum_pair` (`src/agg/par/threads_pg.c`).
///
/// # Safety
/// `src`, `ld`, `sc`, `sm_out`, `ct_out`, `err_msg`, `err` must be valid.
pub unsafe extern "C" fn par_fill_sum_pair(
    src: *const CParSrc,
    ld: *const CParLoad,
    sc: *mut CSiftArena,
    sm_out: *mut *mut u64,
    ct_out: *mut *mut u64,
    err_msg: *const c_char,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: worker-thread bump alloc + `par_fill_int_src`.
    unsafe {
        let nact = (*ld).nact;
        let sm = par_rows_array(sc, nact, 8, err).cast::<u64>();
        let ct = par_rows_array(sc, nact, 8, err).cast::<u64>();
        if sm.is_null() || ct.is_null() {
            return false;
        }
        if !par_fill_int_src(
            src.cast(),
            ld.cast(),
            0,
            sm,
            ptr::null_mut(),
            0,
            ct,
            ptr::null_mut(),
        ) {
            return par_serial(err, err_msg);
        }
        *sm_out = sm;
        *ct_out = ct;
        true
    }
}

/* ---- 2. Group shape & fill (`threads_pg.c`) ---- */

#[inline]
fn par_spec_base_ok(spec: &CSiftAggSpec) -> bool {
    !spec.rows
        && spec.nsets == 0
        && spec.nbins == 0
        && spec.nfcols == 0
        && spec.nfilters == 0
        && spec.lock_k == 0
}

#[inline]
unsafe fn add_plain_sum_src(
    sh: *mut CParShape,
    first: *const c_int,
    arg: &CSiftAggCol,
    slot_idx: usize,
) -> bool {
    // SAFETY: `sh`, `first`, and `arg` are valid.
    unsafe {
        if !par_plain_col(arg) {
            return false;
        }
        let at = par_add_leaf(sh, par_leaf_of(first, arg), false);
        if at < 0 {
            return false;
        }
        (*sh).sum_src[slot_idx] = CParSrc {
            d: ptr::null(),
            at,
            cond: [0; 4],
            _pad0: 0,
        };
        true
    }
}

/// Validates keys and aggregates for `grp_shape` (before PG top-K ordering check).
///
/// # Safety
/// `sp`, `sh`, and `has_ovf_out` must be valid; `first` may be null.
pub(crate) unsafe fn sift_rs_par_grp_shape_core(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
    has_ovf_out: *mut bool,
) -> bool {
    // SAFETY: `sp` and `sh` are valid; `sift_agg_exact_float` is a C GUC.
    unsafe {
        let spec = &*sp;
        let shape = &mut *sh;
        if !par_spec_base_ok(spec)
            || spec.naggs < 1
            || spec.nkeys < 1
            || !par_keys_of(sp, first, sh)
        {
            return false;
        }
        let mut has_int = false;
        let mut has_ovf = false;
        for i in 0..(shape.nk.max(0) as usize) {
            shape.gs.strs |= u32::from(shape.ktext[i]) << i;
            has_int |= !shape.ktext[i];
        }
        shape.gs.has_knulls = has_int;
        shape.gs.nk = (if has_int { shape.nk + 1 } else { shape.nk }) as u8;
        shape.gs.str_nulls_last = true;
        let max_sums =
            sift_host_limit_get(c"par_group_sums".as_ptr(), SIFT_PAR_GROUP_MAX_SUM as i64) as c_int;
        let aggs = opt_slice(spec.agg, spec.naggs as usize);
        let exact_f = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        for a in aggs {
            let w = grp_agg_words(
                a.kind,
                a.arg.typid,
                a.fclause != 0,
                a.nxcols,
                a.arg.derive != 0,
                exact_f,
            );
            let m = shape.nsum;
            has_ovf |= agg_folds_overflow(a);
            if w < 0 || m + w > max_sums {
                return false;
            }
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            if a.kind == SAGG_COUNT {
                if !add_plain_sum_src(sh, first, &a.arg, m as usize) {
                    return false;
                }
            } else if a.kind == SAGG_SUM || a.kind == SAGG_AVG {
                if !par_src_of(
                    sh,
                    sp,
                    first,
                    &a.arg,
                    ptr::addr_of_mut!(shape.sum_src[m as usize]),
                ) {
                    return false;
                }
                if a.arg.typid == FLOAT8OID {
                    shape.gs.float_sums |= 1u64 << (m as u32);
                    if a.kind == SAGG_AVG {
                        shape.gs.avg_sums |= 1u64 << (m as u32);
                    }
                } else if a.arg.typid == INT8OID {
                    shape.gs.wide_sums |= 1u64 << (m as u32);
                }
            } else {
                if !add_plain_sum_src(sh, first, &a.arg, m as usize) {
                    return false;
                }
                if a.arg.typid == FLOAT8OID {
                    if a.kind == SAGG_MIN {
                        shape.gs.min_f64 |= 1u64 << (m as u32);
                    } else {
                        shape.gs.max_f64 |= 1u64 << (m as u32);
                    }
                } else if a.kind == SAGG_MIN {
                    shape.gs.min_i64 |= 1u64 << (m as u32);
                } else {
                    shape.gs.max_i64 |= 1u64 << (m as u32);
                }
            }
            shape.nsum += w;
        }
        *has_ovf_out = has_ovf;
        true
    }
}

/* ---- 3. Distinct shape (`threads_pg_ext.c`) ---- */

/// Validates and populates `dist_shape` (`src/agg/par/threads_pg_ext.c`).
///
/// # Safety
/// `sp` and `sh` must be valid; `first` may be null.
pub unsafe extern "C" fn sift_rs_par_dist_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    // SAFETY: `sp` and `sh` are valid.
    unsafe {
        let spec = &*sp;
        let shape = &mut *sh;
        if !par_spec_base_ok(spec) || spec.affine || !par_keys_of(sp, first, sh) {
            return false;
        }
        for i in 0..(shape.nk.max(0) as usize) {
            shape.ds.kstr |= shape.ktext[i];
            if !shape.ktext[i] {
                shape.ds.kw += 1;
            }
        }
        if shape.nk - (shape.ds.kw as c_int) > 1 {
            return false;
        }
        let max_sums =
            sift_host_limit_get(c"par_group_sums".as_ptr(), SIFT_PAR_GROUP_MAX_SUM as i64) as c_int;
        let aggs = opt_slice(spec.agg, spec.naggs.max(0) as usize);
        let mut nd = 0;
        for a in aggs {
            if a.fclause != 0 || a.nxcols != 0 {
                return false;
            }
            let cls = agg_class_of_oid(a.arg.typid);
            let plain = par_plain_col(&a.arg);
            let is_int = plain && (cls == SAGG_C_I32 || cls == SAGG_C_I64);
            let is_txt = plain && cls == SAGG_C_TEXT;
            if a.kind == SAGG_COUNT_DISTINCT {
                nd += 1;
                if !is_int && !is_txt {
                    return false;
                }
                shape.ds.vstr = is_txt;
                shape.val_at = par_add_leaf(sh, par_leaf_of(first, &a.arg), is_txt);
                if shape.val_at < 0 {
                    return false;
                }
            } else if a.kind == SAGG_MIN || a.kind == SAGG_MAX {
                if !is_txt || (shape.ds.nmm as usize) == SIFT_PAR_DISTINCT_MM_MAX {
                    return false;
                }
                let at = par_add_leaf(sh, par_leaf_of(first, &a.arg), true);
                if at < 0 {
                    return false;
                }
                if a.kind == SAGG_MAX {
                    shape.ds.mm_max |= 1u8 << shape.ds.nmm;
                }
                shape.mm_at[shape.ds.nmm as usize] = at;
                shape.ds.nmm += 1;
            } else if a.kind == SAGG_COUNT_STAR {
                continue;
            } else if a.kind == SAGG_COUNT {
                if shape.nsum + 1 > max_sums
                    || !add_plain_sum_src(sh, first, &a.arg, shape.nsum as usize)
                {
                    return false;
                }
                shape.nsum += 1;
            } else if (a.kind == SAGG_SUM || a.kind == SAGG_AVG)
                && (a.arg.typid == INT2OID || a.arg.typid == INT4OID)
                && shape.nsum + 2 <= max_sums
                && par_src_of(
                    sh,
                    sp,
                    first,
                    &a.arg,
                    ptr::addr_of_mut!(shape.sum_src[shape.nsum as usize]),
                )
            {
                shape.nsum += 2;
            } else {
                return false;
            }
        }
        shape.ds.nsum = shape.nsum as u8;
        shape.ds.novalue = nd == 0;
        nd == 1 || (nd == 0 && shape.nk > 0 && shape.ds.nmm > 0)
    }
}
