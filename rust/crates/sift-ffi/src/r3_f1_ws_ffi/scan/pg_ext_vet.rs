//! Direct Rust implementations of `r3_c_filter_tids_pg_try` and `r3_c_vet_pg_try`
//! (replacing `f1_pg_scan_ext.c` TID filtering and visibility vetting loops).

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip2_f1::unit::{
    sift_rs_cunit_keyed_load, sift_rs_cunit_keyed_walk_batch, sift_rs_cunit_keyed_walk_begin,
    sift_rs_cunit_keyed_walk_end, sift_rs_cunit_page_offsets, sift_rs_cunit_page_offsets_all,
};
use crate::flip2_f1::unit_read::{
    sift_cunit_page_sparse_len, sift_cunit_row_page_from, sift_rs_cunit_page_block,
    sift_rs_cunit_page_offmask_at,
};
use crate::flip2_f1::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCKeyedWalkC};
use crate::flip7_core_root::filter::{SiftFilter, SiftFilterSB, sift_filter_block, sift_filter_sb};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::sift_cpg_palloc;
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC};
use crate::r3_f1_ws_ffi::scan::pg_ext_rs::cs_ptr;
use crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_count;
use crate::r3_f1_ws_ffi::scan::unit::seg::{
    sift_rs_col_hf_filter_page, sift_rs_col_hf_unit, sift_rs_col_unit_allvisible,
    sift_rs_unit_allvisible, sift_rs_unit_allvisible_vm,
};
use crate::r3_f1_ws_ffi::scan::{
    COL_MARK_ROW_PRICE, CS_OFF_ARENA, CS_OFF_CNT, CS_OFF_HFLOG, CS_OFF_INDEX, CS_OFF_VISIBILITY,
    ColUnitC, SIFT_BLK_PAGES, SIFT_CKEYED_BATCH, SiftColCountersFullC, SiftColVisibilityC,
    bit_clear, bit_set, bit_test, r3_c_col_marks_note, r3_c_jitter,
};

const MAX_HEAP_TUPLES_PER_PAGE: usize = 291;

unsafe extern "C" {
    fn r3_c_hf_taken_add(delta: i64);
    fn r3_c_vis_filter_page_try(
        v: *const SiftColVisibilityC,
        blk: u32,
        om: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn r3_c_vis_stream_try(
        v: *const SiftColVisibilityC,
        next: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
        nextarg: *mut c_void,
        whole: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn r3_c_vis_counters_call(v: *const SiftColVisibilityC, hp: *mut i64);
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_paranoid: bool;
    static mut sift_col_vet_offsets: i64;
    fn r3_c_paranoid_report(src: *mut c_void, cu: *const ColUnitC, blk: u32, off: u16);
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
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((w >> sh) & mask) as u32
}

fn keyed_walk_offs(
    w: &SiftCKeyedWalkC,
    row: u32,
    n: u32,
    offs: &mut [u16],
) -> Result<(), SiftError> {
    let mut prev = 0u32;
    for k in 0..n {
        let o = ckeyed_get(w.op, w.oleft, u64::from(row + k) * u64::from(w.bwo), w.bwo);
        if o >= MAX_HEAP_TUPLES_PER_PAGE as u32 || (k > 0 && o <= prev) {
            return Err(SiftError::CorruptIndex {
                msg: "keyed unit offset order is corrupted".into(),
                detail: String::new(),
            });
        }
        offs[k as usize] = (o + 1) as u16;
        prev = o;
    }
    Ok(())
}

fn sel_next(bits: *const u64, nw: u32, from: u32) -> u32 {
    let mut w = from >> 6;
    if w >= nw {
        return nw * 64;
    }
    let mut m = unsafe { *bits.add(w as usize) } & (!0u64 << (from & 63));
    while m == 0 {
        w += 1;
        if w >= nw {
            return nw * 64;
        }
        m = unsafe { *bits.add(w as usize) };
    }
    w * 64 + m.trailing_zeros()
}

/// Direct Rust replacement for `r3_c_filter_tids_pg_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_filter_tids_pg_try(
    cu: *mut ColUnitC,
    filter_p: *const c_void,
    sel: *mut SiftColSelC,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (cur, sr) = unsafe { (&mut *cu, &mut *sel) };
        let filter = filter_p.cast::<SiftFilter>();
        let mut fs = if cur.v.keyed {
            ptr::null()
        } else {
            unsafe { sift_filter_sb(filter, cur.sb) }
        };
        let arena = unsafe { *cs_ptr::<*mut HostMemCtx>(cur.src, CS_OFF_ARENA) };
        let nw = sr.nwords as usize;
        let mut out_raw = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_palloc(arena, nw.max(1) * size_of::<u64>(), true, &mut out_raw, eb)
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
            let lo = unsafe { *cur.v.rowstart.add(p as usize) };
            let hi = unsafe { *cur.v.rowstart.add(p as usize + 1) };
            let lossy = unsafe { ((*fs).lossy[pg / 64] >> (pg & 63)) & 1 } != 0;
            let mut um = [0u64; SIFT_OFFMASK_WORDS];
            if !lossy {
                let b = (pg / SIFT_BLK_PAGES) as i32;
                if *curblk != b {
                    *curblk = b;
                    unsafe { sift_filter_block(filter, fs, b, offs.as_mut_ptr()) };
                }
                host_try(|eb| unsafe {
                    sift_rs_cunit_page_offmask_at(&cur.v, p, soff, um.as_mut_ptr(), eb)
                })?;
            }
            let po = &offs[pg % SIFT_BLK_PAGES];
            if lossy {
                for r in lo..hi {
                    if unsafe { bit_test(sr.bits, r) } {
                        unsafe { bit_set(out, r) };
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
                        if r < hi && ((pm >> b) & 1) != 0 && unsafe { bit_test(sr.bits, r) } {
                            unsafe { bit_set(out, r) };
                        }
                    }
                }
            }
            Ok(())
        };
        if cur.v.keyed {
            let mut w = MaybeUninit::<SiftCKeyedWalkC>::zeroed();
            host_try(|eb| unsafe { sift_rs_cunit_keyed_walk_begin(&cur.v, w.as_mut_ptr(), eb) })?;
            let mut w = unsafe { w.assume_init() };
            let mut blks = [0u32; SIFT_CKEYED_BATCH];
            let mut rows = [0u32; SIFT_CKEYED_BATCH];
            let mut cnts = [0u32; SIFT_CKEYED_BATCH];
            let mut sbcur = u32::MAX;
            let mut koff = [0u16; MAX_HEAP_TUPLES_PER_PAGE];
            loop {
                let mut nb = 0u32;
                host_try(|eb| unsafe {
                    sift_rs_cunit_keyed_walk_batch(
                        &mut w,
                        blks.as_mut_ptr(),
                        rows.as_mut_ptr(),
                        cnts.as_mut_ptr(),
                        &mut nb,
                        eb,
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
                        fs = unsafe { sift_filter_sb(filter, sb) };
                        curblk = -1;
                    }
                    if fs.is_null() || unsafe { ((*fs).pages[pg / 64] >> (pg & 63)) & 1 } == 0 {
                        continue;
                    }
                    if unsafe { ((*fs).lossy[pg / 64] >> (pg & 63)) & 1 } != 0 {
                        for r in row..(row + n) {
                            if unsafe { bit_test(sr.bits, r) } {
                                unsafe { bit_set(out, r) };
                            }
                        }
                        continue;
                    }
                    let b = (pg / SIFT_BLK_PAGES) as i32;
                    if curblk != b {
                        curblk = b;
                        unsafe { sift_filter_block(filter, fs, b, offs.as_mut_ptr()) };
                    }
                    keyed_walk_offs(&w, row, n, &mut koff)?;
                    let po = &offs[pg % SIFT_BLK_PAGES];
                    for k in 0..n {
                        let o = usize::from(koff[k as usize] - 1);
                        if ((po[o / 64] >> (o & 63)) & 1) != 0
                            && unsafe { bit_test(sr.bits, row + k) }
                        {
                            unsafe { bit_set(out, row + k) };
                        }
                    }
                }
            }
            host_try(|eb| unsafe { sift_rs_cunit_keyed_walk_end(&w, eb) })?;
        } else if !fs.is_null() {
            if cur.sparse == 0 {
                cur.sparse = 1;
                for p in 0..cur.v.npages {
                    if unsafe { sift_cunit_page_sparse_len(&cur.v, p) } > 0 {
                        cur.sparse = 2;
                        break;
                    }
                }
            }
            if cur.sparse != 2 {
                let mut before = 0u32;
                for wd in 0..SIFT_PAGEMASK_WORDS {
                    let pm = cur.v.pagemask[wd];
                    let mut m = pm & unsafe { (*fs).pages[wd] };
                    while m != 0 {
                        let bit = m.trailing_zeros();
                        m &= m - 1;
                        let p = before + (pm & ((1u64 << bit) - 1)).count_ones();
                        select_page(
                            cur,
                            fs,
                            wd * 64 + bit as usize,
                            p,
                            0,
                            &mut offs,
                            &mut curblk,
                        )?;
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
                    if unsafe { ((*fs).pages[pg / 64] >> (pg & 63)) & 1 } != 0 {
                        select_page(cur, fs, pg, p, soff, &mut offs, &mut curblk)?;
                    }
                    soff += unsafe { sift_cunit_page_sparse_len(&cur.v, p) };
                }
            }
        }
        unsafe {
            ptr::copy_nonoverlapping(out, sr.bits, nw);
            *out_b = sift_col_sel_count(sel) > 0;
        }
        Ok(())
    })
}

struct VetCursor {
    cu: *const ColUnitC,
    sel: *const SiftColSelC,
    av: *const u64,
    r: u32,
    p: u32,
    lo: u32,
    hi: u32,
    blk: u32,
}

impl VetCursor {
    fn next(&mut self) -> Result<bool, SiftError> {
        let (cu, sr) = unsafe { (&*self.cu, &*self.sel) };
        while self.r < sr.nwords * 64 {
            self.p = unsafe { sift_cunit_row_page_from(&cu.v, self.p, self.r) };
            self.lo = unsafe { *cu.v.rowstart.add(self.p as usize) };
            self.hi = unsafe { *cu.v.rowstart.add(self.p as usize + 1) };
            let mut blk = 0u32;
            host_try(|eb| unsafe { sift_rs_cunit_page_block(&cu.v, cu.sb, self.p, &mut blk, eb) })?;
            self.blk = blk;
            let bit_idx = if cu.v.keyed {
                self.p
            } else {
                blk & (SIFT_SB_PAGES as u32 - 1)
            };
            #[allow(unused_mut)]
            let mut allvis = !self.av.is_null() && unsafe { bit_test(self.av, bit_idx) };
            self.r = sel_next(sr.bits, sr.nwords, self.hi);
            #[cfg(feature = "testing")]
            if allvis && unsafe { sift_test_col_paranoid } {
                allvis = false;
            }
            if !allvis {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

unsafe extern "C" fn vet_stream_next(arg: *mut c_void) -> u32 {
    let c = unsafe { &mut *arg.cast::<VetCursor>() };
    match c.next() {
        Ok(true) => c.blk,
        _ => u32::MAX,
    }
}

/// Direct Rust replacement for `r3_c_vet_pg_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_vet_pg_try(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cu = unsafe { (*unit).priv_ptr.cast::<ColUnitC>() };
        let cur = unsafe { &mut *cu };
        let src = cur.src;
        let vis = unsafe { &*cs_ptr::<SiftColVisibilityC>(src, CS_OFF_VISIBILITY) };
        let mut hf = false;
        host_try(|eb| unsafe { sift_rs_col_hf_unit(src, cu, &mut hf, eb) })?;
        let scnt = unsafe { sift_col_sel_count(sel) };
        let few = hf && !cur.lane && !cur.v.keyed && !cur.av_ready && scnt <= 32;
        let mut av: *const u64 = ptr::null();
        if few {
            host_try(|eb| unsafe { sift_rs_unit_allvisible_vm(cu, &mut av, eb) })?;
        } else {
            host_try(|eb| unsafe { sift_rs_unit_allvisible(cu, &mut av, eb) })?;
        }
        unsafe { r3_c_jitter() };
        #[cfg(feature = "testing")]
        let paranoid = unsafe { sift_test_col_paranoid };
        #[cfg(not(feature = "testing"))]
        let paranoid = false;
        let mut unit_av = false;
        if !paranoid && !few {
            host_try(|eb| unsafe { sift_rs_col_unit_allvisible(unit, &mut unit_av, eb) })?;
        }
        if !paranoid && ((!few && unit_av) || (cur.v.keyed && av.is_null())) {
            unsafe { *out_b = sift_col_sel_count(sel) > 0 };
            return Ok(());
        }
        if !few && cur.marked {
            let index = unsafe { *cs_ptr::<*mut c_void>(src, CS_OFF_INDEX) };
            let hflog = unsafe { *cs_ptr::<*const u64>(src, CS_OFF_HFLOG) };
            let hf_gen = unsafe { *hflog };
            unsafe {
                r3_c_col_marks_note(
                    index,
                    hf_gen,
                    (f64::from(sift_col_sel_count(sel)) * COL_MARK_ROW_PRICE) as u64,
                );
            }
        }
        host_try(|eb| unsafe { sift_rs_cunit_keyed_load(&cur.v, eb) })?;
        if unsafe { sift_col_sel_count(sel) } >= cur.v.nrows / 16 {
            host_try(|eb| unsafe { sift_rs_cunit_page_offsets_all(&cur.v, eb) })?;
        }
        let sr = unsafe { &mut *sel };
        let mut vcur = VetCursor {
            cu,
            sel,
            av,
            r: sel_next(sr.bits, sr.nwords, 0),
            p: 0,
            lo: 0,
            hi: 0,
            blk: 0,
        };
        let mut ahead = VetCursor {
            cu,
            sel,
            av,
            r: vcur.r,
            p: 0,
            lo: 0,
            hi: 0,
            blk: 0,
        };
        let mut npages = 0i32;
        let mut streamed = false;
        let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE];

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
            if npages == 8 && !hf && !vis.stream.is_null() {
                host_try(|eb| unsafe {
                    r3_c_vis_stream_try(
                        vis,
                        Some(vet_stream_next),
                        (&raw mut ahead).cast(),
                        cur.v.keyed,
                        eb,
                    )
                })?;
                streamed = true;
            }
            let dense = !cur.v.keyed && unsafe { sift_cunit_page_sparse_len(&cur.v, p) } == 0;
            if !dense {
                host_try(|eb| unsafe {
                    sift_rs_cunit_page_offsets(&cur.v, p, offs.as_mut_ptr(), eb)
                })?;
                #[cfg(feature = "testing")]
                unsafe {
                    sift_col_vet_offsets += i64::from(hi - lo);
                }
            }
            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
            let mut n = 0u64;
            let mut q = sel_next(sr.bits, sr.nwords, lo);
            while q < hi {
                let off = if dense {
                    q - lo + 1
                } else {
                    u32::from(offs[(q - lo) as usize])
                };
                unsafe { bit_set(offmask.as_mut_ptr(), off - 1) };
                n += 1;
                q = sel_next(sr.bits, sr.nwords, q + 1);
            }
            let cnt = unsafe { &mut *cs_ptr::<SiftColCountersFullC>(src, CS_OFF_CNT) };
            cnt.rows_vetted += n;
            let mut hf_ok = false;
            if hf {
                let mut left = 0i32;
                host_try(|eb| unsafe {
                    sift_rs_col_hf_filter_page(
                        src,
                        blk,
                        offmask.as_mut_ptr(),
                        &mut left,
                        &mut hf_ok,
                        eb,
                    )
                })?;
            }
            if hf_ok {
                cnt.rows_log += n;
                unsafe { r3_c_hf_taken_add(n as i64) };
            } else {
                host_try(|eb| unsafe {
                    r3_c_vis_filter_page_try(vis, blk, offmask.as_mut_ptr(), eb)
                })?;
            }
            let mut q = sel_next(sr.bits, sr.nwords, lo);
            while q < hi {
                let off = if dense {
                    q - lo + 1
                } else {
                    u32::from(offs[(q - lo) as usize])
                };
                if !unsafe { bit_test(offmask.as_ptr(), off - 1) } {
                    #[cfg(feature = "testing")]
                    {
                        let bidx = if cur.v.keyed {
                            p
                        } else {
                            blk & (SIFT_SB_PAGES as u32 - 1)
                        };
                        if unsafe { sift_test_col_paranoid }
                            && !av.is_null()
                            && unsafe { bit_test(av, bidx) }
                        {
                            unsafe { r3_c_paranoid_report(src, cu, blk, off as u16) };
                            q = sel_next(sr.bits, sr.nwords, q + 1);
                            continue;
                        }
                    }
                    unsafe { bit_clear(sr.bits, q) };
                }
                q = sel_next(sr.bits, sr.nwords, q + 1);
            }
        }
        if streamed {
            host_try(|eb| unsafe { r3_c_vis_stream_try(vis, None, ptr::null_mut(), false, eb) })?;
        }
        if !vis.counters.is_null() {
            let mut pages = 0i64;
            unsafe { r3_c_vis_counters_call(vis, &mut pages) };
            unsafe {
                (*cs_ptr::<SiftColCountersFullC>(src, CS_OFF_CNT)).heap_pages += pages as u64;
            }
        }
        unsafe { *out_b = sift_col_sel_count(sel) > 0 };
        Ok(())
    })
}
