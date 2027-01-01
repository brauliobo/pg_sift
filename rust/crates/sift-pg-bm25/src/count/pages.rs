use crate::eval_abi::{
    CSiftFilterSB, CSiftPageMatch, CSiftPlan, EN_LEAF, eval_count_gate, eval_vis_filter_page, eval_vis_sb_mask,
};
use crate::host::{check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete};
use crate::iter::{
    filter_page_mask, iter_begin_rs, iter_filter_sb, iter_find_sb_rs, iter_next_rs, sift_iter_end, sift_iter_ranges,
};
use crate::liveness::{seg_live_count_rs, seg_live_mask_rs, seg_live_stable_rs};
use crate::seg_abi::{
    CItemPointerData, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, pc64,
    seg_sr_release, sift_block_sb,
};
use crate::seg_abi::{GroupPages, OffsetMask, PageMask};
use crate::segment::seg_sb_dirty_rs;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use super::{Verifier, in_scratch, verify_candidate};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) type NextRangeFn = Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>;
pub(super) struct CountCtx {
    pub(super) plan: *mut CSiftPlan,
    pub(super) vis: *mut c_void,

    pub(super) tmpcx: *mut sift_abi::HostMemCtx,
    pub(super) sb: u32,
    pub(super) allvis: PageMask,
}
impl CountCtx {
    pub(super) unsafe fn open<'a>(
        name: &'static core::ffi::CStr,
        plan: &mut CSiftPlan,
        vis: &mut sift_pg_base::abi::engine::CSiftVis,
    ) -> Result<(Self, &'a mut crate::eval_abi::CSiftMatchIter<'a>), SiftError> {
        let tmpcx = unsafe { mcxt_create(pg_mcxt_current().as_ref(), name, false)? };
        let it = match unsafe { iter_begin_rs(plan, false) } {
            Ok(it) => it,
            Err(e) => {
                unsafe { pg_mcxt_delete(Some(tmpcx)) };
                return Err(e);
            }
        };
        Ok((
            Self {
                plan: core::ptr::from_mut(plan),
                vis: core::ptr::from_mut(vis).cast(),
                tmpcx: tmpcx.as_ptr(),
                sb: u32::MAX,
                allvis: PageMask::default(),
            },
            it,
        ))
    }
}
fn offmask_popcount(m: &OffsetMask) -> c_int {
    let mut n = 0u32;
    for &w in m {
        n += pc64(w);
    }
    n as i32
}
unsafe fn allvisible(cc: &mut CountCtx, sb: u32) -> Result<PageMask, SiftError> {
    if sb != cc.sb {
        cc.sb = sb;
        unsafe { eval_vis_sb_mask(&mut *cc.vis.cast(), sb, &mut cc.allvis)? };
    }
    Ok(cc.allvis)
}
pub(super) unsafe fn visible_offsets(
    cc: &mut CountCtx,
    blk: u32,
    offmask: &mut OffsetMask,
) -> Result<c_int, SiftError> {
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    unsafe {
        let av = allvisible(cc, sift_block_sb(blk))?;
        if ((av[page / 64] >> (page % 64)) & 1) != 0 {
            return Ok(offmask_popcount(offmask));
        }
        eval_vis_filter_page(&mut *cc.vis.cast(), blk, offmask)
    }
}
unsafe fn recheck_page(
    cc: &mut CountCtx,
    pm: &mut CSiftPageMatch,
    verify: &mut impl FnMut(&CSiftPlan, &mut CItemPointerData, bool) -> Result<bool, SiftError>,
) -> Result<c_int, SiftError> {
    unsafe {
        let attrs = (&*cc.plan).nattrs > 0;
        let mut sure = OffsetMask::default();
        let (mut any, mut n) = (0u64, 0);
        for (wd, sw) in sure.iter_mut().enumerate() {
            *sw = if pm.recheck { pm.sure[wd] } else { pm.offmask[wd] };
            if attrs {
                *sw &= pm.attr_sure[wd];
            }
            any |= *sw;
            let mut m = pm.offmask[wd] & !*sw;
            while m != 0 {
                let low = m & m.wrapping_neg();
                let mut tid = CItemPointerData::new(pm.blk, (wd * 64 + m.trailing_zeros() as usize + 1) as u16);
                let doc_needed = pm.recheck && (pm.sure[wd] & low) == 0;
                (&mut *cc.plan).stats.candidates += 1;
                let ok = in_scratch(cc.tmpcx.as_ref(), || verify(&*cc.plan, &mut tid, doc_needed))?;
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
unsafe fn eval_pages_rs(
    plan: &mut CSiftPlan,
    vis: &mut sift_pg_base::abi::engine::CSiftVis,
    start: impl FnOnce(&mut crate::eval_abi::CSiftMatchIter<'_>),
    mut verify: impl FnMut(&CSiftPlan, &mut CItemPointerData, bool) -> Result<bool, SiftError>,
    mut emit: impl FnMut(u32, &OffsetMask) -> Result<bool, SiftError>,
) -> Result<i64, SiftError> {
    unsafe {
        let (mut cc, it) = CountCtx::open(c"sift count", plan, vis)?;
        start(&mut *it);
        let mut n = 0i64;
        let mut pm = <CSiftPageMatch as FromZeros>::new_zeroed();
        let res = (|| -> Result<(), SiftError> {
            while iter_next_rs(&mut *it, &mut pm)? {
                check_interrupts_err()?;
                let left = if pm.recheck || (&*plan).nattrs > 0 {
                    recheck_page(&mut cc, &mut pm, &mut verify)?
                } else {
                    visible_offsets(&mut cc, pm.blk, &mut pm.offmask)?
                };
                if left == 0 {
                    continue;
                }
                n += i64::from(left);
                if !emit(pm.blk, &pm.offmask)? {
                    break;
                }
            }
            Ok(())
        })();
        sift_iter_end(it);
        pg_mcxt_delete(cc.tmpcx.as_ref());
        res?;
        (&mut *plan).stats.verified = n;
        Ok(n)
    }
}
unsafe fn count_group_rs(
    cc: &mut CountCtx,
    seg: &mut CSiftSegment,
    g: &SiftGrp,
    fs: Option<&CSiftFilterSB>,
    delta: bool,
) -> Result<i64, SiftError> {
    unsafe {
        let av = allvisible(cc, g.gid)?;
        let mut want = GroupPages::default();
        let mut bulk = GroupPages::default();
        let dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0 && seg_sb_dirty_rs(seg, g.gid)?;
        let fs_ref = fs;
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
            seg_live_count_rs(seg, g, &bulk)? as i64
        } else {
            i64::from(crate::chunk::sift_grp_count_mask(g, &bulk) as u32)
        };
        if bulk != want {
            let mut off = g.off;
            for wd in 0..SIFT_PAGEMASK_WORDS {
                let mut m = g.pages[wd];
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    let page = wd * 64 + bit;
                    if ((bulk[wd] >> bit) & 1) == 0 && ((want[wd] >> bit) & 1) != 0 {
                        let mut mask = OffsetMask::default();
                        sift_pg_base::guard::copy_opt(off, mask.as_mut_ptr().cast(), g.w as usize);
                        let keep = match fs_ref {
                            None => true,
                            Some(f) => filter_page_mask((&*cc.plan).filter.as_ref(), f, page as i32, &mut mask),
                        };
                        if keep {
                            let live_left =
                                if dirty { seg_live_mask_rs(seg, g.gid, page as i32, &mut mask)? } else { 1 };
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
        seg_sr_release(&mut seg.sr);
        Ok(n)
    }
}
unsafe fn count_by_df(plan: &mut CSiftPlan) -> Result<i64, SiftError> {
    unsafe {
        let root = &*plan.root;
        if root.kind != EN_LEAF || !plan.filter.is_null() {
            return Ok(-1);
        }
        let l = &opt_slice(plan.leaves, plan.nleaves.max(0) as usize)[root.leaf as usize];
        if !l.m.is_null() || !l.phrase.is_null() {
            return Ok(-1);
        }
        let nsegs = plan.segments.len();

        let nterms = opt_slice(l.nterms, nsegs);
        let terms = opt_slice(l.terms, nsegs);
        let mut n = 0i64;
        for ((seg, &nt), &ts) in plan.segments.iter_mut().zip(nterms.iter()).zip(terms.iter()) {
            let stable = seg_live_stable_rs(seg)?;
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
    plan: &mut CSiftPlan,
    vis: &mut sift_pg_base::abi::engine::CSiftVis,
    next: NextRangeFn,
    next_arg: &crate::parallel::CSiftPar,
) -> Result<i64, SiftError> {
    unsafe {
        eval_count_gate()?;
        let mut cc = CountCtx {
            plan: core::ptr::from_mut(plan),
            vis: core::ptr::from_mut(vis).cast(),
            tmpcx: ptr::null_mut(),
            sb: u32::MAX,
            allvis: PageMask::default(),
        };
        let mut df_n = if next.is_some() { -1 } else { count_by_df(plan)? };
        let mut delta = df_n >= 0;
        loop {
            let it_ptr = iter_begin_rs(plan, false)?;
            let it = &mut *it_ptr;
            let mut n = if delta { df_n } else { 0 };
            if next.is_some() {
                sift_iter_ranges(it, next, ptr::from_ref(next_arg).cast_mut().cast());
            }
            let mut sb = 0u32;
            let nsegs = (&*plan).segments.len();
            let res = (|| -> Result<(), SiftError> {
                while iter_find_sb_rs(it, &mut sb)? {
                    let flt_sb = iter_filter_sb(it);
                    let grps = opt_slice(it.grp, nsegs);

                    for (&g, seg) in grps.iter().zip((&mut *plan).segments.iter_mut()) {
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
                for seg in (&mut *plan).segments.iter_mut() {
                    if !seg_live_stable_rs(seg)? {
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
pub(crate) unsafe fn pages_from(
    plan: &mut CSiftPlan,
    vis: &mut sift_pg_base::abi::engine::CSiftVis,
    first: u32,
    verify: impl FnMut(&CSiftPlan, &mut CItemPointerData, bool) -> Result<bool, SiftError>,
    emit: impl FnMut(u32, &OffsetMask) -> Result<bool, SiftError>,
) -> Result<i64, SiftError> {
    unsafe {
        let mut range = CSiftPlan { mcxt: pg_mcxt_current(), segments: core::mem::take(&mut plan.segments), ..*plan };
        let res = eval_pages_rs(&mut range, vis, |it| crate::iter::iter_start_at(it, first), verify, emit);
        plan.segments = range.segments;
        if res.is_ok() {
            (*plan).stats = range.stats;
        }
        res
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn count_ranges(
    plan: &mut CSiftPlan,
    vis: &mut sift_pg_base::abi::engine::CSiftVis,
    verify: Verifier,
    next: NextRangeFn,
    next_arg: &crate::parallel::CSiftPar,
) -> Result<i64, SiftError> {
    unsafe {
        let p = &*plan;
        if !p.heap && p.bridge.is_null() && p.npleaf == 0 && p.nmhit == 0 && p.nattrs == 0 {
            count_visible_rs(plan, vis, next, next_arg)
        } else {
            eval_pages_rs(
                plan,
                vis,
                |it| {
                    if next.is_some() {
                        sift_iter_ranges(it, next, ptr::from_ref(next_arg).cast_mut().cast())
                    }
                },
                |plan, tid, needs_doc| {
                    verify_candidate(verify, tid, needs_doc, |doc| crate::phrase_api::doc_pass(plan, doc, None))
                },
                |_, _| Ok(true),
            )
        }
    }
}
