use super::pages::{CountCtx, GroupVerifyFn, visible_offsets};
use crate::eval_abi::{
    CSiftFilterSB, CSiftGroupCounts, CSiftPageMatch, CSiftPlan, EvalCallGroupVerifyArgs,
    eval_call_group_verify, eval_doc_pass, sift_key_to_tid,
};
use crate::host::{
    check_interrupts, pg_alloc, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    pg_mcxt_switch, pg_pfree, pg_repalloc,
};
use crate::iter::{
    filter_page_mask, iter_begin_rs, iter_filter_sb, iter_find_sb_rs, iter_next_rs, sift_iter_end,
};
use crate::liveness::{seg_page_live_rs, sift_rs_r3_seg_live_mask};
use crate::seg_abi::{
    CItemPointerData, CSiftAttrBlock, CSiftDocChunk, CSiftSegment, SIFT_ATTR_MAXCOLS,
    SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_BLK_PAGES, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, seg_sr_release, sift_block_sb, sift_key_block,
};
use crate::segment::{
    seg_docs_rs, seg_sb_dirty_rs, sift_rs_r3_seg_attr_excludes, sift_rs_r3_seg_attr_ncols,
    sift_rs_r3_seg_block_attr, sift_seg_attr_page_mask,
};
use crate::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::hash::fmix64;
use sift_abi::{SiftErrBuf, SiftStatus};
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
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let nk = gc.nkeys as usize;
    unsafe {
        if gc.ngroups == gc.cap {
            let new_cap = if gc.cap == 0 { 64 } else { gc.cap * 2 };
            let new_htcap = if gc.htcap == 0 { 128 } else { gc.htcap * 2 };
            let (mut nkeys_p, mut nnull_p, mut ncnt_p) =
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            if gc.cap == 0 {
                for (dst, sz) in [
                    (&raw mut nkeys_p, (new_cap as usize) * nk * size_of::<i64>()),
                    (&raw mut nnull_p, new_cap as usize),
                    (&raw mut ncnt_p, (new_cap as usize) * size_of::<i64>()),
                ] {
                    status_ok(pg_alloc(ptr::null_mut(), sz, false, false, dst, err))?;
                }
            } else {
                for (old_p, dst, sz) in [
                    (
                        gc.keys.cast::<c_void>(),
                        &raw mut nkeys_p,
                        (new_cap as usize) * nk * size_of::<i64>(),
                    ),
                    (
                        gc.nulls.cast::<c_void>(),
                        &raw mut nnull_p,
                        new_cap as usize,
                    ),
                    (
                        gc.counts.cast::<c_void>(),
                        &raw mut ncnt_p,
                        (new_cap as usize) * size_of::<i64>(),
                    ),
                ] {
                    status_ok(pg_repalloc(old_p, sz, false, dst, err))?;
                }
            }
            gc.keys = nkeys_p.cast();
            gc.nulls = nnull_p.cast();
            gc.counts = ncnt_p.cast();
            let mut nslots = ptr::null_mut();
            status_ok(pg_alloc(
                ptr::null_mut(),
                (new_htcap as usize) * size_of::<u32>(),
                true,
                false,
                &raw mut nslots,
                err,
            ))?;
            let slots = nslots.cast::<u32>();
            let mask = new_htcap - 1;
            for i in 0..(gc.ngroups as usize) {
                let slice = core::slice::from_raw_parts(gc.keys.add(i * nk), nk);
                let mut h = (group_hash(slice, *gc.nulls.add(i)) as u32) & mask;
                while *slots.add(h as usize) != 0 {
                    h = (h + 1) & mask;
                }
                *slots.add(h as usize) = (i + 1) as u32;
            }
            pg_pfree(gc.slots);
            gc.slots = slots;
            gc.cap = new_cap;
            gc.htcap = new_htcap;
        }
        let mask = gc.htcap - 1;
        let mut h = (group_hash(keys, nullmask) as u32) & mask;
        while *gc.slots.add(h as usize) != 0 {
            let idx = (*gc.slots.add(h as usize) - 1) as usize;
            if *gc.nulls.add(idx) == nullmask
                && core::slice::from_raw_parts(gc.keys.add(idx * nk), nk) == keys
            {
                *gc.counts.add(idx) += 1;
                return Ok(());
            }
            h = (h + 1) & mask;
        }
        let idx = gc.ngroups as usize;
        gc.ngroups += 1;
        ptr::copy_nonoverlapping(keys.as_ptr(), gc.keys.add(idx * nk), nk);
        *gc.nulls.add(idx) = nullmask;
        *gc.counts.add(idx) = 1;
        *gc.slots.add(h as usize) = (idx + 1) as u32;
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
struct AttrGroupCountBitsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    attr_blk: &'a0 [CSiftAttrBlock; SIFT_ATTR_MAXCOLS],
    gcols: &'a1 [c_int],
    pg: usize,
    src: &'a2 [u64; SIFT_OFFMASK_WORDS],
    src2: Option<&'a3 [u64; SIFT_OFFMASK_WORDS]>,
    out_mask: &'a4 mut [u64; SIFT_OFFMASK_WORDS],
    clear_matched: bool,
    gc: &'a5 mut CSiftGroupCounts,
    err: &'a6 mut SiftErrBuf,
}
unsafe fn attr_group_count_bits(
    AttrGroupCountBitsArgs {
        attr_blk,
        gcols,
        pg,
        src,
        src2,
        out_mask,
        clear_matched,
        gc,
        err,
    }: AttrGroupCountBitsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<i64, SiftStatus> {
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
                    group_counts_add(gc, &keys[..gcols.len()], nm, err)?;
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
struct CountGroupGroupedArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    cc: &'a0 mut CountCtx,
    seg: *mut CSiftSegment,
    g: &'a1 SiftGrp,
    fs: *const CSiftFilterSB,
    gcols: &'a2 [c_int],
    verify: GroupVerifyFn,
    arg: *mut c_void,
    gc: &'a3 mut CSiftGroupCounts,
    err: &'a4 mut SiftErrBuf,
}
unsafe fn count_group_grouped(
    CountGroupGroupedArgs {
        cc,
        seg,
        g,
        fs,
        gcols,
        verify,
        arg,
        gc,
        err,
    }: CountGroupGroupedArgs<'_, '_, '_, '_, '_>,
) -> Result<i64, SiftStatus> {
    unsafe {
        let plan = &*cc.plan;
        let dirty =
            ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid, err)?;
        let mut seg_ncols = 0;
        status_ok(sift_rs_r3_seg_attr_ncols(seg, &raw mut seg_ncols, err))?;
        if plan.nattrs > 0 && seg_ncols > 0 {
            let mut excl = false;
            status_ok(sift_rs_r3_seg_attr_excludes(
                seg,
                g.gid,
                plan.attrs,
                plan.nattrs,
                &raw mut excl,
                err,
            ))?;
            if excl {
                seg_sr_release(&raw mut (*seg).sr);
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
        for t in 0..(plan.nattrs as usize) {
            let col = (*plan.attrs.add(t)).col;
            if col < seg_ncols {
                need_cols |= 1u8 << col;
            }
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let has_dc = if need_cols != 0 {
            seg_docs_rs(&mut *seg, g.gid, &mut dc, err)?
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
                ptr::copy_nonoverlapping(off, mask.as_mut_ptr().cast(), g.w as usize);
                let mut keep = fs.is_null()
                    || filter_page_mask(plan.filter, &*fs, page as i32, mask.as_mut_ptr());
                if keep && dirty {
                    let mut left = 0;
                    status_ok(sift_rs_r3_seg_live_mask(
                        &mut *seg,
                        g.gid,
                        page as i32,
                        mask.as_mut_ptr(),
                        &raw mut left,
                        err,
                    ))?;
                    keep = left != 0;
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
                                    err,
                                )?;
                            }
                        }
                        cur_block = b;
                    }
                    for t in 0..(plan.nattrs as usize) {
                        let at = plan.attrs.add(t);
                        let ab = if has_dc && (*at).col < seg_ncols {
                            &raw const attr_blk[(*at).col as usize]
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
                        if any_known != 0 && visible_offsets(cc, blk, &mut known, err)? > 0 {
                            total += attr_group_count_bits(AttrGroupCountBitsArgs {
                                attr_blk: &attr_blk,
                                gcols,
                                pg,
                                src: &known,
                                src2: None,
                                out_mask: &mut unknown,
                                clear_matched: false,
                                gc,
                                err,
                            })?;
                        }
                        for k in 0..SIFT_OFFMASK_WORDS {
                            let mut bits = mask[k] & unknown[k];
                            while bits != 0 {
                                let mut tid = CItemPointerData::new(
                                    blk,
                                    (k * 64 + bits.trailing_zeros() as usize + 1) as u16,
                                );
                                verify_and_count_group_tid(VerifyAndCountGroupTidArgs {
                                    plan: &mut *(cc.plan),
                                    verify,
                                    arg,
                                    tid: &mut tid,
                                    ngcols: gcols.len(),
                                    gc,
                                    total: &mut total,
                                    err,
                                })?;
                                bits &= bits - 1;
                            }
                        }
                    }
                }
                off = off.add(g.w as usize);
                m &= m - 1;
            }
        }
        seg_sr_release(&raw mut (*seg).sr);
        Ok(total)
    }
}
pub(crate) unsafe fn load_seg_attr_col(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    b: i32,
    col: c_int,
    out: &mut CSiftAttrBlock,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { sift_rs_r3_seg_block_attr(seg, dc, b, u32::MAX, col, out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
struct VerifyAndCountGroupTidArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    plan: &'a0 mut CSiftPlan,
    verify: GroupVerifyFn,
    arg: *mut c_void,
    tid: &'a1 mut CItemPointerData,
    ngcols: usize,
    gc: &'a2 mut CSiftGroupCounts,
    total: &'a3 mut i64,
    err: &'a4 mut SiftErrBuf,
}
unsafe fn verify_and_count_group_tid(
    VerifyAndCountGroupTidArgs {
        plan,
        verify,
        arg,
        tid,
        ngcols,
        gc,
        total,
        err,
    }: VerifyAndCountGroupTidArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    let mut keys = [0i64; SIFT_ATTR_MAXCOLS];
    let (mut nm, mut ok) = (0u8, false);
    unsafe {
        plan.stats.candidates += 1;
        status_ok(eval_call_group_verify(EvalCallGroupVerifyArgs {
            cb: verify,
            arg,
            tid,
            need_doc: false,
            doc: ptr::null_mut(),
            keys: keys.as_mut_ptr(),
            nullmask: &raw mut nm,
            out: &raw mut ok,
            err,
        }))?;
        if ok {
            group_counts_add(gc, &keys[..ngcols], nm, err)?;
            *total += 1;
        }
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsR3EvalCountGroupedArgs<'a0, 'a1, 'a2> {
    pub plan: *mut CSiftPlan,
    pub vis: *mut c_void,
    pub gcols_ptr: &'a0 [c_int],
    pub ngcols: c_int,
    pub verify: GroupVerifyFn,
    pub arg: *mut c_void,
    pub gc: *mut CSiftGroupCounts,
    pub out_n: &'a1 mut i64,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_rs_r3_eval_count_grouped(
    SiftRsR3EvalCountGroupedArgs {
        plan,
        vis,
        gcols_ptr,
        ngcols,
        verify,
        arg,
        gc,
        out_n,
        err,
    }: SiftRsR3EvalCountGroupedArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(gc, 0, 1);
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
            let it = sift_pg_base::try_status!(value, iter_begin_rs(plan, false, err));
            let (mut sb, mut total) = (0u32, 0i64);
            let res = (|| -> Result<(), SiftStatus> {
                while iter_find_sb_rs(&mut *it, &mut sb, err)? {
                    for s in 0..((*plan).nsegs as usize) {
                        let g = *(*it).grp.add(s);
                        if !g.is_null() && (*g).gid == sb {
                            total += count_group_grouped(CountGroupGroupedArgs {
                                cc: &mut cc,
                                seg: *(*plan).seg.add(s),
                                g: &*g,
                                fs: iter_filter_sb(it),
                                gcols,
                                verify,
                                arg,
                                gc: gc_ref,
                                err,
                            })?;
                        }
                    }
                    while (*it).mpos < (*plan).nmhit {
                        let key = (*(*plan).mhit.add((*it).mpos as usize)).key;
                        if sift_block_sb(sift_key_block(key)) != sb {
                            break;
                        }
                        (*it).mpos += 1;
                        let mut tid = sift_key_to_tid(key);
                        verify_and_count_group_tid(VerifyAndCountGroupTidArgs {
                            plan: &mut *(plan),
                            verify,
                            arg,
                            tid: &mut tid,
                            ngcols: gcols.len(),
                            gc: gc_ref,
                            total: &mut total,
                            err,
                        })?;
                    }
                    (*it).next_sb = sb + 1;
                    (*plan).stats.sb_scanned += 1;
                }
                Ok(())
            })();
            sift_iter_end(it);
            if let Err(st) = res {
                return st;
            }
            (*plan).stats.verified = total;
            *out_n = total;
            return SiftStatus::Ok;
        }
        let mut tmpcx = ptr::null_mut();
        let st = pg_mcxt_create(
            pg_mcxt_current(),
            c"sift group count".as_ptr(),
            false,
            &raw mut tmpcx,
            err,
        );
        crate::try_status!(st);
        let mut cc = CountCtx {
            plan,
            vis,
            verify: None,
            arg: ptr::null_mut(),
            tmpcx,
            sb: u32::MAX,
            allvis: [0; SIFT_PAGEMASK_WORDS],
        };
        let it = match iter_begin_rs(plan, false, err) {
            Ok(it) => it,
            Err(st) => {
                pg_mcxt_delete(tmpcx);
                return st;
            }
        };
        let mut pm = <CSiftPageMatch as FromZeros>::new_zeroed();
        let mut total = 0i64;
        let res = (|| -> Result<(), SiftStatus> {
            while iter_next_rs(&mut *it, &mut pm, err)? {
                check_interrupts(err)?;
                let mut sure = [0u64; SIFT_OFFMASK_WORDS];
                let mut any = 0u64;
                for (wd, sw) in sure.iter_mut().enumerate() {
                    *sw = if pm.recheck {
                        pm.sure[wd]
                    } else {
                        pm.offmask[wd]
                    };
                    if (*plan).nattrs > 0 {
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
                        let (mut nm, mut ok) = (0u8, false);
                        (*plan).stats.candidates += 1;
                        let old = pg_mcxt_switch(cc.tmpcx);
                        let st = eval_call_group_verify(EvalCallGroupVerifyArgs {
                            cb: verify,
                            arg,
                            tid: &raw mut tid,
                            need_doc: doc_needed,
                            doc: &raw mut doc,
                            keys: keys.as_mut_ptr(),
                            nullmask: &raw mut nm,
                            out: &raw mut ok,
                            err,
                        });
                        let st = if st == SiftStatus::Ok && ok && doc_needed {
                            eval_doc_pass(plan, doc, &raw mut ok, err)
                        } else {
                            st
                        };
                        pg_mcxt_switch(old);
                        pg_mcxt_reset(cc.tmpcx);
                        st.into_result()?;
                        if ok {
                            group_counts_add(gc_ref, &keys[..gcols.len()], nm, err)?;
                            total += 1;
                        }
                        m &= m - 1;
                    }
                }
                if any != 0 && visible_offsets(&mut cc, pm.blk, &mut sure, err)? > 0 {
                    let sb = sift_block_sb(pm.blk);
                    let page = (pm.blk as usize) & (SIFT_SB_PAGES - 1);
                    let b = (page / SIFT_BLK_PAGES) as i32;
                    let pg = page % SIFT_BLK_PAGES;
                    for s in 0..((*plan).nsegs as usize) {
                        let seg = *(*plan).seg.add(s);
                        let (sb_lo, sb_hi) = ((*(*seg).hdr).sb_lo, (*(*seg).hdr).sb_hi);
                        if sb < sb_lo || sb > sb_hi {
                            continue;
                        }
                        let mut seg_ncols = 0;
                        status_ok(sift_rs_r3_seg_attr_ncols(seg, &raw mut seg_ncols, err))?;
                        let all_in = gcols.iter().all(|&c| c < seg_ncols);
                        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                        if !all_in || !seg_docs_rs(&mut *seg, sb, &mut dc, err)? {
                            seg_sr_release(&raw mut (*seg).sr);
                            continue;
                        }
                        let mut live = [0u64; SIFT_OFFMASK_WORDS];
                        seg_page_live_rs(&mut *seg, &dc, page, live.as_mut_ptr(), err)?;
                        if (0..SIFT_OFFMASK_WORDS).any(|k| (sure[k] & live[k]) != 0) {
                            let mut attr_blk =
                                [<CSiftAttrBlock as FromZeros>::new_zeroed(); SIFT_ATTR_MAXCOLS];
                            for &col in gcols {
                                status_ok(sift_rs_r3_seg_block_attr(
                                    seg,
                                    &raw const dc,
                                    b,
                                    1u32 << pg,
                                    col,
                                    &raw mut attr_blk[col as usize],
                                    err,
                                ))?;
                            }
                            let sure_copy = sure;
                            total += attr_group_count_bits(AttrGroupCountBitsArgs {
                                attr_blk: &attr_blk,
                                gcols,
                                pg,
                                src: &sure_copy,
                                src2: Some(&live),
                                out_mask: &mut sure,
                                clear_matched: true,
                                gc: gc_ref,
                                err,
                            })?;
                        }
                        seg_sr_release(&raw mut (*seg).sr);
                    }
                    for (k, &word) in sure.iter().enumerate() {
                        let mut bits = word;
                        while bits != 0 {
                            let mut tid = CItemPointerData::new(
                                pm.blk,
                                (k * 64 + bits.trailing_zeros() as usize + 1) as u16,
                            );
                            verify_and_count_group_tid(VerifyAndCountGroupTidArgs {
                                plan: &mut *(plan),
                                verify,
                                arg,
                                tid: &mut tid,
                                ngcols: gcols.len(),
                                gc: gc_ref,
                                total: &mut total,
                                err,
                            })?;
                            bits &= bits - 1;
                        }
                    }
                }
            }
            Ok(())
        })();
        sift_iter_end(it);
        pg_mcxt_delete(tmpcx);
        if let Err(st) = res {
            return st;
        }
        (*plan).stats.verified = total;
        *out_n = total;
    }
    SiftStatus::Ok
}
