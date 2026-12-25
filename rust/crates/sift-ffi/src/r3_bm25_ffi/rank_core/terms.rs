//! Block/term masks, lazy TF decoding, OR-root child skipping, and SIMD leaf accumulation.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;

use crate::r3_bm25_ffi::eval_abi::{CSiftPlan, sum_ub_slack};
use crate::r3_bm25_ffi::host::check_interrupts;
use crate::r3_bm25_ffi::kernels::sift_kern;
use crate::r3_bm25_ffi::rank_abi::{
    BlockMask, RankSeg, RankWork, RkTerm, SIFT_KERN_SLOTS, r3_rank_cur_rewind_list,
    r3_rank_offmask_and, r3_rank_offmask_or, r3_rank_popcount_bytes, r3_rank_post_all_tf1,
    r3_rank_post_block_tf, r3_rank_post_bmw128_ub, r3_rank_post_has_bmw128, sum_margin,
    term_blk_bounds,
};
use crate::r3_bm25_ffi::rank_bounds::term_bound_find_rs;
use crate::r3_bm25_ffi::seg_abi::{
    CSiftSegment, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_KERN_PAD, pc64, r3_seg_post_group_tf,
};
use crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields;

const BLK_TF_LAZY_MAX: c_int = 3;
pub(super) const STAT_BRIDGE_DOCMAP_SKIPS: c_int = 1;
pub(super) const STAT_BMW_KID_SKIPS: c_int = 11;

pub(crate) unsafe fn seg_rewind_rs(rs: &mut RankSeg) {
    // SAFETY: `rs.cs.posting` is a valid PG/SQLite `List*`.
    unsafe { r3_rank_cur_rewind_list(rs.cs.posting) };
    rs.epoch = rs.epoch.wrapping_add(1);
}

pub(crate) unsafe fn term_locate_bound(
    seg: *mut CSiftSegment,
    has_live_bounds: bool,
    t: &mut RkTerm,
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `t` and `seg` are valid.
    unsafe {
        t.bb = term_bound_find_rs(t, gid, err)?;
        t.located = true;
        if !t.bb.is_null() {
            t.eff_bb = term_blk_bounds(seg, has_live_bounds, t.post_off, gid, &(*t.bb).blk_bound);
        }
    }
    Ok(())
}

pub(super) unsafe fn term_mask(g: &SiftGrp, b: usize, out: &mut BlockMask) -> bool {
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
    // SAFETY: `g.off` covers `np * g.w` bytes.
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
    let margin = sum_margin(n as c_int, theta);
    let mut m = n;
    for (k, &ord_k) in ord.iter().enumerate().take(n) {
        let lf = ord_k as usize;
        if !rs.leaf_kid[lf] {
            theta = f32::NEG_INFINITY;
        }
        rs.ordpos[lf] = if have_ug {
            -((k as c_int) + 2)
        } else {
            k as c_int
        };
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

pub(super) unsafe fn kids_mask(rs: &RankSeg, b: usize, live: u32, wk: &mut RankWork) {
    wk.res = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    // SAFETY: `rs.ug[i]` is valid when non-null.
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

unsafe fn term_bases(t: &mut RkTerm) {
    // SAFETY: `t.g` and `t.gc` are valid.
    unsafe {
        let g = &*t.g;
        let mut off = g.off;
        let mut n = 0u32;
        t.based = true;
        t.tf_whole = false;
        t.nblk_tf = 0;
        t.all_tf1 = r3_rank_post_all_tf1(t.gc);
        if t.all_tf1 && !r3_rank_post_has_bmw128(t.gc) {
            return;
        }
        for b in 0..SIFT_BLKS_PER_SB {
            let np = pc64((g.pages[b / 4] >> ((b % 4) * SIFT_BLK_PAGES)) & 0xffff) as usize;
            let len = np * (g.w as usize);
            t.base[b] = n;
            n += r3_rank_popcount_bytes(off, len);
            off = off.add(len);
        }
        t.base[SIFT_BLKS_PER_SB] = n;
    }
}

pub(super) unsafe fn term_block_tf(
    t: &mut RkTerm,
    b: usize,
    blk_tf: &mut [u8; crate::r3_bm25_ffi::rank_abi::BLK_SLOTS + SIFT_KERN_PAD],
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    // SAFETY: `t.gc` is valid.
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
            status_ok(r3_seg_post_group_tf(t.gc, t.tf.as_mut_ptr(), err))?;
            t.tf_whole = true;
        }
        if t.tf_whole {
            return Ok(t.tf.as_ptr().add(rank as usize));
        }
        status_ok(r3_rank_post_block_tf(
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
pub(super) unsafe fn term_has(t: &RkTerm, b: usize) -> bool {
    // SAFETY: `t.g` is valid when non-null.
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
    // SAFETY: `p.leaves`, `p.seg`, `rs.term` are valid.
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
                    if r3_rank_post_has_bmw128(t.gc) {
                        let bm = if l.field != 0 && p.fscored && seg_nf > 0 {
                            &p.bmf[usize::from(l.field - 1)]
                        } else {
                            &p.bm
                        };
                        if !t.based {
                            term_bases(t);
                        }
                        let gbase = (*t.g).base;
                        let bmw_ub = r3_rank_post_bmw128_ub(
                            t.gc,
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

pub(crate) unsafe fn block_live_rs(p: &CSiftPlan, rs: &RankSeg, b: usize, theta: f32) -> u32 {
    let mut pub_arr = [0.0f32; SIFT_BLK_PAGES];
    // SAFETY: `p.leaves`, `rs.term`, and `t.g` are valid.
    unsafe {
        for i in 0..(p.nleaves as usize) {
            let l = &*p.leaves.add(i);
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

pub(super) fn zero_rows(
    buf: &mut [f32; crate::r3_bm25_ffi::rank_abi::BLK_SLOTS],
    mask: &BlockMask,
) {
    for (pg, row) in mask.iter().enumerate() {
        if row.iter().any(|&w| w != 0) {
            let start = pg * SIFT_KERN_SLOTS;
            buf[start..start + SIFT_KERN_SLOTS].fill(0.0);
        }
    }
}

fn add_rows(
    dst: &mut [f32; crate::r3_bm25_ffi::rank_abi::BLK_SLOTS],
    src: &[f32; crate::r3_bm25_ffi::rank_abi::BLK_SLOTS],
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

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn leaf_accum(
    p: &CSiftPlan,
    rs: &mut RankSeg,
    leaf: usize,
    b: usize,
    cand_in: *const BlockMask,
    dst: *mut f32,
    wk: &mut RankWork,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.leaves`, `rs`, `cand_in`, `dst`, `wk` are valid.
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
            r3_rank_offmask_and(
                wk.flt[0].as_mut_ptr(),
                wk.flt[0].as_ptr(),
                (*cand_in)[0].as_ptr(),
                SIFT_BLK_PAGES as c_int,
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
                    r3_rank_offmask_and(
                        wk.tmc[0].as_mut_ptr(),
                        wk.tm[0].as_ptr(),
                        (*cand_ptr)[0].as_ptr(),
                        SIFT_BLK_PAGES as c_int,
                    );
                    r3_rank_offmask_or(
                        wk.lu[0].as_mut_ptr(),
                        wk.lu[0].as_ptr(),
                        wk.tmc[0].as_ptr(),
                        SIFT_BLK_PAGES as c_int,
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
            r3_rank_offmask_and(
                wk.tmc[0].as_mut_ptr(),
                wk.tm[0].as_ptr(),
                (*cand_ptr)[0].as_ptr(),
                SIFT_BLK_PAGES as c_int,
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
                SIFT_BLK_PAGES as c_int,
                tf_ptr,
                knorm,
                t.w,
            );
            if !is_first {
                (kern.max_merge)(
                    wk.leafbuf.as_mut_ptr(),
                    wk.tmp.as_ptr(),
                    wk.tmc[0].as_ptr(),
                    SIFT_BLK_PAGES as c_int,
                );
            }
            is_first = false;
        }
        if np > 1 {
            add_rows(
                &mut *dst.cast::<[f32; crate::r3_bm25_ffi::rank_abi::BLK_SLOTS]>(),
                &wk.leafbuf,
                &wk.lu,
            );
        }
    }
    Ok(())
}
