use crate::abi::consts::SIFT_PF_MAX_GAP_PAGES;
use crate::abi::consts::SIFT_PF_MIN_PAGES;
use crate::abi::consts::SIFT_PF_SINGLE_MIN_PAGES;
use crate::host::f2_part::sift_r3_wide_prefetch_pages;
use crate::host::types::CSiftPart;
use crate::{abi::consts::SEC_GRANULES, host::types::SIFT_IOS_SELECTIVE};
use crate::{host::agg::sift_pf_batch, host::agg::sift_pf_free, host::agg::sift_pf_plan};
use crate::{
    host::f2_part::sift_part_page_block, host::f2_part::sift_part_section,
    host::f2_part::sift_r3_part_read_ranges,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CByteRange;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_host::SiftError;
use sift_pg_base::host_result;
const SIFT_PF_BATCH_PAGES: usize = 256;
const SIFT_PF_COLS_MAX_GRANULES: usize = 32;
use crate::abi::consts::SIFT_GRANULE_MAGIC;
const SIFT_GRANULE_HDR_FIXED: usize = 16;
const SIFT_CHUNK_REF_SIZE: usize = 16;
/// C-ABI mirror of `SiftGranuleDesc` in `src/col/granule/granule.h`.
pub use crate::host::types::CGranuleDesc;
#[derive(Copy, Clone, Debug)]
pub struct PrefetchPartInfo {
    pub is_wide: bool,
    pub is_remote: bool,
    pub is_inline_stream: bool,
    pub has_granules_sec: bool,
    pub gs_off: u64,
    pub gs_len: u64,
    pub ngranules: u32,
    pub ncols: u16,
}
const _: () = assert!(core::mem::size_of::<CGranuleDesc>() == 64);
const _: () = assert!(core::mem::size_of::<CByteRange>() == 16);
#[repr(C)]
struct DirRange {
    dir: *const CGranuleDesc,
    ng: u32,
}
unsafe extern "C" fn dir_range_cb(ctx: *mut c_void, g: u32, off: *mut u64, len: *mut u32) -> bool {
    unsafe {
        let d = &*ctx.cast::<DirRange>();
        if g >= d.ng {
            return false;
        }
        {
            let gd = &*d.dir.add(g as usize);
            *off = gd.data_off;
            *len = gd.data_len;
        }
        true
    }
}
use crate::host::f2_store::sift_f2d_prefetch_blocks_try;
fn issue_pages(rel: *mut HostRel, part: *const c_void, pages: &[u64]) -> Result<u64, SiftError> {
    unsafe {
        if pages.is_empty() {
            return Ok(0);
        }
        let mut blks = [0u32; SIFT_PF_BATCH_PAGES];
        let n = pages.len().min(SIFT_PF_BATCH_PAGES);
        for (i, &pg) in pages[..n].iter().enumerate() {
            blks[i] = sift_part_page_block(part.cast(), pg);
        }
        (sift_f2d_prefetch_blocks_try(rel, blks.as_ptr(), n as u32))?;
        Ok(n as u64)
    }
}
fn load_pf_part_info(part: *const c_void) -> PrefetchPartInfo {
    unsafe {
        let p = &*part.cast::<CSiftPart>();
        let gs = sift_part_section(part.cast(), SEC_GRANULES);
        let (has_granules_sec, gs_off, gs_len) = if gs.is_null() {
            (false, 0, 0)
        } else {
            let se = &*gs;
            (true, se.off, se.len)
        };
        PrefetchPartInfo {
            is_wide: !p.wide.is_null(),
            is_remote: !p.remote.is_null(),
            is_inline_stream: (p.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0,
            has_granules_sec,
            gs_off,
            gs_len,
            ngranules: p.hdr.ngranules,
            ncols: p.hdr.ncols,
        }
    }
}
struct PrefetchWideIfApplicableArgs<'a0, 'a1> {
    rel: *mut HostRel,
    part: *const c_void,
    info: &'a0 PrefetchPartInfo,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    pages: &'a1 mut [u64; SIFT_PF_BATCH_PAGES],
}
fn prefetch_wide_if_applicable(
    PrefetchWideIfApplicableArgs {
        rel,
        part,
        info,
        spans,
        nspans,
        want,
        want_tids,
        pages,
    }: PrefetchWideIfApplicableArgs<'_, '_>,
) -> Result<Option<u64>, SiftError> {
    if !(info.is_wide && !info.is_remote && nspans > 0) {
        return Ok(None);
    }
    let n = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
        sift_r3_wide_prefetch_pages(
            rel,
            part.cast(),
            spans,
            nspans,
            want,
            want_tids,
            pages.as_mut_ptr(),
            SIFT_PF_BATCH_PAGES as u32,
            output,
            eb,
        )
    })?;
    Ok(Some(issue_pages(
        rel,
        part,
        &pages[..(n as usize).min(SIFT_PF_BATCH_PAGES)],
    )?))
}
unsafe fn prefetch_spans_impl(
    rel: *mut HostRel,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        let info = load_pf_part_info(part);
        let mut pages = [0u64; SIFT_PF_BATCH_PAGES];
        if let Some(issued) = prefetch_wide_if_applicable(PrefetchWideIfApplicableArgs {
            rel,
            part,
            info: &info,
            spans,
            nspans,
            want: ptr::null(),
            want_tids: true,
            pages: &mut pages,
        })? {
            return Ok(issued);
        }
        if !info.has_granules_sec || dir.is_null() || info.is_inline_stream || info.is_remote {
            return Ok(0);
        }
        let mut dr = DirRange {
            dir,
            ng: info.ngranules,
        };
        let plan = sift_pf_plan(
            dir_range_cb,
            (&raw mut dr).cast(),
            info.gs_off,
            SIFT_PAGE_PAYLOAD as u32,
            spans,
            nspans,
        );
        if plan.is_null() {
            return Ok(0);
        }
        let n = sift_pf_batch(plan, SIFT_PF_BATCH_PAGES as u32, pages.as_mut_ptr()) as usize;
        sift_pf_free(plan);
        issue_pages(rel, part, &pages[..n.min(SIFT_PF_BATCH_PAGES)])
    }
}
unsafe fn prefetch_cols_impl(
    rel: *mut HostRel,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let info = load_pf_part_info(part);
        let mut pages = [0u64; SIFT_PF_BATCH_PAGES];
        if let Some(issued) = prefetch_wide_if_applicable(PrefetchWideIfApplicableArgs {
            rel,
            part,
            info: &info,
            spans,
            nspans,
            want,
            want_tids,
            pages: &mut pages,
        })? {
            return Ok(issued);
        }
        if want.is_null() {
            return prefetch_spans_impl(rel, part, dir, spans, nspans);
        }
        if !info.has_granules_sec
            || dir.is_null()
            || nspans <= 0
            || info.is_inline_stream
            || info.is_remote
        {
            return Ok(0);
        }
        let ncols = usize::from(info.ncols);
        let nchunks = ncols + 1;
        let want_slice = core::slice::from_raw_parts(want, ncols);
        let nwant = want_slice.iter().filter(|&&w| w).count();
        if nwant == 0 && !want_tids {
            return Ok(0);
        }
        let span_slice = core::slice::from_raw_parts(spans, nspans as usize);
        let mut glist = [0u32; SIFT_PF_COLS_MAX_GRANULES];
        let mut ng = 0usize;
        'outer: for &[lo, hi] in span_slice {
            for g in lo..hi {
                if ng >= SIFT_PF_COLS_MAX_GRANULES {
                    break 'outer;
                }
                if g < info.ngranules {
                    if (*dir.add(g as usize)).data_len > 0 {
                        glist[ng] = g;
                        ng += 1;
                    }
                }
            }
        }
        if ng == 0 {
            return Ok(0);
        }
        if ng == 1 {
            let min_pages = if nwant >= 2 {
                SIFT_PF_MIN_PAGES
            } else {
                SIFT_PF_SINGLE_MIN_PAGES
            };
            let dlen = u64::from((*dir.add(glist[0] as usize)).data_len);
            if dlen < min_pages * (SIFT_PAGE_PAYLOAD as u64) {
                return Ok(0);
            }
        }
        let hdrlen = SIFT_GRANULE_HDR_FIXED + nchunks * SIFT_CHUNK_REF_SIZE;
        let mut hdr_ranges = [CByteRange {
            off: 0,
            len: 0,
            dst_off: 0,
        }; SIFT_PF_COLS_MAX_GRANULES];
        for i in 0..ng {
            let gd = &*dir.add(glist[i] as usize);
            if hdrlen as u32 > gd.data_len
                || gd.data_off.saturating_add(u64::from(gd.data_len)) > info.gs_len
            {
                return Ok(0);
            }
            hdr_ranges[i] = CByteRange {
                off: info.gs_off + gd.data_off,
                len: hdrlen as u32,
                dst_off: (i * hdrlen) as u32,
            };
        }
        let mut hdrs = vec![0u8; ng * hdrlen];
        let mut pcopy = *part.cast::<CSiftPart>();
        pcopy.read_page = ptr::null_mut();
        pcopy.read_page_mask = 0;
        host_result!(sift_r3_part_read_ranges(
            rel,
            (&raw const pcopy),
            hdr_ranges.as_ptr(),
            ng as i32,
            hdrs.as_mut_ptr().cast(),
            SIFT_IOS_SELECTIVE
        ))?;
        let mut pspans: Vec<(u64, u64)> = Vec::with_capacity(ng * (nwant + usize::from(want_tids)));
        for i in 0..ng {
            let hbuf = &hdrs[i * hdrlen..(i + 1) * hdrlen];
            let magic = u32::from_ne_bytes([hbuf[0], hbuf[1], hbuf[2], hbuf[3]]);
            let h_nchunks = u16::from_ne_bytes([hbuf[6], hbuf[7]]) as usize;
            if magic != SIFT_GRANULE_MAGIC || h_nchunks != nchunks {
                continue;
            }
            let base = info.gs_off + (*dir.add(glist[i] as usize)).data_off;
            for c in 0..nchunks {
                let take = if c == 0 { want_tids } else { want_slice[c - 1] };
                if !take {
                    continue;
                }
                let roff = SIFT_GRANULE_HDR_FIXED + c * SIFT_CHUNK_REF_SIZE;
                let ref_off = u32::from_ne_bytes([
                    hbuf[roff],
                    hbuf[roff + 1],
                    hbuf[roff + 2],
                    hbuf[roff + 3],
                ]);
                let ref_len = u32::from_ne_bytes([
                    hbuf[roff + 4],
                    hbuf[roff + 5],
                    hbuf[roff + 6],
                    hbuf[roff + 7],
                ]);
                if ref_len == 0 {
                    continue;
                }
                let first = (base + u64::from(ref_off)) / (SIFT_PAGE_PAYLOAD as u64);
                let last = (base + u64::from(ref_off) + u64::from(ref_len) - 1)
                    / (SIFT_PAGE_PAYLOAD as u64);
                pspans.push((first, last));
            }
        }
        if pspans.is_empty() {
            return Ok(0);
        }
        pspans.sort_unstable();
        let mut run_first = pspans[0].0;
        let mut run_last = pspans[0].1;
        let (mut npages, mut total_pages) = (0usize, 0u64);
        for &(f, l) in pspans.iter().skip(1) {
            if f <= run_last + 1 + SIFT_PF_MAX_GAP_PAGES {
                if l > run_last {
                    run_last = l;
                }
                continue;
            }
            let run_len = run_last - run_first + 1;
            total_pages += run_len;
            let take = (run_len as usize).min(SIFT_PF_BATCH_PAGES - npages);
            for k in 0..take {
                pages[npages] = run_first + (k as u64);
                npages += 1;
            }
            run_first = f;
            run_last = l;
        }
        let run_len = run_last - run_first + 1;
        total_pages += run_len;
        let take = (run_len as usize).min(SIFT_PF_BATCH_PAGES - npages);
        for k in 0..take {
            pages[npages] = run_first + (k as u64);
            npages += 1;
        }
        if total_pages < SIFT_PF_MIN_PAGES {
            return Ok(0);
        }
        issue_pages(rel, part, &pages[..npages])
    }
}
pub unsafe fn sift_rs_f2_prefetch_spans(
    rel: *mut HostRel,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = prefetch_spans_impl(rel, part, dir, spans, nspans)?;
        *out = n;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsF2PrefetchColsArgs {
    pub rel: *mut HostRel,
    pub part: *const c_void,
    pub dir: *const CGranuleDesc,
    pub spans: *const [u32; 2],
    pub nspans: c_int,
    pub want: *const bool,
    pub want_tids: bool,
    pub out: *mut u64,
}
pub unsafe fn sift_rs_f2_prefetch_cols(
    SiftRsF2PrefetchColsArgs {
        rel,
        part,
        dir,
        spans,
        nspans,
        want,
        want_tids,
        out,
    }: SiftRsF2PrefetchColsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = prefetch_cols_impl(rel, part, dir, spans, nspans, want, want_tids)?;
        *out = n;
        Ok(())
    }
}
pub unsafe fn sift_f2_prefetch_spans(
    rel: *mut HostRel,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0u64, |out| {
            sift_rs_f2_prefetch_spans(rel, part, dir, spans, nspans, out)
        })
    }
}
pub unsafe extern "C" fn sift_f2_prefetch_cols(
    rel: *mut HostRel,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0u64, |out| {
            sift_rs_f2_prefetch_cols(SiftRsF2PrefetchColsArgs {
                rel,
                part,
                dir,
                spans,
                nspans,
                want,
                want_tids,
                out,
            })
        })
    }
}
