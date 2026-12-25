//! Heap-page-order matching document iterator (`SiftMatchIter`).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;

use crate::r3_bm25_ffi::eval_abi::{
    CIterCurs, CSiftFilter, CSiftFilterSB, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
    CSiftTidBridge, CSiftTidBridgeSB, SIFT_TIDPROBE_NO, r3_eval_andnot_cursor,
    r3_eval_call_next_range, r3_eval_cur_seek_eq, r3_eval_phrases_hold, r3_eval_posctx_bind_leaf,
    r3_eval_posctx_create, r3_eval_tidbridge_block_mask, r3_eval_tidbridge_probe_tid,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_live_mask;
use crate::r3_bm25_ffi::seg_abi::{
    CSiftAttrBlock, CSiftDocChunk, SIFT_ATTR_MAXCOLS, SIFT_BLK_PAGES, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, SIFT_SIMD_ALIGN, pc64, r3_seg_cur_seek,
    r3_seg_sr_release, sift_block_sb, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{
    seg_docs_rs, seg_sb_dirty_rs, sift_rs_r3_seg_attr_excludes, sift_rs_r3_seg_attr_ncols,
    sift_seg_attr_page_mask,
};

use super::cursor::seg_cursor_rs;

///
/// # Safety
/// `it` must be valid.
pub unsafe extern "C" fn iter_filter_sb(it: *const CSiftMatchIter) -> *const CSiftFilterSB {
    // SAFETY: `it` and `(*it).plan` are valid.
    unsafe {
        let f = (*(*it).plan).filter;
        if f.is_null() {
            ptr::null()
        } else {
            (*f).sb.add((*it).flt_pos as usize)
        }
    }
}

/// Exported directly as `filter_page_mask`.
///
/// # Safety
/// `f`, `fs`, and `mask[SIFT_OFFMASK_WORDS]` must be valid.
pub unsafe extern "C" fn filter_page_mask(
    f: *const CSiftFilter,
    fs: *const CSiftFilterSB,
    page: c_int,
    mask: *mut u64,
) -> bool {
    let p = page as usize;
    let wd = p / 64;
    let bit = p & 63;
    // SAFETY: caller provides valid `f`, `fs`, and `mask`.
    unsafe {
        let fs_ref = &*fs;
        if ((fs_ref.pages[wd] >> bit) & 1) == 0 {
            return false;
        }
        if ((fs_ref.lossy[wd] >> bit) & 1) != 0 {
            return true;
        }
        let mut row = 0u32;
        for w in 0..wd {
            row += pc64(fs_ref.pages[w] & !fs_ref.lossy[w]);
        }
        row += pc64(fs_ref.pages[wd] & !fs_ref.lossy[wd] & ((1u64 << bit) - 1));
        let frow = (*(*f).row.add((fs_ref.row + row) as usize)).as_ptr();
        for k in 0..SIFT_OFFMASK_WORDS {
            *mask.add(k) &= *frow.add(k);
        }
    }
    true
}

/// Exported directly as `sift_iter_ranges`.
///
/// # Safety
/// `it` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_ranges(
    it: *mut CSiftMatchIter,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    arg: *mut c_void,
) {
    // SAFETY: caller provides valid `it`.
    unsafe {
        (*it).next_range = next;
        (*it).range_arg = arg;
        (*it).sb_end = (*it).next_sb;
    }
}

/// Exported directly as `sift_iter_end`.
///
/// # Safety
/// `it` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_end(it: *mut CSiftMatchIter) {
    // SAFETY: caller provides valid `it` and `plan`.
    unsafe {
        let p = &*(*it).plan;
        for s in 0..(p.nsegs as usize) {
            r3_seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
    }
}

unsafe fn mask_or(
    pages: *mut u64,
    om: *mut [u64; SIFT_OFFMASK_WORDS],
    page: usize,
    mask: &[u64; SIFT_OFFMASK_WORDS],
) {
    // SAFETY: `pages` and `om` cover `SIFT_SB_PAGES`.
    unsafe {
        let wd = page / 64;
        let bit = 1u64 << (page & 63);
        let dst = (*om.add(page)).as_mut_ptr();
        if (*pages.add(wd) & bit) == 0 {
            ptr::write_bytes(dst, 0, SIFT_OFFMASK_WORDS);
            *pages.add(wd) |= bit;
        }
        for (k, &v) in mask.iter().enumerate() {
            *dst.add(k) |= v;
        }
    }
}

struct BridgeMask {
    bridge: *const CSiftTidBridge,
    sb: *const CSiftTidBridgeSB,
    block: c_int,
    offsets: [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
}

unsafe fn iter_merge(
    it: &mut CSiftMatchIter,
    s: usize,
    g: &SiftGrp,
    sure: bool,
    mut bridge: Option<&mut BridgeMask>,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `it.plan`, `seg`, and `g` are valid.
    unsafe {
        let p = &*it.plan;
        let seg = *p.seg.add(s);
        let dirty =
            ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid, err)?;
        let pos = !sure && p.npleaf > 0;
        let decided = !sure && !it.som.is_null() && (p.segheap.is_null() || !*p.segheap.add(s));
        let fs = iter_filter_sb(it);
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        let mut attr = [core::mem::zeroed::<CSiftAttrBlock>(); SIFT_ATTR_MAXCOLS];
        let mut ncols = 0;
        if p.nattrs > 0 {
            status_ok(sift_rs_r3_seg_attr_ncols(seg, &raw mut ncols, err))?;
        }
        let mut cur_block = -1i32;
        if ncols > 0 {
            let mut excl = false;
            status_ok(sift_rs_r3_seg_attr_excludes(
                seg,
                g.gid,
                p.attrs,
                p.nattrs,
                &raw mut excl,
                err,
            ))?;
            if excl {
                r3_seg_sr_release(&raw mut (*seg).sr);
                return Ok(());
            }
            seg_docs_rs(&mut *seg, g.gid, &mut dc, err)?;
        }
        if pos {
            let ic = &*it.curs.add(s);
            for k in 0..(p.npleaf as usize) {
                let lf = *p.pleaf.add(k);
                let pc = *(*ic.leafpc.add(lf as usize));
                status_ok(r3_eval_posctx_bind_leaf(it.pos, lf, pc, g.gid, err))?;
            }
        }
        let mut off = g.off;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            let pages = g.pages[wd];
            let selected = if let Some(ref b) = bridge {
                pages & (*b.sb).page_mask[wd]
            } else {
                pages
            };
            let mut page_data = off;
            let mut m = selected;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                let page = wd * 64 + bit;
                let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                let mut unknown = [0u64; SIFT_OFFMASK_WORDS];
                if bridge.is_some() {
                    page_data =
                        off.add((pc64(pages & ((1u64 << bit) - 1)) as usize) * (g.w as usize));
                }
                ptr::copy_nonoverlapping(page_data, mask.as_mut_ptr().cast(), g.w as usize);
                if let Some(ref mut b) = bridge {
                    let blk = (page / SIFT_BLK_PAGES) as c_int;
                    let in_blk = page % SIFT_BLK_PAGES;
                    if b.block != blk {
                        b.block = blk;
                        r3_eval_tidbridge_block_mask(b.bridge, b.sb, blk, b.offsets.as_mut_ptr());
                    }
                    for (k, mw) in mask.iter_mut().enumerate() {
                        *mw &= b.offsets[in_blk][k];
                    }
                }
                if !fs.is_null()
                    && !filter_page_mask(p.filter, fs, page as c_int, mask.as_mut_ptr())
                {
                    page_data = page_data.add(g.w as usize);
                    m &= m - 1;
                    continue;
                }
                if dirty {
                    let mut left = 0;
                    status_ok(sift_rs_r3_seg_live_mask(
                        seg,
                        g.gid,
                        page as c_int,
                        mask.as_mut_ptr(),
                        &raw mut left,
                        err,
                    ))?;
                }
                if ncols > 0 {
                    let b = (page / SIFT_BLK_PAGES) as i32;
                    if b != cur_block {
                        for t in 0..(p.nattrs as usize) {
                            let col = (*p.attrs.add(t)).col;
                            if col < ncols {
                                crate::r3_bm25_ffi::count::grouped::load_seg_attr_col(
                                    seg,
                                    &dc,
                                    b,
                                    col,
                                    &mut attr[col as usize],
                                    err,
                                )?;
                            }
                        }
                        cur_block = b;
                    }
                }
                for t in 0..(p.nattrs as usize) {
                    let at = p.attrs.add(t);
                    let ab = if (*at).col < ncols {
                        &raw const attr[(*at).col as usize]
                    } else {
                        ptr::null()
                    };
                    sift_seg_attr_page_mask(
                        ab,
                        (page % SIFT_BLK_PAGES) as c_int,
                        at,
                        mask.as_mut_ptr(),
                        unknown.as_mut_ptr(),
                    );
                }
                if pos {
                    for (k, mw) in mask.iter_mut().enumerate() {
                        let mut bits = *mw;
                        while bits != 0 {
                            let low = bits & bits.wrapping_neg();
                            let o = k * 64 + bits.trailing_zeros() as usize;
                            let mut ok = false;
                            status_ok(r3_eval_phrases_hold(
                                it.pos,
                                s as c_int,
                                page as c_int,
                                o as c_int,
                                &raw mut ok,
                                err,
                            ))?;
                            if !ok {
                                *mw &= !low;
                            }
                            bits &= bits - 1;
                        }
                    }
                }
                if mask.iter().any(|&v| v != 0) {
                    if sure {
                        mask_or(it.spages.as_mut_ptr(), it.som, page, &mask);
                    } else {
                        if p.nphr > 0 && *p.segheap.add(s) {
                            it.heap[wd] |= 1u64 << (page & 63);
                        }
                        mask_or(it.pages.as_mut_ptr(), it.om, page, &mask);
                        if decided {
                            mask_or(it.spages.as_mut_ptr(), it.som, page, &mask);
                        }
                        if !it.aom.is_null() {
                            for k in 0..SIFT_OFFMASK_WORDS {
                                mask[k] &= !unknown[k];
                            }
                            mask_or(it.apages.as_mut_ptr(), it.aom, page, &mask);
                        }
                    }
                }
                page_data = page_data.add(g.w as usize);
                m &= m - 1;
            }
            off = if bridge.is_some() {
                off.add((pc64(pages) as usize) * (g.w as usize))
            } else {
                page_data
            };
        }
        r3_seg_sr_release(&raw mut (*seg).sr);
    }
    Ok(())
}

unsafe fn iter_start_at(it: &mut CSiftMatchIter, sb: u32) {
    it.next_sb = sb;
    // SAFETY: `it.plan` and `mhit` are valid.
    unsafe {
        let p = &*it.plan;
        while it.mpos < p.nmhit
            && sift_block_sb(sift_key_block((*p.mhit.add(it.mpos as usize)).key)) < sb
        {
            it.mpos += 1;
        }
    }
}

unsafe fn iter_filter_seek(it: &mut CSiftMatchIter, sb: u32) -> bool {
    // SAFETY: `it.plan` and `filter` are valid.
    unsafe {
        let f = &*(*it.plan).filter;
        let mut lo = it.flt_pos;
        let mut step = 1i64;
        if lo < f.nsb && (*f.sb.add(lo as usize)).sb < sb {
            while lo + step < f.nsb && (*f.sb.add((lo + step) as usize)).sb < sb {
                lo += step;
                step <<= 1;
            }
            let mut hi = (lo + step).min(f.nsb);
            lo += 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if (*f.sb.add(mid as usize)).sb < sb {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        it.flt_pos = lo;
        lo < f.nsb
    }
}

pub(crate) unsafe fn iter_find_sb_rs(
    it: &mut CSiftMatchIter,
    sbp: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `it.plan` and cursor arrays are valid.
    unsafe {
        loop {
            let mut sb = u32::MAX;
            if let Some(nr_cb) = it.next_range
                && it.next_sb >= it.sb_end
            {
                let mut lo = 0u32;
                let mut hi = 0u32;
                let mut ok = false;
                status_ok(r3_eval_call_next_range(
                    nr_cb,
                    it.range_arg,
                    &raw mut lo,
                    &raw mut hi,
                    &raw mut ok,
                    err,
                ))?;
                if !ok {
                    return Ok(false);
                }
                iter_start_at(it, lo);
                it.sb_end = hi;
            }
            let p = &*it.plan;
            let bridge = p.bridge;
            if !bridge.is_null() {
                let br = &*bridge;
                while it.bridge_pos < br.nsbs
                    && (*br.sbs.add(it.bridge_pos as usize)).sb < it.next_sb
                {
                    it.bridge_pos += 1;
                }
                if it.bridge_pos == br.nsbs {
                    return Ok(false);
                }
                let bsb = (*br.sbs.add(it.bridge_pos as usize)).sb;
                if bsb >= it.sb_end {
                    it.next_sb = it.sb_end;
                    continue;
                }
                iter_start_at(it, bsb);
            }
            for s in 0..(p.nsegs as usize) {
                let r = *it.root.add(s);
                let g = if r.is_null() {
                    ptr::null()
                } else {
                    let mut gp: *const SiftGrp = ptr::null();
                    status_ok(r3_seg_cur_seek(r, it.next_sb, &raw mut gp, err))?;
                    gp
                };
                *it.grp.add(s) = g;
                if !g.is_null() && (*g).gid < sb {
                    sb = (*g).gid;
                }
            }
            if it.mpos < p.nmhit {
                sb = sb.min(sift_block_sb(sift_key_block(
                    (*p.mhit.add(it.mpos as usize)).key,
                )));
            }
            if sb >= it.sb_end {
                if it.next_range.is_none() {
                    return Ok(false);
                }
                it.next_sb = it.sb_end;
                continue;
            }
            if !bridge.is_null() && (*(*bridge).sbs.add(it.bridge_pos as usize)).sb != sb {
                it.next_sb = sb;
                continue;
            }
            if !p.filter.is_null() {
                if !iter_filter_seek(it, sb) {
                    return Ok(false);
                }
                let fsb = (*(*p.filter).sb.add(it.flt_pos as usize)).sb;
                if fsb != sb {
                    iter_start_at(it, fsb);
                    continue;
                }
            }
            check_interrupts(err)?;
            *sbp = sb;
            return Ok(true);
        }
    }
}

fn iter_next_page(it: &CSiftMatchIter) -> usize {
    let start_wd = (it.page as usize) / 64;
    for wd in start_wd..SIFT_PAGEMASK_WORDS {
        let mask = if wd == start_wd {
            !0u64 << ((it.page as usize) & 63)
        } else {
            !0u64
        };
        let m = it.pages[wd] & mask;
        if m != 0 {
            return wd * 64 + m.trailing_zeros() as usize;
        }
    }
    SIFT_SB_PAGES
}

pub(crate) unsafe fn iter_begin_rs(
    plan: *mut CSiftPlan,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftMatchIter, SiftStatus> {
    // SAFETY: `plan` is valid.
    unsafe {
        let p = &mut *plan;
        status_ok(crate::r3_bm25_ffi::tail::sift_rs_r3_plan_widen(
            plan,
            f32::NEG_INFINITY,
            err,
        ))?;
        let cx = p.mcxt;
        let raw =
            crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftMatchIter>(cx, 1, true, false, err)?;
        let it = &mut *raw;
        it.plan = plan;
        it.zero = zero;
        let ns = (p.nsegs.max(1)) as usize;
        it.root =
            crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(cx, ns, true, false, err)?;
        it.grp =
            crate::r3_bm25_ffi::host::host_alloc_typed::<*const SiftGrp>(cx, ns, true, false, err)?;
        it.om = crate::r3_bm25_ffi::host::host_alloc_aligned_typed::<u64>(
            cx,
            SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
            SIFT_SIMD_ALIGN,
            false,
            err,
        )?
        .cast();
        if p.nattrs > 0 {
            it.aom = crate::r3_bm25_ffi::host::host_alloc_typed::<u64>(
                cx,
                SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
                false,
                false,
                err,
            )?
            .cast();
        }
        it.page = SIFT_SB_PAGES as c_int;
        it.sb_end = u32::MAX;
        if p.nphr > 0 {
            status_ok(r3_eval_posctx_create(plan, &raw mut it.pos, err))?;
            it.curs =
                crate::r3_bm25_ffi::host::host_alloc_typed::<CIterCurs>(cx, ns, true, false, err)?;
        }
        if p.heap {
            it.som = crate::r3_bm25_ffi::host::host_alloc_aligned_typed::<u64>(
                cx,
                SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
                SIFT_SIMD_ALIGN,
                false,
                err,
            )?
            .cast();
            it.sure = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
                cx, ns, true, false, err,
            )?;
        }
        status_ok(crate::r3_bm25_ffi::eval::sift_rs_r3_plan_prefetch_blobs(
            plan, err,
        ))?;
        for s in 0..(p.nsegs as usize) {
            let ic = if !it.curs.is_null() {
                let mut lpc: *mut c_void = ptr::null_mut();
                status_ok(r3_host_alloc(
                    cx,
                    (p.nleaves.max(1) as usize) * size_of::<*mut *mut c_void>(),
                    true,
                    false,
                    &raw mut lpc,
                    err,
                ))?;
                (*it.curs.add(s)).leafpc = lpc.cast();
                (*it.curs.add(s)).pos = it.pos;
                it.curs.add(s).cast_const()
            } else {
                ptr::null()
            };
            let mut rc = seg_cursor_rs(p, s, p.root, ptr::null_mut(), ic, cx, err)?;
            if !rc.is_null() && zero {
                let scored =
                    seg_cursor_rs(p, s, p.score_root, ptr::null_mut(), ptr::null(), cx, err)?;
                if !scored.is_null() {
                    let mut an: *mut c_void = ptr::null_mut();
                    status_ok(r3_eval_andnot_cursor(
                        ptr::null_mut(),
                        cx,
                        rc,
                        scored,
                        &raw mut an,
                        err,
                    ))?;
                    rc = an;
                }
            }
            *it.root.add(s) = rc;
            if !it.sure.is_null() && !p.sure.is_null() && *p.segheap.add(s) {
                *it.sure.add(s) =
                    seg_cursor_rs(p, s, p.sure, ptr::null_mut(), ptr::null(), cx, err)?;
            }
            r3_seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
        Ok(raw.cast())
    }
}

pub(crate) unsafe fn iter_next_rs(
    it: &mut CSiftMatchIter,
    out: &mut CSiftPageMatch,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `it` and `it.plan` are valid.
    unsafe {
        let mut page = iter_next_page(it);
        if page == SIFT_SB_PAGES {
            let mut loaded_sb = false;
            let mut sb = 0u32;
            while iter_find_sb_rs(it, &mut sb, err)? {
                let p = &mut *it.plan;
                let mut bmask = if !p.bridge.is_null() {
                    Some(BridgeMask {
                        bridge: p.bridge,
                        sb: (*p.bridge).sbs.add(it.bridge_pos as usize),
                        block: -1,
                        offsets: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
                    })
                } else {
                    None
                };
                it.pages.fill(0);
                it.heap.fill(0);
                it.spages.fill(0);
                it.apages.fill(0);
                for s in 0..(p.nsegs as usize) {
                    let g = *it.grp.add(s);
                    if !g.is_null() && (*g).gid == sb {
                        let sg = if !it.sure.is_null() && !(*it.sure.add(s)).is_null() {
                            let mut sgp: *const SiftGrp = ptr::null();
                            status_ok(r3_eval_cur_seek_eq(*it.sure.add(s), sb, &raw mut sgp, err))?;
                            sgp
                        } else {
                            ptr::null()
                        };
                        iter_merge(it, s, &*g, false, bmask.as_mut(), err)?;
                        if !sg.is_null() {
                            iter_merge(it, s, &*sg, true, bmask.as_mut(), err)?;
                        }
                    }
                }
                // Merge write-buffer hits for this superblock
                let p = &mut *it.plan;
                while it.mpos < p.nmhit {
                    let h = &*p.mhit.add(it.mpos as usize);
                    if sift_block_sb(sift_key_block(h.key)) != sb {
                        break;
                    }
                    it.mpos += 1;
                    if (it.zero && h.score > 0.0)
                        || (!p.bridge.is_null()
                            && r3_eval_tidbridge_probe_tid(p.bridge, h.key) == SIFT_TIDPROBE_NO)
                    {
                        continue;
                    }
                    let pg = (sift_key_block(h.key) as usize) & (SIFT_SB_PAGES - 1);
                    let off = (h.key & 0xFFFF) as usize - 1;
                    let wd = pg / 64;
                    let pbit = 1u64 << (pg & 63);
                    if (it.pages[wd] & pbit) == 0 {
                        ptr::write_bytes((*it.om.add(pg)).as_mut_ptr(), 0, SIFT_OFFMASK_WORDS);
                        it.pages[wd] |= pbit;
                    }
                    (*it.om.add(pg))[off / 64] |= 1u64 << (off & 63);
                    if h.needs_heap {
                        it.heap[wd] |= pbit;
                    }
                }
                it.next_sb = sb + 1;
                p.stats.sb_scanned += 1;
                if it.pages.iter().any(|&v| v != 0) {
                    it.sb = sb;
                    it.page = 0;
                    loaded_sb = true;
                    break;
                }
            }
            if !loaded_sb {
                return Ok(false);
            }
            page = iter_next_page(it);
        }
        out.blk = (it.sb << SIFT_SB_SHIFT) | (page as u32);
        out.offmask = *it.om.add(page);
        out.sure = [0; SIFT_OFFMASK_WORDS];
        out.attr_sure = [0; SIFT_OFFMASK_WORDS];
        if ((it.apages[page / 64] >> (page & 63)) & 1) != 0 {
            out.attr_sure = *it.aom.add(page);
        }
        out.recheck = ((it.heap[page / 64] >> (page & 63)) & 1) != 0;
        if out.recheck && ((it.spages[page / 64] >> (page & 63)) & 1) != 0 {
            out.sure = *it.som.add(page);
            let mut undecided = 0u64;
            for k in 0..SIFT_OFFMASK_WORDS {
                undecided |= out.offmask[k] & !out.sure[k];
            }
            out.recheck = undecided != 0;
        }
        it.page = (page + 1) as c_int;
        Ok(true)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_iter_begin(
    plan: *mut CSiftPlan,
    zero: bool,
    out: *mut *mut CSiftMatchIter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `iter_begin_rs`.
    unsafe {
        match iter_begin_rs(plan, zero, err) {
            Ok(it) => {
                *out = it;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_iter_find_sb(
    it: *mut CSiftMatchIter,
    sbp: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `iter_find_sb_rs`.
    unsafe {
        let mut sb = 0u32;
        match iter_find_sb_rs(&mut *it, &mut sb, err) {
            Ok(ok) => {
                if ok {
                    *sbp = sb;
                }
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_iter_next(
    it: *mut CSiftMatchIter,
    out: *mut CSiftPageMatch,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `iter_next_rs`.
    unsafe {
        match iter_next_rs(&mut *it, &mut *out, err) {
            Ok(ok) => {
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
