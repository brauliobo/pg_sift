use crate::abi::ws::{SiftColSelC, SiftColUnitC};
use crate::col::pg_prim::sift_cpg_palloc;
use crate::common::host_out;
use crate::consts::MAX_HEAP_TUPLES_PER_PAGE;
use crate::core::unit::{
    sift_rs_cunit_keyed_load, sift_rs_cunit_keyed_walk_batch, sift_rs_cunit_keyed_walk_begin,
    sift_rs_cunit_keyed_walk_end, sift_rs_cunit_page_offsets, sift_rs_cunit_page_offsets_all,
};
use crate::core::unit_read::{
    sift_cunit_page_sparse_len, sift_cunit_row_page_from, sift_rs_cunit_page_block, sift_rs_cunit_page_offmask_at,
};
use crate::core::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCKeyedWalkC};
#[cfg(feature = "testing")]
use crate::leaf::scan_visibility::paranoid_report;
use crate::leaf::scan_visibility::{hf_taken_add, vis_counters_call, vis_filter_page_try, vis_stream_try};
use crate::scan::source::ops::sift_col_sel_count;
use crate::scan::unit::{ScanUnit, col_hf_filter_page_impl};
use crate::scan::{
    COL_MARK_ROW_PRICE, ColUnitC, SIFT_BLK_PAGES, SIFT_CKEYED_BATCH, bit_set, bit_test, jitter, sift_col_marks_note,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::filter::{SiftFilter, SiftFilterSB, sift_filter_block, sift_filter_sb};
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_paranoid: bool;
    static mut sift_col_vet_offsets: i64;
}
fn ckeyed_get(p: *const u8, left: u64, bit: u64, bits: u32) -> u32 {
    if bits == 0 {
        return 0;
    }
    let byte = (bit >> 3) as usize;
    let sh = (bit & 7) as u32;
    let mut w = 0u64;
    let rem = (left as usize).saturating_sub(byte).min(8);
    for i in 0..rem {
        w |= u64::from(unsafe { *p.add(byte + i) }) << (8 * i);
    }
    let mask = if bits == 32 { u64::from(u32::MAX) } else { (1u64 << bits) - 1 };
    ((w >> sh) & mask) as u32
}
fn keyed_walk_offs(w: &SiftCKeyedWalkC, row: u32, n: u32, offs: &mut [u16]) -> Result<(), SiftError> {
    let mut prev = 0u32;
    for k in 0..n {
        let o = ckeyed_get(w.op, w.oleft, u64::from(row + k) * u64::from(w.bwo), w.bwo);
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
pub(crate) unsafe fn filter_tids_pg_try(
    unit: *const SiftColUnitC,
    filter_p: *const SiftFilter,
    sel: *mut SiftColSelC,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut r = ScanUnit::from_unit(unit);
            let (src, cur) = r.parts_mut();
            let sr = &mut *sel;
            let filter = filter_p.cast::<SiftFilter>();
            let mut fs = if cur.v.keyed { ptr::null() } else { sift_filter_sb(filter, cur.sb) };
            let arena = src.arena;
            let nw = sr.nwords as usize;
            let out_raw = host_out(ptr::null_mut(), |output, err| {
                sift_cpg_palloc(arena, nw.max(1) * size_of::<u64>(), true, output, err)
            })?;
            let out = out_raw.cast::<u64>();
            let mut offs = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
            let mut curblk = -1i32;
            let select_page = |cur: &ColUnitC,
                               fs: *const SiftFilterSB,
                               pg: usize,
                               p: u32,
                               soff: u32,
                               offs: &mut [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
                               curblk: &mut i32|
             -> Result<(), SiftError> {
                let lo = *cur.v.rowstart.add(p as usize);
                let hi = *cur.v.rowstart.add(p as usize + 1);
                let lossy = (((*fs).lossy[pg / 64] >> (pg & 63)) & 1) != 0;
                let mut um = [0u64; SIFT_OFFMASK_WORDS];
                if !lossy {
                    let b = (pg / SIFT_BLK_PAGES) as i32;
                    if *curblk != b {
                        *curblk = b;
                        sift_filter_block(filter, fs, b, offs.as_mut_ptr());
                    }
                    sift_rs_cunit_page_offmask_at(&cur.v, p, soff, um.as_mut_ptr())?;
                }
                let po = &offs[pg % SIFT_BLK_PAGES];
                if lossy {
                    for r in lo..hi {
                        if bit_test(sr.bits, r) {
                            bit_set(out, r);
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
                            if r < hi && ((pm >> b) & 1) != 0 && bit_test(sr.bits, r) {
                                bit_set(out, r);
                            }
                        }
                    }
                }
                Ok(())
            };
            if cur.v.keyed {
                let mut w: SiftCKeyedWalkC = FromZeros::new_zeroed();
                (host_result!(sift_rs_cunit_keyed_walk_begin(&cur.v, &raw mut w)))?;
                let mut w = w;
                let mut blks = [0u32; SIFT_CKEYED_BATCH as usize];
                let mut rows = [0u32; SIFT_CKEYED_BATCH as usize];
                let mut cnts = [0u32; SIFT_CKEYED_BATCH as usize];
                let mut sbcur = u32::MAX;
                let mut koff = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
                loop {
                    let nb = host_out(0u32, |output, err| {
                        sift_rs_cunit_keyed_walk_batch(
                            &mut w,
                            blks.as_mut_ptr(),
                            rows.as_mut_ptr(),
                            cnts.as_mut_ptr(),
                            output,
                            err,
                        )
                    })?;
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
                            fs = sift_filter_sb(filter, sb);
                            curblk = -1;
                        }
                        if fs.is_null() || (((*fs).pages[pg / 64] >> (pg & 63)) & 1) == 0 {
                            continue;
                        }
                        if (((*fs).lossy[pg / 64] >> (pg & 63)) & 1) != 0 {
                            for r in row..(row + n) {
                                if bit_test(sr.bits, r) {
                                    bit_set(out, r);
                                }
                            }
                            continue;
                        }
                        let b = (pg / SIFT_BLK_PAGES) as i32;
                        if curblk != b {
                            curblk = b;
                            sift_filter_block(filter, fs, b, offs.as_mut_ptr());
                        }
                        keyed_walk_offs(&w, row, n, &mut koff)?;
                        let po = &offs[pg % SIFT_BLK_PAGES];
                        for k in 0..n {
                            let o = usize::from(koff[k as usize] - 1);
                            if ((po[o / 64] >> (o & 63)) & 1) != 0 && bit_test(sr.bits, row + k) {
                                bit_set(out, row + k);
                            }
                        }
                    }
                }
                (host_result!(sift_rs_cunit_keyed_walk_end(&w)))?;
            } else if !fs.is_null() {
                if cur.sparse == 0 {
                    cur.sparse = 1;
                    for p in 0..cur.v.npages {
                        if sift_cunit_page_sparse_len(&cur.v, p) > 0 {
                            cur.sparse = 2;
                            break;
                        }
                    }
                }
                if cur.sparse != 2 {
                    let mut before = 0u32;
                    for wd in 0..SIFT_PAGEMASK_WORDS {
                        let pm = cur.v.pagemask[wd];
                        let mut m = pm & (*fs).pages[wd];
                        while m != 0 {
                            let bit = m.trailing_zeros();
                            m &= m - 1;
                            let p = before + (pm & ((1u64 << bit) - 1)).count_ones();
                            select_page(cur, fs, wd * 64 + bit as usize, p, 0, &mut offs, &mut curblk)?;
                        }
                        before += pm.count_ones();
                    }
                } else {
                    let mut wd = 0usize;
                    let mut left = cur.v.pagemask[0];
                    let mut soff = 0u32;
                    for p in 0..cur.v.npages {
                        while left == 0 {
                            wd += 1;
                            left = cur.v.pagemask[wd];
                        }
                        let bit = left.trailing_zeros();
                        left &= left - 1;
                        let pg = wd * 64 + bit as usize;
                        if (((*fs).pages[pg / 64] >> (pg & 63)) & 1) != 0 {
                            select_page(cur, fs, pg, p, soff, &mut offs, &mut curblk)?;
                        }
                        soff += sift_cunit_page_sparse_len(&cur.v, p);
                    }
                }
            }

            sift_pg_base::guard::copy_opt(out, sr.bits, nw);
            *out_b = sift_col_sel_count(sel) > 0;

            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
struct VetCursor<'a> {
    cu: &'a ColUnitC,
    bits: &'a [u64],
    av: *const u64,
    r: u32,
    p: u32,
    lo: u32,
    hi: u32,
    blk: u32,
}
impl VetCursor<'_> {
    fn next(&mut self) -> Result<bool, SiftError> {
        let nw = self.bits.len() as u32;
        while self.r < nw * 64 {
            self.p = unsafe { sift_cunit_row_page_from(&self.cu.v, self.p, self.r) };
            self.lo = unsafe { *self.cu.v.rowstart.add(self.p as usize) };
            self.hi = unsafe { *self.cu.v.rowstart.add(self.p as usize + 1) };
            let blk = host_out(0u32, |output, err| unsafe {
                sift_rs_cunit_page_block(&self.cu.v, self.cu.sb, self.p, output, err)
            })?;
            self.blk = blk;
            let bit_idx = if self.cu.v.keyed { self.p } else { blk & (SIFT_SB_PAGES as u32 - 1) };
            let allvis = !self.av.is_null() && unsafe { bit_test(self.av, bit_idx) };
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
unsafe extern "C" fn vet_stream_next(arg: *mut c_void) -> u32 {
    let c = unsafe { &mut *arg.cast::<VetCursor<'_>>() };
    match c.next() {
        Ok(true) => c.blk,
        _ => u32::MAX,
    }
}
impl ScanUnit<'_> {
    pub(crate) fn vet(&mut self, sel_bits: &mut [u64]) -> Result<u32, SiftError> {
        let hf = self.hf_unit()?;
        let scnt: u32 = sel_bits.iter().map(|w| w.count_ones()).sum();
        let few = hf && !self.cu().lane && !self.cu().v.keyed && !self.cu().av_ready && scnt <= 32;
        let av = if few { self.allvisible_vm()? } else { self.allvisible()? };
        jitter();
        #[cfg(feature = "testing")]
        let paranoid = unsafe { sift_test_col_paranoid };
        #[cfg(not(feature = "testing"))]
        let paranoid = false;
        let unit_av = if !paranoid && !few { self.is_clean()? && self.pages_allvisible()? } else { false };
        if !paranoid && ((!few && unit_av) || (self.cu().v.keyed && av.is_null())) {
            return Ok(scnt);
        }
        if !few && self.cu().marked {
            let source = self.src();
            unsafe {
                sift_col_marks_note(
                    source.storage().as_ptr(),
                    source.hfgen,
                    (f64::from(scnt) * COL_MARK_ROW_PRICE) as u64,
                );
            }
        }
        unsafe {
            host_result!(sift_rs_cunit_keyed_load(&self.cu().v))?;
            if scnt >= self.cu().v.nrows / 16 {
                sift_rs_cunit_page_offsets_all(&self.cu().v)?;
            }
        }
        let (src, cu) = self.parts_mut();
        let mut vcur = VetCursor { cu, bits: sel_bits, av, r: sel_next(sel_bits, 0), p: 0, lo: 0, hi: 0, blk: 0 };
        let mut ahead = VetCursor { cu, bits: sel_bits, av, r: vcur.r, p: 0, lo: 0, hi: 0, blk: 0 };
        let mut npages = 0i32;
        let mut streamed = false;
        let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
        let mut clear_rows = Vec::new();
        let vis_stream_some = !src.visibility.stream.is_null();
        let keyed = cu.v.keyed;
        loop {
            if !streamed {
                ahead.r = vcur.r;
                ahead.p = vcur.p;
                ahead.lo = vcur.lo;
                ahead.hi = vcur.hi;
                ahead.blk = vcur.blk;
            }
            if !vcur.next()? {
                break;
            }
            let (lo, hi, p, blk) = (vcur.lo, vcur.hi, vcur.p, vcur.blk);
            npages += 1;
            if npages == 8 && !hf && vis_stream_some {
                unsafe { vis_stream_try(&src.visibility, Some(vet_stream_next), (&raw mut ahead).cast(), keyed)? };
                streamed = true;
            }
            let dense = !keyed && sift_cunit_page_sparse_len(&cu.v, p) == 0;
            if !dense {
                unsafe { sift_rs_cunit_page_offsets(&cu.v, p, offs.as_mut_ptr())? };
                #[cfg(feature = "testing")]
                unsafe {
                    sift_col_vet_offsets += i64::from(hi - lo);
                }
            }
            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
            let mut n = 0u64;
            let mut q = sel_next(sel_bits, lo);
            loop {
                if q >= hi {
                    break;
                }
                let off = if dense { q - lo + 1 } else { u32::from(offs[(q - lo) as usize]) };
                unsafe { bit_set(offmask.as_mut_ptr(), off - 1) };
                n += 1;
                q = sel_next(sel_bits, q + 1);
            }
            src.cnt.rows_vetted += n;
            let mut left = 0;
            let hf_ok =
                if hf { unsafe { col_hf_filter_page_impl(src, blk, offmask.as_mut_ptr(), &mut left)? } } else { false };
            if hf_ok {
                src.cnt.rows_log += n;
                hf_taken_add(n as i64);
            } else {
                unsafe { vis_filter_page_try(&src.visibility, blk, offmask.as_mut_ptr())? };
            }
            let mut q = sel_next(sel_bits, lo);
            loop {
                if q >= hi {
                    break;
                }
                let off = if dense { q - lo + 1 } else { u32::from(offs[(q - lo) as usize]) };
                if !unsafe { bit_test(offmask.as_ptr(), off - 1) } {
                    #[cfg(feature = "testing")]
                    {
                        let bidx = if keyed { p } else { blk & (SIFT_SB_PAGES as u32 - 1) };
                        if unsafe { sift_test_col_paranoid } && !av.is_null() && unsafe { bit_test(av, bidx) } {
                            unsafe { paranoid_report(src, cu, blk, off as u16) };
                            q = sel_next(sel_bits, q + 1);
                            continue;
                        }
                    }
                    clear_rows.push(q);
                }
                q = sel_next(sel_bits, q + 1);
            }
        }
        if streamed {
            unsafe { vis_stream_try(&src.visibility, None, ptr::null_mut(), false)? };
        }
        if !src.visibility.counters.is_null() {
            let mut pages = 0i64;
            unsafe { vis_counters_call(&src.visibility, &mut pages) };
            src.cnt.heap_pages += pages as u64;
        }
        for q in clear_rows {
            sel_bits[(q / 64) as usize] &= !(1u64 << (q % 64));
        }
        Ok(sel_bits.iter().map(|w| w.count_ones()).sum())
    }
}
pub(crate) unsafe fn vet_pg_try(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let bits = opt_slice_mut((*sel).bits, (*sel).nwords as usize);
        crate::guard::run_ffi(err, || {
            let cnt = r.vet(bits)?;
            (*sel).count = cnt;
            *out_b = cnt > 0;
            Ok(())
        })
    }
}
