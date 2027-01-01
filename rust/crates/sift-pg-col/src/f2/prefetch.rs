use crate::abi::consts::{SIFT_PF_MAX_GAP_PAGES, SIFT_PF_MIN_PAGES, SIFT_PF_SINGLE_MIN_PAGES};
use crate::host::f2_part::sift_r3_wide_prefetch_pages;
use crate::host::f2_part::{sift_part_page_block, sift_r3_part_read_ranges};
use crate::host::types::CSiftPart;
use crate::{abi::consts::SEC_GRANULES, host::types::SIFT_IOS_SELECTIVE};
use crate::{host::agg::sift_pf_batch, host::agg::sift_pf_free, host::agg::sift_pf_plan};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CByteRange;
use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
use sift_host::SiftError;
use sift_pg_base::host_result;
const SIFT_PF_BATCH_PAGES: usize = 256;
const SIFT_PF_COLS_MAX_GRANULES: usize = 32;
use crate::abi::consts::SIFT_GRANULE_MAGIC;
const SIFT_GRANULE_HDR_FIXED: usize = 16;
const SIFT_CHUNK_REF_SIZE: usize = 16;
/// C-ABI mirror of `SiftGranuleDesc` in `src/col/granule/granule.h`.
pub use crate::host::types::CGranuleDesc;
const _: () = assert!(core::mem::size_of::<CGranuleDesc>() == 64);
const _: () = assert!(core::mem::size_of::<CByteRange>() == 16);
struct Prefetch<'a> {
    rel: &'a HostRel,
    part: &'a CSiftPart,
    directory: &'a [CGranuleDesc],
    spans: &'a [[u32; 2]],
}
unsafe extern "C" fn dir_range_cb(ctx: *mut c_void, g: u32, off: *mut u64, len: *mut u32) -> bool {
    unsafe {
        let directory = &*ctx.cast::<&[CGranuleDesc]>();
        let Some(gd) = directory.get(g as usize) else { return false };
        *off = gd.data_off;
        *len = gd.data_len;
        true
    }
}
use crate::host::f2_store::sift_f2d_prefetch_blocks_try;
impl Prefetch<'_> {
    fn issue_pages(&self, pages: &[u64]) -> Result<u64, SiftError> {
        if pages.is_empty() {
            return Ok(0);
        }
        let mut blks = [0u32; SIFT_PF_BATCH_PAGES];
        let n = pages.len().min(blks.len());
        unsafe {
            for (blk, &pg) in blks.iter_mut().zip(pages) {
                *blk = sift_part_page_block(self.part, pg);
            }
            sift_f2d_prefetch_blocks_try(self.rel.as_ptr(), blks.as_ptr(), n as u32)?;
        }
        Ok(n as u64)
    }

    fn run(&self, want: Option<&[bool]>, want_tids: bool) -> Result<u64, SiftError> {
        let part = self.part;
        if self.spans.is_empty() || !part.remote.is_null() {
            return Ok(0);
        }
        let mut pages = [0u64; SIFT_PF_BATCH_PAGES];
        if !part.wide.is_null() {
            let n = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
                sift_r3_wide_prefetch_pages(
                    self.rel.as_ptr(),
                    part,
                    self.spans.as_ptr(),
                    self.spans.len() as c_int,
                    want.map_or(ptr::null(), <[bool]>::as_ptr),
                    want_tids,
                    pages.as_mut_ptr(),
                    pages.len() as u32,
                    output,
                    eb,
                )
            })?;
            return self.issue_pages(&pages[..(n as usize).min(pages.len())]);
        }
        if self.directory.is_empty() || part.hdr().flags & SIFT_PART_FLAG_INLINE_STREAM != 0 {
            return Ok(0);
        }
        let dir = part.secdir();
        let Ok(i) = dir.binary_search_by_key(&SEC_GRANULES, |e| e.tag) else { return Ok(0) };
        let section = &dir[i];
        if let Some(cols) = want {
            return self.columns(cols, want_tids, section.off, section.len, &mut pages);
        }
        // The planner calls dir_range_cb synchronously and keeps only the page runs.
        let mut directory = self.directory;
        let n = unsafe {
            let plan = sift_pf_plan(
                dir_range_cb,
                (&raw mut directory).cast(),
                section.off,
                SIFT_PAGE_PAYLOAD as u32,
                self.spans.as_ptr(),
                self.spans.len() as c_int,
            );
            if plan.is_null() {
                return Ok(0);
            }
            let n = sift_pf_batch(plan, pages.len() as u32, pages.as_mut_ptr());
            sift_pf_free(plan);
            n as usize
        };
        self.issue_pages(&pages[..n.min(pages.len())])
    }

    fn columns(
        &self,
        want_slice: &[bool],
        want_tids: bool,
        gs_off: u64,
        gs_len: u64,
        pages: &mut [u64; SIFT_PF_BATCH_PAGES],
    ) -> Result<u64, SiftError> {
        let directory = self.directory;
        let nchunks = want_slice.len() + 1;
        let nwant = want_slice.iter().filter(|&&w| w).count();
        if nwant == 0 && !want_tids {
            return Ok(0);
        }
        let mut glist = [0u32; SIFT_PF_COLS_MAX_GRANULES];
        let mut ng = 0;
        for g in selected_granules(directory, self.spans) {
            glist[ng] = g;
            ng += 1;
        }
        if ng == 0 {
            return Ok(0);
        }
        if ng == 1 {
            let min_pages = if nwant >= 2 { SIFT_PF_MIN_PAGES } else { SIFT_PF_SINGLE_MIN_PAGES };
            let dlen = u64::from(directory[glist[0] as usize].data_len);
            if dlen < min_pages * (SIFT_PAGE_PAYLOAD as u64) {
                return Ok(0);
            }
        }
        let hdrlen = SIFT_GRANULE_HDR_FIXED + nchunks * SIFT_CHUNK_REF_SIZE;
        let mut hdr_ranges = [CByteRange { off: 0, len: 0, dst_off: 0 }; SIFT_PF_COLS_MAX_GRANULES];
        for i in 0..ng {
            let gd = &directory[glist[i] as usize];
            if hdrlen as u32 > gd.data_len || gd.data_off.saturating_add(u64::from(gd.data_len)) > gs_len {
                return Ok(0);
            }
            hdr_ranges[i] = CByteRange { off: gs_off + gd.data_off, len: hdrlen as u32, dst_off: (i * hdrlen) as u32 };
        }
        let mut hdrs = vec![0u8; ng * hdrlen];
        let mut pcopy = *self.part;
        pcopy.read_page = ptr::null_mut();
        pcopy.read_page_mask = 0;
        unsafe {
            host_result!(sift_r3_part_read_ranges(
                self.rel.as_ptr(),
                (&raw const pcopy),
                hdr_ranges.as_ptr(),
                ng as c_int,
                hdrs.as_mut_ptr().cast(),
                SIFT_IOS_SELECTIVE
            ))?
        };
        let mut pspans: Vec<(u64, u64)> = Vec::with_capacity(ng * (nwant + usize::from(want_tids)));
        for i in 0..ng {
            let hbuf = &hdrs[i * hdrlen..(i + 1) * hdrlen];
            let magic = u32::from_ne_bytes([hbuf[0], hbuf[1], hbuf[2], hbuf[3]]);
            let h_nchunks = u16::from_ne_bytes([hbuf[6], hbuf[7]]) as usize;
            if magic != SIFT_GRANULE_MAGIC || h_nchunks != nchunks {
                continue;
            }
            let base = hdr_ranges[i].off;
            for c in 0..nchunks {
                let take = if c == 0 { want_tids } else { want_slice[c - 1] };
                if !take {
                    continue;
                }
                let roff = SIFT_GRANULE_HDR_FIXED + c * SIFT_CHUNK_REF_SIZE;
                let ref_off = u32::from_ne_bytes([hbuf[roff], hbuf[roff + 1], hbuf[roff + 2], hbuf[roff + 3]]);
                let ref_len = u32::from_ne_bytes([hbuf[roff + 4], hbuf[roff + 5], hbuf[roff + 6], hbuf[roff + 7]]);
                if ref_len == 0 {
                    continue;
                }
                let first = (base + u64::from(ref_off)) / (SIFT_PAGE_PAYLOAD as u64);
                let last = (base + u64::from(ref_off) + u64::from(ref_len) - 1) / (SIFT_PAGE_PAYLOAD as u64);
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
        self.issue_pages(&pages[..npages])
    }
}
/// The relation must own the open part and all of its backing storage throughout prefetch.
pub unsafe fn sift_f2_prefetch_cols(
    rel: &HostRel,
    part: &CSiftPart,
    directory: &[CGranuleDesc],
    spans: &[[u32; 2]],
    want: Option<&[bool]>,
    want_tids: bool,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), 0u64, |out| {
            if want.is_some_and(|cols| cols.len() != usize::from(part.hdr().ncols)) {
                return Err(SiftError::invariant("wrong number of prefetch columns"));
            }
            *out = Prefetch { rel, part, directory, spans }.run(want, want_tids)?;
            Ok(())
        })
    }
}

fn selected_granules<'a>(directory: &'a [CGranuleDesc], spans: &'a [[u32; 2]]) -> impl Iterator<Item = u32> + 'a {
    spans
        .iter()
        .flat_map(|&[lo, hi]| lo..hi.min(directory.len() as u32))
        .filter(|&g| directory[g as usize].data_len != 0)
        .take(SIFT_PF_COLS_MAX_GRANULES)
}

#[test]
fn prefetch_skips_empty_granules_and_limits_the_batch() {
    let mut dir = [CGranuleDesc { data_len: 8, ..Default::default() }; 40];
    dir[1].data_len = 0;
    let spans = [[0, 3], [4, 3], [39, u32::MAX]];
    assert_eq!(selected_granules(&dir, &spans).collect::<Vec<_>>(), [0, 2, 39]);
    assert_eq!(selected_granules(&dir, &[[0, 40]]).count(), 32);
    assert_eq!(selected_granules(&[], &spans).next(), None);
}
