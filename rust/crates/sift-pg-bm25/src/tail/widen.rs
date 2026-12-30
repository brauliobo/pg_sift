use crate::eval::expand_bounded_rs;
use crate::eval_abi::{
    CEvalLeaf, CLeafTerm, CSiftPlan, CSiftQNode, EN_AND, EN_LEAF, SIFT_PREFIX_KEY_MAX,
    SIFT_PREFIX_SEP, SQ_PREFIX, WIDE_MAX_MAX, eval_dir_k1_b, eval_leaf_ub_weight,
    eval_post_bounds_span, eval_seg_field_avgdl_ref, eval_tail_stat, sum_ub_slack,
};
use crate::host::{alloc_typed, check_interrupts_err, pg_alloc_res, pg_pfree};
use crate::seg_abi::{
    CSiftScoreRef, SIFT_FIELD_BASE, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, SIFT_TERM_INLINE, seg_sr_release,
};
use crate::segment::seg_nfields_rs;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
const TAIL_STAT_DIRECT: c_int = 0;
const TAIL_STAT_UNIONED: c_int = 1;
const TAIL_STAT_TRIMMED: c_int = 2;
fn wide_key_prefix(n: &CSiftQNode, key: &mut [u8]) -> usize {
    let mut len = 0usize;
    if n.kind == SQ_PREFIX as i32 {
        if n.field != 0 {
            key[len] = SIFT_FIELD_BASE + n.field - 1;
            len += 1;
        }
        key[len] = SIFT_PREFIX_SEP;
        len += 1;
    } else {
        key[len] = 0xFF;
        key[len + 1] = n.kind as u8;
        key[len + 2] = n.fuzzy as u8;
        key[len + 3] = n.field;
        len += 4;
    }
    len
}
pub(crate) fn tail_wide_key_rs(n: &CSiftQNode, key: &mut [u8; SIFT_PREFIX_KEY_MAX]) -> c_int {
    let len = wide_key_prefix(n, key);
    let tlen = n.textlen.max(0) as usize;
    if len + tlen > SIFT_PREFIX_KEY_MAX {
        return 0;
    }
    unsafe { sift_pg_base::guard::copy_opt(n.text.cast::<u8>(), key[len..].as_mut_ptr(), tlen) };
    (len + tlen) as i32
}
pub(super) unsafe fn tail_wide_names_rs(p: &CSiftPlan, l: &mut CEvalLeaf) -> Result<(), SiftError> {
    unsafe {
        let n = &*l.node;
        let tlen = n.textlen.max(0) as usize;
        let raw_k = pg_alloc_res::<u8>(p.mcxt, tlen + 4, false, false)?;
        let kslice = opt_slice_mut(raw_k, tlen + 4);
        let len = wide_key_prefix(n, kslice);
        sift_pg_base::guard::copy_opt(n.text.cast::<u8>(), kslice[len..].as_mut_ptr(), tlen);
        l.wide_keylen = (len + tlen) as i32;
        if n.kind == SQ_PREFIX as i32 {
            l.wide = raw_k.cast();
            l.widelen = l.wide_keylen;
        } else {
            let raw_w = pg_alloc_res::<u8>(p.mcxt, 2, false, false)?;
            let wsl = opt_slice_mut(raw_w, 2);
            wsl[0] = 0xFF;
            wsl[1] = 0;
            l.wide = raw_w.cast();
            l.widelen = 1;
        }
        l.wide_key = if (l.wide_keylen as usize) <= SIFT_PREFIX_KEY_MAX {
            raw_k.cast()
        } else {
            ptr::null_mut()
        };
    }
    Ok(())
}
pub(crate) unsafe fn tail_conj_sb_span_rs(
    p: &CSiftPlan,
    l: &CEvalLeaf,
    s: usize,
) -> Result<(u32, u32), SiftError> {
    unsafe {
        let segs = opt_slice(p.seg, p.nsegs.max(0) as usize);
        let seg = segs[s];
        let h = &*(&*seg).hdr;
        let (mut lo, mut hi) = (h.sb_lo, h.sb_hi);
        if !p.filter.is_null() {
            let f = &*p.filter;
            if f.nsb <= 0 {
                return Ok((1, 0));
            }
            let sbs = opt_slice(f.sb, f.nsb as usize);
            lo = lo.max(sbs[0].sb);
            hi = hi.min(sbs[sbs.len() - 1].sb);
            if lo > hi {
                return Ok((1, 0));
            }
        }
        if !p.bridge.is_null() {
            let br = &*p.bridge;
            if br.nsbs == 0 {
                return Ok((1, 0));
            }
            let sbs = opt_slice(br.sbs, br.nsbs as usize);
            lo = lo.max(sbs[0].sb);
            hi = hi.min(sbs[sbs.len() - 1].sb);
            if lo > hi {
                return Ok((1, 0));
            }
        }
        if lo <= hi && !p.root.is_null() && (&*p.root).kind == EN_AND {
            let root = &*p.root;
            let leaves = opt_slice(p.leaves, p.nleaves.max(0) as usize);
            for &ch_ptr in opt_slice(root.child, root.nchild.max(0) as usize) {
                if lo > hi {
                    break;
                }
                let ch = &*ch_ptr;
                if ch.kind != EN_LEAF {
                    continue;
                }
                let sib = &leaves[ch.leaf as usize];
                if ptr::eq(sib, l) || sib.deferred || sib.nterms.is_null() {
                    continue;
                }
                let nt = opt_slice(sib.nterms, s + 1)[s];
                if nt == 0 {
                    return Ok((1, 0));
                }
                if nt != 1 || lo == hi || p.no_reads {
                    continue;
                }
                let t = &*opt_slice(sib.terms, s + 1)[s];
                if (t.info.flags & SIFT_TERM_INLINE) != 0 {
                    let mut slo = u32::MAX;
                    let mut shi = 0u32;
                    for k in 0..(t.info.df as usize) {
                        let gid = (t.info.inline_keys[k] >> (SIFT_SB_SHIFT + 16)) as u32;
                        slo = slo.min(gid);
                        shi = shi.max(gid);
                    }
                    lo = lo.max(slo);
                    hi = hi.min(shi);
                } else if t.info.df <= 4096 {
                    let (mut has, mut blo, mut bhi) = (false, 0u32, 0u32);
                    host_result!(eval_post_bounds_span(
                        seg,
                        &raw const t.info,
                        t.blob,
                        &raw mut has,
                        &raw mut blo,
                        &raw mut bhi
                    ))?;
                    if has {
                        if blo > bhi {
                            lo = 1;
                            hi = 0;
                        } else {
                            lo = lo.max(blo);
                            hi = hi.min(bhi);
                        }
                    }
                }
            }
        }
        Ok((lo, hi))
    }
}
fn leaf_release(l: &mut CEvalLeaf, s: usize) {
    unsafe {
        let nterms = opt_slice_mut(l.nterms, s + 1);
        let terms = opt_slice_mut(l.terms, s + 1);
        let nt = nterms[s] as usize;
        let ts = terms[s];
        for t in opt_slice(ts, nt) {
            if !t.blob.is_null() && !t.blob_pinned {
                pg_pfree(t.blob.cast_mut());
            }
            if t.term != l.wide {
                pg_pfree(t.term);
            }
            if (t.info.flags & SIFT_TERM_INLINE) != 0 && t.info.pos_len > 0 {
                pg_pfree(t.info.inline_pos.cast_mut());
            }
        }
        if !ts.is_null() {
            pg_pfree(ts);
        }
        nterms[s] = 0;
        terms[s] = ptr::null_mut();
    }
}
unsafe fn union_seg(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    s: usize,
    min_bound: c_int,
    left_out: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let (sb_lo, sb_hi) = tail_conj_sb_span_rs(p, l, s)?;
        if sb_lo > sb_hi {
            opt_slice_mut(l.nterms, s + 1)[s] = 0;
            opt_slice_mut(l.terms, s + 1)[s] = ptr::null_mut();
            sift_pg_base::guard::write_opt(left_out, 0);
            return Ok(());
        }
        let seg = opt_slice(p.seg, p.nsegs.max(0) as usize)[s];
        let mut rf = CSiftScoreRef::default();
        eval_dir_k1_b((&*p.st).dir, &raw mut rf.k1, &raw mut rf.b);
        rf.avgdl = (&*(&*seg).hdr).avgdl_ref;
        if l.field != 0 {
            let nf = seg_nfields_rs(&mut *seg)?;
            if nf >= c_int::from(l.field) {
                let fref = eval_seg_field_avgdl_ref(seg, c_int::from(l.field - 1));
                rf.avgdl_ref[usize::from(l.field - 1)] = fref;
            }
        }
        let t_ptr = alloc_typed::<CLeafTerm>(p.mcxt, 1, true, false)?;
        let t = &mut *t_ptr;
        let (blob, pinned) = crate::wmemo_prefix_api::prefix_union(
            seg,
            l.m.cast(),
            l.wide_key,
            l.wide_keylen,
            &raw const rf,
            p.scoring && l.scoring,
            min_bound,
            sb_lo,
            sb_hi,
            p.mcxt,
            &raw mut t.info,
            left_out,
        )?;
        t.blob = blob;
        t.blob_pinned = pinned;
        t.term = l.wide;
        t.len = l.widelen;
        opt_slice_mut(l.nterms, s + 1)[s] = c_int::from(t.info.df > 0);
        opt_slice_mut(l.terms, s + 1)[s] = t_ptr;
        seg_sr_release(&raw mut (&mut *seg).sr);
    }
    Ok(())
}
pub(crate) unsafe fn tail_widen_leaf_rs(p: &CSiftPlan, l: &mut CEvalLeaf) -> Result<(), SiftError> {
    unsafe {
        tail_wide_names_rs(p, l)?;
        for s in 0..(p.nsegs as usize) {
            check_interrupts_err()?;
            leaf_release(l, s);
            union_seg(p, l, s, 0, ptr::null_mut())?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn tail_defer_leaf_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
) -> Result<(), SiftError> {
    unsafe {
        tail_wide_names_rs(p, l)?;
        for s in 0..(p.nsegs as usize) {
            leaf_release(l, s);
        }
        l.deferred = true;
        p.ndeferred += 1;
    }
    Ok(())
}
unsafe fn leaf_ub_max(p: &CSiftPlan, l: &CEvalLeaf, s: usize) -> f32 {
    unsafe {
        let mb = if l.deferred {
            opt_slice(l.all_mb, s + 1)[s]
        } else {
            let nt = opt_slice(l.nterms, s + 1)[s] as usize;
            let ts = opt_slice(opt_slice(l.terms, s + 1)[s], nt);
            ts.iter().fold(0u8, |m, t| m.max(t.info.max_bound))
        };
        if mb == 0 {
            return 0.0;
        }
        let w = if l.deferred {
            l.wide_w
        } else {
            (&*opt_slice(l.terms, s + 1)[s]).w
        };
        eval_leaf_ub_weight(p, l, s as i32, w) * f32::from(mb)
    }
}
pub(super) unsafe fn seg_ub_sums(p: &CSiftPlan) -> Result<Vec<f64>, SiftError> {
    let ns = p.nsegs.max(0) as usize;
    let mut sum = vec![0.0f64; ns];
    unsafe {
        for (s, slot) in sum.iter_mut().enumerate() {
            check_interrupts_err()?;
            for lf in opt_slice(p.leaves, p.nleaves.max(0) as usize) {
                if lf.scoring {
                    *slot += f64::from(leaf_ub_max(p, lf, s));
                }
            }
        }
    }
    Ok(sum)
}
pub(super) unsafe fn seg_settled(
    p: &CSiftPlan,
    i: usize,
    s: usize,
    theta: f32,
    sum: &[f64],
) -> bool {
    unsafe {
        let lf = &opt_slice(p.leaves, p.nleaves.max(0) as usize)[i];
        let mb = opt_slice(lf.tail_mb, s + 1)[s];
        if mb == 0 {
            return true;
        }
        let own = if lf.scoring {
            f64::from(leaf_ub_max(p, lf, s))
        } else {
            0.0
        };
        let others = sum[s] - own;
        let ubw = eval_leaf_ub_weight(p, lf, s as i32, lf.wide_w);
        let bound = f64::from(ubw) * f64::from(mb) + others;
        bound * sum_ub_slack(p.nleaves) <= f64::from(theta)
    }
}
pub(super) unsafe fn widen_seg(
    p: &mut CSiftPlan,
    i: usize,
    s: usize,
    theta: f32,
    direct: bool,
    sum: &[f64],
) -> Result<(), SiftError> {
    unsafe {
        let lf: &mut CEvalLeaf =
            &mut *(&raw mut opt_slice_mut(p.leaves, p.nleaves.max(0) as usize)[i]);
        let own = if lf.scoring {
            f64::from(leaf_ub_max(p, lf, s))
        } else {
            0.0
        };
        let others = sum[s] - own;
        let slack = sum_ub_slack(p.nleaves);
        let ubw_f = eval_leaf_ub_weight(p, lf, s as i32, lf.wide_w);
        let ubw = f64::from(ubw_f);
        let bound = if others * slack > f64::from(theta) {
            0
        } else if ubw <= 0.0 || ubw.is_nan() {
            255
        } else {
            let est = (f64::from(theta) / slack - others) / ubw;
            let mut mb = if est <= 0.0 {
                0
            } else if est >= 255.0 {
                255
            } else {
                est as i32
            };
            while mb > 0 && (ubw * f64::from(mb - 1) + others) * slack > f64::from(theta) {
                mb -= 1;
            }
            for cand in mb..255 {
                if (ubw * f64::from(cand) + others) * slack > f64::from(theta) {
                    break;
                }
                mb = cand + 1;
            }
            mb
        };
        leaf_release(lf, s);
        let mut left_out = 0u8;
        let seg = opt_slice(p.seg, p.nsegs.max(0) as usize)[s];
        let dirty = ((&*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
        let did_direct = direct
            && theta > f32::NEG_INFINITY
            && !expand_bounded_rs(p, lf, s, dirty, WIDE_MAX_MAX, bound, Some(&mut left_out))?;
        if did_direct {
            eval_tail_stat(TAIL_STAT_DIRECT);
        } else {
            leaf_release(lf, s);
            union_seg(p, lf, s, bound, &raw mut left_out)?;
            eval_tail_stat(TAIL_STAT_UNIONED);
        }
        let nt = opt_slice(lf.nterms, s + 1)[s] as usize;
        let ts = opt_slice_mut(opt_slice(lf.terms, s + 1)[s], nt);
        for t in ts {
            t.w = lf.wide_w;
        }
        opt_slice_mut(lf.tail_mb, s + 1)[s] = left_out;
        if left_out > 0 {
            eval_tail_stat(TAIL_STAT_TRIMMED);
        }
    }
    Ok(())
}
