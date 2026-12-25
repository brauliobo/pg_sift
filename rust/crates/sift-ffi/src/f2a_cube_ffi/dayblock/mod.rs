//! Live Rust replacement for `src/col/f2/cube/dayblock.c`.
//!
//! Daily summary buckets (`SiftScopeDayTable`), yearly rollups
//! (`SiftScopeYearTable`), packed per-(key, month) DayBlocks, and per-L1-node
//! day/excluded blobs.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_storage::cube::{sift_scube_align_leaves, sift_sday_null_leaves, sift_sday_widen};
use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_MEAS_ASIDE, SIFT_SCOPE_MEAS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT,
    SIFT_SLA_SKIP, SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayEntryC,
    SiftScopeDayTableC, SiftScopeDictMapC, SiftScopeLeafAggC, SiftScopeMonthTableC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeYearEntryC, SiftScopeYearTableC, sift_f2a_write_len,
};
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube,
    sift_scope_month_first, sift_scope_shape_compatible, sift_scube_free, sift_scube_free_tables,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2a_cube_ffi::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2a_cube_ffi::dayblock_sparse::{
    lz4_wrap_read_ex_inner, lz4_wrap_write_alg_vec, sparse_analyze_inner, sparse_key_walk_inner,
    sparse_merge_day_inner, sparse_read_day_inner, sparse_read_header_inner, sparse_write_day_vec,
    sparse_write_header_vec,
};
use crate::f2a_cube_ffi::extrema::{
    leaf_add_val, leaf_merge, mm_eq, mm_test, time_add_one, time_merge,
};
use crate::f2a_cube_ffi::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, WireCurC, lz4_decompress_exact, lz4_try_compress, put_var, require_lz4,
    scope_inner_lz4, si_append, wire_unzig, wire_zig,
};
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err};

pub const SIFT_AGG_USECS_PER_DAY: i64 = 86_400_000_000;
pub const SIFT_DAYBLOCK_KEY_PACK_MAX_RAW: usize = 4096;
pub const DAYBLOCK_LZ4_MAX_RATIO: u64 = 255;
const SDAY_SORTED_MAX: u32 = 16;

pub const SIFT_DAYBLOCK_LZ4: u8 = 1 << 0;
pub const SIFT_DAYBLOCK_SPARSE: u8 = 1 << 1;
pub const SIFT_DAYBLOCK_KEY_PACK: u8 = 1 << 2;
pub const SIFT_DAYBLOCK_KNOWN: u8 =
    SIFT_DAYBLOCK_LZ4 | SIFT_DAYBLOCK_SPARSE | SIFT_DAYBLOCK_KEY_PACK;

#[unsafe(no_mangle)]
pub static sift_test_scope_force_dense: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
const fn floor_div64(a: i64, b: i64) -> i64 {
    let q = a / b;
    let r = a % b;
    if r != 0 && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_day_of(ts: i64) -> i32 {
    floor_div64(ts, SIFT_AGG_USECS_PER_DAY) as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_day_start(day_id: i32) -> i64 {
    if day_id <= sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    i64::from(day_id) * SIFT_AGG_USECS_PER_DAY
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_day_end(day_id: i32) -> i64 {
    if day_id < sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    (i64::from(day_id) + 1) * SIFT_AGG_USECS_PER_DAY
}

#[inline]
const fn day_time_in_range(ts: i64) -> bool {
    ts >= i64::MIN + 40 * SIFT_AGG_USECS_PER_DAY && ts <= i64::MAX - 40 * SIFT_AGG_USECS_PER_DAY
}

pub extern "C" fn sift_day_time_ok(ts: i64) -> bool {
    day_time_in_range(ts)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_year_of(month_id: i32) -> i32 {
    2000 + floor_div64(i64::from(month_id), 12) as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_month_start(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        sift_scope_month_first(month_id)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_month_end(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        sift_scope_month_first(month_id + 1)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_year_end(year: i32) -> i64 {
    sift_scope_month_end((year - 2000) * 12 + 11)
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_init(t: *mut SiftScopeDayTableC) {
    if !t.is_null() {
        // SAFETY: zeroes `*t`.
        unsafe { ptr::write_bytes(t, 0, 1) };
    }
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_clear(t: *mut SiftScopeDayTableC) {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    tr.n = 0;
    tr.last = 0;
    tr.unsorted = false;
    tr.bytes = (tr.cap as usize)
        * (size_of::<SiftScopeDayEntryC>()
            + usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>());
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_free(t: *mut SiftScopeDayTableC) {
    // SAFETY: clears and frees all backing arrays.
    unsafe {
        sift_sday_clear(t);
        pfree((*t).e.cast::<c_void>());
        pfree((*t).meas.cast::<c_void>());
        pfree((*t).ht.cast::<c_void>());
        ptr::write_bytes(t, 0, 1);
    }
}

/// # Safety
/// `ct` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_sort(ct: *const SiftScopeDayTableC) {
    // SAFETY: mirrors C lazy sort.
    let t = unsafe { &mut *ct.cast_mut() };
    // SAFETY: `t.e` has `t.n` entries.
    unsafe {
        crate::f2a_cube_ffi::sort_lazy_table(t.e, t.n, &mut t.unsorted, &mut t.last, |e| e.day_id);
    }
}

unsafe fn sday_slot(
    t: *mut SiftScopeDayTableC,
    day_id: i32,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftScopeDayEntryC, SiftStatus> {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    if tr.cap > 0 && shape.nmeas > tr.shape.nmeas {
        // SAFETY: delegates widening to `f2_storage::cube::sift_sday_widen`.
        unsafe { sift_sday_widen(t, &shape) };
    } else if tr.n == 0 && tr.cap == 0 {
        tr.shape = SiftScopeShapeC {
            nmeas: shape.nmeas,
            float_meas: shape.float_meas,
            bin_meas: shape.bin_meas,
            minmax: shape.minmax,
            ..SiftScopeShapeC::default()
        };
    }
    if tr.last < tr.n {
        // SAFETY: `tr.last < tr.n`.
        let last_e = unsafe { tr.e.add(tr.last as usize) };
        // SAFETY: `last_e` is valid.
        if unsafe { (*last_e).day_id } == day_id {
            return Ok(last_e);
        }
    }
    let esz = size_of::<SiftScopeDayEntryC>();
    // SAFETY: looks up `day_id` in sorted or hashed index.
    let (found, mut at) =
        unsafe { crate::f2a_cube_ffi::topk::IdixTable::from_days(tr).lookup(day_id) };
    if found {
        tr.last = at;
        // SAFETY: `at < tr.n`.
        return Ok(unsafe { tr.e.add(at as usize) });
    }
    if tr.n == tr.cap {
        let stride = esz + usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>();
        let old = (tr.cap as usize) * stride;
        tr.cap = if tr.cap == 0 {
            1
        } else if tr.cap >= 256 {
            tr.cap + tr.cap / 4
        } else {
            tr.cap * 2
        };
        // SAFETY: grows `tr.e`.
        tr.e = unsafe { repalloc_or_alloc(tr.e.cast::<c_void>(), (tr.cap as usize) * esz) }
            .cast::<SiftScopeDayEntryC>();
        if tr.shape.nmeas > 0 {
            let msz =
                (tr.cap as usize) * usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>();
            // SAFETY: grows `tr.meas`.
            tr.meas = unsafe { repalloc_or_alloc(tr.meas.cast::<c_void>(), msz) }
                .cast::<SiftScopeLeafAggC>();
        }
        tr.bytes += (tr.cap as usize) * stride - old;
    }
    let slot = tr.n;
    // SAFETY: prepares insertion slot `at`.
    let st = unsafe {
        crate::f2a_cube_ffi::topk::IdixTable::from_days(tr).prepare_insert(
            &mut at,
            SDAY_SORTED_MAX,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    tr.n += 1;
    // SAFETY: `at < tr.n <= tr.cap`.
    let de = unsafe { tr.e.add(at as usize) };
    // SAFETY: initializes new day entry.
    unsafe {
        *de = SiftScopeDayEntryC {
            day_id,
            slot,
            ..SiftScopeDayEntryC::default()
        };
    }
    if tr.shape.nmeas > 0 {
        let nm = usize::from(tr.shape.nmeas);
        // SAFETY: `slot < tr.cap`.
        let leaf = unsafe { tr.meas.add((slot as usize) * nm) };
        // SAFETY: zeroes `nm` leaves.
        unsafe { ptr::write_bytes(leaf, 0, nm) };
        for m in 0..u32::from(tr.shape.nmeas) {
            let zf = (if mm_test(tr.shape.float_meas, m) {
                SIFT_SLA_FLOAT
            } else {
                0
            }) | (if mm_test(tr.shape.bin_meas, m) {
                SIFT_SLA_BINS
            } else {
                0
            });
            // SAFETY: `m < nm`.
            unsafe { (*leaf.add(m as usize)).zflags = zf };
        }
    }
    let new_n = tr.n;
    // SAFETY: updates hash index after insert.
    let st =
        unsafe { crate::f2a_cube_ffi::topk::IdixTable::from_days(tr).after_insert(new_n, at, err) };
    if !st.is_ok() {
        return Err(st);
    }
    tr.last = at;
    Ok(de)
}

unsafe fn sday_add_leaf_row(
    t: &SiftScopeDayTableC,
    de: &mut SiftScopeDayEntryC,
    r: &SiftScopeRowsC,
    row: u32,
    bin_cut: *const [f64; 2],
) {
    let nm = usize::from(t.shape.nmeas);
    let leaf = if nm > 0 {
        // SAFETY: `de.slot < t.cap`.
        unsafe { t.meas.add((de.slot as usize) * nm) }
    } else {
        ptr::null_mut()
    };
    for m in 0..nm {
        // SAFETY: `m < nm`.
        let l = unsafe { &mut *leaf.add(m) };
        let is_aside = r.meas[m].is_null()
            || (!r.meas_null[m].is_null()
                // SAFETY: `row < r.n`.
                && unsafe { *r.meas_null[m].add(row as usize) } == SIFT_MEAS_ASIDE);
        if is_aside {
            l.zflags |= SIFT_SLA_SKIP;
            continue;
        }
        if !r.meas_null[m].is_null()
            // SAFETY: `row < r.n`.
            && unsafe { *r.meas_null[m].add(row as usize) } != 0
        {
            l.nnull += 1;
            continue;
        }
        // SAFETY: `row < r.n` and `r.meas[m]` is non-null.
        let v = unsafe { *r.meas[m].add(row as usize) };
        leaf_add_val(&t.shape, bin_cut, l, m as u32, de.row_count == l.nnull, v);
    }
    let mut tnn = u64::from(de.time_nn);
    let mut tlo = u64::from(de.time_min_cnt);
    let mut thi = u64::from(de.time_max_cnt);
    // SAFETY: `row < r.n` and `r.time` is non-null.
    let ts = unsafe { *r.time.add(row as usize) };
    time_add_one(
        &mut de.has_time,
        &mut de.time_min,
        &mut de.time_max,
        &mut tnn,
        &mut tlo,
        &mut thi,
        ts,
    );
    de.time_nn = if tnn <= u64::from(u32::MAX) {
        tnn as u32
    } else {
        0
    };
    de.time_min_cnt = if tlo <= u64::from(u32::MAX) {
        tlo as u32
    } else {
        0
    };
    de.time_max_cnt = if thi <= u64::from(u32::MAX) {
        thi as u32
    } else {
        0
    };
    de.row_count += 1;
}

/// FFI entrypoint for `sift_sday_add_rows`.
///
/// # Safety
/// `t` and `r` must be valid; `sel`, `map`, and `bin_cut` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_sday_add_rows(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    _map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    // SAFETY: iterates non-null timed rows in `sel`.
    unsafe {
        crate::f2a_cube_ffi::for_each_timed_row(r, sel, nsel, |row, ts| {
            if !day_time_in_range(ts) {
                return SiftStatus::Ok;
            }
            // SAFETY: finds or creates day slot.
            let de = match sday_slot(t, sift_scope_day_of(ts), shape, err) {
                Ok(p) => p,
                Err(st) => return st,
            };
            // SAFETY: `t` and `de` are valid.
            sday_add_leaf_row(&*t, &mut *de, rr, row, bin_cut);
            SiftStatus::Ok
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sday_merge_leaves(
    t: &SiftScopeDayTableC,
    de: &mut SiftScopeDayEntryC,
    src_rows: u64,
    src_has_time: bool,
    src_tmin: i64,
    src_tmax: i64,
    src_tnn: u64,
    src_tmin_c: u64,
    src_tmax_c: u64,
    mut src_leaf: *const SiftScopeLeafAggC,
    src_nmeas: u32,
) {
    let nm = usize::from(t.shape.nmeas);
    let leaf = if nm > 0 {
        // SAFETY: `de.slot < t.cap`.
        unsafe { t.meas.add((de.slot as usize) * nm) }
    } else {
        ptr::null_mut()
    };
    let mut wide = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
    if src_nmeas < u32::from(t.shape.nmeas) {
        if src_nmeas > 0 {
            // SAFETY: copies `src_nmeas` leaves.
            unsafe {
                ptr::copy_nonoverlapping(src_leaf, wide.as_mut_ptr(), src_nmeas as usize);
            }
        }
        // SAFETY: initializes widened null leaves.
        unsafe { sift_sday_null_leaves(&t.shape, wide.as_mut_ptr(), src_nmeas, src_rows) };
        src_leaf = wide.as_ptr();
    }
    for m in 0..nm {
        // SAFETY: `m < nm`.
        let dl = unsafe { &mut *leaf.add(m) };
        // SAFETY: `m < nm`.
        let sl = unsafe { &*src_leaf.add(m) };
        leaf_merge(&t.shape, m as u32, dl, de.row_count, sl, src_rows);
    }
    if src_has_time {
        let mut tnn = u64::from(de.time_nn);
        let mut tlo = u64::from(de.time_min_cnt);
        let mut thi = u64::from(de.time_max_cnt);
        time_merge(
            &mut de.has_time,
            &mut de.time_min,
            &mut de.time_max,
            &mut tnn,
            &mut tlo,
            &mut thi,
            true,
            src_tmin,
            src_tmax,
            src_tnn,
            src_tmin_c,
            src_tmax_c,
        );
        de.time_nn = if tnn <= u64::from(u32::MAX) {
            tnn as u32
        } else {
            0
        };
        de.time_min_cnt = if tlo <= u64::from(u32::MAX) {
            tlo as u32
        } else {
            0
        };
        de.time_max_cnt = if thi <= u64::from(u32::MAX) {
            thi as u32
        } else {
            0
        };
    }
    de.row_count += src_rows;
}

pub(crate) unsafe fn sday_merge_cube_inner(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pick_sh = if src.shape.nmeas > shape.nmeas {
        src.shape
    } else {
        shape
    };
    // SAFETY: finds or creates day slot.
    let de = match unsafe { sday_slot(t, day_id, pick_sh, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: `t` and `de` are valid.
    unsafe {
        sday_merge_leaves(
            &*t,
            &mut *de,
            src.row_count,
            src.has_time,
            src.time_min,
            src.time_max,
            src.time_nn,
            src.time_min_cnt,
            src.time_max_cnt,
            src.leaf,
            u32::from(src.shape.nmeas),
        );
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sday_merge_cube`.
///
/// # Safety
/// `t` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sday_merge_cube(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: *const SiftScopeCubeAccC,
    _map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `src` is valid.
    unsafe { sday_merge_cube_inner(t, shape, day_id, &*src, err) }
}

/// FFI entrypoint for `sift_sday_merge`.
///
/// # Safety
/// `dst` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sday_merge(
    dst: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    src: *const SiftScopeDayTableC,
    _map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `src` is valid.
    let sr = unsafe { &*src };
    let snm = usize::from(sr.shape.nmeas);
    for i in 0..sr.n {
        // SAFETY: `i < sr.n`.
        let se = unsafe { &*sr.e.add(i as usize) };
        let pick_sh = if sr.shape.nmeas > shape.nmeas {
            sr.shape
        } else {
            shape
        };
        // SAFETY: finds or creates day slot in `dst`.
        let de = match unsafe { sday_slot(dst, se.day_id, pick_sh, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        let sl = if snm > 0 {
            // SAFETY: `se.slot < sr.cap`.
            unsafe { sr.meas.add((se.slot as usize) * snm) }
        } else {
            ptr::null()
        };
        // SAFETY: merges source day leaves into `dst`.
        unsafe {
            sday_merge_leaves(
                &*dst,
                &mut *de,
                se.row_count,
                se.has_time,
                se.time_min,
                se.time_max,
                u64::from(se.time_nn),
                u64::from(se.time_min_cnt),
                u64::from(se.time_max_cnt),
                sl,
                u32::from(sr.shape.nmeas),
            );
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `t` must be valid.
pub unsafe extern "C" fn sift_sday_bytes(t: *const SiftScopeDayTableC) -> usize {
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    tr.bytes + (tr.ht_cap as usize) * size_of::<u32>()
}

pub(crate) mod pack;
pub(crate) mod unpack;

pub use pack::*;
pub use unpack::*;

pub(crate) use pack::{
    dayblock_pack_month_vec, dayblock_put_inner, dayblock_raw_inner, sday_write_cube_vec,
};
pub(crate) use unpack::l1_excl_fold_inner;
