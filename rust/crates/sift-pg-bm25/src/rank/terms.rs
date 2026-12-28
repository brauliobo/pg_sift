use crate::eval_abi::{CSiftPlan, sum_ub_slack};
use crate::host::check_interrupts;
use crate::kernels::sift_kern;
use crate::rank_abi::{
    BlockMask, RankSeg, RankWork, RkTerm, SIFT_KERN_SLOTS, rank_cur_rewind_list, rank_offmask_and,
    rank_offmask_or, rank_post_block_tf, sum_margin, term_blk_bounds,
};
use crate::rank_bounds::term_bound_find_rs;
use crate::seg_abi::{
    CSiftSegment, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_KERN_PAD, pc64, seg_post_group_tf,
};
use crate::segment::sift_rs_r3_seg_nfields;
use crate::status::status_ok;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::bm25::simd::SiftGrp;
const BLK_TF_LAZY_MAX: c_int = 3;
pub(super) const STAT_BRIDGE_DOCMAP_SKIPS: c_int = 1;
pub(super) const STAT_BMW_KID_SKIPS: c_int = 11;
pub(crate) fn seg_rewind_rs(rs: &mut RankSeg) {
    unsafe { rank_cur_rewind_list(rs.cs.posting) };
    rs.epoch = rs.epoch.wrapping_add(1);
}
pub(crate) unsafe fn term_locate_bound(
    seg: *mut CSiftSegment,
    has_live_bounds: bool,
    t: &mut RkTerm,
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        t.bb = term_bound_find_rs(t, gid, err)?;
        t.located = true;
        if !t.bb.is_null() {
            t.eff_bb = term_blk_bounds(seg, has_live_bounds, t.post_off, gid, &(*t.bb).blk_bound);
        }
    }
    Ok(())
}
pub(super) fn term_mask(g: &SiftGrp, b: usize, out: &mut BlockMask) -> bool {
    let mut pm = (g.pages[b / 4] >> ((b % 4) * 16)) & 0xffff;
    if pm == 0 {
        return false;
    }
    let mut idx = 0u32;
    for wd in 0..(b / 4) {
        idx += pc64(g.pages[wd]);
    }
    idx += pc64(g.pages[b / 4] & ((1u64 << ((b % 4) * 16)) - 1));
    *out = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    unsafe {
        while pm != 0 {
            let pg = pm.trailing_zeros() as usize;
            ptr::copy_nonoverlapping(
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
    rs: &mut RankSeg,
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
            if leaf >= 0 && !rs.ug[i].is_null() && rs.ordpos[leaf as usize] <= -2 {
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
        rs.kidskip[i] = m < n
            && kl >= 0
            && !(rs.ordpos[kl as usize] >= 0 && (rs.ordpos[kl as usize] as usize) < m);
    }
    for &lf in ord.iter().take(n) {
        rs.ordpos[lf as usize] = -1;
    }
}
pub(super) fn kids_mask(rs: &RankSeg, b: usize, live: u32, wk: &mut RankWork) {
    wk.res = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    unsafe {
        for i in 0..rs.ug.len() {
            let g_ptr = rs.ug[i];
            if g_ptr.is_null() || rs.kidskip[i] {
                continue;
            }
            let g = &*g_ptr;
            let mut pm = (g.pages[b / 4] >> ((b % 4) * 16)) & 0xffff;
            if pm == 0 {
                continue;
            }
            let mut idx = 0u32;
            for wd in 0..(b / 4) {
                idx += pc64(g.pages[wd]);
            }
            idx += pc64(g.pages[b / 4] & ((1u64 << ((b % 4) * 16)) - 1));
            while pm != 0 {
                let pg = pm.trailing_zeros() as usize;
                if ((live >> pg) & 1) != 0 {
                    let mut tmp = [0u64; SIFT_OFFMASK_WORDS];
                    ptr::copy_nonoverlapping(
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
fn term_bases(t: &mut RkTerm) {
    unsafe {
        let g = &*t.g;
        let (mut off, mut n) = (g.off, 0u32);
        t.based = true;
        t.tf_whole = false;
        t.nblk_tf = 0;
        t.all_tf1 = crate::posting_tf_api::sift_post_group_all_tf1(t.gc.cast());
        if t.all_tf1 && !crate::posting_api::sift_post_has_bmw128(t.gc.cast()) {
            return;
        }
        for b in 0..SIFT_BLKS_PER_SB {
            let np = pc64((g.pages[b / 4] >> ((b % 4) * SIFT_BLK_PAGES)) & 0xffff) as usize;
            let len = np * (g.w as usize);
            t.base[b] = n;
            n += crate::chunk::sift_popcount(off, len) as u32;
            off = off.add(len);
        }
        t.base[SIFT_BLKS_PER_SB] = n;
    }
}
pub(super) unsafe fn term_block_tf(
    t: &mut RkTerm,
    b: usize,
    blk_tf: &mut [u8; crate::rank_abi::BLK_SLOTS + SIFT_KERN_PAD],
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    unsafe {
        if !t.based {
            term_bases(t);
        }
        if t.all_tf1 {
            return Ok(ptr::null());
        }
        let rank = t.base[b];
        let cnt = t.base[b + 1] - rank;
        let total_n = t.base[SIFT_BLKS_PER_SB];
        if !t.tf_whole && (t.nblk_tf >= BLK_TF_LAZY_MAX || cnt * 3 >= total_n) {
            let need = (total_n as usize) + SIFT_KERN_PAD;
            if t.tf.len() < need {
                t.tf.resize(need.max(t.tf.len() * 2), 0);
            }
            status_ok(seg_post_group_tf(t.gc, t.tf.as_mut_ptr(), err))?;
            t.tf_whole = true;
        }
        if t.tf_whole {
            return Ok(t.tf.as_ptr().add(rank as usize));
        }
        status_ok(rank_post_block_tf(
            t.gc,
            rank,
            cnt,
            total_n,
            blk_tf.as_mut_ptr(),
            err,
        ))?;
        t.nblk_tf += 1;
        Ok(blk_tf.as_ptr())
    }
}
#[inline]
pub(super) fn term_has(t: &RkTerm, b: usize) -> bool {
    !t.g.is_null() && unsafe { (((*t.g).pages[b / 4] >> ((b % 4) * 16)) & 0xffff) != 0 }
}
pub(crate) unsafe fn block_terms_rs(
    p: &CSiftPlan,
    rs: &mut RankSeg,
    b: usize,
    theta: f32,
    ub: &mut [f32],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let nl = p.nleaves as usize;
    unsafe {
        let seg = *p.seg.add(rs.s);
        let mut seg_nf = 0;
        status_ok(sift_rs_r3_seg_nfields(seg, &raw mut seg_nf, err))?;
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
                t.act = term_has(t, b);
                if t.act {
                    let mut v = t.ubw * f32::from(t.eff_bb[b]);
                    if crate::posting_api::sift_post_has_bmw128(t.gc.cast()) {
                        let bm = if l.field != 0 && p.fscored && seg_nf > 0 {
                            &p.bmf[usize::from(l.field - 1)]
                        } else {
                            &p.bm
                        };
                        if !t.based {
                            term_bases(t);
                        }
                        let gbase = (*t.g).base;
                        let bmw_ub = crate::posting_tf_api::sift_post_bmw128_ub(
                            t.gc.cast(),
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
pub(crate) fn block_live_rs(p: &CSiftPlan, rs: &RankSeg, b: usize, theta: f32) -> u32 {
    let mut pub_arr = [0.0f32; SIFT_BLK_PAGES];
    unsafe {
        for (i, l) in sift_pg_base::guard::opt_slice(p.leaves, p.nleaves as usize)
            .iter()
            .enumerate()
        {
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(rs.s) as usize;
            let first = rs.first[i];
            if nt == 1 {
                let t = &rs.term[first];
                if t.act && term_has(t, b) {
                    let v = t.blk_ub;
                    let mut m = ((*t.g).pages[b / 4] >> ((b % 4) * 16)) & 0xffff;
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
                if !t.act || !term_has(t, b) {
                    continue;
                }
                let v = t.blk_ub;
                let mut m = ((*t.g).pages[b / 4] >> ((b % 4) * 16)) & 0xffff;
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
fn add_rows(
    dst: &mut [f32; crate::rank_abi::BLK_SLOTS],
    src: &[f32; crate::rank_abi::BLK_SLOTS],
    mask: &BlockMask,
) {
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
pub(super) struct LeafAccumArgs<'a0, 'a1, 'a2> {
    pub(super) p: &'a0 CSiftPlan,
    pub(super) rs: &'a1 mut RankSeg,
    pub(super) leaf: usize,
    pub(super) b: usize,
    pub(super) cand_in: *const BlockMask,
    pub(super) dst: *mut f32,
    pub(super) wk: &'a2 mut RankWork,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn leaf_accum(
    LeafAccumArgs {
        p,
        rs,
        leaf,
        b,
        cand_in,
        dst,
        wk,
        err,
    }: LeafAccumArgs<'_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let l = &*p.leaves.add(leaf);
        let nt = *l.nterms.add(rs.s) as usize;
        let first = rs.first[leaf];
        let knorm = if l.field != 0 {
            wk.lknorm[usize::from(l.field - 1)]
        } else {
            wk.knorm.as_ptr()
        };
        let cand_ptr = if !rs.phrase_group.is_empty() && l.optional >= 0 {
            let g_ptr = rs.phrase_group[l.optional as usize];
            if g_ptr.is_null() || !term_mask(&*g_ptr, b, &mut wk.flt) {
                return Ok(());
            }
            rank_offmask_and(
                wk.flt[0].as_mut_ptr(),
                wk.flt[0].as_ptr(),
                (*cand_in)[0].as_ptr(),
                SIFT_BLK_PAGES as i32,
            );
            &raw const wk.flt
        } else {
            cand_in
        };
        let mut np = 0usize;
        for j in 0..nt {
            let t = &rs.term[first + j];
            if t.act && term_has(t, b) {
                np += 1;
            }
        }
        if np == 0 {
            return Ok(());
        }
        if np > 1 {
            wk.lu = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
            for j in 0..nt {
                let t = &rs.term[first + j];
                if t.act && term_has(t, b) {
                    term_mask(&*t.g, b, &mut wk.tm);
                    rank_offmask_and(
                        wk.tmc[0].as_mut_ptr(),
                        wk.tm[0].as_ptr(),
                        (*cand_ptr)[0].as_ptr(),
                        SIFT_BLK_PAGES as i32,
                    );
                    rank_offmask_or(
                        wk.lu[0].as_mut_ptr(),
                        wk.lu[0].as_ptr(),
                        wk.tmc[0].as_ptr(),
                        SIFT_BLK_PAGES as i32,
                    );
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
                check_interrupts(err)?;
            }
            let t = &mut rs.term[first + j];
            if !t.act || !term_has(t, b) {
                continue;
            }
            term_mask(&*t.g, b, &mut wk.tm);
            rank_offmask_and(
                wk.tmc[0].as_mut_ptr(),
                wk.tm[0].as_ptr(),
                (*cand_ptr)[0].as_ptr(),
                SIFT_BLK_PAGES as i32,
            );
            if !mask_any(&wk.tmc) {
                continue;
            }
            let out_ptr = if !is_first {
                zero_rows(&mut wk.tmp, &wk.tmc);
                wk.tmp.as_mut_ptr()
            } else if np == 1 {
                dst
            } else {
                wk.leafbuf.as_mut_ptr()
            };
            let tf_ptr = term_block_tf(t, b, &mut wk.blk_tf, err)?;
            (kern.bm25_sel)(
                out_ptr,
                wk.tm[0].as_ptr(),
                (*cand_ptr)[0].as_ptr(),
                SIFT_BLK_PAGES as i32,
                tf_ptr,
                knorm,
                t.w,
            );
            if !is_first {
                (kern.max_merge)(
                    wk.leafbuf.as_mut_ptr(),
                    wk.tmp.as_ptr(),
                    wk.tmc[0].as_ptr(),
                    SIFT_BLK_PAGES as i32,
                );
            }
            is_first = false;
        }
        if np > 1 {
            add_rows(
                &mut *dst.cast::<[f32; crate::rank_abi::BLK_SLOTS]>(),
                &wk.leafbuf,
                &wk.lu,
            );
        }
    }
    Ok(())
}
