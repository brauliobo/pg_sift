use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::granule::core::sift_rs_granule_tids_head;
use crate::f2::storage::granule::part::read::{
    chunk_ref, granule_hdrlen, granule_head_ok, granule_section, part_tid_ends,
};
use crate::f2::storage::granule::part::{
    SEC_GRANULES, SIFT_GRANULE_ROWS, sift_r3_gp_visit_read_ranges_try, sift_r3_gp_visit_tids_cb_try,
};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::api::open_part;
use core::ffi::{c_int, c_void};
use core::ops::Range;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;
const TID_VISIT_BATCH_GRANULES: u32 = 1024;
const TID_VISIT_BATCH_BYTES: usize = 16 << 20;
#[inline]
fn align8(n: u32) -> usize {
    ((n as usize) + 7) & !7
}
/// Where the `_tid` chunk of the granule `g` ends in it.
fn tid_span(part: PartViewRef<'_>, dir: &[CGranuleDesc], ends: &[u32], g: u32) -> Result<u32, SiftError> {
    let (gd, end) = (&dir[g as usize], ends[g as usize]);
    if granule_section(part, gd).is_none() {
        return Err(corrupt_err(format!("Granule {g} of the part is outside its section.")));
    }
    if end > gd.data_len || end < granule_hdrlen(part) {
        return Err(corrupt_err(format!("The _tid chunk of granule {g} lies outside it.")));
    }
    Ok(end)
}
/// Decodes the row addresses from the first bytes of the granule `g`, up to the end of its `_tid` chunk.
fn decode_tids(
    part: PartViewRef<'_>,
    gd: &CGranuleDesc,
    g: u32,
    rec: &mut [u8],
    tids: &mut [u64],
) -> Result<(), SiftError> {
    if !granule_head_ok(part, rec, gd) {
        return Err(corrupt_err(format!("The row count of granule {g} is invalid.")));
    }
    let tid = chunk_ref(rec, 0);
    if tid.off < granule_hdrlen(part) || u64::from(tid.off) + u64::from(tid.len) != rec.len() as u64 {
        return Err(corrupt_err(format!("The _tid offset of granule {g} does not match its header.")));
    }
    let mut view = CGranuleView::new_zeroed();
    (view.rec, view.len, view.hdr) = (rec.as_mut_ptr().cast(), rec.len() as u32, rec.as_ptr().cast());
    let tids = &mut tids[..usize::from(gd.nrows)];
    // SAFETY: the view holds the header and the `_tid` chunk; `tids` takes a row address for each row.
    unsafe { sift_rs_granule_tids_head(&view, c_int::from(gd.nrows), tids.as_mut_ptr()) }
}
pub(super) fn read_tids(
    rel: &HostRel,
    part: PartViewRef<'_>,
    dir: &[CGranuleDesc],
    g: u32,
    tids: &mut [u64],
) -> Result<(), SiftError> {
    let gd = &dir[g as usize];
    let end = tid_span(part, dir, part_tid_ends(rel, part)?, g)?;
    let Some(sec) = part.section(SEC_GRANULES) else { return Ok(()) };
    let mut rec = vec![0u8; end as usize];
    part.read_bytes(rel, sec.entry().off + gd.data_off, &mut rec)?;
    decode_tids(part, gd, g, &mut rec, tids)
}
/// `dir` holds the descriptors of all granules of the part.
pub unsafe fn sift_r3_part_read_tids(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let part = open_part(part)?;
            let dir = opt_slice(dir, part.ngranules() as usize);
            let nrows = usize::from(dir[g as usize].nrows);
            let tids = scope_alloc(nrows.max(1) * 8, false)?.cast::<u64>();
            read_tids(&*rel, part, dir, g, opt_slice_mut(tids, nrows))?;
            *out = tids;
            Ok(())
        })
    }
}
/// Reads the row addresses of the granules `g0..g0 + n`, many at once, and hands each granule to `visit`.
fn visit_tids(
    rel: &HostRel,
    part: PartViewRef<'_>,
    dir: &[CGranuleDesc],
    granules: Range<u32>,
    mode: c_int,
    mut visit: impl FnMut(u32, &[u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let Some(sec) = part.section(SEC_GRANULES).filter(|_| !granules.is_empty()) else { return Ok(()) };
    let ends = part_tid_ends(rel, part)?;
    let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
    let mut rest = granules;
    while !rest.is_empty() {
        let (first, mut total) = (rest.start, 0usize);
        let mut ranges = Vec::new();
        for g in rest.clone().take(TID_VISIT_BATCH_GRANULES as usize) {
            let end = tid_span(part, dir, ends, g)?;
            if g > first && total + end as usize > TID_VISIT_BATCH_BYTES {
                break;
            }
            let off = sec.entry().off + dir[g as usize].data_off;
            ranges.push(CByteRange { off, len: end, dst_off: total as u32 });
            total += align8(end);
        }
        rest.start += ranges.len() as u32;
        let mut buf = vec![0u8; total];
        // SAFETY: every range ends in `buf`.
        unsafe {
            host_result!(sift_r3_gp_visit_read_ranges_try(
                rel,
                part.as_ptr().cast(),
                ranges.as_ptr(),
                ranges.len() as c_int,
                buf.as_mut_ptr().cast(),
                mode,
            ))
        }?;
        for (g, r) in (first..).zip(&ranges) {
            let gd = &dir[g as usize];
            decode_tids(part, gd, g, &mut buf[r.dst_off as usize..][..r.len as usize], &mut tids)?;
            visit(g, &tids[..usize::from(gd.nrows)])?;
        }
    }
    Ok(())
}
/// `dir` holds the descriptors of all granules of the part; `visit` accepts `arg`.
pub unsafe fn sift_r3_part_visit_tids(
    rel: &HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g0: u32,
    n: u32,
    mode: c_int,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let part = open_part(part)?;
        let dir = opt_slice(dir, part.ngranules() as usize);
        visit_tids(rel, part, dir, g0..g0 + n, mode, |g, tids| {
            host_result!(sift_r3_gp_visit_tids_cb_try(visit, arg, g, tids.as_ptr(), tids.len() as u16))
        })
    }
}
