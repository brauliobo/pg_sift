//! Live C-ABI cutover for `src/col/f2/prefetch/pg.c`
//! (`sift_f2_prefetch_spans`, `sift_f2_prefetch_cols`).
//!
//! All granule selection, header range planning, page-span merging, gap
//! coalescing, and threshold gating live in Rust; PG `PrefetchBuffer`,
//! `sift_wide_prefetch_pages`, and `sift_part_read_ranges` go through tiny
//! `SIFT_HOST_TRY`-guarded hooks in `src/col/f2/prefetch/r3_prefetch_pg.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::ffi_guard;
use crate::flip5_agg_exec::f2_prefetch::{sift_pf_batch, sift_pf_free, sift_pf_plan};
use crate::r3_f2_gp_ffi::f2_part_ffi::SIFT_PART_FLAG_INLINE_STREAM;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{
    sift_part_page_block, sift_part_section, sift_r3_part_read_ranges,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::sift_r3_wide_prefetch_pages;
use crate::r3_f2_gp_ffi::gbuf_ffi::{SEC_GRANULES, SIFT_IOS_SELECTIVE};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

const SIFT_PF_MIN_PAGES: u64 = 2;
const SIFT_PF_SINGLE_MIN_PAGES: u64 = 16;
const SIFT_PF_MAX_GAP_PAGES: u64 = 2;
const SIFT_PF_BATCH_PAGES: usize = 256;
const SIFT_PF_COLS_MAX_GRANULES: usize = 32;
const SIFT_GRANULE_MAGIC: u32 = 0x4752_4E32;
const SIFT_GRANULE_HDR_FIXED: usize = 16;
const SIFT_CHUNK_REF_SIZE: usize = 16;

/// C-ABI mirror of `SiftGranuleDesc` in `src/col/granule/granule.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleDesc {
    pub data_off: u64,
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub single_cmin: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub tid_min: u64,
    pub tid_max: u64,
    pub row_base: u64,
}

/// Extracted metadata of `SiftPart` needed by prefetch planning.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3PfPartInfo {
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
    // SAFETY: `ctx` points to stack-live `DirRange` for the duration of `sift_pf_plan`.
    let d = unsafe { &*ctx.cast::<DirRange>() };
    if g >= d.ng {
        return false;
    }
    // SAFETY: `g < d.ng` and `d.dir` holds `d.ng` valid `CGranuleDesc` entries.
    unsafe {
        let gd = &*d.dir.add(g as usize);
        *off = gd.data_off;
        *len = gd.data_len;
    }
    true
}

use crate::f2d_storage_ffi::stor_pg::sift_f2d_prefetch_blocks_try;

fn issue_pages(rel: *mut c_void, part: *const c_void, pages: &[u64]) -> Result<u64, SiftError> {
    if pages.is_empty() {
        return Ok(0);
    }
    let mut blks = [0u32; SIFT_PF_BATCH_PAGES];
    let n = pages.len().min(SIFT_PF_BATCH_PAGES);
    for (i, &pg) in pages[..n].iter().enumerate() {
        // SAFETY: `part` is a valid `SiftPart`.
        blks[i] = unsafe { sift_part_page_block(part, pg) };
    }
    // SAFETY: `blks[..n]` is readable; `sift_f2d_prefetch_blocks_try` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_f2d_prefetch_blocks_try(rel, blks.as_ptr(), n as u32, eb) })?;
    Ok(n as u64)
}

fn load_pf_part_info(part: *const c_void) -> CR3PfPartInfo {
    // SAFETY: `part` is a valid `SiftPart` (`CSiftPart` layout verified by `rust-abi.py`).
    let p = unsafe { &*part.cast::<CSiftPart>() };
    // SAFETY: `part` is a valid `SiftPart`.
    let gs = unsafe { sift_part_section(part, SEC_GRANULES) };
    let (has_granules_sec, gs_off, gs_len) = if gs.is_null() {
        (false, 0, 0)
    } else {
        // SAFETY: non-null section entry from `sift_part_section`.
        let se = unsafe { &*gs };
        (true, se.off, se.len)
    };
    CR3PfPartInfo {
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

#[allow(clippy::too_many_arguments)]
fn prefetch_wide_if_applicable(
    rel: *mut c_void,
    part: *const c_void,
    info: &CR3PfPartInfo,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    pages: &mut [u64; SIFT_PF_BATCH_PAGES],
) -> Result<Option<u64>, SiftError> {
    if !(info.is_wide && !info.is_remote && nspans > 0) {
        return Ok(None);
    }
    let mut n = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: direct Rust call to `sift_r3_wide_prefetch_pages`.
        unsafe {
            sift_r3_wide_prefetch_pages(
                rel,
                part,
                spans,
                nspans,
                want,
                want_tids,
                pages.as_mut_ptr(),
                SIFT_PF_BATCH_PAGES as u32,
                &mut n,
                eb,
            )
        }
    })?;
    Ok(Some(issue_pages(
        rel,
        part,
        &pages[..(n as usize).min(SIFT_PF_BATCH_PAGES)],
    )?))
}

unsafe fn prefetch_spans_impl(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
) -> Result<u64, SiftError> {
    let info = load_pf_part_info(part);
    let mut pages = [0u64; SIFT_PF_BATCH_PAGES];
    if let Some(issued) = prefetch_wide_if_applicable(
        rel,
        part,
        &info,
        spans,
        nspans,
        ptr::null(),
        true,
        &mut pages,
    )? {
        return Ok(issued);
    }
    if !info.has_granules_sec || dir.is_null() || info.is_inline_stream || info.is_remote {
        return Ok(0);
    }
    let mut dr = DirRange {
        dir,
        ng: info.ngranules,
    };
    // SAFETY: `sift_pf_plan` is pure Rust in `flip5_agg_exec::f2_prefetch`.
    let plan = unsafe {
        sift_pf_plan(
            dir_range_cb,
            (&raw mut dr).cast(),
            info.gs_off,
            SIFT_PAGE_PAYLOAD as u32,
            spans,
            nspans,
        )
    };
    if plan.is_null() {
        return Ok(0);
    }
    // SAFETY: `plan` is valid; retrieves up to `SIFT_PF_BATCH_PAGES` pages.
    let n = unsafe { sift_pf_batch(plan, SIFT_PF_BATCH_PAGES as u32, pages.as_mut_ptr()) } as usize;
    // SAFETY: frees `plan`.
    unsafe { sift_pf_free(plan) };
    issue_pages(rel, part, &pages[..n.min(SIFT_PF_BATCH_PAGES)])
}

unsafe fn prefetch_cols_impl(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
) -> Result<u64, SiftError> {
    let info = load_pf_part_info(part);
    let mut pages = [0u64; SIFT_PF_BATCH_PAGES];
    if let Some(issued) =
        prefetch_wide_if_applicable(rel, part, &info, spans, nspans, want, want_tids, &mut pages)?
    {
        return Ok(issued);
    }
    if want.is_null() {
        // SAFETY: forwards caller preconditions.
        return unsafe { prefetch_spans_impl(rel, part, dir, spans, nspans) };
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
    // SAFETY: caller guarantees `want` has `ncols` bools.
    let want_slice = unsafe { core::slice::from_raw_parts(want, ncols) };
    let nwant = want_slice.iter().filter(|&&w| w).count();
    if nwant == 0 && !want_tids {
        return Ok(0);
    }
    // SAFETY: caller guarantees `spans` has `nspans` pairs.
    let span_slice = unsafe { core::slice::from_raw_parts(spans, nspans as usize) };
    let mut glist = [0u32; SIFT_PF_COLS_MAX_GRANULES];
    let mut ng = 0usize;
    'outer: for &[lo, hi] in span_slice {
        for g in lo..hi {
            if ng >= SIFT_PF_COLS_MAX_GRANULES {
                break 'outer;
            }
            if g < info.ngranules {
                // SAFETY: `g < info.ngranules`.
                if unsafe { (*dir.add(g as usize)).data_len } > 0 {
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
        // SAFETY: `glist[0] < info.ngranules`.
        let dlen = u64::from(unsafe { (*dir.add(glist[0] as usize)).data_len });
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
        // SAFETY: `glist[i] < info.ngranules`.
        let gd = unsafe { &*dir.add(glist[i] as usize) };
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
    // SAFETY: copies `CSiftPart` and clears `read_page` so `sift_r3_part_read_ranges` skips page cache.
    let mut pcopy = unsafe { *part.cast::<CSiftPart>() };
    pcopy.read_page = ptr::null_mut();
    pcopy.read_page_mask = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: direct Rust call to `sift_r3_part_read_ranges`.
        unsafe {
            sift_r3_part_read_ranges(
                rel,
                (&raw const pcopy).cast(),
                hdr_ranges.as_ptr(),
                ng as c_int,
                hdrs.as_mut_ptr().cast(),
                SIFT_IOS_SELECTIVE,
                eb,
            )
        }
    })?;
    let mut pspans: Vec<(u64, u64)> = Vec::with_capacity(ng * (nwant + usize::from(want_tids)));
    for i in 0..ng {
        let hbuf = &hdrs[i * hdrlen..(i + 1) * hdrlen];
        let magic = u32::from_ne_bytes([hbuf[0], hbuf[1], hbuf[2], hbuf[3]]);
        let h_nchunks = u16::from_ne_bytes([hbuf[6], hbuf[7]]) as usize;
        if magic != SIFT_GRANULE_MAGIC || h_nchunks != nchunks {
            continue;
        }
        // SAFETY: `glist[i] < info.ngranules`.
        let base = info.gs_off + unsafe { (*dir.add(glist[i] as usize)).data_off };
        for c in 0..nchunks {
            let take = if c == 0 { want_tids } else { want_slice[c - 1] };
            if !take {
                continue;
            }
            let roff = SIFT_GRANULE_HDR_FIXED + c * SIFT_CHUNK_REF_SIZE;
            let ref_off =
                u32::from_ne_bytes([hbuf[roff], hbuf[roff + 1], hbuf[roff + 2], hbuf[roff + 3]]);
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
            let last =
                (base + u64::from(ref_off) + u64::from(ref_len) - 1) / (SIFT_PAGE_PAYLOAD as u64);
            pspans.push((first, last));
        }
    }
    if pspans.is_empty() {
        return Ok(0);
    }
    pspans.sort_unstable();
    let mut run_first = pspans[0].0;
    let mut run_last = pspans[0].1;
    let mut npages = 0usize;
    let mut total_pages = 0u64;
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

/// # Safety
/// `rel`, `part`, `dir`, `spans`, `out`, `err` valid per `sift_f2_prefetch_spans`.
pub(crate) unsafe fn sift_rs_f2_prefetch_spans(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let n = unsafe { prefetch_spans_impl(rel, part, dir, spans, nspans)? };
        // SAFETY: `out` is writable.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// `rel`, `part`, `dir`, `spans`, `want`, `out`, `err` valid per `sift_f2_prefetch_cols`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2_prefetch_cols(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let n = unsafe { prefetch_cols_impl(rel, part, dir, spans, nspans, want, want_tids)? };
        // SAFETY: `out` is writable.
        unsafe { *out = n };
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_prefetch_spans`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_prefetch_spans`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_prefetch_spans(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |out, eb| {
            sift_rs_f2_prefetch_spans(rel, part, dir, spans, nspans, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint replacing `sift_f2_prefetch_cols`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_prefetch_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_prefetch_cols(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |out, eb| {
            sift_rs_f2_prefetch_cols(rel, part, dir, spans, nspans, want, want_tids, out, eb)
        })
    }
}
