use crate::f2::cube::abi::{
    SIFT_L2_PART_LOCAL, SiftKeyRecC, SiftOptWritersC, SiftScopeCubeAccC, SiftScopeDayBlockEntryC,
    SiftScopeDayTableC, SiftScopeExclFooterC, SiftScopeExclKeyC, SiftScopeExclMonthCellC,
    SiftScopeYearCellC, StringInfoDataC, sift_f2a_bytes_read, sift_f2a_meta_dayblock_emit_secs,
    sift_f2a_meta_opt_info, sift_f2a_scope_stream_range, sift_f2a_scope_write,
    sift_f2a_scope_write_pad, sift_f2a_section_len, sift_f2a_write_len,
};
use crate::f2::cube::cube::{scope_month_of, sift_smonth_sort};
use crate::f2::cube::cubewire::scube_write_ex_vec;
use crate::f2::cube::dayblock::{
    dayblock_pack_month_vec, sift_scope_day_start, sift_sday_sort, sift_test_scope_force_dense,
};
use crate::f2::cube::dayblock_sparse::sift_rs_f2a_dayblock_pack_key;
use crate::f2::cube::opt_stream::opt_rebind_cube_vec;
use crate::f2::cube::wire::SIFT_EXT_TOP2_MIN_ROWS;
use crate::f2::cube::{palloc, pfree, set_err_hint};
use crate::host::{sift_host_alloc_huge, sift_host_current_mcxt, sift_host_realloc_huge};
use core::ffi::c_char;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[inline]
pub(crate) const fn ext_top2_key_min(row_count: u64) -> u32 {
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
    unsafe {
        let new_cap = if *cap == 0 { init_cap } else { *cap * 2 };
        let bytes = (new_cap as usize) * size_of::<T>();
        let out = if p.is_null() {
            sift_host_alloc_huge(mcxt, bytes, 8, false, err)
        } else {
            sift_host_realloc_huge(p.cast(), bytes, err)
        };
        if out.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        *cap = new_cap;
        Ok(out.cast::<T>())
    }
}
unsafe fn stream_cube(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    cube: &SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let mut cb = Vec::new();
        let st = crate::status_of(
            err,
            scube_write_ex_vec(&mut cb, cube, opt, ext_top2_key_min(cube.row_count)),
        );
        if !st.is_ok() {
            return Err(st);
        }
        write_scope_bytes(out, &cb, err)
    }
}
unsafe fn copy_or_rebind_cube(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    m: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        if len == 0 {
            return Ok(0);
        }
        let can_stream = if opt.is_null() {
            let mut ds = ptr::null();
            let mut gs = ptr::null();
            let mut od = ptr::null();
            let mut c0 = ptr::null_mut();
            let mut c1 = ptr::null_mut();
            sift_f2a_meta_opt_info(m, &mut ds, &mut gs, &mut od, &mut c0, &mut c1);
            (*ds).len == 0 && (*gs).len == 0
        } else {
            (*opt).base_src == m
        };
        if can_stream {
            crate::check_status(crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, sec, off, u64::from(len)),
            ))?;
            return Ok(len);
        }
        let mut cb = Vec::new();
        crate::check_status(crate::status_of(
            err,
            opt_rebind_cube_vec(&mut cb, m, sec, off, len, opt),
        ))?;
        let out_len = cb.len() as u32;
        if out_len == len {
            let (owned, prev) = crate::f2::cube::bytes_view(sec, off, u64::from(len), err)?;
            let same = slice::from_raw_parts(prev.cast::<u8>(), len as usize) == cb.as_slice();
            if !owned.is_null() {
                pfree(owned);
            }
            if same {
                crate::check_status(crate::status_of(
                    err,
                    sift_f2a_scope_stream_range(out, sec, off, u64::from(len)),
                ))?;
                return Ok(out_len);
            }
        }
        let st = crate::status_of(
            err,
            sift_f2a_scope_write(out, cb.as_ptr().cast(), u64::from(out_len)),
        );
        if !st.is_ok() {
            return Err(st);
        }
        Ok(out_len)
    }
}
unsafe fn read_sec_footer(
    s: *const crate::cube::abi::SiftScopeSectionC,
    rec_size: u64,
    count: &mut u32,
    pool: &mut u64,
    recs_off: &mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let slen = unsafe { sift_f2a_section_len(s) };
    if slen < 16 {
        return Ok(false);
    }
    let mut f = [0u32; 2];
    crate::check_status(unsafe {
        crate::status_of(
            err,
            sift_f2a_bytes_read(s, slen - 16, 8, f.as_mut_ptr().cast()),
        )
    })?;
    let st = unsafe {
        crate::status_of(
            err,
            sift_f2a_bytes_read(s, slen - 8, 8, ptr::from_mut(pool).cast()),
        )
    };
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
    s: *const crate::cube::abi::SiftScopeSectionC,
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
        crate::check_status(unsafe {
            crate::status_of(
                err,
                sift_f2a_bytes_read(
                    s,
                    off + u64::from(mid) * size,
                    4,
                    ptr::from_mut(&mut ko).cast(),
                ),
            )
        })?;
        if ko < key_ord {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}
unsafe fn copy_dayblock_run(
    s: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    cnt: u32,
    old_ord: u32,
    new_ord: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let e_sz = size_of::<SiftScopeDayBlockEntryC>() as u64;
        let start = sift_pg_base::try_status!(value, first_of_key(s, off, cnt, e_sz, old_ord, err));
        for i in start..cnt {
            let mut e: SiftScopeDayBlockEntryC =
                match crate::f2::cube::read_pod(s, off + u64::from(i) * e_sz, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            if e.key_ord != old_ord {
                break;
            }
            let at = sift_f2a_write_len(out) - base;
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, s, e.off, u64::from(e.len))
            ));
            e.key_ord = new_ord;
            e.off = at;
            crate::try_status!(crate::status_of(
                err,
                excl::dir_push(dir_mcxt, entries, ne, cap, 64, e)
            ));
        }
        SiftStatus::Ok
    })
}
unsafe fn copy_year_from_meta(
    m: *const crate::cube::abi::SiftScopeMetaC,
    old_ord: u32,
    new_ord: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mut l2_year, mut dayblocks, mut excl) = (ptr::null(), ptr::null(), ptr::null());
        sift_f2a_meta_dayblock_emit_secs(m, &mut l2_year, &mut dayblocks, &mut excl);
        if sift_f2a_section_len(l2_year) == 0 {
            return SiftStatus::Ok;
        }
        let y_sz = size_of::<SiftScopeYearCellC>() as u64;
        let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
        let ok = sift_pg_base::try_status!(
            value,
            read_sec_footer(l2_year, y_sz, &mut cnt, &mut pool, &mut off, err)
        );
        if !ok || cnt == 0 {
            return SiftStatus::Ok;
        }
        let start =
            sift_pg_base::try_status!(value, first_of_key(l2_year, off, cnt, y_sz, old_ord, err));
        for i in start..cnt {
            let cell: SiftScopeYearCellC =
                match crate::f2::cube::read_pod(l2_year, off + u64::from(i) * y_sz, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            if cell.key_ord != old_ord {
                break;
            }
            let at = sift_f2a_write_len(out) - base;
            let clen = match copy_or_rebind_cube(
                out,
                m,
                l2_year,
                cell.cube_off,
                cell.cube_len,
                opt,
                err,
            ) {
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
            crate::try_status!(crate::status_of(
                err,
                excl::dir_push(dir_mcxt, cells, nc, cap, 64, yc)
            ));
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_emit_years_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rr = &*r;
        if rr.l2_years.is_null() {
            if !rr.from.is_null() && rr.root.nmonths > 1 {
                return copy_year_from_meta(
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
                );
            }
            return Ok(());
        }
        let yt = &*rr.l2_years;
        excl::emit_year_table_cells(key_ord, yt, out, base, cells, nc, cap, 64, dir_mcxt, opt)
    }
}
unsafe fn write_dir_tail<T>(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    dir: *mut T,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let f = [n, 0u32];
        let st = crate::status_of(err, sift_f2a_scope_write_pad(out));
        if !st.is_ok() {
            pfree(dir);
            return st;
        }
        let pool = sift_f2a_write_len(out) - base;
        let mut st = SiftStatus::Ok;
        if n > 0 {
            st = crate::status_of(
                err,
                sift_f2a_scope_write(out, dir.cast(), u64::from(n) * (size_of::<T>() as u64)),
            );
        }
        if st.is_ok() {
            st = crate::status_of(err, sift_f2a_scope_write(out, f.as_ptr().cast(), 8));
        }
        if st.is_ok() {
            st = crate::status_of(
                err,
                sift_f2a_scope_write(out, ptr::from_ref(&pool).cast(), 8),
            );
        }
        pfree(dir);
        st
    })
}
unsafe fn emit_dir_section<T>(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    nrecs: u32,
    err: *mut SiftErrBuf,
    mut emit_one: impl FnMut(u32, u64, *mut *mut T, *mut u32, *mut u32, *mut HostMemCtx) -> SiftStatus,
) -> SiftStatus {
    unsafe {
        let base = sift_f2a_write_len(out);
        let mcxt = sift_host_current_mcxt();
        let (mut dir, mut n, mut cap) = (ptr::null_mut(), 0u32, 0u32);
        for i in 0..nrecs {
            let st = emit_one(i, base, &mut dir, &mut n, &mut cap, mcxt);
            if !st.is_ok() {
                pfree(dir);
                return st;
            }
        }
        crate::status_of(&mut *err, write_dir_tail(out, base, dir, n))
    }
}
pub unsafe extern "C" fn sift_rs_f2a_emit_years(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        emit_dir_section::<SiftScopeYearCellC>(out, nrecs, err, |i, base, dir, n, cap, mcxt| {
            crate::status_of(
                err,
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
                ),
            )
        })
    }
}
pub(crate) mod days;
pub(crate) mod excl;
use days::pack_day_table;
pub use days::*;
pub use excl::*;
unsafe fn write_scope_bytes(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    data: &[u8],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let len = data.len() as u32;
    let st = unsafe {
        crate::status_of(
            err,
            sift_f2a_scope_write(out, data.as_ptr().cast(), u64::from(len)),
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(len)
}
