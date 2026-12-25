//! Live Rust replacement for `src/col/f2/cube/cube.c`.
//!
//! Scope cube accumulators (`SiftScopeCubeAcc`), month tables
//! (`SiftScopeMonthTable`), UTC calendar math, exact merge & subtraction.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_storage::cube::sift_dset_filter_cube_row;
use crate::f2a_cube_ffi::abi::{
    SIFT_MEAS_ASIDE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_DSETS_CAP,
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SLA_SKIP,
    SIFT_SLA_SUMSQ_OVF, SIFT_SUB_BOUNDS, SIFT_SUB_DSETS, SIFT_SUB_FLOAT, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDictMapC, SiftScopeDimC, SiftScopeLeafAggC,
    SiftScopeMonthEntryC, SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeSubLossC,
};
use crate::f2a_cube_ffi::dim::{
    dim_limit_of, sdim_sub_checked, sift_idix_search, sift_scube_drop_dim_bins,
    sift_scube_shape_dim_note, sift_sdim_group_for, sift_sdim_merge, sift_sdim_overflow,
    sift_sdim_release, sift_sdim_search, sift_sdim_sort,
};
use crate::f2a_cube_ffi::extrema::{
    dim_key_checked, dim_rec, dset_full_has, dset_mark_overflow, dset_norm, ext_sub2, i128_from_a8,
    i128_to_a8, leaf_add_val, leaf_at, leaf_bin_sub, leaf_flags, leaf_merge, meas_cmp_shape,
    mm_and, mm_andnot, mm_any, mm_eq, mm_low_bits, mm_or, mm_popcount, mm_set, mm_test,
    need_group_mask, rec_bins_mut, rec_cnt_mut, rec_ext_mut, rec_key, rec_m_mut, rec_size,
    shape_bin_ord, time_add_one, time_merge, time_sub,
};
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err};

const SIFT_AGG_USECS_PER_DAY: i64 = 86_400_000_000;
use sift_abi::calendar::DAYS_1970_TO_2000;
const SMONTH_SORTED_MAX: u32 = 16;

#[inline]
const fn floor_div(a: i64, b: i64) -> i64 {
    let q = a / b;
    let r = a % b;
    if r != 0 && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

const fn civil_from_days(mut z: i64) -> (i64, i32) {
    z += 719_468;
    let era = floor_div(z, 146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as i32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m)
}

const fn days_from_civil(mut y: i64, m: i32) -> i64 {
    if m <= 2 {
        y -= 1;
    }
    let era = floor_div(y, 400);
    let yoe = y - era * 400;
    let m_adj = (if m > 2 { m - 3 } else { m + 9 }) as i64;
    let doy = (153 * m_adj + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[inline]
pub(crate) const fn scope_month_of(ts: i64) -> i32 {
    let (y, m) = civil_from_days(floor_div(ts, SIFT_AGG_USECS_PER_DAY) + DAYS_1970_TO_2000);
    ((y - 2000) * 12 + ((m - 1) as i64)) as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_month_of(ts: i64) -> i32 {
    scope_month_of(ts)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_month_first(month_id: i32) -> i64 {
    let mid = i64::from(month_id);
    let y = 2000 + floor_div(mid, 12);
    let m = (mid - floor_div(mid, 12) * 12) as i32 + 1;
    if month_id <= scope_month_of(i64::MIN) || month_id > scope_month_of(i64::MAX) {
        return if month_id < 0 { i64::MIN } else { i64::MAX };
    }
    (days_from_civil(y, m) - DAYS_1970_TO_2000) * SIFT_AGG_USECS_PER_DAY
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_monthmap_tz_safe(zoned: bool, tz_is_utc: bool) -> bool {
    !zoned || tz_is_utc
}

/// # Safety
/// `first` and `last` must be valid writable pointers.
pub unsafe extern "C" fn sift_scope_months_inside(
    lo: i64,
    hi: i64,
    first: *mut i32,
    last: *mut i32,
) -> bool {
    let mut f = scope_month_of(lo);
    if sift_scope_month_first(f) < lo {
        f += 1;
    }
    let l = scope_month_of(hi) - 1;
    // SAFETY: `first` and `last` are valid.
    unsafe {
        *first = f;
        *last = l;
    }
    f <= l
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_measure_cmp(
    a: *const SiftScopeCubeAccC,
    m: u32,
    x: i64,
    y: i64,
) -> i32 {
    // SAFETY: `a` is valid.
    meas_cmp_shape(unsafe { &(*a).shape }, m, x, y)
}

pub(crate) fn shape_equal_ref(a: &SiftScopeShapeC, b: &SiftScopeShapeC) -> bool {
    if a.nmeas != b.nmeas
        || a.ndims != b.ndims
        || !mm_eq(a.float_meas, b.float_meas)
        || a.nrollups != b.nrollups
        || a.ndsets != b.ndsets
        || a.minmax != b.minmax
        || a.dim_bins != b.dim_bins
        || (a.dim_bins && !mm_eq(a.bin_meas, b.bin_meas))
    {
        return false;
    }
    for r in 0..usize::from(a.nrollups) {
        let ra = &a.rollup[r];
        let rb = &b.rollup[r];
        if ra.nd != rb.nd || ra.dim[..usize::from(ra.nd)] != rb.dim[..usize::from(rb.nd)] {
            return false;
        }
    }
    true
}

/// # Safety
/// `a` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_shape_equal(
    a: *const SiftScopeShapeC,
    b: *const SiftScopeShapeC,
) -> bool {
    // SAFETY: `a` and `b` are valid.
    shape_equal_ref(unsafe { &*a }, unsafe { &*b })
}

/// # Safety
/// `a` and `b` must be valid pointers.
pub unsafe extern "C" fn sift_scope_shape_compatible(
    a: *const SiftScopeShapeC,
    b: *const SiftScopeShapeC,
) -> bool {
    // SAFETY: `a` and `b` are valid.
    let (ar, br) = unsafe { (&*a, &*b) };
    let n = ar.nmeas.min(br.nmeas);
    let mask = mm_low_bits(u32::from(n));
    let mut x = *ar;
    let mut y = *br;
    x.nmeas = n;
    y.nmeas = n;
    x.float_meas = mm_and(x.float_meas, mask);
    y.float_meas = mm_and(y.float_meas, mask);
    x.bin_meas = mm_and(x.bin_meas, mask);
    y.bin_meas = mm_and(y.bin_meas, mask);
    shape_equal_ref(&x, &y)
}

#[inline]
fn ndim_all(a: &SiftScopeCubeAccC) -> u32 {
    u32::from(a.shape.ndims) + u32::from(a.shape.nrollups)
}

#[inline]
fn dim_at_ptr(a: *mut SiftScopeCubeAccC, i: u32) -> *mut SiftScopeDimC {
    // SAFETY: `a` is valid and `i < ndims + nrollups`.
    unsafe {
        let ndims = u32::from((*a).shape.ndims);
        if i < ndims {
            ptr::addr_of_mut!((*a).dim[i as usize])
        } else {
            ptr::addr_of_mut!((*a).rollup[(i - ndims) as usize])
        }
    }
}

#[inline]
fn comp_dim(a: &SiftScopeCubeAccC, i: u32, j: u32) -> u32 {
    let ndims = u32::from(a.shape.ndims);
    if i < ndims {
        i
    } else {
        u32::from(a.shape.rollup[(i - ndims) as usize].dim[j as usize])
    }
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_sort(a: *const SiftScopeCubeAccC) {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let sh = &ar.shape as *const SiftScopeShapeC;
    for i in 0..ndim_all(ar) {
        // SAFETY: sorts dim `i` in place.
        unsafe { sift_sdim_sort(sh, dim_at_ptr(a.cast_mut(), i)) };
    }
}

/// # Safety
/// `d` must be valid.
pub unsafe extern "C" fn sift_dim_limit(d: *const SiftScopeDimC) -> u32 {
    // SAFETY: `d` is valid.
    dim_limit_of(unsafe { &*d })
}

/// # Safety
/// `a` and `d` must be valid.
pub unsafe extern "C" fn sift_dim_size(
    a: *mut SiftScopeCubeAccC,
    d: *mut SiftScopeDimC,
    ngroups: u32,
) {
    // SAFETY: `a` and `d` are valid.
    let (ar, dr) = unsafe { (&*a, &mut *d) };
    let bytes = (ngroups as usize) * rec_size(&ar.shape, u32::from(dr.nk));
    // SAFETY: allocates zeroed groups array.
    dr.groups = unsafe { palloc(bytes, true) }.cast::<c_char>();
    dr.cap = ngroups;
    dr.ngroups = ngroups;
}

pub(crate) unsafe fn scube_init_group_inner(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if u32::from(shape.nmeas) > SIFT_SCOPE_MEAS_CAP
        || usize::from(shape.ndims) > SIFT_SCOPE_DIMS_CAP
        || usize::from(shape.nrollups) > SIFT_SCOPE_ROLLUPS_CAP
        || usize::from(shape.ndsets) > SIFT_SCOPE_DSETS_CAP
    {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube shape out of range",
        );
    }
    for r in 0..usize::from(shape.nrollups) {
        let nd = usize::from(shape.rollup[r].nd);
        if !(1..=SIFT_SCOPE_RDIMS_CAP).contains(&nd) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope cube: invalid rollup dimension count",
            );
        }
        for j in 0..nd {
            if u16::from(shape.rollup[r].dim[j]) >= shape.ndims {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope cube: a rollup of a dim that is not there",
                );
            }
        }
    }
    // SAFETY: zeroes `*a` and sets fields.
    unsafe { ptr::write_bytes(a, 0, 1) };
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    ar.shape = shape;
    ar.null_leaves = mm_low_bits(u32::from(shape.nmeas));
    for d in 0..usize::from(shape.ndims) {
        ar.dim[d].nk = 1;
    }
    for r in 0..usize::from(shape.nrollups) {
        ar.rollup[r].nk = shape.rollup[r].nd;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_init_group`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_init_group(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_init_group_inner`.
    unsafe { scube_init_group_inner(a, shape, err) }
}

pub(crate) unsafe fn scube_view_inner(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes cube group state.
    crate::try_status!(unsafe { scube_init_group_inner(a, shape, err) });
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    ar.null_leaves = SiftMeasMaskC::default();
    if shape.nmeas > 0 && !leaf.is_null() {
        // SAFETY: zeroes `shape.nmeas` leaves.
        unsafe { ptr::write_bytes(leaf, 0, usize::from(shape.nmeas)) };
    }
    ar.leaf = leaf;
    for m in 0..u32::from(shape.nmeas) {
        // SAFETY: `m < shape.nmeas`.
        unsafe { (*leaf.add(m as usize)).zflags = leaf_flags(&shape, m) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_view`.
///
/// # Safety
/// `a` and `leaf` (when `shape.nmeas > 0`) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_view(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_view_inner`.
    unsafe { scube_view_inner(a, shape, leaf, err) }
}

unsafe fn grow_leaves(a: &mut SiftScopeCubeAccC, need: SiftMeasMaskC) {
    let add = mm_and(a.null_leaves, need);
    if !mm_any(add) {
        return;
    }
    let mut n = u32::from(a.shape.nmeas) - mm_popcount(a.null_leaves);
    let mut to = n + mm_popcount(add);
    let bytes = (to as usize) * size_of::<SiftScopeLeafAggC>();
    // SAFETY: allocates or grows `a.leaf`.
    a.leaf =
        unsafe { repalloc_or_alloc(a.leaf.cast::<c_void>(), bytes) }.cast::<SiftScopeLeafAggC>();
    let mut m = i32::from(a.shape.nmeas) - 1;
    while m >= 0 && to > n {
        let mu = m as u32;
        if mm_test(add, mu) {
            to -= 1;
            // SAFETY: `to` is within newly allocated leaf array.
            unsafe {
                *a.leaf.add(to as usize) = SiftScopeLeafAggC {
                    zflags: leaf_flags(&a.shape, mu),
                    nnull: a.row_count,
                    ..SiftScopeLeafAggC::default()
                };
            }
        } else if !mm_test(a.null_leaves, mu) {
            to -= 1;
            n -= 1;
            // SAFETY: shifts existing leaf into its new slot.
            unsafe { *a.leaf.add(to as usize) = *a.leaf.add(n as usize) };
        }
        m -= 1;
    }
    a.null_leaves = mm_andnot(a.null_leaves, add);
}

unsafe fn row_leaves(a: &mut SiftScopeCubeAccC, r: &SiftScopeRowsC, row: u32) {
    let mut need = SiftMeasMaskC::default();
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        let is_null_1 = !r.meas[mi].is_null()
            && !r.meas_null[mi].is_null()
            // SAFETY: `row < r.n`.
            && unsafe { *r.meas_null[mi].add(row as usize) } == 1;
        if !is_null_1 {
            mm_set(&mut need, m);
        }
    }
    // SAFETY: grows leaves to cover `need`.
    unsafe { grow_leaves(a, need) };
}

/// # Safety
/// `dst` and `src` must be valid pointers.
pub unsafe extern "C" fn sift_scube_fold_leaves(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
) {
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    if !mm_any(sr.null_leaves) && !mm_any(dr.null_leaves) {
        for m in 0..u32::from(dr.shape.nmeas) {
            // SAFETY: both cubes have full leaf arrays.
            let dl = unsafe { &mut *dr.leaf.add(m as usize) };
            // SAFETY: `m < nmeas`.
            let sl = unsafe { &*sr.leaf.add(m as usize) };
            leaf_merge(&dr.shape, m, dl, dr.row_count, sl, sr.row_count);
        }
        return;
    }
    if mm_any(dr.null_leaves) {
        let mut need = SiftMeasMaskC::default();
        for m in 0..u32::from(dr.shape.nmeas) {
            let o = leaf_at(sr, m);
            if o.nnull != sr.row_count || o.zflags != leaf_flags(&dr.shape, m) {
                mm_set(&mut need, m);
            }
        }
        // SAFETY: grows `dr.leaf` for non-empty source measures.
        unsafe { grow_leaves(dr, need) };
    }
    let mut i = 0usize;
    for m in 0..u32::from(dr.shape.nmeas) {
        if !mm_test(dr.null_leaves, m) {
            let o = leaf_at(sr, m);
            // SAFETY: `i` indexes the packed non-null leaves of `dr`.
            let dl = unsafe { &mut *dr.leaf.add(i) };
            leaf_merge(&dr.shape, m, dl, dr.row_count, &o, sr.row_count);
            i += 1;
        }
    }
}

pub(crate) unsafe fn scube_init_inner(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates leaf array matching C `palloc(sizeof(SiftScopeLeafAgg) * shape.nmeas)`.
    let leaf = unsafe {
        palloc(
            usize::from(shape.nmeas) * size_of::<SiftScopeLeafAggC>(),
            false,
        )
    }
    .cast::<SiftScopeLeafAggC>();
    // SAFETY: delegates to `scube_view_inner`.
    unsafe { scube_view_inner(a, shape, leaf, err) }
}

/// FFI entrypoint for `sift_scube_init`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_init(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_init_inner`.
    unsafe { scube_init_inner(a, shape, err) }
}

#[repr(transparent)]
struct SyncCube(SiftScopeCubeAccC);
// SAFETY: read-only static empty cube returned by `sift_scube_none()`.
unsafe impl Sync for SyncCube {}

#[repr(transparent)]
struct SyncLeaves([SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize]);
// SAFETY: zero-initialized read-only static leaf array for `sift_scube_none()`.
unsafe impl Sync for SyncLeaves {}

const ZERO_LEAF: SiftScopeLeafAggC = SiftScopeLeafAggC {
    sum: crate::f2a_cube_ffi::abi::SiftCI128A8 { lo: 0, hi: 0 },
    sumsq: crate::f2a_cube_ffi::abi::SiftCI128A8 { lo: 0, hi: 0 },
    nnull: 0,
    min: 0,
    max: 0,
    sum_f: 0.0,
    bin_n: [0; 5],
    min_cnt: 0,
    max_cnt: 0,
    min2_pack: 0,
    max2_pack: 0,
    zflags: 0,
};

const ZERO_DIM: SiftScopeDimC = SiftScopeDimC {
    ngroups: 0,
    cap: 0,
    overflow: false,
    nk: 0,
    unsorted: false,
    ht: ptr::null_mut(),
    ht_cap: 0,
    groups: ptr::null_mut(),
};

static NONE_LEAVES: SyncLeaves = SyncLeaves([ZERO_LEAF; SIFT_SCOPE_MEAS_CAP as usize]);
static NONE_CUBE: SyncCube = SyncCube(SiftScopeCubeAccC {
    shape: SiftScopeShapeC {
        nmeas: SIFT_SCOPE_MEAS_CAP as u16,
        ndims: 0,
        float_meas: SiftMeasMaskC { w: [0; 2] },
        bin_meas: SiftMeasMaskC { w: [0; 2] },
        nrollups: 0,
        ndsets: 0,
        minmax: false,
        dim_bins: false,
        rollup: [crate::f2a_cube_ffi::abi::SiftScopeRollupDefC { nd: 0, dim: [0; 6] };
            SIFT_SCOPE_ROLLUPS_CAP],
    },
    row_count: 0,
    time_min: 0,
    time_max: 0,
    time_nn: 0,
    time_min_cnt: 0,
    time_max_cnt: 0,
    has_time: false,
    partial: false,
    null_leaves: SiftMeasMaskC { w: [0; 2] },
    leaf: NONE_LEAVES.0.as_ptr().cast_mut(),
    dim: [ZERO_DIM; SIFT_SCOPE_DIMS_CAP],
    rollup: [ZERO_DIM; SIFT_SCOPE_ROLLUPS_CAP],
    dset: [ptr::null_mut(); SIFT_SCOPE_DSETS_CAP],
});

#[unsafe(no_mangle)]
pub extern "C" fn sift_scube_none() -> *const SiftScopeCubeAccC {
    &NONE_CUBE.0
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_clear(a: *mut SiftScopeCubeAccC) {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let ndall = ndim_all(ar) as usize;
    let mut keep = [ZERO_DIM; SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
    for (i, slot) in keep.iter_mut().enumerate().take(ndall) {
        // SAFETY: `i < ndall`.
        let mut d = unsafe { *dim_at_ptr(a, i as u32) };
        d.ngroups = 0;
        d.overflow = false;
        d.unsorted = false;
        if !d.ht.is_null() {
            // SAFETY: frees dim hash table.
            unsafe { pfree(d.ht.cast::<c_void>()) };
            d.ht = ptr::null_mut();
        }
        d.ht_cap = 0;
        *slot = d;
    }
    let sets = ar.dset;
    let shape = ar.shape;
    let mut eb = SiftErrBuf::zeroed();
    if mm_any(ar.null_leaves) || ar.leaf.is_null() {
        if !ar.leaf.is_null() {
            // SAFETY: frees leaf array.
            unsafe { pfree(ar.leaf.cast::<c_void>()) };
        }
        // SAFETY: re-initializes cube with existing validated shape.
        unsafe {
            let _ = scube_init_group_inner(a, shape, &mut eb);
        }
    } else {
        let leaf = ar.leaf;
        // SAFETY: resets view with existing leaf array.
        unsafe {
            let _ = scube_view_inner(a, shape, leaf, &mut eb);
        }
    }
    for (i, d) in keep[..ndall].iter().enumerate() {
        // SAFETY: restores retained dim allocations.
        unsafe { *dim_at_ptr(a, i as u32) = *d };
    }
    for (s, &ds) in sets[..usize::from(ar.shape.ndsets)].iter().enumerate() {
        ar.dset[s] = ds;
        if !ds.is_null() {
            // SAFETY: resets distinct set counters.
            unsafe {
                (*ds).n = 0;
                (*ds).sorted = 0;
                (*ds).overflow = false;
            }
        }
    }
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_free_tables(a: *mut SiftScopeCubeAccC) {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    for i in 0..ndim_all(ar) {
        // SAFETY: releases dim/rollup memory.
        unsafe { sift_sdim_release(dim_at_ptr(a, i)) };
    }
    for s in 0..SIFT_SCOPE_DSETS_CAP {
        let ds = ar.dset[s];
        if !ds.is_null() {
            // SAFETY: frees distinct set and its id array.
            unsafe {
                pfree((*ds).ids.cast::<c_void>());
                pfree(ds.cast::<c_void>());
            }
        }
    }
    ar.dim = [ZERO_DIM; SIFT_SCOPE_DIMS_CAP];
    ar.rollup = [ZERO_DIM; SIFT_SCOPE_ROLLUPS_CAP];
    ar.dset = [ptr::null_mut(); SIFT_SCOPE_DSETS_CAP];
}

/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_free(a: *mut SiftScopeCubeAccC) {
    // SAFETY: releases tables and leaf array.
    unsafe {
        sift_scube_free_tables(a);
        pfree((*a).leaf.cast::<c_void>());
        (*a).leaf = ptr::null_mut();
    }
}

pub(crate) mod ops;
pub(crate) mod sub_month;

pub use ops::*;
pub use sub_month::*;

pub(crate) use ops::{scube_add_row_inner, scube_group_merge_inner, scube_merge_inner};
pub(crate) use sub_month::{scube_group_sub_inner, smonth_get_inner};

use ops::scube_align;
