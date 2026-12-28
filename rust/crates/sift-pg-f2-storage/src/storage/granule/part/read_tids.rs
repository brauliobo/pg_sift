use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView};
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::granule::core::sift_rs_granule_tids_head;
use crate::f2::storage::granule::part::read::{
    part_tid_ends_impl, sift_part_granule_fits, sift_part_granule_head_ok,
};
use crate::f2::storage::granule::part::{
    SEC_GRANULES, SIFT_GRANULE_ROWS, gd_data_len, gd_data_off, gd_nrows, part_granule_hdrlen,
    sec_off, sift_r3_gp_part_read_bytes_try, sift_r3_gp_visit_read_ranges_try,
    sift_r3_gp_visit_tids_cb_try,
};
use crate::f2::storage::l0::del::delete::sift_r3_del_part_section;
use crate::f2::storage::l0::gbuf::CByteRange;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const TID_VISIT_BATCH_GRANULES: u32 = 1024;
const TID_VISIT_BATCH_BYTES: usize = 16 << 20;
#[inline]
fn align8(n: u32) -> usize {
    ((n as usize) + 7) & !7
}
fn tid_span(
    part: *const sift_pg_col::host::types::CSiftPart,
    gs: *const c_void,
    gd: *const CGranuleDesc,
    g: u32,
    end: u32,
) -> Result<u32, SiftError> {
    if !sift_part_granule_fits(part, gs, gd) {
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
    part: *const sift_pg_col::host::types::CSiftPart,
    gd: *const CGranuleDesc,
    g: u32,
    rec: *mut c_char,
    end: u32,
) -> Result<CGranuleView, SiftError> {
    unsafe {
        if !sift_part_granule_head_ok(part, rec, gd) {
            return Err(corrupt_err(format!(
                "The row count of granule {g} is invalid."
            )));
        }
        let hdrlen = part_granule_hdrlen(part);
        let tid_ref = *rec.add(16).cast::<CChunkRef>();
        if tid_ref.off < hdrlen || (tid_ref.off as u64) + (tid_ref.len as u64) != end as u64 {
            return Err(corrupt_err(format!(
                "The _tid offset of granule {g} does not match its header."
            )));
        }
        let mut v = <CGranuleView as FromZeros>::new_zeroed();
        {
            let vp = (&raw mut v).cast::<u8>();
            *vp.cast::<*const c_char>() = rec;
            *vp.add(8).cast::<u32>() = end;
            *vp.add(16).cast::<*const c_void>() = rec.cast();
        }
        Ok(v)
    }
}
pub unsafe fn sift_r3_part_read_tids(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let gs = sift_r3_del_part_section(part, SEC_GRANULES);
            let ends = part_tid_ends_impl(rel, part)?;
            let gd = dir.add(g as usize);
            let end = tid_span(part, gs, gd, g, *ends.add(g as usize))?;
            let mut rec = vec![0u8; end as usize];
            sift_r3_gp_part_read_bytes_try(
                rel,
                part,
                sec_off(gs) + gd_data_off(gd),
                end as u64,
                rec.as_mut_ptr().cast(),
            )?;
            let v = tid_view(part, gd, g, rec.as_mut_ptr().cast(), end)?;
            let nrows = gd_nrows(gd);
            let res = scope_alloc((nrows as usize).max(1) * 8, false)?.cast::<u64>();
            sift_rs_granule_tids_head(&v, i32::from(nrows), res)?;
            *out = res;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub struct SiftR3PartVisitTidsArgs {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub dir: *const CGranuleDesc,
    pub g0: u32,
    pub n: u32,
    pub mode: c_int,
    pub visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    pub arg: *mut c_void,
}
impl core::fmt::Debug for SiftR3PartVisitTidsArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftR3PartVisitTidsArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_r3_part_visit_tids(
    SiftR3PartVisitTidsArgs {
        rel,
        part,
        dir,
        g0,
        n,
        mode,
        visit,
        arg,
    }: SiftR3PartVisitTidsArgs,
) -> Result<(), SiftError> {
    unsafe {
        if n == 0 {
            return Ok(());
        }
        let gs = sift_r3_del_part_section(part, SEC_GRANULES);
        let ends = part_tid_ends_impl(rel, part)?;
        let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
        let mut w0 = 0u32;
        while w0 < n {
            let mut wn = 0u32;
            let mut total = 0usize;
            while w0 + wn < n && wn < TID_VISIT_BATCH_GRANULES {
                let g = g0 + w0 + wn;
                let gd = dir.add(g as usize);
                let end = tid_span(part, gs, gd, g, *ends.add(g as usize))?;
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
                let (gd, end) = (dir.add(g as usize), *ends.add(g as usize));
                ranges.push(CByteRange {
                    off: sec_off(gs) + gd_data_off(gd),
                    len: end,
                    dst_off: off_acc as u32,
                });
                off_acc += align8(end);
            }
            host_result!(sift_r3_gp_visit_read_ranges_try(
                rel,
                part.cast(),
                ranges.as_ptr(),
                wn as i32,
                buf.as_mut_ptr().cast(),
                mode
            ))?;
            for i in 0..wn {
                let g = g0 + w0 + i;
                let (gd, end) = (dir.add(g as usize), *ends.add(g as usize));
                let rec = buf
                    .as_mut_ptr()
                    .add(ranges[i as usize].dst_off as usize)
                    .cast::<c_char>();
                let v = tid_view(part, gd, g, rec, end)?;
                let nr = gd_nrows(gd);
                sift_rs_granule_tids_head(&v, i32::from(nr), tids.as_mut_ptr())?;
                sift_pg_base::host_result!(sift_r3_gp_visit_tids_cb_try(
                    visit,
                    arg,
                    g,
                    tids.as_ptr(),
                    nr
                ))?;
            }
            w0 += wn;
        }
        let _ = ptr::null::<u8>();
        Ok(())
    }
}
