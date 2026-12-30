use crate::eval_abi::{
    CSiftFilterSB, CSiftPageMatch, CSiftPlan, EN_LEAF, eval_call_page_fn, eval_call_page_step,
    eval_call_verify, eval_count_gate, eval_doc_pass, eval_vis_filter_page, eval_vis_sb_mask,
};
use crate::host::{
    check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    res_out_to_status,
};
use crate::iter::{
    filter_page_mask, iter_begin_rs, iter_filter_sb, iter_find_sb_rs, iter_next_rs, sift_iter_end,
    sift_iter_ranges,
};
use crate::liveness::{seg_live_count_rs, seg_live_mask_rs, seg_live_stable_rs};
use crate::seg_abi::{
    CItemPointerData, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    SIFT_SEG_DIRTY, pc64, seg_sr_release, sift_block_sb,
};
use crate::segment::seg_sb_dirty_rs;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) type VerifyFn = Option<
    unsafe extern "C" fn(
        *mut c_void,
        *mut CItemPointerData,
        bool,
        *mut *mut sift_abi::handles::Varlena,
    ) -> bool,
>;
pub(super) type GroupVerifyFn = unsafe extern "C" fn(
    *mut c_void,
    *mut CItemPointerData,
    bool,
    *mut *mut sift_abi::handles::Varlena,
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
    pub(super) tmpcx: *mut sift_abi::HostMemCtx,
    pub(super) sb: u32,
    pub(super) allvis: [u64; SIFT_PAGEMASK_WORDS],
}
impl CountCtx {
    pub(super) unsafe fn open(
        name: &'static core::ffi::CStr,
        plan: *mut CSiftPlan,
        vis: *mut c_void,
        verify: VerifyFn,
        arg: *mut c_void,
    ) -> Result<(Self, *mut crate::eval_abi::CSiftMatchIter), SiftError> {
        let tmpcx = unsafe { mcxt_create(pg_mcxt_current(), name, false)? };
        let it = match unsafe { iter_begin_rs(plan, false) } {
            Ok(it) => it,
            Err(e) => {
                unsafe { pg_mcxt_delete(tmpcx) };
                return Err(e);
            }
        };
        Ok((
            Self {
                plan,
                vis,
                verify,
                arg,
                tmpcx,
                sb: u32::MAX,
                allvis: [0; SIFT_PAGEMASK_WORDS],
            },
            it,
        ))
    }
}
fn offmask_popcount(m: &[u64; SIFT_OFFMASK_WORDS]) -> c_int {
    let mut n = 0u32;
    for &w in m {
        n += pc64(w);
    }
    n as i32
}
unsafe fn allvisible(cc: &mut CountCtx, sb: u32) -> Result<[u64; SIFT_PAGEMASK_WORDS], SiftError> {
    if sb != cc.sb {
        cc.sb = sb;
        unsafe { eval_vis_sb_mask(cc.vis, sb, cc.allvis.as_mut_ptr())? };
    }
    Ok(cc.allvis)
}
pub(super) unsafe fn visible_offsets(
    cc: &mut CountCtx,
    blk: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
) -> Result<c_int, SiftError> {
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    unsafe {
        let av = allvisible(cc, sift_block_sb(blk))?;
        if ((av[page / 64] >> (page % 64)) & 1) != 0 {
            return Ok(offmask_popcount(offmask));
        }
        eval_vis_filter_page(cc.vis.cast(), blk, offmask.as_mut_ptr())
    }
}
unsafe fn recheck_page(cc: &mut CountCtx, pm: &mut CSiftPageMatch) -> Result<c_int, SiftError> {
    unsafe {
        let attrs = (&*cc.plan).nattrs > 0;
        let mut sure = [0u64; SIFT_OFFMASK_WORDS];
        let (mut any, mut n) = (0u64, 0);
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
                (&mut *cc.plan).stats.candidates += 1;
                let ok = verify_candidate_in_tmpcx(
                    cc.tmpcx,
                    cc.verify,
                    cc.arg,
                    &mut tid,
                    doc_needed,
                    |doc, ok_ref| {
                        *ok_ref = eval_doc_pass(cc.plan, doc);
                        Ok(())
                    },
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
            n += visible_offsets(cc, pm.blk, &mut sure)?;
            for wd in 0..SIFT_OFFMASK_WORDS {
                pm.offmask[wd] &= !(seen[wd] & !sure[wd]);
            }
        }
        Ok(n)
    }
}
pub(crate) unsafe fn verify_candidate_in_tmpcx(
    tmpcx: *mut sift_abi::HostMemCtx,
    verify: VerifyFn,
    arg: *mut c_void,
    tid: &mut CItemPointerData,
    doc_needed: bool,
    on_doc: impl FnOnce(*mut c_void, &mut bool) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(tmpcx);
        let (mut doc, mut ok) = (ptr::null_mut(), false);
        let res = (|| -> Result<bool, SiftError> {
            if let Some(vcb) = verify {
                ok = eval_call_verify(vcb, arg, tid, doc_needed, &raw mut doc)?;
            }
            if ok && doc_needed {
                on_doc(doc.cast(), &mut ok)?;
            }
            Ok(ok)
        })();
        drop(_old_mcxt);
        pg_mcxt_reset(tmpcx);
        res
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
) -> Result<i64, SiftError> {
    unsafe {
        let (mut cc, it) = CountCtx::open(c"sift count", plan, vis, verify, arg)?;
        if next.is_some() {
            sift_iter_ranges(it, next, next_arg);
        }
        let mut n = 0i64;
        let mut pm = <CSiftPageMatch as FromZeros>::new_zeroed();
        let res = (|| -> Result<(), SiftError> {
            while iter_next_rs(&mut *it, &mut pm)? {
                check_interrupts_err()?;
                let left = if pm.recheck || (&*plan).nattrs > 0 {
                    recheck_page(&mut cc, &mut pm)?
                } else {
                    visible_offsets(&mut cc, pm.blk, &mut pm.offmask)?
                };
                if left == 0 {
                    continue;
                }
                n += i64::from(left);
                if let Some(scb) = step_fn {
                    if !eval_call_page_step(scb, fnarg, pm.blk, pm.offmask.as_ptr())? {
                        break;
                    }
                } else if let Some(fcb) = page_fn {
                    eval_call_page_fn(fcb, fnarg, pm.blk, pm.offmask.as_ptr())?;
                }
            }
            Ok(())
        })();
        sift_iter_end(it);
        pg_mcxt_delete(cc.tmpcx);
        res?;
        (&mut *plan).stats.verified = n;
        Ok(n)
    }
}
unsafe fn count_group_rs(
    cc: &mut CountCtx,
    seg: *mut CSiftSegment,
    g: &SiftGrp,
    fs: *const CSiftFilterSB,
    delta: bool,
) -> Result<i64, SiftError> {
    unsafe {
        let av = allvisible(cc, g.gid)?;
        let mut want = [0u64; 4];
        let mut bulk = [0u64; 4];
        let dirty =
            ((&*seg).entry.flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(&mut *seg, g.gid)?;
        let fs_ref = (!fs.is_null()).then(|| &*fs);
        for wd in 0..SIFT_PAGEMASK_WORDS {
            want[wd] = match fs_ref {
                Some(f) => g.pages[wd] & f.pages[wd],
                None => g.pages[wd],
            };
            bulk[wd] = want[wd] & av[wd] & fs_ref.map_or(!0u64, |f| f.lossy[wd]);
        }
        let mut n = if delta {
            0i64
        } else if dirty {
            seg_live_count_rs(&mut *seg, g, bulk.as_ptr())? as i64
        } else {
            i64::from(crate::chunk::sift_grp_count_mask(g, bulk.as_ptr()) as u32)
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
                        sift_pg_base::guard::copy_opt(off, mask.as_mut_ptr().cast(), g.w as usize);
                        let keep = match fs_ref {
                            None => true,
                            Some(f) => filter_page_mask(
                                (&*cc.plan).filter,
                                f,
                                page as i32,
                                mask.as_mut_ptr(),
                            ),
                        };
                        if keep {
                            let live_left = if dirty {
                                seg_live_mask_rs(&mut *seg, g.gid, page as i32, mask.as_mut_ptr())?
                            } else {
                                1
                            };
                            if live_left != 0 {
                                if delta {
                                    n -= i64::from(offmask_popcount(&mask));
                                }
                                let blk = (g.gid << SIFT_SB_SHIFT) | (page as u32);
                                n += i64::from(visible_offsets(cc, blk, &mut mask)?);
                            }
                        }
                    }
                    off = off.add(g.w as usize);
                    m &= m - 1;
                }
            }
        }
        seg_sr_release(&raw mut (&mut *seg).sr);
        Ok(n)
    }
}
unsafe fn count_by_df(plan: &CSiftPlan) -> Result<i64, SiftError> {
    unsafe {
        let root = &*plan.root;
        if root.kind != EN_LEAF || !plan.filter.is_null() {
            return Ok(-1);
        }
        let l = &opt_slice(plan.leaves, plan.nleaves.max(0) as usize)[root.leaf as usize];
        if !l.m.is_null() || !l.phrase.is_null() {
            return Ok(-1);
        }
        let nsegs = plan.nsegs.max(0) as usize;
        let segs = opt_slice(plan.seg, nsegs);
        let nterms = opt_slice(l.nterms, nsegs);
        let terms = opt_slice(l.terms, nsegs);
        let mut n = 0i64;
        for ((&seg, &nt), &ts) in segs.iter().zip(nterms.iter()).zip(terms.iter()) {
            let stable = seg_live_stable_rs(&mut *seg)?;
            if nt > 1 || !stable {
                return Ok(-1);
            }
            if nt > 0 {
                n += i64::from((&*ts).info.ldf);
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
) -> Result<i64, SiftError> {
    unsafe {
        eval_count_gate()?;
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
            count_by_df(&*plan)?
        };
        let mut delta = df_n >= 0;
        loop {
            let it_ptr = iter_begin_rs(plan, false)?;
            let it = &mut *it_ptr;
            let mut n = if delta { df_n } else { 0 };
            if next.is_some() {
                sift_iter_ranges(it_ptr, next, next_arg);
            }
            let mut sb = 0u32;
            let nsegs = (&*plan).nsegs.max(0) as usize;
            let res = (|| -> Result<(), SiftError> {
                while iter_find_sb_rs(it, &mut sb)? {
                    let flt_sb = iter_filter_sb(it);
                    let grps = opt_slice(it.grp, nsegs);
                    let segs = opt_slice((&*plan).seg, nsegs);
                    for (&g, &seg) in grps.iter().zip(segs.iter()) {
                        if !g.is_null() && (&*g).gid == sb {
                            n += count_group_rs(&mut cc, seg, &*g, flt_sb, delta)?;
                        }
                    }
                    it.next_sb = sb + 1;
                    (&mut *plan).stats.sb_scanned += 1;
                }
                Ok(())
            })();
            sift_iter_end(it_ptr);
            res?;
            let mut retry = false;
            if delta {
                for &seg in opt_slice((&*plan).seg, nsegs) {
                    if !seg_live_stable_rs(&mut *seg)? {
                        delta = false;
                        df_n = 0;
                        retry = true;
                        break;
                    }
                }
            }
            if !retry {
                (&mut *plan).stats.verified = n;
                return Ok(n);
            }
        }
    }
}
/* ---- C-ABI entrypoints ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_eval_pages(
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
    out_n: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if range_copy {
            let mut range = *plan;
            range.mcxt = pg_mcxt_current();
            let res = eval_pages_rs(
                &raw mut range,
                vis,
                verify,
                arg,
                page_fn,
                step_fn,
                fnarg,
                next,
                next_arg,
            );
            if res.is_ok() {
                (*plan).stats = range.stats;
            }
            res_out_to_status(res, out_n, err)
        } else {
            res_out_to_status(
                eval_pages_rs(
                    plan, vis, verify, arg, page_fn, step_fn, fnarg, next, next_arg,
                ),
                out_n,
                err,
            )
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_eval_count_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: VerifyFn,
    arg: *mut c_void,
    next: NextRangeFn,
    next_arg: *mut c_void,
    out_n: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &*plan;
        let r = if !p.heap && p.bridge.is_null() && p.npleaf == 0 && p.nmhit == 0 && p.nattrs == 0 {
            count_visible_rs(plan, vis, next, next_arg)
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
            )
        };
        res_out_to_status(r, out_n, err)
    }
}
