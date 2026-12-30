use super::cursor::seg_cursor_rs;
use crate::eval_abi::{
    CIterCurs, CSiftFilter, CSiftFilterSB, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
    CSiftTidBridge, CSiftTidBridgeSB, SIFT_TIDPROBE_NO, eval_andnot_cursor, eval_call_next_range,
    eval_cur_seek_eq, eval_phrases_hold, eval_posctx_bind_leaf, eval_posctx_create,
    eval_tidbridge_block_mask, eval_tidbridge_probe_tid,
};
use crate::host::{alloc_aligned, alloc_typed, check_interrupts_err, res_out_to_status};
use crate::liveness::seg_live_mask_rs;
use crate::seg_abi::{
    CSiftAttrBlock, CSiftDocChunk, SIFT_ATTR_MAXCOLS, SIFT_BLK_PAGES, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, SIFT_SIMD_ALIGN, pc64, seg_cur_seek,
    seg_sr_release, sift_block_sb, sift_key_block,
};
use crate::segment::{
    seg_docs_rs, seg_sb_dirty_rs, sift_rs_r3_seg_attr_excludes, sift_rs_r3_seg_attr_ncols,
    sift_seg_attr_page_mask,
};
use crate::views::{Bm25PlanView, FilterView};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub unsafe fn iter_filter_sb(it: *const CSiftMatchIter) -> *const CSiftFilterSB {
    // SAFETY: caller guarantees `it` and its `plan` are valid.
    unsafe {
        let it = &*it;
        let Some(fv) = FilterView::from_raw((&*it.plan).filter) else {
            return ptr::null();
        };
        fv.sbs
            .get(it.flt_pos as usize)
            .map_or(ptr::null(), ptr::from_ref)
    }
}
pub unsafe fn filter_page_mask(
    f: *const CSiftFilter,
    fs_ref: &CSiftFilterSB,
    page: c_int,
    mask: *mut u64,
) -> bool {
    // SAFETY: caller guarantees `f` and `mask` (at least `SIFT_OFFMASK_WORDS` u64s) are valid.
    unsafe {
        let Some(fv) = FilterView::from_raw(f) else {
            return false;
        };
        let mask_ref = &mut *mask.cast::<[u64; SIFT_OFFMASK_WORDS]>();
        fv.apply_page_mask(fs_ref, page as usize, mask_ref)
    }
}
pub unsafe extern "C" fn sift_iter_ranges(
    it: *mut CSiftMatchIter,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    arg: *mut c_void,
) {
    unsafe {
        let it = &mut *it;
        it.next_range = next;
        it.range_arg = arg;
        it.sb_end = it.next_sb;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_end(it: *mut CSiftMatchIter) {
    // SAFETY: caller guarantees `it` and its `plan` and segment list are valid.
    unsafe {
        let pv = Bm25PlanView::from_ref(&*(&*it).plan);
        for &segment in pv.segs {
            seg_sr_release(&raw mut (&mut *segment).sr);
        }
    }
}
fn mask_or(
    pages: &mut [u64; SIFT_PAGEMASK_WORDS],
    om: &mut [[u64; SIFT_OFFMASK_WORDS]],
    page: usize,
    mask: &[u64; SIFT_OFFMASK_WORDS],
) {
    let bit = 1u64 << (page & 63);
    let Some(word) = pages.get_mut(page / 64) else {
        return;
    };
    let Some(dst) = om.get_mut(page) else {
        return;
    };
    if *word & bit == 0 {
        *dst = *mask;
        *word |= bit;
    } else {
        for (slot, &bits) in dst.iter_mut().zip(mask) {
            *slot |= bits;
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
) -> Result<(), SiftError> {
    unsafe {
        let p = &*it.plan;
        let ns = p.nsegs.max(0) as usize;
        let seg = opt_slice(p.seg, ns)[s];
        let seg_flags = (&*seg).entry.flags;
        let dirty = (seg_flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid)?;
        let pos = !sure && p.npleaf > 0;
        let segheap_s = !p.segheap.is_null() && opt_slice(p.segheap, ns)[s];
        let decided = !sure && !it.som.is_null() && !segheap_s;
        let fs = iter_filter_sb(it);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let mut attr = [<CSiftAttrBlock as FromZeros>::new_zeroed(); SIFT_ATTR_MAXCOLS];
        let mut ncols = 0;
        if p.nattrs > 0 {
            host_result!(sift_rs_r3_seg_attr_ncols(seg, &raw mut ncols))?;
        }
        let mut cur_block = -1i32;
        if ncols > 0 {
            let mut excl = false;
            host_result!(sift_rs_r3_seg_attr_excludes(
                seg,
                g.gid,
                p.attrs,
                p.nattrs,
                &raw mut excl
            ))?;
            if excl {
                seg_sr_release(&raw mut (&mut *seg).sr);
                return Ok(());
            }
            seg_docs_rs(&mut *seg, g.gid, &mut dc)?;
        }
        if pos {
            let ic = &opt_slice(it.curs, ns)[s];
            let leafpc = opt_slice(ic.leafpc, p.nleaves.max(1) as usize);
            for &lf in opt_slice(p.pleaf, p.npleaf as usize) {
                let pc = *leafpc[lf as usize];
                host_result!(eval_posctx_bind_leaf(it.pos, lf, pc.cast(), g.gid))?;
            }
        }
        let attrs_sl = opt_slice(p.attrs, p.nattrs.max(0) as usize);
        let mut off = g.off;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            let pages = g.pages[wd];
            let selected = if let Some(ref b) = bridge {
                pages & (&*b.sb).page_mask[wd]
            } else {
                pages
            };
            let (mut page_data, mut m) = (off, selected);
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                let page = wd * 64 + bit;
                let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                let mut unknown = [0u64; SIFT_OFFMASK_WORDS];
                if bridge.is_some() {
                    page_data =
                        off.add((pc64(pages & ((1u64 << bit) - 1)) as usize) * (g.w as usize));
                }
                sift_pg_base::guard::copy_opt(page_data, mask.as_mut_ptr().cast(), g.w as usize);
                if let Some(ref mut b) = bridge {
                    let blk = (page / SIFT_BLK_PAGES) as i32;
                    let in_blk = page % SIFT_BLK_PAGES;
                    if b.block != blk {
                        b.block = blk;
                        eval_tidbridge_block_mask(b.bridge, b.sb, blk, b.offsets.as_mut_ptr());
                    }
                    for (k, mw) in mask.iter_mut().enumerate() {
                        *mw &= b.offsets[in_blk][k];
                    }
                }
                if !fs.is_null()
                    && !filter_page_mask(p.filter, &*fs, page as i32, mask.as_mut_ptr())
                {
                    page_data = page_data.add(g.w as usize);
                    m &= m - 1;
                    continue;
                }
                if dirty {
                    let _ = seg_live_mask_rs(&mut *seg, g.gid, page as i32, mask.as_mut_ptr())?;
                }
                if ncols > 0 {
                    let b = (page / SIFT_BLK_PAGES) as i32;
                    if b != cur_block {
                        for at in attrs_sl {
                            if at.col < ncols {
                                crate::count::grouped::load_seg_attr_col(
                                    &mut *seg,
                                    &dc,
                                    b,
                                    at.col,
                                    &mut attr[at.col as usize],
                                )?;
                            }
                        }
                        cur_block = b;
                    }
                }
                for at in attrs_sl {
                    let ab = if at.col < ncols {
                        &raw const attr[at.col as usize]
                    } else {
                        ptr::null()
                    };
                    sift_seg_attr_page_mask(
                        ab,
                        (page % SIFT_BLK_PAGES) as i32,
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
                            let ok = eval_phrases_hold(it.pos, s as i32, page as i32, o as i32);
                            if !ok {
                                *mw &= !low;
                            }
                            bits &= bits - 1;
                        }
                    }
                }
                if mask.iter().any(|&v| v != 0) {
                    if sure {
                        mask_or(
                            &mut it.spages,
                            opt_slice_mut(it.som, SIFT_SB_PAGES),
                            page,
                            &mask,
                        );
                    } else {
                        if p.nphr > 0 && segheap_s {
                            it.heap[wd] |= 1u64 << (page & 63);
                        }
                        mask_or(
                            &mut it.pages,
                            opt_slice_mut(it.om, SIFT_SB_PAGES),
                            page,
                            &mask,
                        );
                        if decided {
                            mask_or(
                                &mut it.spages,
                                opt_slice_mut(it.som, SIFT_SB_PAGES),
                                page,
                                &mask,
                            );
                        }
                        if !it.aom.is_null() {
                            for k in 0..SIFT_OFFMASK_WORDS {
                                mask[k] &= !unknown[k];
                            }
                            mask_or(
                                &mut it.apages,
                                opt_slice_mut(it.aom, SIFT_SB_PAGES),
                                page,
                                &mask,
                            );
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
        seg_sr_release(&raw mut (&mut *seg).sr);
    }
    Ok(())
}
fn iter_start_at(it: &mut CSiftMatchIter, sb: u32) {
    it.next_sb = sb;
    unsafe {
        let p = &*it.plan;
        let mhits = opt_slice(p.mhit, p.nmhit.max(0) as usize);
        while (it.mpos as usize) < mhits.len()
            && sift_block_sb(sift_key_block(mhits[it.mpos as usize].key)) < sb
        {
            it.mpos += 1;
        }
    }
}
fn iter_filter_seek(it: &mut CSiftMatchIter, sb: u32) -> bool {
    unsafe {
        let f = &*(&*it.plan).filter;
        let sbs = opt_slice(f.sb, f.nsb.max(0) as usize);
        let (mut lo, mut step) = (it.flt_pos as usize, 1usize);
        if lo < sbs.len() && sbs[lo].sb < sb {
            while lo + step < sbs.len() && sbs[lo + step].sb < sb {
                lo += step;
                step <<= 1;
            }
            let hi = (lo + step).min(sbs.len());
            lo = sift_host::sort::partition_point_usize(lo + 1, hi, |mid| sbs[mid].sb < sb);
        }
        it.flt_pos = lo as i64;
        lo < sbs.len()
    }
}
pub(crate) unsafe fn iter_find_sb_rs(
    it: &mut CSiftMatchIter,
    sbp: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        loop {
            let mut sb = u32::MAX;
            if let Some(nr_cb) = it.next_range
                && it.next_sb >= it.sb_end
            {
                let (mut lo, mut hi) = (0u32, 0u32);
                let ok = eval_call_next_range(nr_cb, it.range_arg, &raw mut lo, &raw mut hi)?;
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
                let br_sbs = opt_slice(br.sbs, br.nsbs.max(0) as usize);
                while (it.bridge_pos as usize) < br_sbs.len()
                    && br_sbs[it.bridge_pos as usize].sb < it.next_sb
                {
                    it.bridge_pos += 1;
                }
                if (it.bridge_pos as usize) == br_sbs.len() {
                    return Ok(false);
                }
                let bsb = br_sbs[it.bridge_pos as usize].sb;
                if bsb >= it.sb_end {
                    it.next_sb = it.sb_end;
                    continue;
                }
                iter_start_at(it, bsb);
            }
            let ns = p.nsegs.max(0) as usize;
            let grps = opt_slice_mut(it.grp, ns);
            for (slot, &r) in grps.iter_mut().zip(opt_slice(it.root, ns).iter()) {
                let g = if r.is_null() {
                    ptr::null()
                } else {
                    seg_cur_seek(r, it.next_sb)
                };
                *slot = g;
                if !g.is_null() && (&*g).gid < sb {
                    sb = (&*g).gid;
                }
            }
            let mhits = opt_slice(p.mhit, p.nmhit.max(0) as usize);
            if (it.mpos as usize) < mhits.len() {
                sb = sb.min(sift_block_sb(sift_key_block(mhits[it.mpos as usize].key)));
            }
            if sb >= it.sb_end {
                if it.next_range.is_none() {
                    return Ok(false);
                }
                it.next_sb = it.sb_end;
                continue;
            }
            if !bridge.is_null() {
                let br = &*bridge;
                if opt_slice(br.sbs, br.nsbs.max(0) as usize)[it.bridge_pos as usize].sb != sb {
                    it.next_sb = sb;
                    continue;
                }
            }
            if !p.filter.is_null() {
                if !iter_filter_seek(it, sb) {
                    return Ok(false);
                }
                let flt = &*p.filter;
                let fsb = opt_slice(flt.sb, flt.nsb.max(0) as usize)[it.flt_pos as usize].sb;
                if fsb != sb {
                    iter_start_at(it, fsb);
                    continue;
                }
            }
            check_interrupts_err()?;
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
) -> Result<*mut CSiftMatchIter, SiftError> {
    unsafe {
        let p = &mut *plan;
        host_result!(crate::tail::sift_rs_r3_plan_widen(plan, f32::NEG_INFINITY))?;
        let cx = p.mcxt;
        let raw = alloc_typed::<CSiftMatchIter>(cx, 1, true, false)?;
        let it = &mut *raw;
        it.plan = plan;
        it.zero = zero;
        let ns = (p.nsegs.max(1)) as usize;
        let nsegs = p.nsegs.max(0) as usize;
        it.root = alloc_typed::<*mut c_void>(cx, ns, true, false)?;
        it.grp = alloc_typed::<*const SiftGrp>(cx, ns, true, false)?;
        it.om = alloc_aligned::<u64>(
            cx,
            SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
            SIFT_SIMD_ALIGN,
            false,
        )?
        .cast();
        if p.nattrs > 0 {
            it.aom =
                alloc_typed::<u64>(cx, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS, false, false)?.cast();
        }
        it.page = SIFT_SB_PAGES as i32;
        it.sb_end = u32::MAX;
        if p.nphr > 0 {
            it.pos = eval_posctx_create(plan);
            it.curs = alloc_typed::<CIterCurs>(cx, ns, true, false)?;
        }
        if p.heap {
            it.som = alloc_aligned::<u64>(
                cx,
                SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
                SIFT_SIMD_ALIGN,
                false,
            )?
            .cast();
            it.sure = alloc_typed::<*mut c_void>(cx, ns, true, false)?;
        }
        host_result!(crate::eval::sift_rs_r3_plan_prefetch_blobs(plan))?;
        let root_sl = opt_slice_mut(it.root, nsegs);
        let segs_sl = opt_slice(p.seg, nsegs);
        for s in 0..nsegs {
            let ic = if !it.curs.is_null() {
                let c_ref = &mut opt_slice_mut(it.curs, nsegs)[s];
                c_ref.leafpc =
                    alloc_typed::<*mut *mut c_void>(cx, p.nleaves.max(1) as usize, true, false)?;
                c_ref.pos = it.pos;
                c_ref as *const CIterCurs
            } else {
                ptr::null()
            };
            let mut rc = seg_cursor_rs(p, s, p.root, ptr::null_mut(), ic, cx)?;
            if !rc.is_null() && zero {
                let scored = seg_cursor_rs(p, s, p.score_root, ptr::null_mut(), ptr::null(), cx)?;
                if !scored.is_null() {
                    let mut an = ptr::null_mut();
                    host_result!(eval_andnot_cursor(
                        ptr::null_mut(),
                        cx,
                        rc,
                        scored,
                        &raw mut an
                    ))?;
                    rc = an;
                }
            }
            root_sl[s] = rc;
            if !it.sure.is_null() && !p.sure.is_null() && opt_slice(p.segheap, nsegs)[s] {
                opt_slice_mut(it.sure, nsegs)[s] =
                    seg_cursor_rs(p, s, p.sure, ptr::null_mut(), ptr::null(), cx)?;
            }
            seg_sr_release(&raw mut (&mut *segs_sl[s]).sr);
        }
        Ok(raw)
    }
}
pub(crate) unsafe fn iter_next_rs(
    it: &mut CSiftMatchIter,
    out: &mut CSiftPageMatch,
) -> Result<bool, SiftError> {
    unsafe {
        let mut page = iter_next_page(it);
        if page == SIFT_SB_PAGES {
            let (mut loaded_sb, mut sb) = (false, 0u32);
            while iter_find_sb_rs(it, &mut sb)? {
                let p = &mut *it.plan;
                let mut bmask = if !p.bridge.is_null() {
                    let br = &*p.bridge;
                    Some(BridgeMask {
                        bridge: p.bridge,
                        sb: &raw const opt_slice(br.sbs, br.nsbs.max(0) as usize)
                            [it.bridge_pos as usize],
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
                let nsegs = p.nsegs.max(0) as usize;
                for s in 0..nsegs {
                    let g = opt_slice(it.grp, nsegs)[s];
                    if !g.is_null() && (&*g).gid == sb {
                        let sg = if !it.sure.is_null() {
                            let su = opt_slice(it.sure, nsegs)[s];
                            if !su.is_null() {
                                eval_cur_seek_eq(su, sb)
                            } else {
                                ptr::null()
                            }
                        } else {
                            ptr::null()
                        };
                        iter_merge(it, s, &*g, false, bmask.as_mut())?;
                        if !sg.is_null() {
                            iter_merge(it, s, &*sg, true, bmask.as_mut())?;
                        }
                    }
                }
                let p = &mut *it.plan;
                let mhits = opt_slice(p.mhit, p.nmhit.max(0) as usize);
                let om_sl = opt_slice_mut(it.om, SIFT_SB_PAGES);
                while (it.mpos as usize) < mhits.len() {
                    let h = &mhits[it.mpos as usize];
                    if sift_block_sb(sift_key_block(h.key)) != sb {
                        break;
                    }
                    it.mpos += 1;
                    if (it.zero && h.score > 0.0)
                        || (!p.bridge.is_null()
                            && eval_tidbridge_probe_tid(p.bridge, h.key) == SIFT_TIDPROBE_NO)
                    {
                        continue;
                    }
                    let pg = (sift_key_block(h.key) as usize) & (SIFT_SB_PAGES - 1);
                    let off = (h.key & 0xFFFF) as usize - 1;
                    let wd = pg / 64;
                    let pbit = 1u64 << (pg & 63);
                    if (it.pages[wd] & pbit) == 0 {
                        om_sl[pg] = [0; SIFT_OFFMASK_WORDS];
                        it.pages[wd] |= pbit;
                    }
                    om_sl[pg][off / 64] |= 1u64 << (off & 63);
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
        it.page = (page + 1) as i32;
        Ok(true)
    }
}
pub unsafe fn sift_rs_r3_iter_begin(
    plan: *mut CSiftPlan,
    zero: bool,
    out: &mut *mut CSiftMatchIter,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_out_to_status(iter_begin_rs(plan, zero), out, err) }
}
pub unsafe fn sift_rs_r3_iter_next(
    it: &mut CSiftMatchIter,
    out: *mut CSiftPageMatch,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_out_to_status(iter_next_rs(&mut *it, &mut *out), out_ok, err) }
}
