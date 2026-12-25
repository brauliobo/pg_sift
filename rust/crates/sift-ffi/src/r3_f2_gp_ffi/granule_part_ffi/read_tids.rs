//! Live C-ABI cutover replacing `src/col/granule/part/read_tids.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleView};
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_tids_head;
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::sift_r3_del_part_section;
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;
use crate::r3_f2_gp_ffi::granule_part_ffi::read::{
    part_tid_ends_impl, sift_part_granule_fits, sift_part_granule_head_ok,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::{
    SEC_GRANULES, SIFT_GRANULE_ROWS, gd_data_len, gd_data_off, gd_nrows, part_granule_hdrlen,
    sec_off, sift_r3_gp_part_read_bytes_try, sift_r3_gp_visit_read_ranges_try,
    sift_r3_gp_visit_tids_cb_try,
};
use crate::r3_f2_gp_ffi::{corrupt_err, scope_alloc};

const TID_VISIT_BATCH_GRANULES: u32 = 1024;
const TID_VISIT_BATCH_BYTES: usize = 16 << 20;

#[inline]
fn align8(n: u32) -> usize {
    ((n as usize) + 7) & !7
}

fn tid_span(
    part: *const c_void,
    gs: *const c_void,
    gd: *const CGranuleDesc,
    g: u32,
    end: u32,
) -> Result<u32, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_part_granule_fits(part, gs, gd) } {
        return Err(corrupt_err(format!(
            "Granule {g} of the part is outside its section."
        )));
    }
    if end > gd_data_len(gd) || end < part_granule_hdrlen(part) {
        return Err(corrupt_err(format!(
            "The _tid chunk of granule {g} lies outside it."
        )));
    }
    Ok(end)
}

fn tid_view(
    part: *const c_void,
    gd: *const CGranuleDesc,
    g: u32,
    rec: *mut c_char,
    end: u32,
) -> Result<CGranuleView, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_part_granule_head_ok(part, rec, gd) } {
        return Err(corrupt_err(format!(
            "The row count of granule {g} is invalid."
        )));
    }
    let hdrlen = part_granule_hdrlen(part);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let tid_ref = unsafe { *rec.add(16).cast::<CChunkRef>() };
    if tid_ref.off < hdrlen || (tid_ref.off as u64) + (tid_ref.len as u64) != end as u64 {
        return Err(corrupt_err(format!(
            "The _tid offset of granule {g} does not match its header."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut v = unsafe { core::mem::zeroed::<CGranuleView>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let vp = (&mut v as *mut CGranuleView).cast::<u8>();
        *vp.cast::<*const c_char>() = rec;
        *vp.add(8).cast::<u32>() = end;
        *vp.add(16).cast::<*const c_void>() = rec.cast();
    }
    Ok(v)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_tids(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        let ends = part_tid_ends_impl(rel, part)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gd = unsafe { dir.add(g as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let end = tid_span(part, gs, gd, g, unsafe { *ends.add(g as usize) })?;
        let mut rec = vec![0u8; end as usize];
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gp_part_read_bytes_try(
                    rel,
                    part,
                    sec_off(gs) + gd_data_off(gd),
                    end as u64,
                    rec.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        let v = tid_view(part, gd, g, rec.as_mut_ptr().cast(), end)?;
        let nrows = gd_nrows(gd);
        let res = scope_alloc((nrows as usize).max(1) * 8, false)?.cast::<u64>();
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_tids_head(&v, nrows as c_int, res, eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_visit_tids(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g0: u32,
    n: u32,
    mode: c_int,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if n == 0 {
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        let ends = part_tid_ends_impl(rel, part)?;
        let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
        let mut w0 = 0u32;
        while w0 < n {
            let mut wn = 0u32;
            let mut total = 0usize;
            while w0 + wn < n && wn < TID_VISIT_BATCH_GRANULES {
                let g = g0 + w0 + wn;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let gd = unsafe { dir.add(g as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let end = tid_span(part, gs, gd, g, unsafe { *ends.add(g as usize) })?;
                if wn > 0 && total + (end as usize) > TID_VISIT_BATCH_BYTES {
                    break;
                }
                total += align8(end);
                wn += 1;
            }
            let mut ranges = Vec::with_capacity(wn as usize);
            let mut buf = vec![0u8; total.max(1)];
            let mut off_acc = 0usize;
            for i in 0..wn {
                let g = g0 + w0 + i;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let gd = unsafe { dir.add(g as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let end = unsafe { *ends.add(g as usize) };
                ranges.push(CByteRange {
                    off: sec_off(gs) + gd_data_off(gd),
                    len: end,
                    dst_off: off_acc as u32,
                });
                off_acc += align8(end);
            }
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_gp_visit_read_ranges_try(
                        rel,
                        part,
                        ranges.as_ptr(),
                        wn as c_int,
                        buf.as_mut_ptr().cast(),
                        mode,
                        eb,
                    )
                }
            })?;
            for i in 0..wn {
                let g = g0 + w0 + i;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let gd = unsafe { dir.add(g as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let end = unsafe { *ends.add(g as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rec = unsafe {
                    buf.as_mut_ptr()
                        .add(ranges[i as usize].dst_off as usize)
                        .cast::<c_char>()
                };
                let v = tid_view(part, gd, g, rec, end)?;
                let nr = gd_nrows(gd);
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { sift_rs_granule_tids_head(&v, nr as c_int, tids.as_mut_ptr(), eb) }
                })?;
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { sift_r3_gp_visit_tids_cb_try(visit, arg, g, tids.as_ptr(), nr, eb) }
                })?;
            }
            w0 += wn;
        }
        let _ = ptr::null::<u8>();
        Ok(())
    })
}
