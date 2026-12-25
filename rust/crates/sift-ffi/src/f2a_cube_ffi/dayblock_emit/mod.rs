//! Live Rust replacement for `src/col/f2/cube/dayblock_emit.c`.
//!
//! Streaming section writers for `SEC_SCOPE_L2_YEAR`, `SEC_SCOPE_DAYBLOCKS`,
//! and `SEC_SCOPE_EXCL`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L2_PART_LOCAL, SiftKeyRecC, SiftOptStreamCacheC, SiftOptWritersC, SiftScopeCubeAccC,
    SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeExclFooterC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeSectionC, SiftScopeYearCellC, StringInfoDataC,
    sift_f2a_bytes_read, sift_f2a_meta_dayblock_emit_secs, sift_f2a_meta_opt_info,
    sift_f2a_scope_stream_range, sift_f2a_scope_write, sift_f2a_scope_write_pad,
    sift_f2a_section_len, sift_f2a_write_len,
};
use crate::f2a_cube_ffi::cube::{scope_month_of, sift_smonth_sort};
use crate::f2a_cube_ffi::cubewire::scube_write_ex_vec;
use crate::f2a_cube_ffi::dayblock::{
    dayblock_pack_month_vec, sift_scope_day_start, sift_sday_sort, sift_test_scope_force_dense,
};
use crate::f2a_cube_ffi::dayblock_sparse::sift_rs_f2a_dayblock_pack_key;
use crate::f2a_cube_ffi::opt_stream::opt_rebind_cube_vec;
use crate::f2a_cube_ffi::wire::SIFT_EXT_TOP2_MIN_ROWS;
use crate::f2a_cube_ffi::{palloc, pfree, set_err_hint};
use crate::flip5_agg_exec::{sift_host_alloc_huge, sift_host_current_mcxt, sift_host_realloc_huge};

#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= 4096 {
        SIFT_EXT_TOP2_MIN_ROWS
    } else {
        0
    }
}

unsafe fn dir_grow_huge<T>(
    mcxt: *mut HostMemCtx,
    p: *mut T,
    cap: &mut u32,
    init_cap: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let new_cap = if *cap == 0 { init_cap } else { *cap * 2 };
    let bytes = (new_cap as usize) * size_of::<T>();
    let out = if p.is_null() {
        // SAFETY: huge allocation in `mcxt` wrapped in `SIFT_HOST_TRY`.
        unsafe { sift_host_alloc_huge(mcxt, bytes, 8, false, err) }
    } else {
        // SAFETY: huge reallocation wrapped in `SIFT_HOST_TRY`.
        unsafe { sift_host_realloc_huge(p.cast::<c_void>(), bytes, err) }
    };
    if out.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    *cap = new_cap;
    Ok(out.cast::<T>())
}

unsafe fn stream_cube(
    out: *mut c_void,
    cube: &SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut cb = Vec::new();
    // SAFETY: serializes cube.
    let st =
        unsafe { scube_write_ex_vec(&mut cb, cube, opt, ext_top2_key_min(cube.row_count), err) };
    if !st.is_ok() {
        return Err(st);
    }
    let len = cb.len() as u32;
    // SAFETY: writes cube bytes.
    let st =
        unsafe { sift_f2a_scope_write(out, cb.as_ptr().cast::<c_void>(), u64::from(len), err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(len)
}

unsafe fn copy_or_rebind_cube(
    out: *mut c_void,
    m: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u32,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if len == 0 {
        return Ok(0);
    }
    let can_stream = if opt.is_null() {
        let mut ds: *const SiftScopeSectionC = ptr::null();
        let mut gs: *const SiftScopeSectionC = ptr::null();
        let mut od: *const SiftScopeSectionC = ptr::null();
        let mut c0: *mut SiftOptStreamCacheC = ptr::null_mut();
        let mut c1: *mut SiftOptStreamCacheC = ptr::null_mut();
        // SAFETY: queries optional stream lengths.
        unsafe {
            sift_f2a_meta_opt_info(m, &mut ds, &mut gs, &mut od, &mut c0, &mut c1);
            (*ds).len == 0 && (*gs).len == 0
        }
    } else {
        // SAFETY: `opt` is non-null.
        unsafe { (*opt).base_src == m }
    };
    if can_stream {
        // SAFETY: streams range verbatim.
        let st = unsafe { sift_f2a_scope_stream_range(out, sec, off, u64::from(len), err) };
        if !st.is_ok() {
            return Err(st);
        }
        return Ok(len);
    }
    let mut cb = Vec::new();
    // SAFETY: rebinds cube into `cb`.
    let st = unsafe { opt_rebind_cube_vec(&mut cb, m, sec, off, len, opt, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let out_len = cb.len() as u32;
    if out_len == len {
        // SAFETY: views section bytes.
        let (owned, prev) =
            unsafe { crate::f2a_cube_ffi::bytes_view(sec, off, u64::from(len), err)? };
        // SAFETY: `prev` spans `len` bytes.
        let same =
            unsafe { slice::from_raw_parts(prev.cast::<u8>(), len as usize) } == cb.as_slice();
        if !owned.is_null() {
            // SAFETY: frees view buffer.
            unsafe { pfree(owned.cast::<c_void>()) };
        }
        if same {
            // SAFETY: streams verbatim.
            let st = unsafe { sift_f2a_scope_stream_range(out, sec, off, u64::from(len), err) };
            if !st.is_ok() {
                return Err(st);
            }
            return Ok(out_len);
        }
    }
    // SAFETY: writes rebound bytes.
    let st =
        unsafe { sift_f2a_scope_write(out, cb.as_ptr().cast::<c_void>(), u64::from(out_len), err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(out_len)
}

unsafe fn read_sec_footer(
    s: *const c_void,
    rec_size: u64,
    count: &mut u32,
    pool: &mut u64,
    recs_off: &mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `s` is valid.
    let slen = unsafe { sift_f2a_section_len(s) };
    if slen < 16 {
        return Ok(false);
    }
    let mut f = [0u32; 2];
    // SAFETY: reads footer count.
    let st = unsafe { sift_f2a_bytes_read(s, slen - 16, 8, f.as_mut_ptr().cast::<c_void>(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: reads footer pool length.
    let st =
        unsafe { sift_f2a_bytes_read(s, slen - 8, 8, ptr::from_mut(pool).cast::<c_void>(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    *count = f[0];
    let dir_bytes = u64::from(f[0]).saturating_mul(rec_size);
    if dir_bytes.saturating_add(16) > slen || *pool > slen {
        return Ok(false);
    }
    *recs_off = slen - 16 - dir_bytes;
    Ok(*recs_off >= *pool)
}

unsafe fn first_of_key(
    s: *const c_void,
    off: u64,
    cnt: u32,
    size: u64,
    key_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut lo = 0u32;
    let mut hi = cnt;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut ko = 0u32;
        // SAFETY: reads leading `key_ord` at record `mid`.
        let st = unsafe {
            sift_f2a_bytes_read(
                s,
                off + u64::from(mid) * size,
                4,
                ptr::from_mut(&mut ko).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if ko < key_ord {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

#[allow(clippy::too_many_arguments)]
unsafe fn copy_dayblock_run(
    s: *const c_void,
    off: u64,
    cnt: u32,
    old_ord: u32,
    new_ord: u32,
    out: *mut c_void,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let e_sz = size_of::<SiftScopeDayBlockEntryC>() as u64;
    // SAFETY: finds first dayblock for `old_ord`.
    let start = match unsafe { first_of_key(s, off, cnt, e_sz, old_ord, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    for i in start..cnt {
        // SAFETY: reads dayblock entry `i`.
        let mut e: SiftScopeDayBlockEntryC =
            match unsafe { crate::f2a_cube_ffi::read_pod(s, off + u64::from(i) * e_sz, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        if e.key_ord != old_ord {
            break;
        }
        // SAFETY: reads write offset.
        let at = unsafe { sift_f2a_write_len(out) } - base;
        // SAFETY: streams dayblock bytes.
        crate::try_status!(unsafe {
            sift_f2a_scope_stream_range(out, s, e.off, u64::from(e.len), err)
        });
        e.key_ord = new_ord;
        e.off = at;
        // SAFETY: appends to `entries`.
        crate::try_status!(unsafe { excl::dir_push(dir_mcxt, entries, ne, cap, 64, e, err) });
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn copy_year_from_meta(
    m: *const c_void,
    old_ord: u32,
    new_ord: u32,
    out: *mut c_void,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut l2_year: *const c_void = ptr::null();
    let mut dayblocks: *const c_void = ptr::null();
    let mut excl: *const c_void = ptr::null();
    // SAFETY: queries sections from `m`.
    unsafe { sift_f2a_meta_dayblock_emit_secs(m, &mut l2_year, &mut dayblocks, &mut excl) };
    // SAFETY: `l2_year` is valid.
    if unsafe { sift_f2a_section_len(l2_year) } == 0 {
        return SiftStatus::Ok;
    }
    let y_sz = size_of::<SiftScopeYearCellC>() as u64;
    let mut cnt = 0u32;
    let mut pool = 0u64;
    let mut off = 0u64;
    // SAFETY: reads year section footer.
    let ok = match unsafe { read_sec_footer(l2_year, y_sz, &mut cnt, &mut pool, &mut off, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ok || cnt == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: finds first year cell for `old_ord`.
    let start = match unsafe { first_of_key(l2_year, off, cnt, y_sz, old_ord, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    for i in start..cnt {
        // SAFETY: reads year cell `i`.
        let cell: SiftScopeYearCellC =
            match unsafe { crate::f2a_cube_ffi::read_pod(l2_year, off + u64::from(i) * y_sz, err) }
            {
                Ok(v) => v,
                Err(st) => return st,
            };
        if cell.key_ord != old_ord {
            break;
        }
        // SAFETY: reads write offset.
        let at = unsafe { sift_f2a_write_len(out) } - base;
        // SAFETY: copies or rebinds year cube.
        let clen = match unsafe {
            copy_or_rebind_cube(out, m, l2_year, cell.cube_off, cell.cube_len, opt, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let yc = SiftScopeYearCellC {
            key_ord: new_ord,
            year: cell.year,
            cube_off: at,
            cube_len: clen,
            pad: 0,
        };
        // SAFETY: appends to `cells`.
        crate::try_status!(unsafe { excl::dir_push(dir_mcxt, cells, nc, cap, 64, yc, err) });
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_years_key`.
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_emit_years_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut c_void,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if rr.l2_years.is_null() {
        if !rr.from.is_null() && rr.root.nmonths > 1 {
            // SAFETY: copies year cells from base summary.
            return unsafe {
                copy_year_from_meta(
                    rr.from,
                    rr.from_ord,
                    key_ord,
                    out,
                    base,
                    cells,
                    nc,
                    cap,
                    dir_mcxt,
                    opt,
                    err,
                )
            };
        }
        return SiftStatus::Ok;
    }
    // SAFETY: `rr.l2_years` is non-null.
    let yt = unsafe { &*rr.l2_years };
    // SAFETY: streams year cells.
    unsafe {
        excl::emit_year_table_cells(
            key_ord, yt, out, base, cells, nc, cap, 64, dir_mcxt, opt, err,
        )
    }
}

unsafe fn write_dir_tail<T>(
    out: *mut c_void,
    base: u64,
    dir: *mut T,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let f = [n, 0u32];
    // SAFETY: pads output to 8 bytes.
    let st = unsafe { sift_f2a_scope_write_pad(out, err) };
    if !st.is_ok() {
        // SAFETY: frees `dir`.
        unsafe { pfree(dir.cast::<c_void>()) };
        return st;
    }
    // SAFETY: reads pool length.
    let pool = unsafe { sift_f2a_write_len(out) } - base;
    let mut st = SiftStatus::Ok;
    if n > 0 {
        // SAFETY: writes directory entries.
        st = unsafe {
            sift_f2a_scope_write(
                out,
                dir.cast::<c_void>(),
                u64::from(n) * (size_of::<T>() as u64),
                err,
            )
        };
    }
    if st.is_ok() {
        // SAFETY: writes footer count.
        st = unsafe { sift_f2a_scope_write(out, f.as_ptr().cast::<c_void>(), 8, err) };
    }
    if st.is_ok() {
        // SAFETY: writes pool length.
        st = unsafe { sift_f2a_scope_write(out, ptr::from_ref(&pool).cast::<c_void>(), 8, err) };
    }
    // SAFETY: frees `dir`.
    unsafe { pfree(dir.cast::<c_void>()) };
    st
}

unsafe fn emit_dir_section<T>(
    out: *mut c_void,
    nrecs: u32,
    err: *mut SiftErrBuf,
    mut emit_one: impl FnMut(u32, u64, *mut *mut T, *mut u32, *mut u32, *mut HostMemCtx) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: reads starting offset and current MemoryContext.
    let base = unsafe { sift_f2a_write_len(out) };
    // SAFETY: queries `CurrentMemoryContext`.
    let mcxt = unsafe { sift_host_current_mcxt() };
    let mut dir: *mut T = ptr::null_mut();
    let mut n = 0u32;
    let mut cap = 0u32;
    for i in 0..nrecs {
        let st = emit_one(i, base, &mut dir, &mut n, &mut cap, mcxt);
        if !st.is_ok() {
            // SAFETY: frees `dir` on error.
            unsafe { pfree(dir.cast::<c_void>()) };
            return st;
        }
    }
    // SAFETY: writes directory tail and frees `dir`.
    unsafe { write_dir_tail(out, base, dir, n, err) }
}

/// FFI entrypoint for `sift_emit_years`.
///
/// # Safety
/// `out` and `recs` (for `nrecs` entries) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_years(
    out: *mut c_void,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: emits years for all keys and writes directory tail.
    unsafe {
        emit_dir_section::<SiftScopeYearCellC>(out, nrecs, err, |i, base, dir, n, cap, mcxt| {
            sift_rs_f2a_emit_years_key(
                i,
                recs.add(i as usize),
                out,
                base,
                dir,
                n,
                cap,
                mcxt,
                ptr::null_mut(),
                err,
            )
        })
    }
}

pub(crate) mod days;
pub(crate) mod excl;

pub use days::*;
pub use excl::*;

use days::pack_day_table;
