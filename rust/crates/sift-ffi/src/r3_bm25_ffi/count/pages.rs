//! Page-streaming evaluation and ungrouped count paths (`sift_eval_pages`, `sift_eval_count`).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;

use crate::r3_bm25_ffi::eval_abi::{
    CSiftFilterSB, CSiftPageMatch, CSiftPlan, EN_LEAF, r3_eval_call_page_fn,
    r3_eval_call_page_step, r3_eval_call_verify, r3_eval_count_gate, r3_eval_doc_pass,
    r3_eval_vis_filter_page, r3_eval_vis_sb_mask,
};
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_reset,
    r3_host_mcxt_switch,
};
use crate::r3_bm25_ffi::iter::{
    filter_page_mask, iter_begin_rs, iter_filter_sb, iter_find_sb_rs, iter_next_rs, sift_iter_end,
    sift_iter_ranges,
};
use crate::r3_bm25_ffi::liveness::{
    seg_live_count_rs, sift_rs_r3_seg_live_mask, sift_rs_r3_seg_live_stable,
};
use crate::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    SIFT_SEG_DIRTY, pc64, r3_seg_grp_count_mask, r3_seg_sr_release, sift_block_sb,
};
use crate::r3_bm25_ffi::segment::seg_sb_dirty_rs;

pub(super) type VerifyFn = Option<
    unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut c_void) -> bool,
>;
pub(super) type GroupVerifyFn = unsafe extern "C" fn(
    *mut c_void,
    *mut CItemPointerData,
    bool,
    *mut *mut c_void,
    *mut i64,
    *mut u8,
) -> bool;
pub(super) type PageFn = Option<unsafe extern "C" fn(*mut c_void, u32, *const u64)>;
pub(super) type PageStepFn = Option<unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool>;
pub(super) type NextRangeFn = Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>;

pub(super) struct CountCtx {
    pub(super) plan: *mut CSiftPlan,
    pub(super) vis: *mut c_void,
    pub(super) verify: VerifyFn,
    pub(super) arg: *mut c_void,
    pub(super) tmpcx: *mut c_void,
    pub(super) sb: u32,
    pub(super) allvis: [u64; SIFT_PAGEMASK_WORDS],
}

fn offmask_popcount(m: &[u64; SIFT_OFFMASK_WORDS]) -> c_int {
    let mut n = 0u32;
    for &w in m {
        n += pc64(w);
    }
    n as c_int
}

unsafe fn allvisible(
    cc: &mut CountCtx,
    sb: u32,
    err: *mut SiftErrBuf,
) -> Result<[u64; SIFT_PAGEMASK_WORDS], SiftStatus> {
    if sb != cc.sb {
        cc.sb = sb;
        // SAFETY: `cc.vis` is valid.
        status_ok(unsafe { r3_eval_vis_sb_mask(cc.vis, sb, cc.allvis.as_mut_ptr(), err) })?;
    }
    Ok(cc.allvis)
}

pub(super) unsafe fn visible_offsets(
    cc: &mut CountCtx,
    blk: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    // SAFETY: forwarded to `allvisible` / `r3_eval_vis_filter_page`.
    unsafe {
        let av = allvisible(cc, sift_block_sb(blk), err)?;
        if ((av[page / 64] >> (page % 64)) & 1) != 0 {
            return Ok(offmask_popcount(offmask));
        }
        let mut out = 0;
        status_ok(r3_eval_vis_filter_page(
            cc.vis,
            blk,
            offmask.as_mut_ptr(),
            &raw mut out,
            err,
        ))?;
        Ok(out)
    }
}

unsafe fn recheck_page(
    cc: &mut CountCtx,
    pm: &mut CSiftPageMatch,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: `cc.plan` and `cc.tmpcx` are valid.
    unsafe {
        let attrs = (*cc.plan).nattrs > 0;
        let mut sure = [0u64; SIFT_OFFMASK_WORDS];
        let mut any = 0u64;
        let mut n = 0;
        for (wd, sw) in sure.iter_mut().enumerate() {
            *sw = if pm.recheck {
                pm.sure[wd]
            } else {
                pm.offmask[wd]
            };
            if attrs {
                *sw &= pm.attr_sure[wd];
            }
            any |= *sw;
            let mut m = pm.offmask[wd] & !*sw;
            while m != 0 {
                let low = m & m.wrapping_neg();
                let mut tid = CItemPointerData::new(
                    pm.blk,
                    (wd * 64 + m.trailing_zeros() as usize + 1) as u16,
                );
                let doc_needed = pm.recheck && (pm.sure[wd] & low) == 0;
                (*cc.plan).stats.candidates += 1;
                let ok = verify_candidate_in_tmpcx(
                    cc.tmpcx,
                    cc.verify,
                    cc.arg,
                    &mut tid,
                    doc_needed,
                    err,
                    |doc, ok_ref| r3_eval_doc_pass(cc.plan, doc, ok_ref, err),
                )?;
                if ok {
                    n += 1;
                } else {
                    pm.offmask[wd] &= !low;
                }
                m &= m - 1;
            }
        }
        if any != 0 {
            let seen = sure;
            n += visible_offsets(cc, pm.blk, &mut sure, err)?;
            for wd in 0..SIFT_OFFMASK_WORDS {
                pm.offmask[wd] &= !(seen[wd] & !sure[wd]);
            }
        }
        Ok(n)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn verify_candidate_in_tmpcx(
    tmpcx: *mut c_void,
    verify: VerifyFn,
    arg: *mut c_void,
    tid: &mut CItemPointerData,
    doc_needed: bool,
    err: *mut SiftErrBuf,
    on_doc: impl FnOnce(*mut c_void, &mut bool) -> SiftStatus,
) -> Result<bool, SiftStatus> {
    // SAFETY: switches into `tmpcx` and always restores/resets it.
    unsafe {
        let old = r3_host_mcxt_switch(tmpcx);
        let mut doc: *mut c_void = ptr::null_mut();
        let mut ok = false;
        let st = if let Some(vcb) = verify {
            r3_eval_call_verify(vcb, arg, tid, doc_needed, &raw mut doc, &raw mut ok, err)
        } else {
            SiftStatus::Ok
        };
        let st = if st == SiftStatus::Ok && ok && doc_needed {
            on_doc(doc, &mut ok)
        } else {
            st
        };
        r3_host_mcxt_switch(old);
        r3_host_mcxt_reset(tmpcx);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        Ok(ok)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn eval_pages_rs(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: VerifyFn,
    arg: *mut c_void,
    page_fn: PageFn,
    step_fn: PageStepFn,
    fnarg: *mut c_void,
    next: NextRangeFn,
    next_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    // SAFETY: `plan` and `vis` are valid.
    unsafe {
        let tmpcx = crate::r3_bm25_ffi::host::host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift count",
            false,
            err,
        )?;
        let mut cc = CountCtx {
            plan,
            vis,
            verify,
            arg,
            tmpcx,
            sb: u32::MAX,
            allvis: [0; SIFT_PAGEMASK_WORDS],
        };
        let it = match iter_begin_rs(plan, false, err) {
            Ok(it) => it,
            Err(st) => {
                r3_host_mcxt_delete(tmpcx);
                return Err(st);
            }
        };
        if next.is_some() {
            sift_iter_ranges(it, next, next_arg);
        }
        let mut n = 0i64;
        let mut pm = core::mem::zeroed::<CSiftPageMatch>();
        let res = (|| -> Result<(), SiftStatus> {
            while iter_next_rs(&mut *it, &mut pm, err)? {
                check_interrupts(err)?;
                let left = if pm.recheck || (*plan).nattrs > 0 {
                    recheck_page(&mut cc, &mut pm, err)?
                } else {
                    visible_offsets(&mut cc, pm.blk, &mut pm.offmask, err)?
                };
                if left == 0 {
                    continue;
                }
                n += i64::from(left);
                if let Some(scb) = step_fn {
                    let mut cont = false;
                    status_ok(r3_eval_call_page_step(
                        scb,
                        fnarg,
                        pm.blk,
                        pm.offmask.as_ptr(),
                        &raw mut cont,
                        err,
                    ))?;
                    if !cont {
                        break;
                    }
                } else if let Some(fcb) = page_fn {
                    status_ok(r3_eval_call_page_fn(
                        fcb,
                        fnarg,
                        pm.blk,
                        pm.offmask.as_ptr(),
                        err,
                    ))?;
                }
            }
            Ok(())
        })();
        sift_iter_end(it);
        r3_host_mcxt_delete(tmpcx);
        res?;
        (*plan).stats.verified = n;
        Ok(n)
    }
}

unsafe fn count_group_rs(
    cc: &mut CountCtx,
    seg: *mut CSiftSegment,
    g: &SiftGrp,
    fs: *const CSiftFilterSB,
    delta: bool,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    // SAFETY: `seg` and `g` are valid.
    unsafe {
        let av = allvisible(cc, g.gid, err)?;
        let mut want = [0u64; 4];
        let mut bulk = [0u64; 4];
        let dirty =
            ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid, err)?;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            want[wd] = if !fs.is_null() {
                g.pages[wd] & (*fs).pages[wd]
            } else {
                g.pages[wd]
            };
            bulk[wd] = want[wd]
                & av[wd]
                & if !fs.is_null() {
                    (*fs).lossy[wd]
                } else {
                    !0u64
                };
        }
        let mut n = if delta {
            0i64
        } else if dirty {
            seg_live_count_rs(&mut *seg, g, bulk.as_ptr(), err)? as i64
        } else {
            i64::from(r3_seg_grp_count_mask(g, bulk.as_ptr()))
        };
        if bulk != want {
            let mut off = g.off;
            for wd in 0..SIFT_PAGEMASK_WORDS {
                let mut m = g.pages[wd];
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    let page = wd * 64 + bit;
                    if ((bulk[wd] >> bit) & 1) == 0 && ((want[wd] >> bit) & 1) != 0 {
                        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                        ptr::copy_nonoverlapping(off, mask.as_mut_ptr().cast(), g.w as usize);
                        let keep = fs.is_null()
                            || filter_page_mask(
                                (*cc.plan).filter,
                                fs,
                                page as c_int,
                                mask.as_mut_ptr(),
                            );
                        if keep {
                            let mut live_left = 1;
                            if dirty {
                                status_ok(sift_rs_r3_seg_live_mask(
                                    seg,
                                    g.gid,
                                    page as c_int,
                                    mask.as_mut_ptr(),
                                    &raw mut live_left,
                                    err,
                                ))?;
                            }
                            if live_left != 0 {
                                if delta {
                                    n -= i64::from(offmask_popcount(&mask));
                                }
                                let blk = (g.gid << SIFT_SB_SHIFT) | (page as u32);
                                n += i64::from(visible_offsets(cc, blk, &mut mask, err)?);
                            }
                        }
                    }
                    off = off.add(g.w as usize);
                    m &= m - 1;
                }
            }
        }
        r3_seg_sr_release(&raw mut (*seg).sr);
        Ok(n)
    }
}

unsafe fn count_by_df(plan: &CSiftPlan, err: *mut SiftErrBuf) -> Result<i64, SiftStatus> {
    // SAFETY: `plan.root`, `plan.leaves`, `plan.seg` are valid.
    unsafe {
        if (*plan.root).kind != EN_LEAF || !plan.filter.is_null() {
            return Ok(-1);
        }
        let l = &*plan.leaves.add((*plan.root).leaf as usize);
        if !l.m.is_null() || !l.phrase.is_null() {
            return Ok(-1);
        }
        let mut n = 0i64;
        for s in 0..(plan.nsegs as usize) {
            let mut stable = false;
            status_ok(sift_rs_r3_seg_live_stable(
                *plan.seg.add(s),
                &raw mut stable,
                err,
            ))?;
            let nt = *l.nterms.add(s);
            if nt > 1 || !stable {
                return Ok(-1);
            }
            if nt > 0 {
                n += i64::from((*(*l.terms.add(s))).info.ldf);
            }
        }
        Ok(n)
    }
}

unsafe fn count_visible_rs(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    next: NextRangeFn,
    next_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    // SAFETY: `plan` and `vis` are valid.
    unsafe {
        r3_eval_count_gate();
        let mut cc = CountCtx {
            plan,
            vis,
            verify: None,
            arg: ptr::null_mut(),
            tmpcx: ptr::null_mut(),
            sb: u32::MAX,
            allvis: [0; SIFT_PAGEMASK_WORDS],
        };
        let mut df_n = if next.is_some() {
            -1
        } else {
            count_by_df(&*plan, err)?
        };
        let mut delta = df_n >= 0;
        loop {
            let it = iter_begin_rs(plan, false, err)?;
            let mut n = if delta { df_n } else { 0 };
            if next.is_some() {
                sift_iter_ranges(it, next, next_arg);
            }
            let mut sb = 0u32;
            let res = (|| -> Result<(), SiftStatus> {
                while iter_find_sb_rs(&mut *it, &mut sb, err)? {
                    let flt_sb = iter_filter_sb(it);
                    for s in 0..((*plan).nsegs as usize) {
                        let g = *(*it).grp.add(s);
                        if !g.is_null() && (*g).gid == sb {
                            n += count_group_rs(
                                &mut cc,
                                *(*plan).seg.add(s),
                                &*g,
                                flt_sb,
                                delta,
                                err,
                            )?;
                        }
                    }
                    (*it).next_sb = sb + 1;
                    (*plan).stats.sb_scanned += 1;
                }
                Ok(())
            })();
            sift_iter_end(it);
            res?;
            let mut retry = false;
            if delta {
                for s in 0..((*plan).nsegs as usize) {
                    let mut stable = false;
                    status_ok(sift_rs_r3_seg_live_stable(
                        *(*plan).seg.add(s),
                        &raw mut stable,
                        err,
                    ))?;
                    if !stable {
                        delta = false;
                        df_n = 0;
                        retry = true;
                        break;
                    }
                }
            }
            if !retry {
                (*plan).stats.verified = n;
                return Ok(n);
            }
        }
    }
}

/* ---- C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_eval_pages(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: VerifyFn,
    arg: *mut c_void,
    page_fn: PageFn,
    step_fn: PageStepFn,
    fnarg: *mut c_void,
    next: NextRangeFn,
    next_arg: *mut c_void,
    range_copy: bool,
    out_n: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        if range_copy {
            let mut range = *plan;
            range.mcxt = r3_host_mcxt_current();
            match eval_pages_rs(
                &raw mut range,
                vis,
                verify,
                arg,
                page_fn,
                step_fn,
                fnarg,
                next,
                next_arg,
                err,
            ) {
                Ok(n) => {
                    (*plan).stats = range.stats;
                    *out_n = n;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        } else {
            match eval_pages_rs(
                plan, vis, verify, arg, page_fn, step_fn, fnarg, next, next_arg, err,
            ) {
                Ok(n) => {
                    *out_n = n;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_eval_count_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: VerifyFn,
    arg: *mut c_void,
    next: NextRangeFn,
    next_arg: *mut c_void,
    out_n: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let p = &*plan;
        let r = if !p.heap && p.bridge.is_null() && p.npleaf == 0 && p.nmhit == 0 && p.nattrs == 0 {
            count_visible_rs(plan, vis, next, next_arg, err)
        } else {
            eval_pages_rs(
                plan,
                vis,
                verify,
                arg,
                None,
                None,
                ptr::null_mut(),
                next,
                next_arg,
                err,
            )
        };
        match r {
            Ok(n) => {
                *out_n = n;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
