use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_MEAS_ASIDE, SIFT_SCOPE_MEAS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT,
    SIFT_SLA_SKIP, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayEntryC,
    SiftScopeDayTableC, SiftScopeDictMapC, SiftScopeLeafAggC, SiftScopeMonthTableC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeYearEntryC, SiftScopeYearTableC, sift_f2a_write_len,
};
pub use crate::f2::cube::common::SIFT_AGG_USECS_PER_DAY;
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube,
    sift_scope_month_first, sift_scope_shape_compatible, sift_scube_free, sift_scube_free_tables,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2::cube::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2::cube::dayblock_sparse::{
    lz4_wrap_read_ex_inner, lz4_wrap_write_alg_vec, sparse_analyze_inner, sparse_key_walk_inner,
    sparse_merge_day_inner, sparse_merge_day_mask_inner, sparse_read_day_inner,
    sparse_read_header_inner, sparse_write_day_vec, sparse_write_header_vec,
};
use crate::f2::cube::extrema::{
    leaf_add_val, leaf_merge, mm_all, mm_eq, mm_test, time_add_one, time_merge,
};
use crate::f2::cube::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, WireCurC, lz4_decompress_exact, lz4_try_compress, put_var, require_lz4,
    scope_inner_lz4, si_append, wire_unzig, wire_zig,
};
use crate::f2::cube::{pfree, repalloc_or_alloc};
use crate::host::{sift_scube_align_leaves, sift_sday_null_leaves, sift_sday_widen};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub const SIFT_DAYBLOCK_KEY_PACK_MAX_RAW: usize = 4096;
pub const DAYBLOCK_LZ4_MAX_RATIO: u64 = 255;
const SDAY_SORTED_MAX: u32 = 16;
pub const SIFT_DAYBLOCK_LZ4: u8 = 1 << 0;
pub const SIFT_DAYBLOCK_SPARSE: u8 = 1 << 1;
pub use crate::f2::consts::SIFT_DAYBLOCK_KEY_PACK;
pub const SIFT_DAYBLOCK_KNOWN: u8 =
    SIFT_DAYBLOCK_LZ4 | SIFT_DAYBLOCK_SPARSE | SIFT_DAYBLOCK_KEY_PACK;
#[unsafe(no_mangle)]
pub static sift_test_scope_force_dense: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
use crate::f2::cube::cube::floor_div as floor_div64;
pub extern "C" fn sift_scope_day_of(ts: i64) -> i32 {
    floor_div64(ts, SIFT_AGG_USECS_PER_DAY) as i32
}
pub(crate) fn sift_scope_day_start(day_id: i32) -> i64 {
    if day_id <= sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    i64::from(day_id) * SIFT_AGG_USECS_PER_DAY
}
pub(crate) fn sift_scope_day_end(day_id: i32) -> i64 {
    if day_id < sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    (i64::from(day_id) + 1) * SIFT_AGG_USECS_PER_DAY
}
#[inline]
pub const fn sift_day_time_ok(ts: i64) -> bool {
    ts >= i64::MIN + 40 * SIFT_AGG_USECS_PER_DAY && ts <= i64::MAX - 40 * SIFT_AGG_USECS_PER_DAY
}
pub(crate) fn sift_scope_year_of(month_id: i32) -> i32 {
    2000 + floor_div64(i64::from(month_id), 12) as i32
}
pub extern "C" fn sift_scope_month_start(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        sift_scope_month_first(month_id)
    }
}
pub fn sift_scope_month_end(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        sift_scope_month_first(month_id + 1)
    }
}
pub unsafe extern "C" fn sift_sday_init(t: *mut SiftScopeDayTableC) {
    if !t.is_null() {
        unsafe { *t = sift_pg_base::zero::FromZeros::new_zeroed() };
    }
}
pub(crate) unsafe fn sift_sday_clear(t: *mut SiftScopeDayTableC) {
    let tr = unsafe { &mut *t };
    tr.n = 0;
    tr.last = 0;
    tr.unsorted = false;
    tr.bytes = (tr.cap as usize)
        * (size_of::<SiftScopeDayEntryC>()
            + usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>());
}
pub unsafe extern "C" fn sift_sday_free(t: *mut SiftScopeDayTableC) {
    unsafe {
        sift_sday_clear(t);
        pfree((*t).e);
        pfree((*t).meas);
        pfree((*t).ht);
        *t = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub unsafe extern "C" fn sift_sday_sort(ct: *const SiftScopeDayTableC) {
    unsafe {
        let t = &mut *ct.cast_mut();
        crate::f2::cube::sort_lazy_table(t.e, t.n, &mut t.unsorted, &mut t.last, |e| e.day_id);
    }
}
unsafe fn sday_slot(
    t: *mut SiftScopeDayTableC,
    day_id: i32,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftScopeDayEntryC, SiftStatus> {
    unsafe {
        let tr = &mut *t;
        if tr.cap > 0 && shape.nmeas > tr.shape.nmeas {
            sift_sday_widen(t, &shape);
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
            let last_e = tr.e.add(tr.last as usize);
            if (*last_e).day_id == day_id {
                return Ok(last_e);
            }
        }
        let esz = size_of::<SiftScopeDayEntryC>();
        let (found, mut at) = crate::f2::cube::topk::IdixTable::from_days(tr).lookup(day_id);
        if found {
            tr.last = at;
            return Ok(tr.e.add(at as usize));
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
            tr.e = repalloc_or_alloc(tr.e.cast(), (tr.cap as usize) * esz)
                .cast::<SiftScopeDayEntryC>();
            if tr.shape.nmeas > 0 {
                let msz = (tr.cap as usize)
                    * usize::from(tr.shape.nmeas)
                    * size_of::<SiftScopeLeafAggC>();
                tr.meas = repalloc_or_alloc(tr.meas.cast(), msz).cast::<SiftScopeLeafAggC>();
            }
            tr.bytes += (tr.cap as usize) * stride - old;
        }
        let slot = tr.n;
        crate::check_status(
            crate::f2::cube::topk::IdixTable::from_days(tr).prepare_insert(
                &mut at,
                SDAY_SORTED_MAX,
                err,
            ),
        )?;
        tr.n += 1;
        let de = tr.e.add(at as usize);
        *de = SiftScopeDayEntryC {
            day_id,
            slot,
            ..SiftScopeDayEntryC::default()
        };
        if tr.shape.nmeas > 0 {
            let nm = usize::from(tr.shape.nmeas);
            let leaf = tr.meas.add((slot as usize) * nm);
            sift_pg_base::guard::opt_slice_mut(leaf, nm)
                .fill_with(sift_pg_base::zero::FromZeros::new_zeroed);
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
                (*leaf.add(m as usize)).zflags = zf;
            }
        }
        let new_n = tr.n;
        let st = crate::f2::cube::topk::IdixTable::from_days(tr).after_insert(new_n, at, err);
        st.into_result()?;
        tr.last = at;
        Ok(de)
    }
}
unsafe fn sday_add_leaf_row(
    t: &SiftScopeDayTableC,
    de: &mut SiftScopeDayEntryC,
    r: &SiftScopeRowsC,
    row: u32,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        let nm = usize::from(t.shape.nmeas);
        let leaf = if nm > 0 {
            t.meas.add((de.slot as usize) * nm)
        } else {
            ptr::null_mut()
        };
        for m in 0..nm {
            let l = &mut *leaf.add(m);
            let is_aside = r.meas[m].is_null()
                || (!r.meas_null[m].is_null()
                    && *r.meas_null[m].add(row as usize) == SIFT_MEAS_ASIDE);
            if is_aside {
                l.zflags |= SIFT_SLA_SKIP;
                continue;
            }
            if !r.meas_null[m].is_null() && *r.meas_null[m].add(row as usize) != 0 {
                l.nnull += 1;
                continue;
            }
            let v = *r.meas[m].add(row as usize);
            leaf_add_val(&t.shape, bin_cut, l, m as u32, de.row_count == l.nnull, v);
        }
        let (mut tnn, mut tlo) = (u64::from(de.time_nn), u64::from(de.time_min_cnt));
        let mut thi = u64::from(de.time_max_cnt);
        let ts = *r.time.add(row as usize);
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
}
pub unsafe fn sift_rs_f2a_sday_add_rows(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: &SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    _map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rr = r;
        crate::f2::cube::for_each_timed_row(r, sel, nsel, |row, ts| {
            if !sift_day_time_ok(ts) {
                return Ok(());
            }
            let de = crate::call_host_val(|err| sday_slot(t, sift_scope_day_of(ts), shape, err))?;
            sday_add_leaf_row(&*t, &mut *de, rr, row, bin_cut);
            Ok(())
        })
    }
}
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
    meas_mask: SiftMeasMaskC,
) {
    unsafe {
        let nm = usize::from(t.shape.nmeas);
        let leaf = if nm > 0 {
            t.meas.add((de.slot as usize) * nm)
        } else {
            ptr::null_mut()
        };
        let mut wide =
            core::mem::MaybeUninit::<[SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize]>::uninit();
        if src_nmeas < u32::from(t.shape.nmeas) {
            let wp = wide.as_mut_ptr().cast::<SiftScopeLeafAggC>();
            if src_nmeas > 0 {
                sift_pg_base::guard::copy_opt(src_leaf, wp, src_nmeas as usize);
            }
            sift_sday_null_leaves(&t.shape, wp, src_nmeas, src_rows);
            src_leaf = wp;
        }
        for m in 0..nm {
            if !mm_test(meas_mask, m as u32) {
                continue;
            }
            let (dl, sl) = (&mut *leaf.add(m), &*src_leaf.add(m));
            leaf_merge(&t.shape, m as u32, dl, de.row_count, sl, src_rows);
        }
        if src_has_time {
            let (mut tnn, mut tlo) = (u64::from(de.time_nn), u64::from(de.time_min_cnt));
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
}
pub(crate) unsafe fn sday_merge_cube_mask_inner(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
    meas_mask: SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let pick_sh = if src.shape.nmeas > shape.nmeas {
            src.shape
        } else {
            shape
        };
        let de = match unsafe { sday_slot(t, day_id, pick_sh, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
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
                meas_mask,
            );
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sday_merge_cube_inner(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sday_merge_cube_mask_inner(t, shape, day_id, src, mm_all()) }
}
pub unsafe fn sift_rs_f2a_sday_merge_cube(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
    _map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sday_merge_cube_inner(t, shape, day_id, src) }
}
pub unsafe fn sift_rs_f2a_sday_merge(
    dst: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    src: *const SiftScopeDayTableC,
    _map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = &*src;
        let snm = usize::from(sr.shape.nmeas);
        for se in sift_pg_base::guard::opt_slice(sr.e, sr.n.max(0) as usize) {
            let pick_sh = if sr.shape.nmeas > shape.nmeas {
                sr.shape
            } else {
                shape
            };
            let mut de = ptr::null_mut();
            crate::call_host_ptr(|err| match { sday_slot(dst, se.day_id, pick_sh, err) } {
                Ok(v) => {
                    de = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            })?;
            let sl = if snm > 0 {
                sr.meas.add((se.slot as usize) * snm)
            } else {
                ptr::null()
            };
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
                mm_all(),
            );
        }
        Ok(())
    }
}
pub fn sift_sday_bytes(t: &SiftScopeDayTableC) -> usize {
    let tr = &*t;
    tr.bytes + (tr.ht_cap as usize) * size_of::<u32>()
}
pub(crate) mod pack;
pub(crate) mod unpack;
pub use pack::*;
pub(crate) use pack::{
    dayblock_pack_month_vec, dayblock_put_inner, dayblock_raw_inner, sday_write_cube_vec,
};
pub use unpack::*;
pub(crate) use unpack::{l1_excl_fold_days_range_inner, l1_excl_fold_inner};
