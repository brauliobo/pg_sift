//! Wide-leaf naming/cache keys, conjunctive SB span narrowing, and adaptive widening.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval::expand_bounded_rs;
use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CLeafTerm, CSiftPlan, CSiftQNode, EN_AND, EN_LEAF, SIFT_PREFIX_KEY_MAX,
    SIFT_PREFIX_SEP, SQ_PREFIX, WIDE_TOP_MAX, r3_eval_dir_k1_b, r3_eval_leaf_ub_weight,
    r3_eval_post_bounds_span, r3_eval_prefix_union, r3_eval_seg_field_avgdl_ref, r3_eval_tail_stat,
    sum_ub_slack,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc, r3_host_pfree};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftScoreRef, SIFT_FIELD_BASE, SIFT_SB_SHIFT, SIFT_SEG_DIRTY, SIFT_TERM_INLINE,
    r3_seg_sr_release,
};
use crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields;

const TAIL_STAT_DIRECT: c_int = 0;
const TAIL_STAT_UNIONED: c_int = 1;
const TAIL_STAT_TRIMMED: c_int = 2;

fn wide_key_prefix(n: &CSiftQNode, key: &mut [u8]) -> usize {
    let mut len = 0usize;
    if n.kind == SQ_PREFIX {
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

pub(crate) unsafe fn tail_wide_key_rs(
    n: &CSiftQNode,
    key: &mut [u8; SIFT_PREFIX_KEY_MAX],
) -> c_int {
    let len = wide_key_prefix(n, key);
    let tlen = n.textlen.max(0) as usize;
    if len + tlen > SIFT_PREFIX_KEY_MAX {
        return 0;
    }
    // SAFETY: `n.text` holds `tlen` readable bytes.
    unsafe { ptr::copy_nonoverlapping(n.text.cast::<u8>(), key.as_mut_ptr().add(len), tlen) };
    (len + tlen) as c_int
}

pub(super) unsafe fn tail_wide_names_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `l.node` is valid; allocates in `p.mcxt`.
    unsafe {
        let n = &*l.node;
        let tlen = n.textlen.max(0) as usize;
        let mut raw_k: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            tlen + 4,
            false,
            false,
            &raw mut raw_k,
            err,
        ))?;
        let kslice = slice::from_raw_parts_mut(raw_k.cast::<u8>(), tlen + 4);
        let len = wide_key_prefix(n, kslice);
        ptr::copy_nonoverlapping(n.text.cast::<u8>(), raw_k.cast::<u8>().add(len), tlen);
        l.wide_keylen = (len + tlen) as c_int;
        if n.kind == SQ_PREFIX {
            l.wide = raw_k.cast();
            l.widelen = l.wide_keylen;
        } else {
            let mut raw_w: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(p.mcxt, 2, false, false, &raw mut raw_w, err))?;
            *raw_w.cast::<u8>() = 0xFF;
            *raw_w.cast::<u8>().add(1) = 0;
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
    err: *mut SiftErrBuf,
) -> Result<(u32, u32), SiftStatus> {
    // SAFETY: `p.seg[s]` and `p.root` are valid.
    unsafe {
        let h = &*(*(*p.seg.add(s))).hdr;
        let mut lo = h.sb_lo;
        let mut hi = h.sb_hi;
        if !p.filter.is_null() {
            let f = &*p.filter;
            if f.nsb <= 0 {
                return Ok((1, 0));
            }
            lo = lo.max((*f.sb).sb);
            hi = hi.min((*f.sb.add((f.nsb - 1) as usize)).sb);
            if lo > hi {
                return Ok((1, 0));
            }
        }
        if !p.bridge.is_null() {
            let br = &*p.bridge;
            if br.nsbs == 0 {
                return Ok((1, 0));
            }
            lo = lo.max((*br.sbs).sb);
            hi = hi.min((*br.sbs.add((br.nsbs - 1) as usize)).sb);
            if lo > hi {
                return Ok((1, 0));
            }
        }
        if lo <= hi && !p.root.is_null() && (*p.root).kind == EN_AND {
            let root = &*p.root;
            for c in 0..(root.nchild as usize) {
                if lo > hi {
                    break;
                }
                let ch = &*(*root.child.add(c));
                if ch.kind != EN_LEAF {
                    continue;
                }
                let sib = &*p.leaves.add(ch.leaf as usize);
                if ptr::eq(sib, l) || sib.deferred || sib.nterms.is_null() {
                    continue;
                }
                let nt = *sib.nterms.add(s);
                if nt == 0 {
                    return Ok((1, 0));
                }
                if nt != 1 || lo == hi || p.no_reads {
                    continue;
                }
                let t = &*(*sib.terms.add(s));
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
                    let mut has = false;
                    let mut blo = 0u32;
                    let mut bhi = 0u32;
                    status_ok(r3_eval_post_bounds_span(
                        *p.seg.add(s),
                        &raw const t.info,
                        t.blob,
                        &raw mut has,
                        &raw mut blo,
                        &raw mut bhi,
                        err,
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

unsafe fn leaf_release(l: &mut CEvalLeaf, s: usize) {
    // SAFETY: `l.nterms[s]` and `l.terms[s]` are valid host allocations.
    unsafe {
        let nt = *l.nterms.add(s) as usize;
        let ts = *l.terms.add(s);
        for i in 0..nt {
            let t = &*ts.add(i);
            if !t.blob.is_null() && !t.blob_pinned {
                r3_host_pfree(t.blob.cast_mut().cast());
            }
            if t.term != l.wide {
                r3_host_pfree(t.term.cast());
            }
            if (t.info.flags & SIFT_TERM_INLINE) != 0 && t.info.pos_len > 0 {
                r3_host_pfree(t.info.inline_pos.cast_mut().cast());
            }
        }
        if !ts.is_null() {
            r3_host_pfree(ts.cast());
        }
        *l.nterms.add(s) = 0;
        *l.terms.add(s) = ptr::null_mut();
    }
}

unsafe fn union_seg(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    s: usize,
    min_bound: c_int,
    left_out: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.seg[s]` and `p.st` are valid.
    unsafe {
        let (sb_lo, sb_hi) = tail_conj_sb_span_rs(p, l, s, err)?;
        if sb_lo > sb_hi {
            *l.nterms.add(s) = 0;
            *l.terms.add(s) = ptr::null_mut();
            if !left_out.is_null() {
                *left_out = 0;
            }
            return Ok(());
        }
        let seg = *p.seg.add(s);
        let mut rf = CSiftScoreRef::default();
        r3_eval_dir_k1_b((*p.st).dir, &raw mut rf.k1, &raw mut rf.b);
        rf.avgdl = (*(*seg).hdr).avgdl_ref;
        if l.field != 0 {
            let mut nf = 0;
            status_ok(sift_rs_r3_seg_nfields(seg, &raw mut nf, err))?;
            if nf >= c_int::from(l.field) {
                let mut fref = 0.0f32;
                status_ok(r3_eval_seg_field_avgdl_ref(
                    seg,
                    c_int::from(l.field - 1),
                    &raw mut fref,
                    err,
                ))?;
                rf.avgdl_ref[usize::from(l.field - 1)] = fref;
            }
        }
        let t =
            crate::r3_bm25_ffi::host::host_alloc_typed::<CLeafTerm>(p.mcxt, 1, true, false, err)?;
        status_ok(r3_eval_prefix_union(
            seg,
            l.m,
            l.wide_key,
            l.wide_keylen,
            &raw const rf,
            p.scoring && l.scoring,
            min_bound,
            sb_lo,
            sb_hi,
            p.mcxt,
            &raw mut (*t).info,
            left_out,
            &raw mut (*t).blob_pinned,
            &raw mut (*t).blob,
            err,
        ))?;
        (*t).term = l.wide;
        (*t).len = l.widelen;
        *l.nterms.add(s) = c_int::from((*t).info.df > 0);
        *l.terms.add(s) = t;
        r3_seg_sr_release(&raw mut (*seg).sr);
    }
    Ok(())
}

pub(crate) unsafe fn tail_widen_leaf_rs(
    p: &CSiftPlan,
    l: &mut CEvalLeaf,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p` and `l` are valid.
    unsafe {
        tail_wide_names_rs(p, l, err)?;
        for s in 0..(p.nsegs as usize) {
            check_interrupts(err)?;
            leaf_release(l, s);
            union_seg(p, l, s, 0, ptr::null_mut(), err)?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn tail_defer_leaf_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p` and `l` are valid.
    unsafe {
        tail_wide_names_rs(p, l, err)?;
        for s in 0..(p.nsegs as usize) {
            leaf_release(l, s);
        }
        l.deferred = true;
        p.ndeferred += 1;
    }
    Ok(())
}

unsafe fn leaf_ub_max(
    p: &CSiftPlan,
    l: &CEvalLeaf,
    s: usize,
    err: *mut SiftErrBuf,
) -> Result<f32, SiftStatus> {
    // SAFETY: `l` arrays are valid for `p.nsegs`.
    unsafe {
        let mb = if l.deferred {
            *l.all_mb.add(s)
        } else {
            let mut m = 0u8;
            let nt = *l.nterms.add(s) as usize;
            let ts = *l.terms.add(s);
            for i in 0..nt {
                m = m.max((*ts.add(i)).info.max_bound);
            }
            m
        };
        if mb == 0 {
            return Ok(0.0);
        }
        let w = if l.deferred {
            l.wide_w
        } else {
            (*(*l.terms.add(s))).w
        };
        let mut ubw = 0.0f32;
        status_ok(r3_eval_leaf_ub_weight(
            p,
            l,
            s as c_int,
            w,
            &raw mut ubw,
            err,
        ))?;
        Ok(ubw * f32::from(mb))
    }
}

pub(super) unsafe fn seg_ub_sums(
    p: &CSiftPlan,
    err: *mut SiftErrBuf,
) -> Result<Vec<f64>, SiftStatus> {
    let ns = p.nsegs.max(0) as usize;
    let mut sum = vec![0.0f64; ns];
    // SAFETY: `p.leaves[0..p.nleaves]` is valid.
    unsafe {
        for (s, slot) in sum.iter_mut().enumerate() {
            check_interrupts(err)?;
            for j in 0..(p.nleaves as usize) {
                let lf = &*p.leaves.add(j);
                if lf.scoring {
                    *slot += f64::from(leaf_ub_max(p, lf, s, err)?);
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `p.leaves[i]` is valid.
    unsafe {
        let lf = &*p.leaves.add(i);
        let mb = *lf.tail_mb.add(s);
        if mb == 0 {
            return Ok(true);
        }
        let own = if lf.scoring {
            f64::from(leaf_ub_max(p, lf, s, err)?)
        } else {
            0.0
        };
        let others = sum[s] - own;
        let mut ubw = 0.0f32;
        status_ok(r3_eval_leaf_ub_weight(
            p,
            lf,
            s as c_int,
            lf.wide_w,
            &raw mut ubw,
            err,
        ))?;
        let bound = f64::from(ubw) * f64::from(mb) + others;
        Ok(bound * sum_ub_slack(p.nleaves) <= f64::from(theta))
    }
}

pub(super) unsafe fn widen_seg(
    p: &mut CSiftPlan,
    i: usize,
    s: usize,
    theta: f32,
    direct: bool,
    sum: &[f64],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.leaves[i]` is valid.
    unsafe {
        let lf = &mut *p.leaves.add(i);
        let own = if lf.scoring {
            f64::from(leaf_ub_max(p, lf, s, err)?)
        } else {
            0.0
        };
        let others = sum[s] - own;
        let slack = sum_ub_slack(p.nleaves);
        let mut ubw_f = 0.0f32;
        status_ok(r3_eval_leaf_ub_weight(
            p,
            lf,
            s as c_int,
            lf.wide_w,
            &raw mut ubw_f,
            err,
        ))?;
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
                est as c_int
            };
            while mb > 0 && (ubw * f64::from(mb - 1) + others) * slack > f64::from(theta) {
                mb -= 1;
            }
            while mb < 255 && (ubw * f64::from(mb) + others) * slack <= f64::from(theta) {
                mb += 1;
            }
            mb
        };
        leaf_release(lf, s);
        let mut left_out = 0u8;
        let dirty = ((*(*p.seg.add(s))).entry.flags & SIFT_SEG_DIRTY) != 0;
        let did_direct = direct
            && theta > f32::NEG_INFINITY
            && !expand_bounded_rs(
                p,
                lf,
                s,
                dirty,
                WIDE_TOP_MAX,
                bound,
                Some(&mut left_out),
                err,
            )?;
        if did_direct {
            r3_eval_tail_stat(TAIL_STAT_DIRECT);
        } else {
            leaf_release(lf, s);
            union_seg(p, lf, s, bound, &raw mut left_out, err)?;
            r3_eval_tail_stat(TAIL_STAT_UNIONED);
        }
        let nt = *lf.nterms.add(s) as usize;
        let ts = *lf.terms.add(s);
        for j in 0..nt {
            (*ts.add(j)).w = lf.wide_w;
        }
        *lf.tail_mb.add(s) = left_out;
        if left_out > 0 {
            r3_eval_tail_stat(TAIL_STAT_TRIMMED);
        }
    }
    Ok(())
}
