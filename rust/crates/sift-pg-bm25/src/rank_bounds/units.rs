//! Candidate superblock iteration, leaf bound lookup, and `Unit` materialization/sorting.

use crate::status::status_ok;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use std::collections::BinaryHeap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::eval_abi::{
    CEvalNode, CSiftFilter, CSiftPlan, CSiftTidBridge, EN_AND, EN_LEAF, EN_NOT, EN_OR,
    eval_leaf_ub_weight,
};
use crate::host::check_interrupts;
use crate::kernels::sift_kern;
use crate::rank_abi::{
    CSiftGroupBounds, CUnit, CandIter, RankSeg, Ranker, RkTerm, rank_group_bound,
    rank_par_units_grow, rank_post_bounds, rank_post_window_seek, term_blk_bounds,
};
use crate::seg_abi::{
    SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_PAGEMASK_WORDS, SIFT_TERM_INLINE, seg_sr_release,
};

#[derive(Copy, Clone, Eq, PartialEq)]
struct MinGid {
    gid: u32,
    idx: usize,
}
impl Ord for MinGid {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .gid
            .cmp(&self.gid)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}
impl PartialOrd for MinGid {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) fn unit_cmp_rs(a: &CUnit, b: &CUnit) -> Ordering {
    if a.maxub != b.maxub {
        return if a.maxub > b.maxub {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    a.gid.cmp(&b.gid).then_with(|| a.seg.cmp(&b.seg))
}

#[inline]
fn lower_bound_u32(len: usize, sb: u32, sb_at: impl Fn(usize) -> u32) -> usize {
    let (mut lo, mut hi) = (0usize, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if sb_at(mid) < sb {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

unsafe fn filter_first_sb(f: &CSiftFilter, sb: u32) -> i64 {
    // SAFETY: `f.sb[0..f.nsb]` is sorted ascending by `sb`.
    lower_bound_u32(f.nsb.max(0) as usize, sb, |i| unsafe { (*f.sb.add(i)).sb }) as i64
}

unsafe fn bridge_first_sb(br: &CSiftTidBridge, sb: u32) -> u32 {
    // SAFETY: `br.sbs[0..br.nsbs]` is sorted ascending by `sb`.
    lower_bound_u32(br.nsbs as usize, sb, |i| unsafe { (*br.sbs.add(i)).sb }) as u32
}

pub(crate) unsafe fn cand_sb_count_rs(
    f: *const CSiftFilter,
    br: *const CSiftTidBridge,
    sb_lo: u32,
    sb_hi: u32,
) -> u64 {
    if sb_lo > sb_hi {
        return 0;
    }
    let mut n = u64::MAX;
    // SAFETY: `f` and `br` are valid when non-null.
    unsafe {
        if !f.is_null() {
            let fr = &*f;
            let lo = filter_first_sb(fr, sb_lo);
            let hi = if sb_hi == u32::MAX {
                fr.nsb
            } else {
                filter_first_sb(fr, sb_hi + 1)
            };
            n = n.min((hi - lo).max(0) as u64);
        }
        if !br.is_null() {
            let b = &*br;
            let lo = bridge_first_sb(b, sb_lo);
            let hi = if sb_hi == u32::MAX {
                b.nsbs
            } else {
                bridge_first_sb(b, sb_hi + 1)
            };
            n = n.min(u64::from(hi.saturating_sub(lo)));
        }
    }
    if n == u64::MAX { 0 } else { n }
}

pub(crate) unsafe fn cand_iter_init_rs(
    f: *const CSiftFilter,
    br: *const CSiftTidBridge,
    sb_lo: u32,
    sb_hi: u32,
) -> CandIter {
    // SAFETY: `f` and `br` are valid when non-null.
    unsafe {
        let mut it = CandIter {
            flt: f,
            br,
            fi: if !f.is_null() {
                filter_first_sb(&*f, sb_lo)
            } else {
                0
            },
            bi: if !br.is_null() {
                bridge_first_sb(&*br, sb_lo)
            } else {
                0
            },
            sb_hi: if sb_lo > sb_hi { 0 } else { sb_hi },
        };
        if sb_lo > sb_hi {
            if !f.is_null() {
                it.fi = (*f).nsb;
            }
            if !br.is_null() {
                it.bi = (*br).nsbs;
            }
        }
        it
    }
}

pub(crate) unsafe fn cand_iter_next_rs(it: &mut CandIter) -> u32 {
    // SAFETY: `it.flt` and `it.br` are valid when non-null.
    unsafe {
        if !it.flt.is_null() && !it.br.is_null() {
            let f = &*it.flt;
            let b = &*it.br;
            while it.fi < f.nsb && it.bi < b.nsbs {
                let fs = &*f.sb.add(it.fi as usize);
                let bs = &*b.sbs.add(it.bi as usize);
                if fs.sb > it.sb_hi || bs.sb > it.sb_hi {
                    return u32::MAX;
                }
                if fs.sb < bs.sb {
                    it.fi += 1;
                } else if bs.sb < fs.sb {
                    it.bi += 1;
                } else {
                    it.fi += 1;
                    it.bi += 1;
                    if (0..SIFT_PAGEMASK_WORDS).any(|w| (fs.pages[w] & bs.page_mask[w]) != 0) {
                        return fs.sb;
                    }
                }
            }
            return u32::MAX;
        }
        let next_single =
            |idx: &mut usize, len: usize, sb_hi: u32, sb_at: &dyn Fn(usize) -> u32| -> u32 {
                if *idx < len {
                    let sb = sb_at(*idx);
                    if sb <= sb_hi {
                        *idx += 1;
                        return sb;
                    }
                }
                u32::MAX
            };
        if !it.flt.is_null() {
            let f = &*it.flt;
            let mut idx = it.fi as usize;
            let sb = next_single(&mut idx, f.nsb.max(0) as usize, it.sb_hi, &|i| {
                (*f.sb.add(i)).sb
            });
            it.fi = idx as i64;
            return sb;
        }
        if !it.br.is_null() {
            let b = &*it.br;
            let mut idx = it.bi as usize;
            let sb = next_single(&mut idx, b.nsbs as usize, it.sb_hi, &|i| (*b.sbs.add(i)).sb);
            it.bi = idx as u32;
            return sb;
        }
        u32::MAX
    }
}

pub(crate) unsafe fn term_bound_find_rs(
    t: &RkTerm,
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<*const CSiftGroupBounds, SiftStatus> {
    // SAFETY: `t.gb` or `t.pc` is valid.
    unsafe {
        let lo = if !t.gb.is_null() {
            let mut l: c_int = 0;
            let mut h = t.ngb;
            while l < h {
                let mid = l + (h - l) / 2;
                if (*t.gb.add(mid as usize)).gid < gid {
                    l = mid + 1;
                } else {
                    h = mid;
                }
            }
            l
        } else {
            let mut out = 0u32;
            status_ok(rank_post_window_seek(t.pc, 0, gid, &raw mut out, err))?;
            out as c_int
        };
        if lo >= t.ngb {
            return Ok(ptr::null());
        }
        let b = rank_group_bound(t, lo, err)?;
        Ok(if !b.is_null() && (*b).gid == gid {
            b
        } else {
            ptr::null()
        })
    }
}

#[inline]
pub(crate) unsafe fn ub_accum_max(
    ub: &mut [f32; SIFT_BLKS_PER_SB],
    bb: &[u8; SIFT_BLKS_PER_SB],
    ubw: f32,
) {
    // SAFETY: `sift_kern` is initialized and slices cover `SIFT_BLKS_PER_SB`.
    unsafe {
        let ub_accum = (*sift_kern.load(AtomOrd::Acquire)).ub_accum;
        let mut v = [0.0f32; SIFT_BLKS_PER_SB];
        ub_accum(v.as_mut_ptr(), bb.as_ptr(), ubw, SIFT_BLKS_PER_SB as c_int);
        for k in 0..SIFT_BLKS_PER_SB {
            if v[k] > ub[k] {
                ub[k] = v[k];
            }
        }
    }
}

pub(crate) unsafe fn leaf_bound_at_rs(
    p: &CSiftPlan,
    rs: &RankSeg,
    leaf: usize,
    gid: u32,
    ub: &mut [f32; SIFT_BLKS_PER_SB],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    ub.fill(0.0);
    // SAFETY: `rs.term`, `p.leaves`, and `p.seg` are valid.
    unsafe {
        let first = rs.first[leaf];
        let nt = *(*p.leaves.add(leaf)).nterms.add(rs.s) as usize;
        let seg = *p.seg.add(rs.s);
        let mut any = false;
        for j in 0..nt {
            let t = &rs.term[first + j];
            let gb = term_bound_find_rs(t, gid, err)?;
            if gb.is_null() {
                continue;
            }
            any = true;
            let bb = term_blk_bounds(seg, rs.has_live_bounds, t.post_off, gid, &(*gb).blk_bound);
            ub_accum_max(ub, &bb, t.ubw);
        }
        Ok(any)
    }
}

unsafe fn tree_present(
    p: &CSiftPlan,
    n: *const CEvalNode,
    ubp: &[Option<[f32; SIFT_BLKS_PER_SB]>],
) -> bool {
    // SAFETY: `n` and `p.leaves` are valid.
    unsafe {
        let node = &*n;
        match node.kind {
            EN_LEAF => {
                !(*p.leaves.add(node.leaf as usize)).scoring || ubp[node.leaf as usize].is_some()
            }
            EN_AND => {
                for i in 0..(node.nchild as usize) {
                    let ch = *node.child.add(i);
                    if (*ch).kind != EN_NOT && !tree_present(p, ch, ubp) {
                        return false;
                    }
                }
                true
            }
            EN_OR => {
                for i in 0..(node.nchild as usize) {
                    if tree_present(p, *node.child.add(i), ubp) {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }
}

pub(crate) unsafe fn unit_make_rs(
    p: &CSiftPlan,
    s: usize,
    gid: u32,
    ubp: &[Option<[f32; SIFT_BLKS_PER_SB]>],
) -> Option<CUnit> {
    // SAFETY: `p.filter`, `p.bridge`, and `p.root` are valid.
    unsafe {
        let fs: *const crate::eval_abi::CSiftFilterSB = if !p.filter.is_null() {
            sift_pg_core::sys::root::filter::sift_filter_sb(p.filter.cast(), gid).cast()
        } else {
            ptr::null()
        };
        let bsb: *const crate::eval_abi::CSiftTidBridgeSB = if !p.bridge.is_null() {
            sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_sb(p.bridge.cast(), gid)
                .cast()
        } else {
            ptr::null()
        };
        if (!p.filter.is_null() && fs.is_null())
            || (!p.bridge.is_null() && bsb.is_null())
            || !tree_present(p, p.root, ubp)
        {
            return None;
        }
        if !fs.is_null()
            && !bsb.is_null()
            && !(0..SIFT_PAGEMASK_WORDS).any(|w| ((*fs).pages[w] & (*bsb).page_mask[w]) != 0)
        {
            return None;
        }
        let mut u = CUnit {
            seg: s as c_int,
            gid,
            maxub: 0.0,
            nblk: 0,
            ub: [0.0; SIFT_BLKS_PER_SB],
        };
        for arr in ubp.iter().take(p.nleaves as usize).flatten() {
            for (dst, &val) in u.ub.iter_mut().zip(arr.iter()) {
                *dst += val;
            }
        }
        for k in 0..SIFT_BLKS_PER_SB {
            let shift = (k % 4) * SIFT_BLK_PAGES;
            let no_fs = !fs.is_null() && (((*fs).pages[k / 4] >> shift) & 0xffff) == 0;
            let no_bsb = !bsb.is_null() && (((*bsb).page_mask[k / 4] >> shift) & 0xffff) == 0;
            let no_both = !fs.is_null()
                && !bsb.is_null()
                && ((((*fs).pages[k / 4] & (*bsb).page_mask[k / 4]) >> shift) & 0xffff) == 0;
            if no_fs || no_bsb || no_both {
                u.ub[k] = 0.0;
            }
            if u.ub[k] > u.maxub {
                u.maxub = u.ub[k];
            }
            if u.ub[k] > 0.0 {
                u.nblk += 1;
            }
        }
        Some(u)
    }
}

unsafe fn leaf_bounds_list(
    p: &CSiftPlan,
    rs: &RankSeg,
    leaf: usize,
    err: *mut SiftErrBuf,
) -> Result<Vec<(u32, [f32; SIFT_BLKS_PER_SB])>, SiftStatus> {
    // SAFETY: `p.leaves`, `p.seg`, `rs.cs.leafpc` are valid.
    unsafe {
        let l = &*p.leaves.add(leaf);
        let nt = *l.nterms.add(rs.s) as usize;
        if nt == 0 {
            return Ok(Vec::new());
        }
        let seg = *p.seg.add(rs.s);
        let pcs = *rs.cs.leafpc.add(leaf);
        let terms = *l.terms.add(rs.s);
        let ub_accum = (*sift_kern.load(AtomOrd::Acquire)).ub_accum;
        if nt == 1 {
            let mut n = 0;
            let mut g: *const CSiftGroupBounds = ptr::null();
            status_ok(rank_post_bounds(*pcs, &raw mut n, &raw mut g, err))?;
            let mut wt = 0.0f32;
            status_ok(eval_leaf_ub_weight(
                p,
                l,
                rs.s as c_int,
                (*terms).w,
                &raw mut wt,
                err,
            ))?;
            let post_off = if ((*terms).info.flags & SIFT_TERM_INLINE) != 0 {
                u64::MAX
            } else {
                (*terms).info.post_off
            };
            let mut out = Vec::with_capacity(n.max(0) as usize);
            for j in 0..(n.max(0) as usize) {
                if (j & 1023) == 0 {
                    check_interrupts(err)?;
                }
                let gb = &*g.add(j);
                let bb = term_blk_bounds(seg, rs.has_live_bounds, post_off, gb.gid, &gb.blk_bound);
                let mut ub = [0.0f32; SIFT_BLKS_PER_SB];
                ub_accum(ub.as_mut_ptr(), bb.as_ptr(), wt, SIFT_BLKS_PER_SB as c_int);
                out.push((gb.gid, ub));
            }
            return Ok(out);
        }
        let mut gbs = vec![ptr::null::<CSiftGroupBounds>(); nt];
        let mut cnts = vec![0usize; nt];
        let mut pos = vec![0usize; nt];
        let mut ws = vec![0.0f32; nt];
        let mut heap: BinaryHeap<MinGid> = BinaryHeap::with_capacity(nt);
        for i in 0..nt {
            let mut n = 0;
            status_ok(rank_post_bounds(
                *pcs.add(i),
                &raw mut n,
                &raw mut gbs[i],
                err,
            ))?;
            cnts[i] = n.max(0) as usize;
            status_ok(eval_leaf_ub_weight(
                p,
                l,
                rs.s as c_int,
                (*terms.add(i)).w,
                &raw mut ws[i],
                err,
            ))?;
            if cnts[i] > 0 {
                heap.push(MinGid {
                    gid: (*gbs[i]).gid,
                    idx: i,
                });
            }
        }
        let mut out = Vec::new();
        let mut hit = Vec::with_capacity(nt);
        while let Some(top) = heap.peek().copied() {
            if (out.len() & 1023) == 0 {
                check_interrupts(err)?;
            }
            let gid = top.gid;
            hit.clear();
            let mut ub = [0.0f32; SIFT_BLKS_PER_SB];
            while let Some(cur) = heap.peek().copied() {
                if cur.gid != gid {
                    break;
                }
                heap.pop();
                let i = cur.idx;
                hit.push(i);
                let t = &*terms.add(i);
                let post_off = if (t.info.flags & SIFT_TERM_INLINE) != 0 {
                    u64::MAX
                } else {
                    t.info.post_off
                };
                let gb = &*gbs[i].add(pos[i]);
                let bb = term_blk_bounds(seg, rs.has_live_bounds, post_off, gid, &gb.blk_bound);
                let mut v = [0.0f32; SIFT_BLKS_PER_SB];
                ub_accum(
                    v.as_mut_ptr(),
                    bb.as_ptr(),
                    ws[i],
                    SIFT_BLKS_PER_SB as c_int,
                );
                for k in 0..SIFT_BLKS_PER_SB {
                    if v[k] > ub[k] {
                        ub[k] = v[k];
                    }
                }
            }
            out.push((gid, ub));
            for &i in &hit {
                pos[i] += 1;
                if pos[i] < cnts[i] {
                    heap.push(MinGid {
                        gid: (*gbs[i].add(pos[i])).gid,
                        idx: i,
                    });
                }
            }
        }
        Ok(out)
    }
}

pub(crate) unsafe fn rank_materialize_units_rs(
    r: &mut Ranker,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` and `r.seg` are valid.
    unsafe {
        let p = &*r.plan;
        let nl = p.nleaves as usize;
        let mut collected: Vec<CUnit> = Vec::new();
        let mut ubp: Vec<Option<[f32; SIFT_BLKS_PER_SB]>> = vec![None; nl];
        for s in 0..(p.nsegs as usize) {
            if r.seg[s].root.is_null() {
                continue;
            }
            if r.seg[s].inverted {
                let h = &*(*(*p.seg.add(s))).hdr;
                let mut ci = cand_iter_init_rs(p.filter, p.bridge, h.sb_lo, h.sb_hi);
                let mut steps = 0u32;
                loop {
                    let gid = cand_iter_next_rs(&mut ci);
                    if gid == u32::MAX {
                        break;
                    }
                    if (steps & 1023) == 0 {
                        check_interrupts(err)?;
                    }
                    steps = steps.wrapping_add(1);
                    for (l, slot) in ubp.iter_mut().enumerate() {
                        if (*p.leaves.add(l)).scoring {
                            let mut buf = [0.0f32; SIFT_BLKS_PER_SB];
                            *slot = if leaf_bound_at_rs(p, &r.seg[s], l, gid, &mut buf, err)? {
                                Some(buf)
                            } else {
                                None
                            };
                        } else {
                            *slot = None;
                        }
                    }
                    if let Some(u) = unit_make_rs(p, s, gid, &ubp) {
                        collected.push(u);
                    }
                }
            } else {
                let mut lubs: Vec<Vec<(u32, [f32; SIFT_BLKS_PER_SB])>> = Vec::with_capacity(nl);
                for l in 0..nl {
                    if (*p.leaves.add(l)).scoring {
                        check_interrupts(err)?;
                        lubs.push(leaf_bounds_list(p, &r.seg[s], l, err)?);
                    } else {
                        lubs.push(Vec::new());
                    }
                }
                let mut pos = vec![0usize; nl];
                let mut heap: BinaryHeap<MinGid> = BinaryHeap::with_capacity(nl);
                for (l, list) in lubs.iter().enumerate() {
                    if !list.is_empty() {
                        heap.push(MinGid {
                            gid: list[0].0,
                            idx: l,
                        });
                    }
                }
                let mut hit = Vec::with_capacity(nl);
                let mut steps = 0u32;
                while let Some(top) = heap.peek().copied() {
                    if (steps & 1023) == 0 {
                        check_interrupts(err)?;
                    }
                    steps = steps.wrapping_add(1);
                    let gid = top.gid;
                    hit.clear();
                    while let Some(cur) = heap.peek().copied() {
                        if cur.gid != gid {
                            break;
                        }
                        heap.pop();
                        let l = cur.idx;
                        hit.push(l);
                        ubp[l] = Some(lubs[l][pos[l]].1);
                    }
                    if let Some(u) = unit_make_rs(p, s, gid, &ubp) {
                        collected.push(u);
                    }
                    for &l in &hit {
                        ubp[l] = None;
                        pos[l] += 1;
                        if pos[l] < lubs[l].len() {
                            heap.push(MinGid {
                                gid: lubs[l][pos[l]].0,
                                idx: l,
                            });
                        }
                    }
                }
            }
            seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
        if !r.par.is_null() {
            let n = collected.len() as i64;
            if n > 0 {
                let mut ptr_out: *mut CUnit = ptr::null_mut();
                status_ok(rank_par_units_grow(r.par, 0, n, &raw mut ptr_out, err))?;
                sift_pg_base::guard::write_slice(ptr_out, collected.as_ref());
                r.unit_ptr = ptr_out;
            } else {
                r.unit_ptr = ptr::null_mut();
            }
            r.nunit = n;
        } else {
            r.nunit = collected.len() as i64;
            r.unit_own = collected;
            r.unit_ptr = r.unit_own.as_mut_ptr();
        }
        r.units_built = true;
    }
    Ok(())
}

pub(crate) unsafe fn rank_sort_units_rs(
    r: &mut Ranker,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.unit_ptr` covers `r.nunit` units once built.
    unsafe {
        if !r.units_built {
            rank_materialize_units_rs(r, err)?;
        }
        if !r.by_maxub && r.nunit > 1 {
            let sl = core::slice::from_raw_parts_mut(r.unit_ptr, r.nunit as usize);
            sl.sort_by(unit_cmp_rs);
        }
        r.by_maxub = true;
    }
    Ok(())
}
