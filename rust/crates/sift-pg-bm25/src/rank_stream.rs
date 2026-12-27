//! Portable Rust replacement for `src/bm25/rank/stream.c` (deleted).
//!
//! Streams `Unit`s in ascending `(segment, gid)` order for MaxScore, conjunctive,
//! inverted filter/bridge, and parallel per-segment-range ranked searches without
//! materializing a full `Unit[]` array.

use crate::status::status_ok;
use core::ffi::c_int;
use core::sync::atomic::Ordering as AtomOrd;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::eval_abi::{CSiftPlan, EN_AND, EN_LEAF, sum_ub_slack};
use super::host::{check_interrupts, set_err};
use super::kernels::{SiftTopK, sift_kern, sift_kern_topk_theta};
use super::rank_abi::{
    CUnit, LeafBoundCur, RANK_SEED, RankSeg, Ranker, RkTerm, SIFT_POST_WINDOW, SIFT_RM_CONJUNCTIVE,
    UnitStream, rank_apply_live_bounds, rank_group_bound, rank_par_nplanned, rank_post_window_seek,
    rank_stat_inc, rank_visit_phase, term_blk_bounds,
};
use super::rank_bounds::{
    cand_iter_init_rs, cand_iter_next_rs, cand_sb_count_rs, leaf_bound_at_rs, unit_cmp_rs,
    unit_make_rs,
};
use super::seg_abi::{CSiftSegment, SIFT_BLKS_PER_SB};

const SEED_CONJ_SAMPLES: usize = 256;
const RANK_STREAM_SEED_WINS: usize = 2;
const STAT_BMW_WINDOW_SKIPS: c_int = 9;
const PHASE_UNIT_STREAM_BATCH: c_int = 1;

unsafe fn gb_lower(
    t: &RkTerm,
    pos: c_int,
    target: u32,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: `t.gb` or `t.pc` is valid.
    unsafe {
        if t.gb.is_null() {
            let mut out = 0u32;
            status_ok(rank_post_window_seek(
                t.pc,
                pos as u32,
                target,
                &raw mut out,
                err,
            ))?;
            return Ok(out as c_int);
        }
        let n = t.ngb;
        if pos >= n || (*t.gb.add(pos as usize)).gid >= target {
            return Ok(pos);
        }
        let mut lo = pos;
        let mut step: c_int = 1;
        while lo + step < n && (*t.gb.add((lo + step) as usize)).gid < target {
            lo += step;
            step *= 2;
        }
        let mut hi = (lo + step).min(n);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if (*t.gb.add(mid as usize)).gid < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Ok(hi)
    }
}

unsafe fn lbcur_settle(
    c: &mut LeafBoundCur,
    terms: &[RkTerm],
    start: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut min_g = u32::MAX;
    // SAFETY: `terms[c.first_term..]` is valid.
    unsafe {
        for i in 0..c.nterms {
            let t = &terms[c.first_term + i];
            let pos = if start != 0 {
                gb_lower(t, 0, start, err)?
            } else {
                0
            };
            c.tpos[i] = pos;
            if pos < t.ngb {
                let g = (*rank_group_bound(t, pos, err)?).gid;
                if g < min_g {
                    min_g = g;
                }
            }
        }
    }
    c.cur_gid = min_g;
    Ok(())
}

unsafe fn lbcur_advance_to(
    c: &mut LeafBoundCur,
    terms: &[RkTerm],
    target: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if c.cur_gid >= target {
        return Ok(());
    }
    let mut min_g = u32::MAX;
    // SAFETY: `terms[c.first_term..]` is valid.
    unsafe {
        for i in 0..c.nterms {
            let t = &terms[c.first_term + i];
            let mut pos = c.tpos[i];
            if pos < t.ngb {
                let mut g = (*rank_group_bound(t, pos, err)?).gid;
                if g < target {
                    pos = gb_lower(t, pos, target, err)?;
                    c.tpos[i] = pos;
                    g = if pos < t.ngb {
                        (*rank_group_bound(t, pos, err)?).gid
                    } else {
                        u32::MAX
                    };
                }
                if g < min_g {
                    min_g = g;
                }
            }
        }
    }
    c.cur_gid = min_g;
    Ok(())
}

unsafe fn lbcur_ub(
    seg: *mut CSiftSegment,
    has_live_bounds: bool,
    c: &LeafBoundCur,
    terms: &[RkTerm],
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<[f32; SIFT_BLKS_PER_SB], SiftStatus> {
    let mut ub = [0.0f32; SIFT_BLKS_PER_SB];
    // SAFETY: `sift_kern` and `terms` are valid.
    unsafe {
        let ub_accum = (*sift_kern.load(AtomOrd::Acquire)).ub_accum;
        for i in 0..c.nterms {
            let t = &terms[c.first_term + i];
            let pos = c.tpos[i];
            if pos >= t.ngb {
                continue;
            }
            let b = &*rank_group_bound(t, pos, err)?;
            if b.gid != gid {
                continue;
            }
            let bb = term_blk_bounds(seg, has_live_bounds, t.post_off, gid, &b.blk_bound);
            if c.nterms == 1 {
                ub_accum(
                    ub.as_mut_ptr(),
                    bb.as_ptr(),
                    t.ubw,
                    SIFT_BLKS_PER_SB as c_int,
                );
                return Ok(ub);
            }
            crate::rank_bounds::units::ub_accum_max(&mut ub, &bb, t.ubw);
        }
    }
    Ok(ub)
}

unsafe fn gb_seed_entry(
    seg: *mut CSiftSegment,
    hlb: bool,
    t: &RkTerm,
    s: usize,
    bound: u8,
    gid: u32,
    blk_bound: &[u8; SIFT_BLKS_PER_SB],
) -> (f32, u32, u32) {
    let mut mb = bound;
    if hlb && t.post_off != u64::MAX {
        let mut eff = [0u8; SIFT_BLKS_PER_SB];
        // SAFETY: `seg` and `blk_bound` are valid.
        if unsafe {
            rank_apply_live_bounds(seg, t.post_off, gid, blk_bound.as_ptr(), eff.as_mut_ptr())
        } {
            mb = max_blk_bound(&eff);
        }
    }
    (t.ubw * f32::from(mb), s as u32, gid)
}

#[inline]
fn max_blk_bound(blk: &[u8; SIFT_BLKS_PER_SB]) -> u8 {
    blk.iter().copied().max().unwrap_or(0)
}

#[inline]
fn ub_max(ub: &[f32; SIFT_BLKS_PER_SB]) -> f32 {
    ub.iter().copied().fold(0.0f32, f32::max)
}

unsafe fn leaf_required(p: &CSiftPlan, leaf: usize) -> bool {
    // SAFETY: `p.root` is valid.
    unsafe {
        if (*p.root).kind != EN_AND {
            return false;
        }
        let root = &*p.root;
        for i in 0..(root.nchild as usize) {
            let ch = &*(*root.child.add(i));
            if ch.kind == EN_LEAF && ch.leaf == leaf as c_int {
                return true;
            }
        }
        false
    }
}

unsafe fn make_stream(p: &CSiftPlan, rs: &RankSeg, mode: c_int) -> UnitStream {
    let mut cur = Vec::new();
    let mut seg_ub = 0.0f32;
    let mut seg_ub_d = 0.0f64;
    let mut dead = false;
    // SAFETY: `p.leaves` is valid.
    unsafe {
        for (i, l) in sift_pg_base::guard::opt_slice(p.leaves, p.nleaves as usize)
            .iter()
            .enumerate()
        {
            if !l.scoring {
                continue;
            }
            seg_ub += rs.lmax[i];
            seg_ub_d += f64::from(rs.lmax[i]);
            let nt = *l.nterms.add(rs.s) as usize;
            if nt == 0 {
                dead |= mode == SIFT_RM_CONJUNCTIVE && leaf_required(p, i);
                continue;
            }
            cur.push(LeafBoundCur {
                leaf: i,
                lmax: rs.lmax[i],
                first_term: rs.first[i],
                nterms: nt,
                tpos: vec![0; nt],
                cur_gid: u32::MAX,
            });
        }
        cur.sort_by(|a, b| {
            if a.lmax != b.lmax {
                if a.lmax < b.lmax {
                    core::cmp::Ordering::Less
                } else {
                    core::cmp::Ordering::Greater
                }
            } else {
                a.leaf.cmp(&b.leaf)
            }
        });
        let mut req = Vec::new();
        if mode == SIFT_RM_CONJUNCTIVE {
            for (k, c) in cur.iter().enumerate() {
                if leaf_required(p, c.leaf) {
                    req.push(k);
                }
            }
        }
        UnitStream {
            s: rs.s,
            seed: Vec::new(),
            seed_i: 0,
            cur,
            pivot: 0,
            below: 0.0,
            req,
            exhausted: false,
            dead,
            seg_ub,
            seg_ub_d,
            sb_lo: 0,
            sb_hi: u32::MAX,
            cand: cand_iter_init_rs(core::ptr::null(), core::ptr::null(), 1, 0),
        }
    }
}

unsafe fn unit_at(
    p: &CSiftPlan,
    rs: &RankSeg,
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<CUnit>, SiftStatus> {
    let nl = p.nleaves as usize;
    let mut ubp: Vec<Option<[f32; SIFT_BLKS_PER_SB]>> = vec![None; nl];
    // SAFETY: `p.leaves` is valid.
    unsafe {
        for (i, slot) in ubp.iter_mut().enumerate() {
            if (*p.leaves.add(i)).scoring {
                let mut buf = [0.0f32; SIFT_BLKS_PER_SB];
                if leaf_bound_at_rs(p, rs, i, gid, &mut buf, err)? {
                    *slot = Some(buf);
                }
            }
        }
        Ok(unit_make_rs(p, rs.s, gid, &ubp))
    }
}

unsafe fn term_win_max_bound(t: &RkTerm, wi: u32) -> c_int {
    if t.gb.is_null() {
        // SAFETY: `t.pc` is valid.
        return unsafe { crate::posting_api::sift_post_window_max_bound(t.pc.cast(), wi) };
    }
    if (wi as usize) < t.win_max.len() {
        c_int::from(t.win_max[wi as usize])
    } else {
        -1
    }
}

unsafe fn lbcur_skip_windows(
    c: &mut LeafBoundCur,
    terms: &[RkTerm],
    other_max: f64,
    slack: f64,
    theta: f32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if theta == f32::NEG_INFINITY || c.cur_gid == u32::MAX {
        return Ok(false);
    }
    let mut skipped = 0u64;
    let mut min_g = u32::MAX;
    // SAFETY: `terms[c.first_term..]` is valid.
    unsafe {
        for i in 0..c.nterms {
            let t = &terms[c.first_term + i];
            let mut pos = c.tpos[i];
            if pos < t.ngb {
                let g = (*rank_group_bound(t, pos, err)?).gid;
                if g == c.cur_gid {
                    while pos < t.ngb {
                        let wi = (pos as u32) / SIFT_POST_WINDOW as u32;
                        let wm = term_win_max_bound(t, wi);
                        if wm < 0 {
                            break;
                        }
                        if (other_max + f64::from(t.ubw * (wm as f32))) * slack > f64::from(theta) {
                            break;
                        }
                        pos = (((wi + 1) * SIFT_POST_WINDOW as u32) as c_int).min(t.ngb);
                        skipped += 1;
                    }
                    c.tpos[i] = pos;
                }
                if pos < t.ngb {
                    let ng = (*rank_group_bound(t, pos, err)?).gid;
                    if ng < min_g {
                        min_g = ng;
                    }
                }
            }
        }
    }
    if skipped > 0 {
        c.cur_gid = min_g;
        // SAFETY: updates optional test stats.
        unsafe { rank_stat_inc(STAT_BMW_WINDOW_SKIPS, skipped) };
        return Ok(true);
    }
    Ok(false)
}

unsafe fn stream_aligned_gid(
    st: &mut UnitStream,
    terms: &[RkTerm],
    nleaves: c_int,
    theta: f32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let slack = sum_ub_slack(nleaves);
    // SAFETY: `st.req` indexes into `st.cur`.
    unsafe {
        loop {
            let mut gid = 0u32;
            for &rk in &st.req {
                let c = &mut st.cur[rk];
                lbcur_skip_windows(c, terms, st.seg_ub_d - f64::from(c.lmax), slack, theta, err)?;
                if c.cur_gid > gid {
                    gid = c.cur_gid;
                }
            }
            if gid == u32::MAX {
                return Ok(u32::MAX);
            }
            let mut same = true;
            for &rk in &st.req {
                let c = &mut st.cur[rk];
                lbcur_advance_to(c, terms, gid, err)?;
                same &= c.cur_gid == gid;
            }
            if same {
                return Ok(gid);
            }
        }
    }
}

unsafe fn stream_union_gid(
    st: &mut UnitStream,
    terms: &[RkTerm],
    nleaves: c_int,
    theta: f32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let slack = sum_ub_slack(nleaves);
    if st.pivot > 0 && st.below * slack > f64::from(theta) {
        return Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "sift: threshold of a search fell below pivot",
        ));
    }
    while st.pivot + 1 < st.cur.len()
        && (st.below + f64::from(st.cur[st.pivot].lmax)) * slack <= f64::from(theta)
    {
        st.below += f64::from(st.cur[st.pivot].lmax);
        st.pivot += 1;
    }
    // SAFETY: `st.cur` is valid.
    unsafe {
        loop {
            let mut min_gid = u32::MAX;
            let mut min_k = 0usize;
            for k in st.pivot..st.cur.len() {
                let g = st.cur[k].cur_gid;
                if g < min_gid {
                    min_gid = g;
                    min_k = k;
                }
            }
            if min_gid == u32::MAX {
                return Ok(u32::MAX);
            }
            let other_max = st.seg_ub_d - f64::from(st.cur[min_k].lmax);
            if !lbcur_skip_windows(&mut st.cur[min_k], terms, other_max, slack, theta, err)? {
                return Ok(min_gid);
            }
        }
    }
}

pub(crate) unsafe fn rank_seed_units_rs(
    r: &mut Ranker,
    err: *mut SiftErrBuf,
) -> Result<Vec<CUnit>, SiftStatus> {
    // SAFETY: `r.plan` and `r.seg` are valid.
    unsafe {
        let p = &*r.plan;
        let nl = p.nleaves as usize;
        let ns = p.nsegs as usize;
        let mut top: Vec<usize> = Vec::with_capacity(3);
        while top.len() < 3 {
            let mut best: Option<usize> = None;
            let mut bestv = -1.0f32;
            for i in 0..nl {
                if !(*p.leaves.add(i)).scoring || top.contains(&i) {
                    continue;
                }
                let mut v = -1.0f32;
                for s in 0..ns {
                    if !r.seg[s].root.is_null() && r.seg[s].lmax[i] > v {
                        v = r.seg[s].lmax[i];
                    }
                }
                if v > bestv {
                    bestv = v;
                    best = Some(i);
                }
            }
            match best {
                Some(b) => top.push(b),
                None => break,
            }
        }
        let mut ent: Vec<(f32, u32, u32)> = Vec::with_capacity(RANK_SEED);
        let push_seed = |ent: &mut Vec<(f32, u32, u32)>, e: (f32, u32, u32)| {
            if ent.len() < RANK_SEED {
                ent.push(e);
            } else if let Some((wi, _)) = ent
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.0.total_cmp(&b.1.0))
                && e.0 > ent[wi].0
            {
                ent[wi] = e;
            }
        };
        let mut wseed: Vec<(f32, usize, u32, usize)> = Vec::new();
        for s in 0..ns {
            if r.seg[s].root.is_null() {
                continue;
            }
            if r.seg[s].inverted {
                let h = &*(*(*p.seg.add(s))).hdr;
                if r.seg[s].stream.is_none() {
                    r.seg[s].stream = Some(make_stream(p, &r.seg[s], r.mode));
                }
                let dead = r.seg[s].stream.as_ref().is_some_and(|st| st.dead);
                let ncand = cand_sb_count_rs(p.filter, p.bridge, h.sb_lo, h.sb_hi);
                if ncand == 0 || dead {
                    continue;
                }
                let stride = ncand / (SEED_CONJ_SAMPLES as u64) + 1;
                let mut ci = cand_iter_init_rs(p.filter, p.bridge, h.sb_lo, h.sb_hi);
                let mut idx = 0u64;
                loop {
                    let gid = cand_iter_next_rs(&mut ci);
                    if gid == u32::MAX {
                        break;
                    }
                    let take = idx.is_multiple_of(stride);
                    idx += 1;
                    if !take {
                        continue;
                    }
                    if let Some(u) = unit_at(p, &r.seg[s], gid, err)? {
                        push_seed(&mut ent, (u.maxub, s as u32, gid));
                    }
                }
                continue;
            }
            if r.mode == SIFT_RM_CONJUNCTIVE && !r.windowed {
                if r.seg[s].stream.is_none() {
                    r.seg[s].stream = Some(make_stream(p, &r.seg[s], r.mode));
                }
                let has_req = r.seg[s]
                    .stream
                    .as_ref()
                    .is_some_and(|st| !st.req.is_empty());
                if has_req {
                    let mut st = r.seg[s]
                        .stream
                        .take()
                        .unwrap_or_else(|| make_stream(p, &r.seg[s], r.mode));
                    let res = (|| -> Result<(), SiftStatus> {
                        if st.dead {
                            return Ok(());
                        }
                        let terms = &r.seg[s].term;
                        for c in &mut st.cur {
                            lbcur_settle(c, terms, 0, err)?;
                        }
                        let mut lo = u32::MAX;
                        let mut hi = 0u32;
                        for (k, &rk) in st.req.iter().enumerate() {
                            let c = &st.cur[rk];
                            if c.cur_gid == u32::MAX {
                                return Ok(());
                            }
                            lo = if lo == u32::MAX {
                                c.cur_gid
                            } else {
                                lo.max(c.cur_gid)
                            };
                            let mut chi = 0u32;
                            for j in 0..c.nterms {
                                let t = &terms[c.first_term + j];
                                if t.ngb > 0 {
                                    chi = chi.max((*t.gb.add((t.ngb - 1) as usize)).gid);
                                }
                            }
                            hi = if k == 0 { chi } else { hi.min(chi) };
                        }
                        if lo > hi {
                            return Ok(());
                        }
                        let stride = (hi - lo) / (SEED_CONJ_SAMPLES as u32) + 1;
                        let seg = *p.seg.add(s);
                        let hlb = r.seg[s].has_live_bounds;
                        let mut ubp = vec![None; nl];
                        for _ in 0..SEED_CONJ_SAMPLES {
                            let gid = stream_aligned_gid(
                                &mut st,
                                terms,
                                p.nleaves,
                                f32::NEG_INFINITY,
                                err,
                            )?;
                            if gid == u32::MAX {
                                break;
                            }
                            ubp.fill(None);
                            for c in &mut st.cur {
                                lbcur_advance_to(c, terms, gid, err)?;
                                if c.cur_gid == gid {
                                    ubp[c.leaf] = Some(lbcur_ub(seg, hlb, c, terms, gid, err)?);
                                }
                            }
                            if let Some(u) = unit_make_rs(p, s, gid, &ubp) {
                                push_seed(&mut ent, (u.maxub, s as u32, gid));
                            }
                            if gid > u32::MAX - stride {
                                break;
                            }
                            let rk0 = st.req[0];
                            lbcur_advance_to(&mut st.cur[rk0], terms, gid + stride, err)?;
                        }
                        Ok(())
                    })();
                    r.seg[s].stream = Some(st);
                    res?;
                    continue;
                }
            }
            let seg = *p.seg.add(s);
            let hlb = r.seg[s].has_live_bounds;
            for &leaf in &top {
                let nt = *(*p.leaves.add(leaf)).nterms.add(s) as usize;
                let first = r.seg[s].first[leaf];
                for j in 0..nt {
                    let ti = first + j;
                    let t = &r.seg[s].term[ti];
                    if t.gb.is_null() {
                        let nwin = crate::posting_api::sift_post_window_count(t.pc.cast());
                        for wi in 0..nwin {
                            let wm =
                                crate::posting_api::sift_post_window_max_bound(t.pc.cast(), wi);
                            if wm <= 0 {
                                continue;
                            }
                            let ub = t.ubw * (wm as f32);
                            if wseed.len() < RANK_STREAM_SEED_WINS {
                                wseed.push((ub, s, wi, ti));
                            } else {
                                let mut w = 0usize;
                                for q in 1..RANK_STREAM_SEED_WINS {
                                    if wseed[q].0 < wseed[w].0
                                        || (wseed[q].0 == wseed[w].0
                                            && (wseed[q].1 > wseed[w].1
                                                || (wseed[q].1 == wseed[w].1
                                                    && wseed[q].2 > wseed[w].2)))
                                    {
                                        w = q;
                                    }
                                }
                                if ub > wseed[w].0 {
                                    wseed[w] = (ub, s, wi, ti);
                                }
                            }
                        }
                        continue;
                    }
                    for gb in sift_pg_base::guard::opt_slice(t.gb, t.ngb as usize) {
                        push_seed(
                            &mut ent,
                            gb_seed_entry(seg, hlb, t, s, gb.bound, gb.gid, &gb.blk_bound),
                        );
                    }
                }
            }
        }
        for (_ub, s, wi, ti) in wseed {
            let seg = *p.seg.add(s);
            let hlb = r.seg[s].has_live_bounds;
            let t = &r.seg[s].term[ti];
            let lo = wi * SIFT_POST_WINDOW as u32;
            let hi = (lo + SIFT_POST_WINDOW as u32).min(t.ngb as u32);
            for g in lo..hi {
                let b = &*rank_group_bound(t, g as c_int, err)?;
                push_seed(
                    &mut ent,
                    gb_seed_entry(seg, hlb, t, s, b.bound, b.gid, &b.blk_bound),
                );
            }
        }
        ent.sort_by_key(|&(_, s, gid)| (s, gid));
        ent.dedup_by_key(|&mut (_, s, gid)| (s, gid));
        let mut out = Vec::with_capacity(ent.len());
        for (_, s, gid) in ent {
            if let Some(u) = unit_at(p, &r.seg[s as usize], gid, err)? {
                out.push(u);
            }
        }
        Ok(out)
    }
}

pub(crate) unsafe fn unit_stream_open_range_rs(
    r: &mut Ranker,
    s: usize,
    sb_lo: u32,
    sb_hi: u32,
    seed: &[CUnit],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if r.seg[s].root.is_null() {
        return Ok(false);
    }
    // SAFETY: `r.plan` and `r.seg[s]` are valid.
    unsafe {
        let p = &*r.plan;
        let mut st = match r.seg[s].stream.take() {
            Some(existing) => existing,
            None => make_stream(p, &r.seg[s], r.mode),
        };
        st.seed.clear();
        st.seed.extend(seed.iter().map(|u| (u.seg, u.gid)));
        st.seed_i = 0;
        st.sb_lo = sb_lo;
        st.sb_hi = sb_hi;
        st.exhausted = false;
        st.pivot = 0;
        st.below = 0.0;
        if r.seg[s].inverted {
            let h = &*(*(*p.seg.add(s))).hdr;
            st.cand = cand_iter_init_rs(p.filter, p.bridge, sb_lo.max(h.sb_lo), sb_hi.min(h.sb_hi));
        } else {
            let terms = &r.seg[s].term;
            for c in &mut st.cur {
                lbcur_settle(c, terms, sb_lo, err)?;
            }
        }
        let ok = !st.dead;
        r.seg[s].stream = Some(st);
        Ok(ok)
    }
}

pub(crate) unsafe fn unit_stream_next_theta_rs(
    r: &mut Ranker,
    s: usize,
    theta: f32,
    err: *mut SiftErrBuf,
) -> Result<Option<CUnit>, SiftStatus> {
    // SAFETY: `r.plan` and `r.seg[s]` are valid.
    unsafe {
        let Some(mut st) = r.seg[s].stream.take() else {
            return Ok(None);
        };
        let p = &mut *r.plan;
        let seg = *p.seg.add(s);
        let hlb = r.seg[s].has_live_bounds;
        let inv = r.seg[s].inverted;
        let nl = p.nleaves as usize;
        let mut ubp = vec![None; nl];
        let res = (|| -> Result<Option<CUnit>, SiftStatus> {
            loop {
                check_interrupts(err)?;
                if st.exhausted || st.seg_ub <= theta {
                    return Ok(None);
                }
                let gid = if inv {
                    cand_iter_next_rs(&mut st.cand)
                } else if !st.req.is_empty() {
                    stream_aligned_gid(&mut st, &r.seg[s].term, p.nleaves, theta, err)?
                } else {
                    stream_union_gid(&mut st, &r.seg[s].term, p.nleaves, theta, err)?
                };
                if gid == u32::MAX || gid > st.sb_hi {
                    return Ok(None);
                }
                while st.seed_i < st.seed.len()
                    && (st.seed[st.seed_i].0 < s as c_int
                        || (st.seed[st.seed_i].0 == s as c_int && st.seed[st.seed_i].1 < gid))
                {
                    st.seed_i += 1;
                }
                let seeded = st.seed_i < st.seed.len()
                    && st.seed[st.seed_i].0 == s as c_int
                    && st.seed[st.seed_i].1 == gid;
                let made = if seeded {
                    None
                } else if inv {
                    unit_at(p, &r.seg[s], gid, err)?
                } else {
                    let terms = &r.seg[s].term;
                    ubp.fill(None);
                    let mut ub = st.below;
                    for k in st.pivot..st.cur.len() {
                        let c = &mut st.cur[k];
                        lbcur_advance_to(c, terms, gid, err)?;
                        if c.cur_gid == gid {
                            let arr = lbcur_ub(seg, hlb, c, terms, gid, err)?;
                            ub += f64::from(ub_max(&arr));
                            ubp[c.leaf] = Some(arr);
                        }
                    }
                    if st.pivot > 0 && ub * sum_ub_slack(p.nleaves) <= f64::from(theta) {
                        None
                    } else {
                        for k in 0..st.pivot {
                            let c = &mut st.cur[k];
                            lbcur_advance_to(c, terms, gid, err)?;
                            if c.cur_gid == gid {
                                ubp[c.leaf] = Some(lbcur_ub(seg, hlb, c, terms, gid, err)?);
                            }
                        }
                        unit_make_rs(p, s, gid, &ubp)
                    }
                };
                if gid == st.sb_hi {
                    st.exhausted = true;
                } else if !inv {
                    let terms = &r.seg[s].term;
                    for k in st.pivot..st.cur.len() {
                        if st.cur[k].cur_gid <= gid {
                            lbcur_advance_to(&mut st.cur[k], terms, gid + 1, err)?;
                        }
                    }
                }
                if let Some(u) = made {
                    if u.maxub > theta {
                        return Ok(Some(u));
                    }
                    p.stats.blocks_skipped += i64::from(u.nblk);
                }
            }
        })();
        r.seg[s].stream = Some(st);
        res
    }
}

pub(crate) unsafe fn unit_stream_batch_rs(
    r: &mut Ranker,
    s: usize,
    tk: &SiftTopK,
    size: usize,
    err: *mut SiftErrBuf,
) -> Result<Vec<CUnit>, SiftStatus> {
    // SAFETY: visits phase counter and reads `sift_kern_topk_theta`.
    unsafe {
        rank_visit_phase(PHASE_UNIT_STREAM_BATCH);
        let theta = sift_kern_topk_theta(tk);
        let mut batch = Vec::with_capacity(size);
        while batch.len() < size {
            let Some(u) = unit_stream_next_theta_rs(r, s, theta, err)? else {
                break;
            };
            batch.push(u);
        }
        batch.sort_by(unit_cmp_rs);
        Ok(batch)
    }
}

pub(crate) unsafe fn rank_par_seg_plan_rs(r: &Ranker) -> (i64, c_int) {
    // SAFETY: `r.plan` and `r.par` are valid.
    unsafe {
        let nsegs = (*r.plan).nsegs;
        if nsegs <= 0 {
            return (0, 1);
        }
        let nplanned = if !r.par.is_null() {
            rank_par_nplanned(r.par)
        } else {
            1
        };
        let nchunks = if nsegs < 4 * nplanned {
            ((4 * nplanned + nsegs - 1) / nsegs).clamp(1, 16)
        } else {
            1
        };
        (i64::from(nsegs) * i64::from(nchunks), nchunks)
    }
}
