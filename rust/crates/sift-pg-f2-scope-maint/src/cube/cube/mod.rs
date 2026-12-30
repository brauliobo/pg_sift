use crate::f2::cube::abi::{
    SIFT_MEAS_ASIDE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_DSETS_CAP,
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SLA_SKIP,
    SIFT_SLA_SUMSQ_OVF, SIFT_SUB_BOUNDS, SIFT_SUB_DSETS, SIFT_SUB_FLOAT, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDictMapC, SiftScopeDimC, SiftScopeLeafAggC,
    SiftScopeMonthEntryC, SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeSubLossC,
};
use crate::f2::cube::common::SIFT_AGG_USECS_PER_DAY;
use crate::f2::cube::dim::{
    dim_limit_of, sdim_sub_checked, sift_idix_search, sift_scube_drop_dim_bins,
    sift_scube_shape_dim_note, sift_sdim_group_for, sift_sdim_merge, sift_sdim_overflow,
    sift_sdim_release, sift_sdim_search, sift_sdim_sort,
};
use crate::f2::cube::extrema::{
    dim_key_checked, dim_rec, dset_full_has, dset_mark_overflow, dset_norm, i128_from_a8,
    i128_to_a8, leaf_add_val, leaf_at, leaf_bin_sub, leaf_flags, leaf_merge, mm_and, mm_andnot,
    mm_any, mm_eq, mm_low_bits, mm_or, mm_popcount, mm_set, mm_test, need_group_mask, rec_bins_mut,
    rec_cnt_mut, rec_ext_mut, rec_key, rec_m_mut, rec_size, shape_bin_ord, time_add_one,
    time_merge, time_sub,
};
use crate::f2::cube::{palloc, pfree, repalloc_or_alloc};
use crate::host::sift_dset_filter_cube_row;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::calendar::DAYS_1970_TO_2000;
use sift_host::SiftError;
const SMONTH_SORTED_MAX: u32 = 16;
#[inline]
pub(crate) const fn floor_div(a: i64, b: i64) -> i64 {
    let (q, r) = (a / b, a % b);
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
pub const fn scope_month_of(ts: i64) -> i32 {
    let (y, m) = civil_from_days(floor_div(ts, SIFT_AGG_USECS_PER_DAY) + DAYS_1970_TO_2000);
    ((y - 2000) * 12 + ((m - 1) as i64)) as i32
}
pub use self::scope_month_of as sift_scope_month_of;
pub fn sift_scope_month_first(month_id: i32) -> i64 {
    let mid = i64::from(month_id);
    let y = 2000 + floor_div(mid, 12);
    let m = (mid - floor_div(mid, 12) * 12) as i32 + 1;
    if month_id <= scope_month_of(i64::MIN) || month_id > scope_month_of(i64::MAX) {
        return if month_id < 0 { i64::MIN } else { i64::MAX };
    }
    (days_from_civil(y, m) - DAYS_1970_TO_2000) * SIFT_AGG_USECS_PER_DAY
}
pub fn sift_scope_monthmap_tz_safe(zoned: bool, tz_is_utc: bool) -> bool {
    !zoned || tz_is_utc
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
pub fn sift_scope_shape_compatible(a: &SiftScopeShapeC, b: &SiftScopeShapeC) -> bool {
    let (ar, br) = (&*a, &*b);
    let n = ar.nmeas.min(br.nmeas);
    let mask = mm_low_bits(u32::from(n));
    let (mut x, mut y) = (*ar, *br);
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
    unsafe {
        let a = &mut *a;
        let ndims = u32::from(a.shape.ndims);
        if i < ndims {
            ptr::addr_of_mut!(a.dim[i as usize])
        } else {
            ptr::addr_of_mut!(a.rollup[(i - ndims) as usize])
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
pub(crate) unsafe fn sift_scube_sort(a: *const SiftScopeCubeAccC) {
    unsafe {
        let ar = &*a;
        let sh = &ar.shape as *const SiftScopeShapeC;
        for i in 0..ndim_all(ar) {
            sift_sdim_sort(&*sh, dim_at_ptr(a.cast_mut(), i));
        }
    }
}
pub fn sift_dim_limit(d: &SiftScopeDimC) -> u32 {
    dim_limit_of(d)
}
pub unsafe fn sift_dim_size(a: *mut SiftScopeCubeAccC, d: &mut SiftScopeDimC, ngroups: u32) {
    unsafe {
        let (ar, dr) = (&*a, d);
        let bytes = (ngroups as usize) * rec_size(&ar.shape, u32::from(dr.nk));
        dr.groups = palloc(bytes, true).cast::<c_char>();
        dr.cap = ngroups;
        dr.ngroups = ngroups;
    }
}
unsafe fn init_group(a: *mut SiftScopeCubeAccC, shape: SiftScopeShapeC) -> Result<(), SiftError> {
    unsafe {
        let nrollups = usize::from(shape.nrollups);
        if u32::from(shape.nmeas) > SIFT_SCOPE_MEAS_CAP
            || usize::from(shape.ndims) > SIFT_SCOPE_DIMS_CAP
            || nrollups > SIFT_SCOPE_ROLLUPS_CAP
            || usize::from(shape.ndsets) > SIFT_SCOPE_DSETS_CAP
        {
            return Err(SiftError::invariant("scope cube shape out of range"));
        }
        let rollups = &shape.rollup[..nrollups];
        for rollup in rollups {
            let nd = usize::from(rollup.nd);
            if !(1..=SIFT_SCOPE_RDIMS_CAP).contains(&nd) {
                return Err(SiftError::invariant(
                    "scope cube: invalid rollup dimension count",
                ));
            }
            if rollup.dim[..nd]
                .iter()
                .any(|&dim| u16::from(dim) >= shape.ndims)
            {
                return Err(SiftError::invariant(
                    "scope cube: a rollup of a dim that is not there",
                ));
            }
        }
        *a = sift_pg_base::zero::FromZeros::new_zeroed();
        let cube = &mut *a;
        cube.shape = shape;
        cube.null_leaves = mm_low_bits(u32::from(shape.nmeas));
        for dim in &mut cube.dim[..usize::from(shape.ndims)] {
            dim.nk = 1;
        }
        for (dest, src) in cube.rollup.iter_mut().zip(rollups) {
            dest.nk = src.nd;
        }
        Ok(())
    }
}
unsafe fn init_view(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
) -> Result<(), SiftError> {
    unsafe {
        init_group(a, shape)?;
        let cube = &mut *a;
        cube.null_leaves = SiftMeasMaskC::default();
        cube.leaf = leaf;
        let count = usize::from(shape.nmeas);
        if count > 0 {
            sift_pg_base::zero::zero_slice(leaf, count);
            for (m, value) in sift_pg_base::guard::opt_slice_mut(leaf, count)
                .iter_mut()
                .enumerate()
            {
                value.zflags = leaf_flags(&shape, m as u32);
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn init_cube(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
) -> Result<(), SiftError> {
    let bytes = usize::from(shape.nmeas) * size_of::<SiftScopeLeafAggC>();
    unsafe { init_view(a, shape, palloc(bytes, false).cast()) }
}
pub unsafe fn sift_rs_f2a_scube_init_group(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    unsafe { init_group(a, shape) }
}
pub unsafe fn sift_rs_f2a_scube_view(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
) -> Result<(), sift_host::SiftError> {
    unsafe { init_view(a, shape, leaf) }
}
pub unsafe fn sift_rs_f2a_scube_init(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    unsafe { init_cube(a, shape) }
}
pub(crate) use self::{
    sift_rs_f2a_scube_init as scube_init_inner,
    sift_rs_f2a_scube_init_group as scube_init_group_inner,
    sift_rs_f2a_scube_view as scube_view_inner,
};
fn grow_leaves(a: &mut SiftScopeCubeAccC, need: SiftMeasMaskC) {
    unsafe {
        let add = mm_and(a.null_leaves, need);
        if !mm_any(add) {
            return;
        }
        let mut n = u32::from(a.shape.nmeas) - mm_popcount(a.null_leaves);
        let mut to = n + mm_popcount(add);
        let bytes = (to as usize) * size_of::<SiftScopeLeafAggC>();
        a.leaf = repalloc_or_alloc(a.leaf.cast(), bytes).cast::<SiftScopeLeafAggC>();
        let mut m = i32::from(a.shape.nmeas) - 1;
        while m >= 0 && to > n {
            let mu = m as u32;
            if mm_test(add, mu) {
                to -= 1;
                a.leaf.add(to as usize).write(SiftScopeLeafAggC {
                    zflags: leaf_flags(&a.shape, mu),
                    nnull: a.row_count,
                    ..SiftScopeLeafAggC::default()
                });
            } else if !mm_test(a.null_leaves, mu) {
                to -= 1;
                n -= 1;
                core::ptr::copy(a.leaf.add(n as usize), a.leaf.add(to as usize), 1);
            }
            m -= 1;
        }
        a.null_leaves = mm_andnot(a.null_leaves, add);
    }
}
fn row_leaves(a: &mut SiftScopeCubeAccC, r: &SiftScopeRowsC, row: u32) {
    let mut need = SiftMeasMaskC::default();
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        let is_null_1 = !r.meas[mi].is_null()
            && !r.meas_null[mi].is_null()
            && unsafe {
                sift_pg_base::guard::opt_slice(r.meas_null[mi], r.n as usize)[row as usize]
            } == 1;
        if !is_null_1 {
            mm_set(&mut need, m);
        }
    }
    grow_leaves(a, need);
}
pub unsafe fn sift_scube_fold_leaves(dr: &mut SiftScopeCubeAccC, sr: &SiftScopeCubeAccC) {
    unsafe {
        if !mm_any(sr.null_leaves) && !mm_any(dr.null_leaves) {
            for m in 0..u32::from(dr.shape.nmeas) {
                let (dl, sl) = (
                    &mut sift_pg_base::guard::opt_slice_mut(
                        dr.leaf,
                        (u32::from(dr.shape.nmeas) - mm_popcount(dr.null_leaves)) as usize,
                    )[m as usize],
                    &sift_pg_base::guard::opt_slice(sr.leaf, (sr.shape.nmeas) as usize)[m as usize],
                );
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
            grow_leaves(dr, need);
        }
        let mut i = 0usize;
        for m in 0..u32::from(dr.shape.nmeas) {
            if !mm_test(dr.null_leaves, m) {
                let o = leaf_at(sr, m);
                let dl = &mut sift_pg_base::guard::opt_slice_mut(
                    dr.leaf,
                    (u32::from(dr.shape.nmeas) - mm_popcount(dr.null_leaves)) as usize,
                )[i];
                leaf_merge(&dr.shape, m, dl, dr.row_count, &o, sr.row_count);
                i += 1;
            }
        }
    }
}
#[repr(transparent)]
struct SyncCube(SiftScopeCubeAccC);
unsafe impl Sync for SyncCube {}
#[repr(transparent)]
struct SyncLeaves([SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize]);
unsafe impl Sync for SyncLeaves {}
const ZERO_LEAF: SiftScopeLeafAggC = SiftScopeLeafAggC {
    sum: crate::f2::cube::abi::SiftCI128A8 { lo: 0, hi: 0 },
    sumsq: crate::f2::cube::abi::SiftCI128A8 { lo: 0, hi: 0 },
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
        rollup: [crate::f2::cube::abi::SiftScopeRollupDefC { nd: 0, dim: [0; 6] };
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
pub fn sift_scube_none() -> *const SiftScopeCubeAccC {
    &NONE_CUBE.0
}
pub(crate) unsafe fn sift_scube_clear(a: *mut SiftScopeCubeAccC) {
    unsafe {
        let ar = &mut *a;
        let ndall = ndim_all(ar) as usize;
        let mut keep = [ZERO_DIM; SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
        for (i, slot) in keep.iter_mut().enumerate().take(ndall) {
            let mut d = *dim_at_ptr(ar, i as u32);
            d.ngroups = 0;
            d.overflow = false;
            d.unsorted = false;
            if !d.ht.is_null() {
                pfree(d.ht);
                d.ht = ptr::null_mut();
            }
            d.ht_cap = 0;
            *slot = d;
        }
        let (sets, shape) = (ar.dset, ar.shape);
        if mm_any(ar.null_leaves) || ar.leaf.is_null() {
            if !ar.leaf.is_null() {
                pfree(ar.leaf);
                ar.leaf = ptr::null_mut();
            }
            {
                let _ = scube_init_group_inner(ar, shape);
            }
        } else {
            let leaf = ar.leaf;
            {
                let _ = scube_view_inner(ar, shape, leaf);
            }
        }
        for (i, d) in keep[..ndall].iter().enumerate() {
            *dim_at_ptr(ar, i as u32) = *d;
        }
        for (s, &ds) in sets[..usize::from(ar.shape.ndsets)].iter().enumerate() {
            ar.dset[s] = ds;
            if !ds.is_null() {
                let ds = &mut *ds;
                ds.n = 0;
                ds.sorted = 0;
                ds.overflow = false;
            }
        }
    }
}
pub(crate) unsafe fn sift_scube_free_tables(a: *mut SiftScopeCubeAccC) {
    unsafe {
        let ar = &mut *a;
        for i in 0..ndim_all(ar) {
            sift_sdim_release(dim_at_ptr(ar, i));
        }
        for s in 0..SIFT_SCOPE_DSETS_CAP {
            let ds = ar.dset[s];
            if !ds.is_null() {
                pfree((&*ds).ids);
                pfree(ds);
            }
        }
        ar.dim = [ZERO_DIM; SIFT_SCOPE_DIMS_CAP];
        ar.rollup = [ZERO_DIM; SIFT_SCOPE_ROLLUPS_CAP];
        ar.dset = [ptr::null_mut(); SIFT_SCOPE_DSETS_CAP];
    }
}
pub unsafe extern "C" fn sift_scube_free(a: *mut SiftScopeCubeAccC) {
    unsafe {
        sift_scube_free_tables(a);
        let a = &mut *a;
        pfree(a.leaf);
        a.leaf = ptr::null_mut();
    }
}
pub mod ops;
pub mod sub_month;
use ops::scube_align;
pub use ops::*;
pub(crate) use ops::{scube_add_row_inner, scube_group_merge_inner, scube_merge_inner};
pub use sub_month::*;
pub(crate) use sub_month::{scube_group_sub_inner, smonth_get_inner};
