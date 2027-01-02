use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SiftColSelC, SiftColUnitC};
use crate::consts::MAX_HEAP_TUPLES_PER_PAGE;
use crate::core::unit::{keyed_get, keyed_walk_batch, keyed_walk_end};
use crate::core::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCKeyedWalkC};
#[cfg(feature = "testing")]
use crate::leaf::scan_visibility::paranoid_report;
use crate::leaf::scan_visibility::{BlockStream, hf_taken_add, vis_counters_call, vis_filter_page_try, vis_stream_try};
use crate::scan::unit::{ScanUnit, col_hf_filter_page_impl};
use crate::scan::{COL_MARK_ROW_PRICE, ColUnit, SIFT_BLK_PAGES, SIFT_CKEYED_BATCH, jitter, sift_col_marks_note};
use sift_abi::bits::{bit_set, bit_test};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_col_am::filter::filter_extract_block;
use sift_host::SiftError;
use sift_pg_core::sys::root::filter::{SiftFilter, SiftFilterSB};
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_paranoid: bool;
    static mut sift_col_vet_offsets: i64;
}
fn keyed_walk_offs(w: &SiftCKeyedWalkC, row: u32, n: u32, offs: &mut [u16]) -> Result<(), SiftError> {
    let mut prev = 0u32;
    // SAFETY: the walk holds `oleft` bytes of offsets.
    let packed = unsafe { crate::guard::opt_slice(w.op, w.oleft as usize) };
    for k in 0..n {
        let o = keyed_get(packed, u64::from(row + k) * u64::from(w.bwo), w.bwo);
        if o >= MAX_HEAP_TUPLES_PER_PAGE || (k > 0 && o <= prev) {
            return Err(SiftError::corrupt_index("keyed unit offset order is corrupted"));
        }
        offs[k as usize] = (o + 1) as u16;
        prev = o;
    }
    Ok(())
}
fn sel_next(bits: &[u64], from: u32) -> u32 {
    let nw = bits.len() as u32;
    let mut w = from >> 6;
    if w >= nw {
        return nw * 64;
    }
    let mut m = bits[w as usize] & (!0u64 << (from & 63));
    while m == 0 {
        w += 1;
        if w >= nw {
            return nw * 64;
        }
        m = bits[w as usize];
    }
    w * 64 + m.trailing_zeros()
}
/// Narrows the selection to the rows whose address the filter holds, and says whether any is left.
pub(crate) fn filter_tids_pg_try(
    unit: &SiftColUnitC,
    filter: &SiftFilter,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let cur = r.cu_mut();
        let mut bits =
            crate::common::row_mask(crate::guard::opt_slice_mut(sel.bits, sel.nwords as usize), sel.n as usize)?;
        let blocks = crate::guard::opt_slice(filter.sb, filter.nsb.max(0) as usize);
        let rows = crate::guard::opt_slice(filter.row, filter.nrow.max(0) as usize);
        let find = |sb| blocks.binary_search_by_key(&sb, |b| b.sb).ok().map(|i| &blocks[i]);
        let mut out = vec![0; bits.len()];
        let mut offs = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
        let mut current = None;
        let mut load = |fs: &SiftFilterSB, pg: usize, offs: &mut [[u64; SIFT_OFFMASK_WORDS]]| {
            let b = pg / SIFT_BLK_PAGES;
            if current != Some((fs.sb, b)) {
                filter_extract_block(&fs.pages, &fs.lossy, fs.row, rows, b, SIFT_BLK_PAGES, offs);
                current = Some((fs.sb, b));
            }
        };
        let mut select_page =
            |cur: &ColUnit<'_>, fs: &SiftFilterSB, pg: usize, p: u32, soff: u32| -> Result<(), SiftError> {
                let rowstart = cur.v.rowstart();
                let lo = rowstart[p as usize];
                let hi = rowstart[p as usize + 1];
                let lossy = ((fs.lossy[pg / 64] >> (pg & 63)) & 1) != 0;
                let mut um = [0u64; SIFT_OFFMASK_WORDS];
                if !lossy {
                    load(fs, pg, &mut offs);
                    cur.v.page_offmask_at(p, soff, &mut um)?;
                }
                let po = &offs[pg % SIFT_BLK_PAGES];
                if lossy {
                    for r in lo..hi {
                        if bit_test(&bits, r as usize) {
                            bit_set(&mut out, r as usize);
                        }
                    }
                } else {
                    let mut pos = 0u32;
                    for w in 0..SIFT_OFFMASK_WORDS {
                        let mut m = um[w];
                        let pm = po[w];
                        while m != 0 {
                            let b = m.trailing_zeros();
                            m &= m - 1;
                            let r = lo + pos;
                            pos += 1;
                            if r < hi && ((pm >> b) & 1) != 0 && bit_test(&bits, r as usize) {
                                bit_set(&mut out, r as usize);
                            }
                        }
                    }
                }
                Ok(())
            };
        if cur.v.keyed() {
            let mut w = cur.v.keyed_walk_begin()?;
            let mut blks = [0u32; SIFT_CKEYED_BATCH as usize];
            let mut rows = [0u32; SIFT_CKEYED_BATCH as usize];
            let mut cnts = [0u32; SIFT_CKEYED_BATCH as usize];
            let mut sbcur = u32::MAX;
            let mut fs = None;
            let mut koff = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
            loop {
                let nb = keyed_walk_batch(&mut w, &mut blks, &mut rows, &mut cnts)?;
                if nb == 0 {
                    break;
                }
                for i in 0..(nb as usize) {
                    let blk = blks[i];
                    let row = rows[i];
                    let n = cnts[i];
                    let pg = (blk as usize) % SIFT_SB_PAGES;
                    let sb = blk / (SIFT_SB_PAGES as u32);
                    if sb != sbcur {
                        sbcur = sb;
                        fs = find(sb);
                    }
                    let Some(fs) = fs else { continue };
                    if ((fs.pages[pg / 64] >> (pg & 63)) & 1) == 0 {
                        continue;
                    }
                    if ((fs.lossy[pg / 64] >> (pg & 63)) & 1) != 0 {
                        for r in row..(row + n) {
                            if bit_test(&bits, r as usize) {
                                bit_set(&mut out, r as usize);
                            }
                        }
                        continue;
                    }
                    load(fs, pg, &mut offs);
                    keyed_walk_offs(&w, row, n, &mut koff)?;
                    let po = &offs[pg % SIFT_BLK_PAGES];
                    for k in 0..n {
                        let o = usize::from(koff[k as usize] - 1);
                        if ((po[o / 64] >> (o & 63)) & 1) != 0 && bit_test(&bits, (row + k) as usize) {
                            bit_set(&mut out, (row + k) as usize);
                        }
                    }
                }
            }
            keyed_walk_end(&w)?;
        } else if let Some(fs) = find(cur.sb) {
            let npages = cur.v.npages();
            let pagemask = cur.v.pagemask();
            if cur.sparse == 0 {
                cur.sparse = 1;
                for p in 0..npages {
                    if cur.v.page_sparse_len(p) > 0 {
                        cur.sparse = 2;
                        break;
                    }
                }
            }
            if cur.sparse != 2 {
                let mut before = 0u32;
                for wd in 0..SIFT_PAGEMASK_WORDS {
                    let pm = pagemask[wd];
                    let mut m = pm & fs.pages[wd];
                    while m != 0 {
                        let bit = m.trailing_zeros();
                        m &= m - 1;
                        let p = before + (pm & ((1u64 << bit) - 1)).count_ones();
                        select_page(cur, fs, wd * 64 + bit as usize, p, 0)?;
                    }
                    before += pm.count_ones();
                }
            } else {
                let mut wd = 0usize;
                let mut left = pagemask[0];
                let mut soff = 0u32;
                for p in 0..npages {
                    while left == 0 {
                        wd += 1;
                        left = pagemask[wd];
                    }
                    let bit = left.trailing_zeros();
                    left &= left - 1;
                    let pg = wd * 64 + bit as usize;
                    if ((fs.pages[pg / 64] >> (pg & 63)) & 1) != 0 {
                        select_page(cur, fs, pg, p, soff)?;
                    }
                    soff += cur.v.page_sparse_len(p);
                }
            }
        }

        bits.copy_from_slice(&out);
        sel.count = bits.iter().map(|word| word.count_ones()).sum();
        Ok(sel.count > 0)
    }
}
#[derive(Clone, Copy)]
struct VetCursor<'a, 'u> {
    cu: &'a ColUnit<'u>,
    bits: &'a [u64],
    av: Option<&'a [u64]>,
    r: u32,
    p: u32,
    lo: u32,
    hi: u32,
    blk: u32,
}
impl SiftColSourceC {
    fn visibility_callbacks(&mut self) -> &crate::scan::SiftColVisibilityC {
        if self.flags & crate::scan::COLO_TABLE == 0 {
            self.visibility.arg = core::ptr::from_mut(&mut self.vis).cast();
        }
        &self.visibility
    }
    pub(in crate::scan) fn visible_mask(
        &mut self,
        sb: u32,
        mask: &mut crate::seg::pagg_super::PageMask,
    ) -> Result<(), SiftError> {
        // SAFETY: the source retains the visibility callbacks until close.
        crate::scan::vis_sb_mask_try(self.visibility_callbacks(), sb, mask)
    }
}
impl VetCursor<'_, '_> {
    fn walk(
        mut self,
        src: &mut SiftColSourceC,
        hf: bool,
        mut visit: impl FnMut(&Self, &mut SiftColSourceC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if !hf && !src.visibility.stream.is_null() {
            for _ in 0..7 {
                if !self.next()? {
                    return Ok(());
                }
                visit(&self, src)?;
            }
            let mut ahead = self;
            if !self.next()? {
                return Ok(());
            }
            // SAFETY: ahead stays in this frame until the stop call, including on visit errors.
            {
                vis_stream_try(src.visibility_callbacks(), Some(&mut ahead), self.cu.v.keyed())?
            };
            let result = (|| loop {
                visit(&self, src)?;
                if !self.next()? {
                    break Ok(());
                }
            })();
            {
                vis_stream_try::<Self>(src.visibility_callbacks(), None, false)?
            };
            return result;
        }
        while self.next()? {
            visit(&self, src)?;
        }
        Ok(())
    }

    fn visible(&self, page: u32) -> bool {
        self.av.is_some_and(|words| words[page as usize / 64] & (1u64 << (page % 64)) != 0)
    }
    fn next(&mut self) -> Result<bool, SiftError> {
        let nw = self.bits.len() as u32;
        while self.r < nw * 64 {
            self.p = self.cu.v.row_page_from(self.p, self.r);
            let rowstart = self.cu.v.rowstart();
            self.lo = rowstart[self.p as usize];
            self.hi = rowstart[self.p as usize + 1];
            let blk = self.cu.v.page_block(self.cu.sb, self.p)?;
            self.blk = blk;
            let bit_idx = if self.cu.v.keyed() { self.p } else { blk & (SIFT_SB_PAGES as u32 - 1) };
            let allvis = self.visible(bit_idx);
            self.r = sel_next(self.bits, self.hi);
            #[cfg(feature = "testing")]
            let allvis = allvis && !unsafe { sift_test_col_paranoid };
            if !allvis {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl BlockStream for VetCursor<'_, '_> {
    fn next_block(&mut self) -> u32 {
        match self.next() {
            Ok(true) => self.blk,
            _ => u32::MAX,
        }
    }
}
impl ScanUnit<'_, '_> {
    pub(crate) fn vet(&mut self, sel_bits: &mut [u64]) -> Result<u32, SiftError> {
        let hf = self.hf_unit()?;
        let scnt: u32 = sel_bits.iter().map(|w| w.count_ones()).sum();
        let few = hf && !self.cu().lane && !self.cu().v.keyed() && !self.cu().av_ready && scnt <= 32;
        if few {
            self.allvisible_vm()?
        } else {
            self.allvisible()?
        }
        jitter();
        #[cfg(feature = "testing")]
        let paranoid = unsafe { sift_test_col_paranoid };
        #[cfg(not(feature = "testing"))]
        let paranoid = false;
        let unit_av = if !paranoid && !few { self.is_clean()? && self.pages_allvisible()? } else { false };
        if !paranoid && ((!few && unit_av) || (self.cu().v.keyed() && self.cu().avk.is_none())) {
            return Ok(scnt);
        }
        if !few && self.cu().marked {
            let source = self.src();
            unsafe {
                sift_col_marks_note(source.storage(), source.hfgen, (f64::from(scnt) * COL_MARK_ROW_PRICE) as u64);
            }
        }
        self.cu_mut().v.load_keyed()?;
        if scnt >= self.cu().v.nrows() / 16 {
            self.cu().v.page_offsets_all()?;
        }
        let (src, cu) = self.parts_mut();
        let av = cu.visible_pages(few);
        let cursor = VetCursor { cu, bits: sel_bits, av, r: sel_next(sel_bits, 0), p: 0, lo: 0, hi: 0, blk: 0 };
        let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
        let mut clear_rows = Vec::new();
        let keyed = cu.v.keyed();
        cursor.walk(src, hf, |vcur, src| {
            let (lo, hi, p, blk) = (vcur.lo, vcur.hi, vcur.p, vcur.blk);
            let dense = !keyed && cu.v.page_sparse_len(p) == 0;
            if !dense {
                cu.v.page_offsets(p, &mut offs)?;
                #[cfg(feature = "testing")]
                unsafe {
                    sift_col_vet_offsets += i64::from(hi - lo);
                }
            }
            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
            let mut n = 0u64;
            let offsets = &offs;
            let selected = || {
                let mut q = sel_next(sel_bits, lo);
                core::iter::from_fn(move || {
                    if q >= hi {
                        return None;
                    }
                    let row = q;
                    q = sel_next(vcur.bits, row + 1);
                    let off = if dense { row - lo + 1 } else { u32::from(offsets[(row - lo) as usize]) };
                    Some((row, off))
                })
            };
            for (_, off) in selected() {
                bit_set(&mut offmask, (off - 1) as usize);
                n += 1;
            }
            src.cnt.rows_vetted += n;
            if hf && { col_hf_filter_page_impl(src, blk, &mut offmask)? } {
                src.cnt.rows_log += n;
                hf_taken_add(n as i64);
            } else {
                vis_filter_page_try(src.visibility_callbacks(), blk, &mut offmask)?;
            }
            for (q, off) in selected() {
                if !sift_abi::bits::bit_test(&offmask, (off - 1) as usize) {
                    #[cfg(feature = "testing")]
                    {
                        let bidx = if keyed { p } else { blk & (SIFT_SB_PAGES as u32 - 1) };
                        if unsafe { sift_test_col_paranoid } && vcur.visible(bidx) {
                            {
                                paranoid_report(src, cu, blk, off as u16)
                            };
                            continue;
                        }
                    }
                    clear_rows.push(q);
                }
            }
            Ok(())
        })?;
        if !src.visibility.counters.is_null() {
            let pages = vis_counters_call(src.visibility_callbacks());
            src.cnt.heap_pages += pages as u64;
        }
        for q in clear_rows {
            sel_bits[(q / 64) as usize] &= !(1u64 << (q % 64));
        }
        Ok(sel_bits.iter().map(|w| w.count_ones()).sum())
    }
}
pub fn vet_pg_try(unit: &SiftColUnitC, sel: &mut SiftColSelC) -> Result<bool, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let bits =
            &mut *crate::common::row_mask(crate::guard::opt_slice_mut(sel.bits, sel.nwords as usize), sel.n as usize)?;
        sel.count = r.vet(bits)?;
        Ok(sel.count > 0)
    }
}
