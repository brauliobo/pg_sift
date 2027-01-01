use crate::eval_abi::{CSiftPlan, sum_ub_slack};
use crate::host::check_interrupts_err;
use crate::kernels::sift_kern;
use crate::posting_tf_api::sift_post_group_tf;
use crate::rank_abi::block_pages;
use crate::rank_abi::{
    BlockMask, RankSeg, RankWork, RkTerm, SIFT_KERN_SLOTS, rank_post_block_tf, sum_margin, term_blk_bounds,
};
use crate::rank_bounds::term_bound_find_rs;
use crate::seg_abi::OffsetMask;
use crate::seg_abi::{CSiftSegment, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_KERN_PAD, pc64};
use crate::segment::seg_nfields_rs;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use sift_host::SiftError;
use sift_pg_core::bm25::simd::{SIFT_VEC_PRED_AND, SIFT_VEC_PRED_OR, SiftGrp};
const BLK_TF_LAZY_MAX: c_int = 3;
pub(super) const STAT_BRIDGE_DOCMAP_SKIPS: c_int = 1;
pub(super) const STAT_BMW_KID_SKIPS: c_int = 11;
pub(crate) fn seg_rewind_rs(rs: &mut RankSeg<'_>) {
    for pc in &mut rs.cs.posting {
        crate::posting_tf_api::post_rewind(unsafe { pc.write() });
    }
    rs.epoch = rs.epoch.wrapping_add(1);
}
pub(crate) unsafe fn term_locate_bound(seg: &mut CSiftSegment, has_live_bounds: bool, t: &mut RkTerm<'_>, gid: u32) {
    unsafe {
        let bound = term_bound_find_rs(t, gid);
        t.located = true;
        t.present = bound.is_some();
        if let Some(g) = bound {
            t.eff_bb = term_blk_bounds(seg, has_live_bounds, t.post_off, gid, &g.blk_bound);
        }
    }
}
pub(super) fn term_mask(g: &SiftGrp, b: usize, out: &mut BlockMask) -> bool {
    let mut pm = block_pages(&g.pages, b);
    if pm == 0 {
        return false;
    }
    let mut idx = sift_bm25::segment::masks::pages_before(&g.pages, b * SIFT_BLK_PAGES) as u32;
    *out = [OffsetMask::default(); SIFT_BLK_PAGES];
    unsafe {
        while pm != 0 {
            let pg = pm.trailing_zeros() as usize;
            sift_pg_base::guard::copy_opt(
                g.off.add((idx as usize) * (g.w as usize)),
                out[pg].as_mut_ptr().cast(),
                g.w as usize,
            );
            idx += 1;
            pm &= pm - 1;
        }
    }
    true
}
pub(super) fn kids_skip(
    rs: &mut RankSeg<'_>,
    mut theta: f32,
    n: usize,
    ord: &[c_int],
    rest: &[f64],
    ub: &[f32],
    have_ug: bool,
) {
    let margin = sum_margin(n as i32, theta);
    let mut m = n;
    for (k, &ord_k) in ord.iter().enumerate().take(n) {
        let lf = ord_k as usize;
        if !rs.leaf_kid[lf] {
            theta = f32::NEG_INFINITY;
        }
        rs.ordpos[lf] = if have_ug { -((k as i32) + 2) } else { k as i32 };
    }
    if have_ug {
        for i in 0..rs.ug.len() {
            let leaf = rs.kidleaf[i];
            if leaf >= 0 && rs.ug[i].is_some() && rs.ordpos[leaf as usize] <= -2 {
                rs.ordpos[leaf as usize] = -(rs.ordpos[leaf as usize] + 2);
            }
        }
    }
    if theta > f32::NEG_INFINITY && n > 1 {
        let mut missing = 0.0f64;
        for k in 1..n {
            let prev = ord[k - 1] as usize;
            if have_ug && rs.ordpos[prev] < 0 {
                missing += f64::from(ub[prev]);
            }
            if rest[k - 1] + missing + f64::from(margin) <= f64::from(theta) {
                m = k;
                break;
            }
        }
    }
    for i in 0..rs.ug.len() {
        let kl = rs.kidleaf[i];
        rs.kidskip[i] = m < n && kl >= 0 && !(rs.ordpos[kl as usize] >= 0 && (rs.ordpos[kl as usize] as usize) < m);
    }
    for &lf in ord.iter().take(n) {
        rs.ordpos[lf as usize] = -1;
    }
}
pub(super) fn kids_mask(rs: &RankSeg<'_>, b: usize, live: u32, wk: &mut RankWork) {
    wk.res = [OffsetMask::default(); SIFT_BLK_PAGES];
    unsafe {
        for i in 0..rs.ug.len() {
            let Some(g) = rs.ug[i].as_ref().filter(|_| !rs.kidskip[i]) else { continue };
            let mut pm = block_pages(&g.pages, b);
            if pm == 0 {
                continue;
            }
            let mut idx = sift_bm25::segment::masks::pages_before(&g.pages, b * SIFT_BLK_PAGES) as u32;
            while pm != 0 {
                let pg = pm.trailing_zeros() as usize;
                if ((live >> pg) & 1) != 0 {
                    let mut tmp = OffsetMask::default();
                    sift_pg_base::guard::copy_opt(
                        g.off.add((idx as usize) * (g.w as usize)),
                        tmp.as_mut_ptr().cast(),
                        g.w as usize,
                    );
                    let nw = (g.w as usize).div_ceil(8);
                    for (dst, &src) in wk.res[pg].iter_mut().zip(tmp.iter()).take(nw) {
                        *dst |= src;
                    }
                }
                idx += 1;
                pm &= pm - 1;
            }
        }
    }
}
fn term_bases(t: &mut RkTerm<'_>, g: &SiftGrp) {
    unsafe {
        let mut n = 0u32;
        t.based = true;
        t.tf_whole = false;
        t.nblk_tf = 0;
        t.all_tf1 = crate::posting_tf_api::sift_post_group_all_tf1(t.gc.write());
        if t.all_tf1 && !crate::posting_api::sift_post_has_bmw128(t.gc.read()) {
            return;
        }
        let size = sift_bm25::bitmap::pages_count(&g.pages) as usize * g.w as usize;
        let mut offsets = sift_pg_base::guard::opt_slice(g.off, size);
        for b in 0..SIFT_BLKS_PER_SB {
            let np = pc64(block_pages(&g.pages, b)) as usize;
            let len = np * (g.w as usize);
            t.base[b] = n;
            let (block, rest) = offsets.split_at(len);
            n += (crate::active_kernels().popcount)(block.as_ptr(), block.len()) as u32;
            offsets = rest;
        }
        t.base[SIFT_BLKS_PER_SB] = n;
    }
}
pub(super) unsafe fn term_block_tf<'a>(
    t: &'a mut RkTerm<'_>,
    g: &SiftGrp,
    b: usize,
    blk_tf: &'a mut [u8; crate::rank_abi::BLK_SLOTS + SIFT_KERN_PAD],
) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        if !t.based {
            term_bases(t, g);
        }
        if t.all_tf1 {
            return Ok(None);
        }
        let rank = t.base[b];
        let cnt = t.base[b + 1] - rank;
        let total_n = t.base[SIFT_BLKS_PER_SB];
        if !t.tf_whole && (t.nblk_tf >= BLK_TF_LAZY_MAX || cnt * 3 >= total_n) {
            let need = (total_n as usize) + SIFT_KERN_PAD;
            if t.tf.len() < need {
                t.tf.resize(need.max(t.tf.len() * 2), 0);
            }
            sift_post_group_tf(t.gc.write(), t.tf.as_mut_ptr());
            t.tf_whole = true;
        }
        if t.tf_whole {
            return Ok(Some(&t.tf[rank as usize..]));
        }
        rank_post_block_tf(t.gc.write(), rank, cnt, total_n, blk_tf)?;
        t.nblk_tf += 1;
        Ok(Some(blk_tf))
    }
}
#[inline]
pub(super) fn term_group<'c>(t: &'c RkTerm<'_>, b: usize) -> Option<&'c SiftGrp> {
    t.g.as_ref().filter(|g| block_pages(&g.pages, b) != 0)
}
pub(crate) unsafe fn block_terms_rs(
    p: &mut CSiftPlan,
    rs: &mut RankSeg<'_>,
    b: usize,
    theta: f32,
    ub: &mut [f32],
) -> Result<bool, SiftError> {
    let nl = p.nleaves as usize;
    unsafe {
        let seg = p.segments.get_mut(rs.s);
        let seg_nf = seg_nfields_rs(seg)?;
        for (i, ub_i) in ub.iter_mut().enumerate().take(nl) {
            *ub_i = 0.0;
            let l = &*p.leaves.add(i);
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(rs.s) as usize;
            let first = rs.first[i];
            for j in 0..nt {
                let t = &mut rs.term[first + j];
                let group = term_group(t, b).copied();
                t.act = group.is_some();
                if let Some(g) = &group {
                    let mut v = t.ubw * f32::from(t.eff_bb[b]);
                    if crate::posting_api::sift_post_has_bmw128(t.gc.read()) {
                        let bm = if l.field != 0 && p.fscored && seg_nf > 0 {
                            &p.bmf[usize::from(l.field - 1)]
                        } else {
                            &p.bm
                        };
                        if !t.based {
                            term_bases(t, g);
                        }
                        let gbase = g.base;
                        let bmw_ub = crate::posting_tf_api::sift_post_bmw128_ub(
                            t.gc.read(),
                            gbase + t.base[b],
                            gbase + t.base[b + 1],
                            bm.k1,
                            bm.b,
                            bm.avgdl,
                            t.w,
                        );
                        if bmw_ub >= 0.0 && bmw_ub < v {
                            v = bmw_ub;
                        }
                    }
                    t.blk_ub = v;
                    if v > *ub_i {
                        *ub_i = v;
                    }
                } else {
                    t.blk_ub = 0.0;
                }
            }
        }
        let total: f64 = ub.iter().take(nl).map(|&v| f64::from(v)).sum();
        let slack = sum_ub_slack(p.nleaves);
        if total * slack <= f64::from(theta) {
            return Ok(false);
        }
        for (i, &ub_i) in ub.iter().enumerate().take(nl) {
            let l = &*p.leaves.add(i);
            let nt = *l.nterms.add(rs.s) as usize;
            if !l.scoring || nt <= 1 {
                continue;
            }
            let other = total - f64::from(ub_i);
            let first = rs.first[i];
            for j in 0..nt {
                let t = &mut rs.term[first + j];
                let v = if t.act { t.blk_ub } else { 0.0 };
                t.act = t.act && (v >= ub_i || (other + f64::from(v)) * slack > f64::from(theta));
            }
        }
        Ok(true)
    }
}
pub(crate) fn block_live_rs(p: &CSiftPlan, rs: &RankSeg<'_>, b: usize, theta: f32) -> u32 {
    let mut pub_arr = [0.0f32; SIFT_BLK_PAGES];
    unsafe {
        for (i, l) in sift_pg_base::guard::opt_slice(p.leaves, p.nleaves.max(0) as usize).iter().enumerate() {
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(rs.s) as usize;
            let first = rs.first[i];
            if nt == 1 {
                let t = &rs.term[first];
                if t.act
                    && let Some(g) = term_group(t, b)
                {
                    let v = t.blk_ub;
                    let mut m = block_pages(&g.pages, b);
                    while m != 0 {
                        pub_arr[m.trailing_zeros() as usize] += v;
                        m &= m - 1;
                    }
                }
                continue;
            }
            let mut lm = [0.0f32; SIFT_BLK_PAGES];
            for j in 0..nt {
                let t = &rs.term[first + j];
                let Some(g) = term_group(t, b).filter(|_| t.act) else { continue };
                let v = t.blk_ub;
                let mut m = block_pages(&g.pages, b);
                while m != 0 {
                    let pg = m.trailing_zeros() as usize;
                    if v > lm[pg] {
                        lm[pg] = v;
                    }
                    m &= m - 1;
                }
            }
            for pg in 0..SIFT_BLK_PAGES {
                pub_arr[pg] += lm[pg];
            }
        }
    }
    let mut live = 0u32;
    for (pg, &v) in pub_arr.iter().enumerate() {
        if v > theta {
            live |= 1u32 << pg;
        }
    }
    live
}
pub(super) fn zero_rows(buf: &mut [f32; crate::rank_abi::BLK_SLOTS], mask: &BlockMask) {
    for (pg, row) in mask.iter().enumerate() {
        if row.iter().any(|&w| w != 0) {
            let start = pg * SIFT_KERN_SLOTS;
            buf[start..start + SIFT_KERN_SLOTS].fill(0.0);
        }
    }
}
fn add_rows(dst: &mut [f32; crate::rank_abi::BLK_SLOTS], src: &[f32; crate::rank_abi::BLK_SLOTS], mask: &BlockMask) {
    for (pg, row) in mask.iter().enumerate() {
        for (k, &word) in row.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let idx = pg * SIFT_KERN_SLOTS + k * 64 + m.trailing_zeros() as usize;
                dst[idx] += src[idx];
                m &= m - 1;
            }
        }
    }
}
#[inline]
fn mask_any(m: &BlockMask) -> bool {
    m.iter().any(|r| r.iter().any(|&w| w != 0))
}
pub(super) enum ScorePass {
    Candidates,
    Survivors,
    Partial,
}

fn combine(dst: &mut BlockMask, a: Option<&BlockMask>, b: &BlockMask, op: c_int) {
    let dst = dst.as_flattened_mut();
    let target = dst.as_mut_ptr();
    let left = a.map_or(target.cast_const(), |mask| mask.as_flattened().as_ptr());
    unsafe { (crate::active_kernels().vop)(target, left, b.as_flattened().as_ptr(), dst.len(), op) }
}

pub(super) unsafe fn leaf_accum(
    p: &CSiftPlan,
    rs: &mut RankSeg<'_>,
    leaf: usize,
    b: usize,
    pass: ScorePass,
    wk: &mut RankWork,
) -> Result<(), SiftError> {
    unsafe {
        let l = &*p.leaves.add(leaf);
        let nt = *l.nterms.add(rs.s) as usize;
        let first = rs.first[leaf];
        let knorm = if l.field != 0 { wk.lknorm[usize::from(l.field - 1)] } else { wk.knorm.as_ptr() };
        let (cand_in, dst) = match pass {
            ScorePass::Candidates => (&wk.cand, &mut wk.scores),
            ScorePass::Survivors => (&wk.res, &mut wk.scores),
            ScorePass::Partial => (&wk.res, &mut wk.part),
        };
        let candidates = if !rs.phrase_group.is_empty() && l.optional >= 0 {
            if !rs.phrase_group[l.optional as usize].as_ref().is_some_and(|g| term_mask(g, b, &mut wk.flt)) {
                return Ok(());
            }
            combine(&mut wk.flt, None, cand_in, SIFT_VEC_PRED_AND);
            &wk.flt
        } else {
            cand_in
        };
        let mut np = 0usize;
        for j in 0..nt {
            let t = &rs.term[first + j];
            if t.act && term_group(t, b).is_some() {
                np += 1;
            }
        }
        if np == 0 {
            return Ok(());
        }
        if np > 1 {
            wk.lu = [OffsetMask::default(); SIFT_BLK_PAGES];
            for j in 0..nt {
                let t = &rs.term[first + j];
                if t.act
                    && let Some(g) = term_group(t, b)
                {
                    term_mask(g, b, &mut wk.tm);
                    combine(&mut wk.tmc, Some(&wk.tm), candidates, SIFT_VEC_PRED_AND);
                    combine(&mut wk.lu, None, &wk.tmc, SIFT_VEC_PRED_OR);
                }
            }
            if !mask_any(&wk.lu) {
                return Ok(());
            }
            zero_rows(&mut wk.leafbuf, &wk.lu);
        }
        let kern = &*sift_kern.load(AtomOrd::Acquire);
        let mut is_first = true;
        for j in 0..nt {
            if (j & 63) == 0 {
                check_interrupts_err()?;
            }
            let t = &mut rs.term[first + j];
            let Some(g) = term_group(t, b).filter(|_| t.act).copied() else { continue };
            term_mask(&g, b, &mut wk.tm);
            combine(&mut wk.tmc, Some(&wk.tm), candidates, SIFT_VEC_PRED_AND);
            if !mask_any(&wk.tmc) {
                continue;
            }
            let out_ptr = if !is_first {
                zero_rows(&mut wk.tmp, &wk.tmc);
                wk.tmp.as_mut_ptr()
            } else if np == 1 {
                dst.as_mut_ptr()
            } else {
                wk.leafbuf.as_mut_ptr()
            };
            let tf_ptr = term_block_tf(t, &g, b, &mut wk.blk_tf)?.map_or(ptr::null(), <[u8]>::as_ptr);
            (kern.bm25_sel)(
                out_ptr,
                wk.tm[0].as_ptr(),
                candidates.as_flattened().as_ptr(),
                SIFT_BLK_PAGES as i32,
                tf_ptr,
                knorm,
                t.w,
            );
            if !is_first {
                (kern.max_merge)(wk.leafbuf.as_mut_ptr(), wk.tmp.as_ptr(), wk.tmc[0].as_ptr(), SIFT_BLK_PAGES as i32);
            }
            is_first = false;
        }
        if np > 1 {
            add_rows(dst, &wk.leafbuf, &wk.lu);
        }
    }
    Ok(())
}
