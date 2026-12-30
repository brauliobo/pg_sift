use super::pages::{CountCtx, GroupVerifyFn, visible_offsets};
use crate::eval_abi::{
    CSiftFilterSB, CSiftGroupCounts, CSiftPageMatch, CSiftPlan, eval_call_group_verify,
    eval_doc_pass, sift_key_to_tid,
};
use crate::host::{
    alloc_typed, check_interrupts_err, pg_alloc_res, pg_mcxt_delete, pg_mcxt_reset, pg_pfree,
    repalloc_res, res_out_to_status,
};
use crate::iter::{
    filter_page_mask, iter_begin_rs, iter_filter_sb, iter_find_sb_rs, iter_next_rs, sift_iter_end,
};
use crate::liveness::{seg_live_mask_rs, seg_page_live_rs};
use crate::seg_abi::{
    CItemPointerData, CSiftAttrBlock, CSiftDocChunk, CSiftSegment, SIFT_ATTR_MAXCOLS,
    SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_BLK_PAGES, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, seg_sr_release, sift_block_sb, sift_key_block,
};
use crate::segment::{
    seg_docs_rs, seg_sb_dirty_rs, sift_rs_r3_seg_attr_excludes, sift_rs_r3_seg_attr_ncols,
    sift_rs_r3_seg_block_attr, sift_seg_attr_page_mask,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::hash::fmix64;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
/* ---- Grouped count over INCLUDE columns ---- */
fn group_hash(keys: &[i64], nullmask: u8) -> u64 {
    let mut h = fmix64(u64::from(nullmask) ^ 0x9e37_79b9_7f4a_7c15);
    for &k in keys {
        h = fmix64(h ^ (k as u64));
    }
    h
}
unsafe fn group_counts_add(
    gc: &mut CSiftGroupCounts,
    keys: &[i64],
    nullmask: u8,
) -> Result<(), SiftError> {
    let nk = gc.nkeys as usize;
    unsafe {
        if gc.ngroups == gc.cap {
            let new_cap = if gc.cap == 0 { 64 } else { gc.cap * 2 };
            let new_htcap = if gc.htcap == 0 { 128 } else { gc.htcap * 2 };
            let (ks, ns, cs) = (
                (new_cap as usize) * nk * size_of::<i64>(),
                new_cap as usize,
                (new_cap as usize) * size_of::<i64>(),
            );
            if gc.cap == 0 {
                gc.keys = pg_alloc_res(ptr::null_mut(), ks, false, false)?;
                gc.nulls = pg_alloc_res(ptr::null_mut(), ns, false, false)?;
                gc.counts = pg_alloc_res(ptr::null_mut(), cs, false, false)?;
            } else {
                gc.keys = repalloc_res(gc.keys, ks, false)?;
                gc.nulls = repalloc_res(gc.nulls, ns, false)?;
                gc.counts = repalloc_res(gc.counts, cs, false)?;
            }
            let slots = alloc_typed::<u32>(ptr::null_mut(), new_htcap as usize, true, false)?;
            let slots_sl = opt_slice_mut(slots, new_htcap as usize);
            let ng = gc.ngroups as usize;
            let keys_sl = opt_slice(gc.keys, ng * nk);
            let nulls_sl = opt_slice(gc.nulls, ng);
            let mask = new_htcap - 1;
            for i in 0..ng {
                let slice = &keys_sl[i * nk..(i + 1) * nk];
                let mut h = (group_hash(slice, nulls_sl[i]) as u32) & mask;
                while slots_sl[h as usize] != 0 {
                    h = (h + 1) & mask;
                }
                slots_sl[h as usize] = (i + 1) as u32;
            }
            pg_pfree(gc.slots);
            gc.slots = slots;
            gc.cap = new_cap;
            gc.htcap = new_htcap;
        }
        let cap_u = gc.cap as usize;
        let slots_sl = opt_slice_mut(gc.slots, gc.htcap as usize);
        let keys_sl = opt_slice_mut(gc.keys, cap_u * nk);
        let nulls_sl = opt_slice_mut(gc.nulls, cap_u);
        let counts_sl = opt_slice_mut(gc.counts, cap_u);
        let mask = gc.htcap - 1;
        let mut h = (group_hash(keys, nullmask) as u32) & mask;
        while slots_sl[h as usize] != 0 {
            let idx = (slots_sl[h as usize] - 1) as usize;
            if nulls_sl[idx] == nullmask && &keys_sl[idx * nk..(idx + 1) * nk] == keys {
                counts_sl[idx] += 1;
                return Ok(());
            }
            h = (h + 1) & mask;
        }
        let idx = gc.ngroups as usize;
        gc.ngroups += 1;
        keys_sl[idx * nk..(idx + 1) * nk].copy_from_slice(keys);
        nulls_sl[idx] = nullmask;
        counts_sl[idx] = 1;
        slots_sl[h as usize] = (idx + 1) as u32;
    }
    Ok(())
}
fn attr_get_val(ab: &CSiftAttrBlock, pg: usize, slot: c_int) -> (u8, i64) {
    if ab.norows || ab.row[pg].is_null() || slot >= ab.nslots[pg] {
        return (SIFT_AV_UNKNOWN, 0);
    }
    unsafe {
        let row = ab.row[pg];
        if ab.width == c_int::from(SIFT_ATTR_RAW) {
            let s = slot as usize;
            let v = ptr::read_unaligned(row.add(s * 8).cast::<i64>());
            return (*row.add((ab.nslots[pg] as usize) * 8 + s), v);
        }
        let bit = (slot as u64) * (ab.width as u64);
        let raw = ptr::read_unaligned(row.add((bit >> 3) as usize).cast::<u64>());
        let code = (raw >> (bit & 7)) & ((1u64 << (ab.width as u32)) - 1);
        if code == 0 {
            (SIFT_AV_NULL, 0)
        } else if code == ab.unk {
            (SIFT_AV_UNKNOWN, 0)
        } else {
            (
                0,
                (ab.base as u64).wrapping_add(code).wrapping_sub(1) as i64,
            )
        }
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn attr_group_count_bits(
    attr_blk: &[CSiftAttrBlock; SIFT_ATTR_MAXCOLS],
    gcols: &[c_int],
    pg: usize,
    src: &[u64; SIFT_OFFMASK_WORDS],
    src2: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    out_mask: &mut [u64; SIFT_OFFMASK_WORDS],
    clear_matched: bool,
    gc: &mut CSiftGroupCounts,
) -> Result<i64, SiftError> {
    let mut added = 0i64;
    let mut keys = [0i64; SIFT_ATTR_MAXCOLS];
    unsafe {
        for k in 0..SIFT_OFFMASK_WORDS {
            let mut bits = match src2 {
                Some(s2) => src[k] & s2[k],
                None => src[k],
            };
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let slot = (k * 64 + bit) as i32;
                let (mut nm, mut known) = (0u8, true);
                for (i, &col) in gcols.iter().enumerate() {
                    let (st, v) = attr_get_val(&attr_blk[col as usize], pg, slot);
                    if st == SIFT_AV_UNKNOWN {
                        known = false;
                        break;
                    }
                    if st == SIFT_AV_NULL {
                        keys[i] = 0;
                        nm |= 1u8 << i;
                    } else {
                        keys[i] = v;
                    }
                }
                if known {
                    group_counts_add(gc, &keys[..gcols.len()], nm)?;
                    added += 1;
                    if clear_matched {
                        out_mask[k] &= !(1u64 << bit);
                    }
                } else if !clear_matched {
                    out_mask[k] |= 1u64 << bit;
                }
                bits &= bits - 1;
            }
        }
    }
    Ok(added)
}
#[allow(clippy::too_many_arguments)]
unsafe fn count_group_grouped(
    cc: &mut CountCtx,
    seg: *mut CSiftSegment,
    g: &SiftGrp,
    fs: *const CSiftFilterSB,
    gcols: &[c_int],
    verify: GroupVerifyFn,
    arg: *mut c_void,
    gc: &mut CSiftGroupCounts,
) -> Result<i64, SiftError> {
    unsafe {
        let plan = &*cc.plan;
        let seg_flags = (&*seg).entry.flags;
        let dirty = (seg_flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid)?;
        let mut seg_ncols = 0;
        host_result!(sift_rs_r3_seg_attr_ncols(seg, &raw mut seg_ncols))?;
        if plan.nattrs > 0 && seg_ncols > 0 {
            let mut excl = false;
            host_result!(sift_rs_r3_seg_attr_excludes(
                seg,
                g.gid,
                plan.attrs,
                plan.nattrs,
                &raw mut excl
            ))?;
            if excl {
                seg_sr_release(&raw mut (&mut *seg).sr);
                return Ok(0);
            }
        }
        let (mut all_gcols, mut need_cols) = (true, 0u8);
        for &col in gcols {
            if col < seg_ncols {
                need_cols |= 1u8 << col;
            } else {
                all_gcols = false;
            }
        }
        let attrs_sl = opt_slice(plan.attrs, plan.nattrs.max(0) as usize);
        for at in attrs_sl {
            if at.col < seg_ncols {
                need_cols |= 1u8 << at.col;
            }
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let has_dc = if need_cols != 0 {
            seg_docs_rs(&mut *seg, g.gid, &mut dc)?
        } else {
            false
        };
        let mut attr_blk = [<CSiftAttrBlock as FromZeros>::new_zeroed(); SIFT_ATTR_MAXCOLS];
        let (mut cur_block, mut total) = (-1i32, 0i64);
        let mut off = g.off;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            let mut m = g.pages[wd];
            while m != 0 {
                let page = wd * 64 + m.trailing_zeros() as usize;
                let blk = (g.gid << SIFT_SB_SHIFT) | (page as u32);
                let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                let mut unknown = [0u64; SIFT_OFFMASK_WORDS];
                let mut known = [0u64; SIFT_OFFMASK_WORDS];
                sift_pg_base::guard::copy_opt(off, mask.as_mut_ptr().cast(), g.w as usize);
                let mut keep = fs.is_null()
                    || filter_page_mask(plan.filter, &*fs, page as i32, mask.as_mut_ptr());
                if keep && dirty {
                    keep = seg_live_mask_rs(&mut *seg, g.gid, page as i32, mask.as_mut_ptr())? != 0;
                }
                if keep {
                    let b = (page / SIFT_BLK_PAGES) as i32;
                    let pg = page % SIFT_BLK_PAGES;
                    if has_dc && b != cur_block {
                        for col in 0..seg_ncols {
                            if (need_cols & (1u8 << col)) != 0 {
                                load_seg_attr_col(
                                    &mut *seg,
                                    &dc,
                                    b,
                                    col,
                                    &mut attr_blk[col as usize],
                                )?;
                            }
                        }
                        cur_block = b;
                    }
                    for at in attrs_sl {
                        let ab = if has_dc && at.col < seg_ncols {
                            &raw const attr_blk[at.col as usize]
                        } else {
                            ptr::null()
                        };
                        sift_seg_attr_page_mask(
                            ab,
                            pg as i32,
                            at,
                            mask.as_mut_ptr(),
                            unknown.as_mut_ptr(),
                        );
                    }
                    if mask.iter().any(|&v| v != 0) {
                        if !has_dc || !all_gcols {
                            unknown = mask;
                        }
                        let mut any_known = 0u64;
                        for k in 0..SIFT_OFFMASK_WORDS {
                            known[k] = mask[k] & !unknown[k];
                            any_known |= known[k];
                        }
                        if any_known != 0 && visible_offsets(cc, blk, &mut known)? > 0 {
                            total += attr_group_count_bits(
                                &attr_blk,
                                gcols,
                                pg,
                                &known,
                                None,
                                &mut unknown,
                                false,
                                gc,
                            )?;
                        }
                        for k in 0..SIFT_OFFMASK_WORDS {
                            let mut bits = mask[k] & unknown[k];
                            while bits != 0 {
                                let mut tid = CItemPointerData::new(
                                    blk,
                                    (k * 64 + bits.trailing_zeros() as usize + 1) as u16,
                                );
                                verify_and_count_group_tid(
                                    &mut *cc.plan,
                                    verify,
                                    arg,
                                    &mut tid,
                                    gcols.len(),
                                    gc,
                                    &mut total,
                                )?;
                                bits &= bits - 1;
                            }
                        }
                    }
                }
                off = off.add(g.w as usize);
                m &= m - 1;
            }
        }
        seg_sr_release(&raw mut (&mut *seg).sr);
        Ok(total)
    }
}
pub(crate) unsafe fn load_seg_attr_col(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    b: i32,
    col: c_int,
    out: &mut CSiftAttrBlock,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_rs_r3_seg_block_attr(seg, dc, b, u32::MAX, col, out)) }
}
#[allow(clippy::too_many_arguments)]
unsafe fn verify_and_count_group_tid(
    plan: &mut CSiftPlan,
    verify: GroupVerifyFn,
    arg: *mut c_void,
    tid: &mut CItemPointerData,
    ngcols: usize,
    gc: &mut CSiftGroupCounts,
    total: &mut i64,
) -> Result<(), SiftError> {
    let mut keys = [0i64; SIFT_ATTR_MAXCOLS];
    let mut nm = 0u8;
    unsafe {
        plan.stats.candidates += 1;
        let ok = eval_call_group_verify(
            verify,
            arg,
            tid,
            false,
            ptr::null_mut(),
            keys.as_mut_ptr(),
            &raw mut nm,
        )?;
        if ok {
            group_counts_add(gc, &keys[..ngcols], nm)?;
            *total += 1;
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_eval_count_grouped(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    gcols_ptr: &[c_int],
    ngcols: c_int,
    verify: GroupVerifyFn,
    arg: *mut c_void,
    gc: *mut CSiftGroupCounts,
    out_n: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_out_to_status(
            (|| -> Result<i64, SiftError> {
                sift_pg_base::guard::opt_slice_mut(
                    gc.cast::<u8>(),
                    core::mem::size_of::<CSiftGroupCounts>(),
                )
                .fill(0);
                let gc_ref = &mut *gc;
                gc_ref.nkeys = ngcols;
                let gcols = gcols_ptr;
                let p = &*plan;
                if !p.heap && p.bridge.is_null() && p.npleaf == 0 {
                    let mut cc = CountCtx {
                        plan,
                        vis,
                        verify: None,
                        arg: ptr::null_mut(),
                        tmpcx: ptr::null_mut(),
                        sb: u32::MAX,
                        allvis: [0; SIFT_PAGEMASK_WORDS],
                    };
                    let it_ptr = iter_begin_rs(plan, false)?;
                    let it = &mut *it_ptr;
                    let (mut sb, mut total) = (0u32, 0i64);
                    let res = (|| -> Result<(), SiftError> {
                        while iter_find_sb_rs(it, &mut sb)? {
                            let nsegs = (&*plan).nsegs.max(0) as usize;
                            for s in 0..nsegs {
                                let g = opt_slice(it.grp, nsegs)[s];
                                if !g.is_null() && (&*g).gid == sb {
                                    let seg = opt_slice((&*plan).seg, nsegs)[s];
                                    total += count_group_grouped(
                                        &mut cc,
                                        seg,
                                        &*g,
                                        iter_filter_sb(it),
                                        gcols,
                                        verify,
                                        arg,
                                        gc_ref,
                                    )?;
                                }
                            }
                            let nmhit = (&*plan).nmhit.max(0) as usize;
                            let mhits = opt_slice((&*plan).mhit, nmhit);
                            while (it.mpos as usize) < mhits.len() {
                                let key = mhits[it.mpos as usize].key;
                                if sift_block_sb(sift_key_block(key)) != sb {
                                    break;
                                }
                                it.mpos += 1;
                                let mut tid = sift_key_to_tid(key);
                                verify_and_count_group_tid(
                                    &mut *plan,
                                    verify,
                                    arg,
                                    &mut tid,
                                    gcols.len(),
                                    gc_ref,
                                    &mut total,
                                )?;
                            }
                            it.next_sb = sb + 1;
                            (&mut *plan).stats.sb_scanned += 1;
                        }
                        Ok(())
                    })();
                    sift_iter_end(it_ptr);
                    res?;
                    (&mut *plan).stats.verified = total;
                    return Ok(total);
                }
                let (mut cc, it) =
                    CountCtx::open(c"sift group count", plan, vis, None, ptr::null_mut())?;
                let mut pm = <CSiftPageMatch as FromZeros>::new_zeroed();
                let mut total = 0i64;
                let res = (|| -> Result<(), SiftError> {
                    while iter_next_rs(&mut *it, &mut pm)? {
                        check_interrupts_err()?;
                        let mut sure = [0u64; SIFT_OFFMASK_WORDS];
                        let mut any = 0u64;
                        let nattrs = (&*plan).nattrs;
                        for (wd, sw) in sure.iter_mut().enumerate() {
                            *sw = if pm.recheck {
                                pm.sure[wd]
                            } else {
                                pm.offmask[wd]
                            };
                            if nattrs > 0 {
                                *sw &= pm.attr_sure[wd];
                            }
                            any |= *sw;
                            let mut m = pm.offmask[wd] & !*sw;
                            while m != 0 {
                                let low = m & m.wrapping_neg();
                                let doc_needed = pm.recheck && (pm.sure[wd] & low) == 0;
                                let mut tid = CItemPointerData::new(
                                    pm.blk,
                                    (wd * 64 + m.trailing_zeros() as usize + 1) as u16,
                                );
                                let mut doc = ptr::null_mut();
                                let mut keys = [0i64; SIFT_ATTR_MAXCOLS];
                                let mut nm = 0u8;
                                (&mut *plan).stats.candidates += 1;
                                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cc.tmpcx);
                                let vres = eval_call_group_verify(
                                    verify,
                                    arg,
                                    &raw mut tid,
                                    doc_needed,
                                    &raw mut doc,
                                    keys.as_mut_ptr(),
                                    &raw mut nm,
                                );
                                let ok = match vres {
                                    Ok(true) if doc_needed => Ok(eval_doc_pass(plan, doc.cast())),
                                    other => other,
                                };
                                drop(_old_mcxt);
                                pg_mcxt_reset(cc.tmpcx);
                                if ok? {
                                    group_counts_add(gc_ref, &keys[..gcols.len()], nm)?;
                                    total += 1;
                                }
                                m &= m - 1;
                            }
                        }
                        if any != 0 && visible_offsets(&mut cc, pm.blk, &mut sure)? > 0 {
                            let sb = sift_block_sb(pm.blk);
                            let page = (pm.blk as usize) & (SIFT_SB_PAGES - 1);
                            let b = (page / SIFT_BLK_PAGES) as i32;
                            let pg = page % SIFT_BLK_PAGES;
                            let nsegs = (&*plan).nsegs.max(0) as usize;
                            for &seg in opt_slice((&*plan).seg, nsegs) {
                                let hdr = &*(&*seg).hdr;
                                if sb < hdr.sb_lo || sb > hdr.sb_hi {
                                    continue;
                                }
                                let mut seg_ncols = 0;
                                host_result!(sift_rs_r3_seg_attr_ncols(seg, &raw mut seg_ncols))?;
                                let all_in = gcols.iter().all(|&c| c < seg_ncols);
                                let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                                if !all_in || !seg_docs_rs(&mut *seg, sb, &mut dc)? {
                                    seg_sr_release(&raw mut (&mut *seg).sr);
                                    continue;
                                }
                                let mut live = [0u64; SIFT_OFFMASK_WORDS];
                                seg_page_live_rs(&mut *seg, &dc, page, live.as_mut_ptr())?;
                                if (0..SIFT_OFFMASK_WORDS).any(|k| (sure[k] & live[k]) != 0) {
                                    let mut attr_blk = [<CSiftAttrBlock as FromZeros>::new_zeroed();
                                        SIFT_ATTR_MAXCOLS];
                                    for &col in gcols {
                                        host_result!(sift_rs_r3_seg_block_attr(
                                            seg,
                                            &raw const dc,
                                            b,
                                            1u32 << pg,
                                            col,
                                            &raw mut attr_blk[col as usize]
                                        ))?;
                                    }
                                    let sure_copy = sure;
                                    total += attr_group_count_bits(
                                        &attr_blk,
                                        gcols,
                                        pg,
                                        &sure_copy,
                                        Some(&live),
                                        &mut sure,
                                        true,
                                        gc_ref,
                                    )?;
                                }
                                seg_sr_release(&raw mut (&mut *seg).sr);
                            }
                            for (k, &word) in sure.iter().enumerate() {
                                let mut bits = word;
                                while bits != 0 {
                                    let mut tid = CItemPointerData::new(
                                        pm.blk,
                                        (k * 64 + bits.trailing_zeros() as usize + 1) as u16,
                                    );
                                    verify_and_count_group_tid(
                                        &mut *plan,
                                        verify,
                                        arg,
                                        &mut tid,
                                        gcols.len(),
                                        gc_ref,
                                        &mut total,
                                    )?;
                                    bits &= bits - 1;
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                sift_iter_end(it);
                pg_mcxt_delete(cc.tmpcx);
                res?;
                (*plan).stats.verified = total;
                Ok(total)
            })(),
            out_n,
            err,
        )
    }
}
