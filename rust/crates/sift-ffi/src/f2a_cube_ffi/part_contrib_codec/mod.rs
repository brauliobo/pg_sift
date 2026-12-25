//! Live Rust replacement for `src/col/f2/cube/part_contrib_codec.c`.
//!
//! Per-(key, partition) contribution blob encoding, folding, directory lookup,
//! and cold-partition loading.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L2_PART_LOCAL, SIFT_PART_CONTRIB_MAGIC, SIFT_PCONTRIB_FLAG_BOUNDS, SIFT_SCOPE_NO_MONTH,
    SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePartContribBlobHdrC,
    SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopeShapeC, sift_f2a_bytes_read, sift_f2a_l2_month_dir_off, sift_f2a_meta_pcontrib_info,
    sift_f2a_pcontrib_fold_cold_l1, sift_f2a_scope_excl_merge_key, sift_f2a_scope_key_cube,
    sift_f2a_scope_node_at, sift_f2a_scope_node_part_id, sift_f2a_section_len,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube, sift_scube_free,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2a_cube_ffi::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2a_cube_ffi::dayblock::{
    l1_excl_fold_inner, sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_days_write,
    sift_rs_f2a_l1_excl_write, sift_sday_init, sift_sday_sort,
};
use crate::f2a_cube_ffi::native_v3_read::{v3_contrib_entry_at_inner, v3_contrib_span_inner};
use crate::f2a_cube_ffi::wire::{put_pod, si_append};
use crate::f2a_cube_ffi::{palloc, pfree};

pub(crate) mod decode;

pub(crate) use decode::*;
pub use decode::{
    sift_rs_f2a_pcontrib_fold_blob, sift_rs_f2a_pcontrib_key_range, sift_rs_f2a_pcontrib_load_cold,
    sift_rs_f2a_pcontrib_read_hdr,
};

#[inline]
pub(crate) fn pcontrib_hdr_size(bh: &SiftScopePartContribBlobHdrC) -> u32 {
    size_of::<SiftScopePartContribBlobHdrC>() as u32
        + if (bh.flags & SIFT_PCONTRIB_FLAG_BOUNDS) != 0 {
            size_of::<SiftScopePartContribBoundsC>() as u32
        } else {
            0
        }
}

#[inline]
fn shape_needs_pcontrib(shape: &SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}

fn u64_in_sorted(v: *const u64, n: u32, x: u64) -> bool {
    if n == 0 || v.is_null() {
        return false;
    }
    // SAFETY: `v` has `n` sorted u64 elements.
    let sl = unsafe { slice::from_raw_parts(v, n as usize) };
    sl.binary_search(&x).is_ok()
}

fn fill_bounds(
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    b: &mut SiftScopePartContribBoundsC,
) -> bool {
    let mut have_m = false;
    let mut have_d = false;
    *b = SiftScopePartContribBoundsC {
        min_month: i32::MAX,
        max_month: i32::MIN,
        min_day: i32::MAX,
        max_day: i32::MIN,
        sub_blocks: 0,
        sub_span_bytes: 0,
    };
    let mut note_bound = |have: &mut bool, lo: &mut i32, hi: &mut i32, val: i32| {
        if !*have || val < *lo {
            *lo = val;
        }
        if !*have || val > *hi {
            *hi = val;
        }
        *have = true;
        b.sub_blocks += 1;
    };
    if !months.is_null() {
        // SAFETY: `months` is non-null.
        let mr = unsafe { &*months };
        for i in 0..mr.n {
            // SAFETY: `i < mr.n`.
            let me = unsafe { &*mr.e.add(i as usize) };
            if me.cube.row_count > 0 {
                note_bound(&mut have_m, &mut b.min_month, &mut b.max_month, me.month_id);
            }
        }
    }
    if !days.is_null() {
        // SAFETY: `days` is non-null.
        let dr = unsafe { &*days };
        for i in 0..dr.n {
            // SAFETY: `i < dr.n`.
            let de = unsafe { &*dr.e.add(i as usize) };
            if de.row_count > 0 {
                note_bound(&mut have_d, &mut b.min_day, &mut b.max_day, de.day_id);
            }
        }
    }
    have_m || have_d
}

unsafe fn pcontrib_ensure_excl(
    ex: *mut *mut SiftKeyExclC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ex` is valid.
    if !unsafe { (*ex).is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates zeroed `SiftKeyExclC`.
    let ptr_ex = unsafe { palloc(size_of::<SiftKeyExclC>(), true) }.cast::<SiftKeyExclC>();
    // SAFETY: `ex` and `ptr_ex` are valid.
    unsafe {
        *ex = ptr_ex;
        crate::try_status!(scube_init_inner(&mut (*ptr_ex).all, shape, err));
        sift_smonth_init(&mut (*ptr_ex).months);
        sift_sday_init(&mut (*ptr_ex).days);
    }
    SiftStatus::Ok
}

/// # Safety
/// `ex` must be valid.
pub unsafe extern "C" fn sift_pcontrib_free_excl(ex: *mut *mut SiftKeyExclC) {
    if ex.is_null() {
        return;
    }
    // SAFETY: `ex` is non-null; frees `SiftKeyExclC` tables (without `years`) and clears `*ex`.
    unsafe {
        let p = *ex;
        if !p.is_null() {
            *ex = ptr::null_mut();
            crate::f2a_cube_ffi::free_excl_tables(
                &mut (*p).all,
                None,
                &mut (*p).months,
                &mut (*p).days,
                p.cast::<c_void>(),
            );
        }
    }
}

/// FFI entrypoint for `sift_pcontrib_single_part_id`.
///
/// # Safety
/// `m` and `out` must be valid; `r` may be null.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_single_part_id(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if r.is_null() {
        // SAFETY: `out` is valid.
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: `r` is non-null.
    let rr = unsafe { &*r };
    if rr.l1_count == 0 {
        // SAFETY: `out` is valid.
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    let mut nd = SiftScopeL1NodeC::default();
    // SAFETY: reads first L1 node.
    crate::try_status!(unsafe { sift_f2a_scope_node_at(m, rr.l1_first, &mut nd, err) });
    // SAFETY: queries partition id of `nd`.
    unsafe { sift_f2a_scope_node_part_id(m, &nd, out, err) }
}

unsafe fn pcontrib_init_kept(
    shape: SiftScopeShapeC,
    has_time: bool,
    all: *mut *mut SiftScopeCubeAccC,
    months: *mut *mut SiftScopeMonthTableC,
    days: *mut *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `all` is valid.
    if !unsafe { (*all).is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates `SiftScopeCubeAccC`.
    let ap = unsafe { palloc(size_of::<SiftScopeCubeAccC>(), false) }.cast::<SiftScopeCubeAccC>();
    // SAFETY: initializes `*ap`.
    let st = unsafe { scube_init_inner(ap, shape, err) };
    if !st.is_ok() {
        // SAFETY: frees `ap` on error.
        unsafe { pfree(ap.cast::<c_void>()) };
        return st;
    }
    // SAFETY: `all` is valid.
    unsafe { *all = ap };
    if has_time {
        // SAFETY: allocates and initializes month and day tables.
        unsafe {
            let mp =
                palloc(size_of::<SiftScopeMonthTableC>(), false).cast::<SiftScopeMonthTableC>();
            sift_smonth_init(mp);
            *months = mp;
            let dp = palloc(size_of::<SiftScopeDayTableC>(), false).cast::<SiftScopeDayTableC>();
            sift_sday_init(dp);
            *days = dp;
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcontrib_encode`.
///
/// # Safety
/// `out` must be a valid `StringInfo`; cube/table pointers may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_encode(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hdr = SiftScopePartContribBlobHdrC::default();
    let mut bounds = SiftScopePartContribBoundsC::default();
    let has_bounds = fill_bounds(months, days, &mut bounds);
    hdr.flags = if has_bounds {
        SIFT_PCONTRIB_FLAG_BOUNDS
    } else {
        0
    };
    let mut buf = Vec::new();
    put_pod(&mut buf, &hdr);
    if has_bounds {
        put_pod(&mut buf, &bounds);
    }
    if !all.is_null() {
        // SAFETY: `all` is non-null.
        let ar = unsafe { &*all };
        if ar.row_count > 0 {
            let mut mrows = 0u64;
            let mut mn = 0u32;
            if !months.is_null() {
                // SAFETY: `months` is non-null.
                let mr = unsafe { &*months };
                mn = mr.n;
                for i in 0..mr.n {
                    // SAFETY: `i < mr.n`.
                    mrows += unsafe { (*mr.e.add(i as usize)).cube.row_count };
                }
            }
            if months.is_null() || mn == 0 || mrows != ar.row_count {
                let mark = buf.len();
                // SAFETY: serializes `all` cube.
                crate::try_status!(unsafe {
                    scube_write_ex_vec(&mut buf, ar, ptr::null_mut(), 2, err)
                });
                hdr.all_len = (buf.len() - mark) as u32;
            }
        }
    }
    if !months.is_null() {
        // SAFETY: `months` is non-null.
        let mr = unsafe { &*months };
        if mr.n > 0 {
            let mark = buf.len();
            for i in 0..mr.n {
                // SAFETY: `i < mr.n`.
                let me = unsafe { &*mr.e.add(i as usize) };
                if me.cube.row_count == 0 {
                    continue;
                }
                buf.extend_from_slice(&me.month_id.to_ne_bytes());
                let len_pos = buf.len();
                buf.extend_from_slice(&0u32.to_ne_bytes());
                // SAFETY: serializes month cube.
                crate::try_status!(unsafe {
                    scube_write_ex_vec(&mut buf, &me.cube, ptr::null_mut(), 2, err)
                });
                let clen = (buf.len() - (len_pos + 4)) as u32;
                buf[len_pos..len_pos + 4].copy_from_slice(&clen.to_ne_bytes());
                hdr.nmonths += 1;
            }
            hdr.months_len = (buf.len() - mark) as u32;
        }
    }
    let has_days = if days.is_null() {
        false
    } else {
        // SAFETY: `days` is non-null.
        unsafe { (*days).n > 0 }
    };
    let has_excl = if excl_all.is_null() {
        false
    } else {
        // SAFETY: `excl_all` is non-null.
        unsafe { (*excl_all).row_count > 0 }
    };
    // Append prefix first, then delegate days/excl directly to `out`, or capture lengths via `StringInfo`!
    // SAFETY: reads starting `StringInfo` length.
    let hdr_pos = unsafe { crate::c_host::sift_host_stringinfo_len(out) } as usize;
    // SAFETY: appends `buf` to `out`.
    crate::try_status!(unsafe { si_append(out, &buf, err) });
    if has_days {
        // SAFETY: reads `out` length before and after `sift_rs_f2a_l1_days_write`.
        let mark = unsafe { crate::c_host::sift_host_stringinfo_len(out) };
        // SAFETY: serializes L1 days into `out`.
        crate::try_status!(unsafe { sift_rs_f2a_l1_days_write(days, out, err) });
        // SAFETY: computes days length.
        let end = unsafe { crate::c_host::sift_host_stringinfo_len(out) };
        hdr.days_len = (end - mark) as u32;
    }
    if has_excl {
        let empty_days = core::mem::MaybeUninit::<SiftScopeDayTableC>::zeroed();
        // SAFETY: zero-initializes `empty_days`.
        let empty_days = unsafe { empty_days.assume_init_ref() };
        let ed = if excl_days.is_null() {
            empty_days as *const SiftScopeDayTableC
        } else {
            excl_days
        };
        // SAFETY: reads `out` length before and after `sift_rs_f2a_l1_excl_write`.
        let mark = unsafe { crate::c_host::sift_host_stringinfo_len(out) };
        // SAFETY: serializes excluded blob into `out`.
        crate::try_status!(unsafe {
            sift_rs_f2a_l1_excl_write(excl_all, excl_months, ed, out, err)
        });
        // SAFETY: computes excl length.
        let end = unsafe { crate::c_host::sift_host_stringinfo_len(out) };
        hdr.excl_len = (end - mark) as u32;
    }
    // Patch `hdr` and `bounds` in place in `StringInfoData.data + hdr_pos`.
    // SAFETY: `out` is a valid `StringInfoDataC` whose `data` spans at least `hdr_pos + sizeof(hdr) + sizeof(bounds)`.
    unsafe {
        let si = &*(out.cast::<crate::f2a_cube_ffi::abi::StringInfoDataC>());
        let base = si.data.cast::<u8>().add(hdr_pos);
        ptr::copy_nonoverlapping(
            ptr::from_ref(&hdr).cast::<u8>(),
            base,
            size_of::<SiftScopePartContribBlobHdrC>(),
        );
        if has_bounds {
            bounds.sub_span_bytes = hdr.months_len + hdr.days_len;
            ptr::copy_nonoverlapping(
                ptr::from_ref(&bounds).cast::<u8>(),
                base.add(size_of::<SiftScopePartContribBlobHdrC>()),
                size_of::<SiftScopePartContribBoundsC>(),
            );
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcontrib_encode_state`.
///
/// # Safety
/// `all`, `months`, `excl`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_encode_state(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    excl: *mut *mut SiftKeyExclC,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sorts `months` before encoding.
    unsafe { sift_smonth_sort(months) };
    // SAFETY: `excl` is valid.
    let ex = unsafe { *excl };
    let (ea, em) = if ex.is_null() {
        (ptr::null(), ptr::null())
    } else {
        // SAFETY: `ex` is non-null.
        unsafe { (ptr::addr_of!((*ex).all), ptr::addr_of!((*ex).months)) }
    };
    // SAFETY: encodes state.
    let st = unsafe {
        sift_rs_f2a_pcontrib_encode(all, months, ptr::null(), ea, em, ptr::null(), out, err)
    };
    // SAFETY: frees consumed state.
    unsafe {
        sift_scube_free(all);
        sift_smonth_free(months);
        sift_pcontrib_free_excl(excl);
    }
    st
}

/// FFI entrypoint for `sift_pcontrib_encode_l2`.
///
/// # Safety
/// `m`, `r`, `out`, and `ok_out` must be valid.
pub(super) struct MetaPcontribInfo {
    pub(super) is_part_aligned: bool,
    pub(super) has_time: bool,
    pub(super) dual: bool,
    pub(super) l2_sec: *const c_void,
    pub(super) excl_len: u64,
}

pub(super) unsafe fn meta_pcontrib_info(m: *const c_void) -> MetaPcontribInfo {
    // SAFETY: POD/pointer fields initialized by `sift_f2a_meta_pcontrib_info`.
    let mut info: MetaPcontribInfo = unsafe { core::mem::zeroed() };
    let MetaPcontribInfo {
        is_part_aligned,
        has_time,
        dual,
        l2_sec,
        excl_len,
    } = &mut info;
    // SAFETY: queries metadata flags and sections.
    unsafe { sift_f2a_meta_pcontrib_info(m, is_part_aligned, has_time, dual, l2_sec, excl_len) };
    info
}

/// FFI entrypoint for `sift_pcontrib_encode_l2`.
///
/// # Safety
/// `m`, `r`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_encode_l2(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ord: u32,
    out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries metadata flags and sections.
    let MetaPcontribInfo {
        has_time,
        dual,
        l2_sec,
        excl_len,
        ..
    } = unsafe { meta_pcontrib_info(m) };
    let mut all = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut ok = false;
    // SAFETY: reads key all-time cube.
    crate::try_status!(unsafe {
        sift_f2a_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, all.as_mut_ptr(), &mut ok, err)
    });
    if !ok {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `all` initialized on `ok`.
    let mut all = unsafe { all.assume_init() };
    let mut months = core::mem::MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    // SAFETY: initializes month table.
    unsafe { sift_smonth_init(months.as_mut_ptr()) };
    // SAFETY: `months` initialized.
    let mut months = unsafe { months.assume_init() };
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if has_time && rr.nmonths > 0 {
        // SAFETY: computes month directory offset.
        let dir_off = unsafe { sift_f2a_l2_month_dir_off(r) };
        let csz = size_of::<SiftScopeMonthCellC>() as u64;
        for j in 0..u32::from(rr.nmonths) {
            let mut cell = SiftScopeMonthCellC::default();
            // SAFETY: reads month cell `j`.
            let st = unsafe {
                sift_f2a_bytes_read(
                    l2_sec,
                    dir_off + u64::from(j) * csz,
                    csz,
                    ptr::from_mut(&mut cell).cast::<c_void>(),
                    err,
                )
            };
            if !st.is_ok() {
                // SAFETY: cleans up on error.
                unsafe {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                }
                return st;
            }
            let mut mc = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut mok = false;
            // SAFETY: reads month cube.
            let st = unsafe {
                sift_f2a_scope_key_cube(m, r, cell.month_id, mc.as_mut_ptr(), &mut mok, err)
            };
            if !st.is_ok() || !mok {
                // SAFETY: cleans up on error/corruption.
                unsafe {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    *ok_out = false;
                }
                return st;
            }
            // SAFETY: `mc` initialized.
            let mut mc = unsafe { mc.assume_init() };
            // SAFETY: merges month cube into `months`.
            let st = unsafe {
                sift_rs_f2a_smonth_merge_cube(
                    &mut months,
                    all.shape,
                    cell.month_id,
                    &mc,
                    ptr::null(),
                    err,
                )
            };
            // SAFETY: frees `mc`.
            unsafe { sift_scube_free(&mut mc) };
            if !st.is_ok() {
                // SAFETY: cleans up on error.
                unsafe {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                }
                return st;
            }
        }
    }
    let mut excl: *mut SiftKeyExclC = ptr::null_mut();
    if dual && excl_len > 0 {
        // SAFETY: merges excluded key state via `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2a_scope_excl_merge_key(m, ord, all.shape, &mut excl, err) };
        if !st.is_ok() {
            // SAFETY: cleans up on error.
            unsafe {
                sift_scube_free(&mut all);
                sift_smonth_free(&mut months);
                sift_pcontrib_free_excl(&mut excl);
            }
            return st;
        }
    }
    // SAFETY: encodes state and frees `all`, `months`, `excl`.
    let st =
        unsafe { sift_rs_f2a_pcontrib_encode_state(&mut all, &mut months, &mut excl, out, err) };
    if st.is_ok() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
    }
    st
}

unsafe fn fold_months_blob(
    p: &[u8],
    nmonths: u32,
    shape: SiftScopeShapeC,
    months: *mut SiftScopeMonthTableC,
    all_out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    crate::f2a_cube_ffi::native_v3_read::for_each_month_blob_entry(p, nmonths, |mid, slice| {
        let mut mc = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: decodes month cube.
        let ok = unsafe { scube_read_slice(slice, true, true, mc.as_mut_ptr(), err)? };
        if !ok {
            return Ok(false);
        }
        // SAFETY: `mc` initialized.
        let mut mc = unsafe { mc.assume_init() };
        let mut st = SiftStatus::Ok;
        if !all_out.is_null() {
            // SAFETY: merges month cube into `all_out`.
            st = unsafe { scube_merge_inner(all_out, &mc, ptr::null(), err) };
        }
        if st.is_ok() && !months.is_null() {
            // SAFETY: merges month cube into `months`.
            st =
                unsafe { sift_rs_f2a_smonth_merge_cube(months, shape, mid, &mc, ptr::null(), err) };
        }
        // SAFETY: frees `mc`.
        unsafe { sift_scube_free(&mut mc) };
        if !st.is_ok() {
            return Err(st);
        }
        Ok(true)
    })
}
