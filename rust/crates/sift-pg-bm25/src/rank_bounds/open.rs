use super::units::{cand_sb_count_rs, rank_materialize_units_rs, unit_cmp_rs};
use crate::eval_abi::{
    CIterCurs, CSegCurs, CSiftPlan, EN_AND, EN_LEAF, eval_leaf_ub_weight, eval_posctx_create,
};
use crate::host::{alloc_typed, check_interrupts_err, mcxt_create, res_to_status};
use crate::iter::{seg_cursor_rs, sift_rs_r3_seg_rank_cursor};
use crate::rank_abi::{
    BLK_SLOTS, CUnit, RankSeg, RankWork, Ranker, RkTerm, SIFT_POST_WINDOW, SIFT_RM_BATCH_BMW,
    SIFT_RM_CONJUNCTIVE, SIFT_RM_MAXSCORE_SB, rank_has_live_bounds, rank_limit_batch_leaves,
    rank_limit_batch_units, rank_note_stream, rank_post_bounds, rank_stat_inc, rank_test_mode,
    rank_work_mem_kb,
};
use crate::seg_abi::{SIFT_SEGFMT_F21, SIFT_TERM_INLINE, seg_sr_release};
use crate::tail::{
    sift_plan_tail_doomed, sift_rs_r3_plan_tail_settled, sift_rs_r3_plan_warm_begin,
    sift_rs_r3_plan_widen,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use std::collections::HashMap;
const RANK_SKEW: f32 = 2.5;
const STAT_INVERTED_SEGS: c_int = 0;
unsafe fn rank_open_seg(r: &mut Ranker, s: usize) -> Result<(), SiftError> {
    unsafe {
        let p = &mut *r.plan;
        let nl = p.nleaves.max(0) as usize;
        let ns = p.nsegs.max(0) as usize;
        let mcxt = p.mcxt;
        let seg = opt_slice(p.seg, ns)[s];
        let mut rs = RankSeg {
            s,
            last: -1,
            has_live_bounds: rank_has_live_bounds(seg),
            ..RankSeg::default()
        };
        rs.cs.leafpc = alloc_typed::<*mut *mut c_void>(mcxt, nl.max(1), true, false)?;
        rs.cs.leafor = alloc_typed::<*mut c_void>(mcxt, nl.max(1), true, false)?;
        let ic = if p.nphr > 0 && !opt_slice(p.segheap, ns)[s] {
            let ic_p = alloc_typed::<CIterCurs>(mcxt, 1, false, false)?;
            *ic_p = CIterCurs {
                leafpc: rs.cs.leafpc,
                pos: r.phrpos,
            };
            ic_p.cast_const()
        } else {
            ptr::null()
        };
        let mut root = ptr::null_mut();
        host_result!(sift_rs_r3_seg_rank_cursor(
            p,
            s as i32,
            &raw mut rs.cs,
            ic,
            mcxt,
            &raw mut root
        ))?;
        rs.root = root.cast();
        if root.is_null() {
            r.seg[s] = rs;
            return Ok(());
        }
        let leaves = opt_slice(p.leaves, nl);
        if !ic.is_null() && p.rescore {
            let mut cs2 = CSegCurs {
                posting: rs.cs.posting,
                ops: rs.cs.ops,
                leafpc: alloc_typed::<*mut *mut c_void>(mcxt, nl.max(1), true, false)?,
                leafor: ptr::null_mut(),
            };
            let ic2_p = alloc_typed::<CIterCurs>(mcxt, 1, false, false)?;
            *ic2_p = CIterCurs {
                leafpc: cs2.leafpc,
                pos: r.phrpos,
            };
            rs.phrase_score = vec![ptr::null_mut(); p.nphr as usize];
            rs.phrase_group = vec![ptr::null(); p.nphr as usize];
            for (i, ph) in opt_slice(p.phr, p.nphr.max(0) as usize).iter().enumerate() {
                let lf0 = *ph.leaf as usize;
                if leaves[lf0].optional == i as i32 {
                    rs.phrase_score[i] = seg_cursor_rs(p, s, ph.node, &raw mut cs2, ic2_p, mcxt)?;
                }
            }
            rs.cs.ops = cs2.ops;
            rs.cs.posting = cs2.posting;
        }
        let mut nk = 0;
        let kid_ptr = crate::bitmap_api::sift_cur_or_kids(rs.root.cast(), &raw mut nk);
        if !kid_ptr.is_null() && nk > 0 {
            rs.ug = vec![ptr::null(); nk as usize];
        }
        rs.lmax = vec![0.0; nl];
        rs.first = vec![0; nl];
        let mut nterms = 0usize;
        for (i, l) in leaves.iter().enumerate() {
            rs.first[i] = nterms;
            if l.scoring {
                nterms += opt_slice(l.nterms, ns)[s] as usize;
            }
        }
        rs.term = (0..nterms).map(|_| RkTerm::default()).collect();
        let leafpc_sl = opt_slice(rs.cs.leafpc, nl);
        for (i, l) in leaves.iter().enumerate() {
            if !l.scoring {
                continue;
            }
            let nt = opt_slice(l.nterms, ns)[s] as usize;
            let lts = opt_slice(opt_slice(l.terms, ns)[s], nt);
            let pcs = opt_slice(leafpc_sl[i], nt);
            for (j, (lt, &pc_j)) in lts.iter().zip(pcs.iter()).enumerate() {
                let t = &mut rs.term[rs.first[i] + j];
                t.pc = pc_j;
                t.w = lt.w;
                t.post_off = if (lt.info.flags & SIFT_TERM_INLINE) != 0 {
                    u64::MAX
                } else {
                    lt.info.post_off
                };
                t.gb = rank_post_bounds(t.pc, &raw mut t.ngb);
                if t.gb.is_null() {
                    r.windowed = true;
                    rank_note_stream();
                }
                let top = if t.ngb > 0 {
                    crate::posting_api::sift_post_max_bound(t.pc.cast())
                } else {
                    0
                };
                if !t.gb.is_null() && (t.ngb as u32) >= SIFT_POST_WINDOW as u32 {
                    let gbs = opt_slice(t.gb, t.ngb as usize);
                    let nwin = (t.ngb as u32).div_ceil(SIFT_POST_WINDOW as u32);
                    let mut wmax = Vec::with_capacity(nwin as usize);
                    let mut varies = false;
                    for wi in 0..nwin {
                        let lo = (wi * SIFT_POST_WINDOW as u32) as usize;
                        let hi = ((lo as u32) + SIFT_POST_WINDOW as u32).min(t.ngb as u32) as usize;
                        let wm = gbs[lo..hi].iter().fold(0u8, |m, g| m.max(g.bound));
                        if wm < top {
                            varies = true;
                        }
                        wmax.push(wm);
                    }
                    if varies {
                        t.win_max = wmax;
                    }
                }
                t.ubw = eval_leaf_ub_weight(p, l, s as i32, t.w);
                t.tub = t.ubw * f32::from(top);
                if t.tub > rs.lmax[i] {
                    rs.lmax[i] = t.tub;
                }
            }
        }
        if !p.filter.is_null() || !p.bridge.is_null() {
            let h = &*(&*seg).hdr;
            let seg_sbs = if h.sb_hi >= h.sb_lo {
                u64::from(h.sb_hi) - u64::from(h.sb_lo) + 1
            } else {
                0
            };
            let cand = cand_sb_count_rs(p.filter, p.bridge, h.sb_lo, h.sb_hi);
            if cand == 0 {
                rs.inverted = true;
            } else {
                let mut driver = 0u64;
                let mut req_min = u64::MAX;
                let root_n = &*p.root;
                let conj = root_n.kind == EN_AND;
                let root_children = opt_slice(root_n.child, root_n.nchild.max(0) as usize);
                for (i, l) in leaves.iter().enumerate() {
                    if !l.scoring {
                        continue;
                    }
                    let nt = opt_slice(l.nterms, ns)[s] as usize;
                    let mut lsbs = 0u64;
                    for j in 0..nt {
                        lsbs += rs.term[rs.first[i] + j].ngb.max(0) as u64;
                    }
                    lsbs = lsbs.min(seg_sbs);
                    driver = (driver + lsbs).min(seg_sbs);
                    if conj {
                        for &ch_ptr in root_children {
                            let ch = &*ch_ptr;
                            if ch.kind == EN_LEAF && ch.leaf == i as i32 {
                                req_min = req_min.min(lsbs);
                            }
                        }
                    }
                }
                if req_min < u64::MAX {
                    driver = req_min;
                }
                rs.inverted = cand * 2 < driver;
            }
        }
        if rs.inverted {
            rank_stat_inc(STAT_INVERTED_SEGS, 1);
        }
        if !rs.ug.is_empty() {
            let nku = rs.ug.len();
            rs.kidleaf = vec![-1; nku];
            rs.kidskip = vec![false; nku];
            let leafor_sl = opt_slice(rs.cs.leafor, nl);
            let mut lcs: Vec<(usize, usize)> = Vec::new();
            for (i, l) in leaves.iter().enumerate() {
                let lor = leafor_sl[i];
                let lc = if !lor.is_null() {
                    lor
                } else if l.scoring && opt_slice(l.nterms, ns)[s] == 1 {
                    crate::posting_api::sift_post_cursor((*leafpc_sl[i]).cast()).cast()
                } else {
                    ptr::null_mut()
                };
                if !lc.is_null() {
                    lcs.push((lc as usize, i));
                }
            }
            lcs.sort_unstable();
            for (k, &kp) in opt_slice(kid_ptr, nku).iter().enumerate() {
                let addr = kp as usize;
                let idx = lcs.partition_point(|&(a, _)| a <= addr);
                if idx > 0 && lcs[idx - 1].0 == addr {
                    rs.kidleaf[k] = lcs[idx - 1].1 as i32;
                }
            }
            rs.leaf_kid = vec![false; nl];
            rs.ordpos = vec![-1; nl];
            for &kl in &rs.kidleaf {
                if kl >= 0 {
                    rs.leaf_kid[kl as usize] = true;
                }
            }
        }
        r.seg[s] = rs;
    }
    Ok(())
}
fn choose_mode_fast(r: &Ranker) -> c_int {
    unsafe {
        let forced = rank_test_mode();
        if forced >= 0 {
            return forced;
        }
        let p = &*r.plan;
        let nl = p.nleaves.max(0) as usize;
        let ns = p.nsegs.max(0) as usize;
        let leaves = opt_slice(p.leaves, nl);
        let leaf_sbs = |leaf: usize| -> u64 {
            let nterms = opt_slice(leaves[leaf].nterms, ns);
            let mut n = 0u64;
            for (s, &nt) in nterms.iter().enumerate() {
                if !r.seg[s].root.is_null() {
                    for j in 0..(nt as usize) {
                        n += r.seg[s].term[r.seg[s].first[leaf] + j].ngb.max(0) as u64;
                    }
                }
            }
            n
        };
        let mut nscoring: c_int = 0;
        let mut nrequired: c_int = 0;
        let mut sum = 0u64;
        let mut required_min = u64::MAX;
        let mut hi = 0.0f32;
        let mut lo = f32::INFINITY;
        for (i, l) in leaves.iter().enumerate() {
            if l.scoring {
                nscoring += 1;
                sum += leaf_sbs(i);
                let mut gmax = 0.0f32;
                for seg in &r.seg[..ns] {
                    if !seg.root.is_null() && seg.lmax[i] > gmax {
                        gmax = seg.lmax[i];
                    }
                }
                if gmax > hi {
                    hi = gmax;
                }
                if gmax < lo {
                    lo = gmax;
                }
            }
        }
        let root = &*p.root;
        if root.kind == EN_AND {
            for &ch_ptr in opt_slice(root.child, root.nchild.max(0) as usize) {
                let ch = &*ch_ptr;
                if ch.kind == EN_LEAF && leaves[ch.leaf as usize].scoring {
                    nrequired += 1;
                    required_min = required_min.min(leaf_sbs(ch.leaf as usize));
                }
            }
        }
        if r.k <= 0 {
            return if root.kind == EN_AND {
                SIFT_RM_CONJUNCTIVE
            } else {
                SIFT_RM_MAXSCORE_SB
            };
        }
        if nrequired >= 2 {
            return SIFT_RM_CONJUNCTIVE;
        }
        let wm_units =
            ((rank_work_mem_kb().max(1) as u64) * 1024) / (size_of::<CUnit>() as u64) / 8;
        let max_u = (rank_limit_batch_units() as u64).min(wm_units);
        let skew = hi / lo.max(1e-6f32);
        if nscoring > rank_limit_batch_leaves()
            || (if nrequired == 1 { required_min } else { sum }) > max_u
            || (nscoring >= 3 && skew >= RANK_SKEW)
        {
            return SIFT_RM_MAXSCORE_SB;
        }
        SIFT_RM_BATCH_BMW
    }
}
pub(crate) unsafe fn rank_open_rs(r: &mut Ranker) -> Result<(), SiftError> {
    unsafe {
        let p = &*r.plan;
        let ns = p.nsegs.max(0) as usize;
        let segs = opt_slice(p.seg, ns);
        r.seg = (0..ns).map(|_| RankSeg::default()).collect();
        r.unit_own.clear();
        r.unit_ptr = ptr::null_mut();
        r.nunit = 0;
        r.units_built = false;
        r.by_maxub = false;
        r.windowed = false;
        host_result!(crate::eval::sift_rs_r3_plan_prefetch_blobs(r.plan))?;
        for (s, &seg) in segs.iter().enumerate() {
            check_interrupts_err()?;
            rank_open_seg(r, s)?;
            seg_sr_release(&raw mut (&mut *seg).sr);
        }
        r.mode = choose_mode_fast(r);
    }
    Ok(())
}
pub(crate) unsafe fn rank_widen_rs(r: &mut Ranker, theta: f32) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_rs_r3_plan_widen(r.plan, theta))?;
        let mut settled = false;
        host_result!(sift_rs_r3_plan_tail_settled(
            &*r.plan,
            f32::NEG_INFINITY,
            &raw mut settled
        ))?;
        r.deferred = !settled;
        rank_open_rs(r)
    }
}
pub unsafe fn sift_rs_r3_rank_begin(
    plan: *mut CSiftPlan,
    k: i64,
    verify: crate::rank_abi::VerifyFn,
    arg: *mut c_void,
    out_r: *mut *mut Ranker,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let p = &*plan;
                let tmpcx = mcxt_create(p.mcxt, c"sift candidate", false)?;
                let mut wk = RankWork::new_boxed();
                for f in 0..(p.nfields as usize) {
                    if p.scoring && ((p.fmask >> f) & 1) != 0 {
                        wk.fknorm[f] = Some(Box::new(crate::rank_abi::AlignedF32Block(
                            [0.0f32; BLK_SLOTS],
                        )));
                    }
                }
                let nl = p.nleaves.max(1) as usize;
                let mut r = Box::new(Ranker {
                    plan,
                    verify,
                    arg,
                    tmpcx,
                    seg: Vec::new(),
                    unit_own: Vec::new(),
                    unit_ptr: ptr::null_mut(),
                    nunit: 0,
                    units_built: false,
                    windowed: false,
                    floor: f32::NEG_INFINITY,
                    deferred: false,
                    mode: SIFT_RM_BATCH_BMW,
                    by_maxub: false,
                    wk,
                    leafub: vec![0.0; nl],
                    ord: vec![0; nl],
                    rest: vec![0.0; nl],
                    kids_scratch: Vec::new(),
                    leaf_has: vec![false; nl],
                    ubp: vec![None; nl],
                    k,
                    big_k: 0,
                    hit: Vec::new(),
                    hot: HashMap::new(),
                    nhit: 0,
                    pos: 0,
                    spill_all: false,
                    spill: ptr::null_mut(),
                    spill_ok: false,
                    spill_ready: false,
                    spill_head: crate::kernels::SiftHit { key: 0, score: 0.0 },
                    searched: false,
                    fb_read0: 0,
                    fb_kept0: 0,
                    dropping: false,
                    fb_read: 0,
                    fb_kept: 0,
                    fb_want: 0,
                    complete: false,
                    ties: false,
                    group_floor: ptr::null_mut(),
                    par: ptr::null_mut(),
                    par_active: false,
                    par_seg: false,
                    phrpos: ptr::null_mut(),
                    verify_seg: -1,
                    posok: false,
                });
                if p.nphr > 0 {
                    r.phrpos = eval_posctx_create(plan);
                }
                if p.complement {
                    host_result!(sift_rs_r3_plan_widen(plan, f32::NEG_INFINITY))?;
                    if p.score_root.is_null() {
                        *out_r = Box::into_raw(r);
                        return Ok(());
                    }
                } else {
                    let mut warmed = false;
                    host_result!(sift_rs_r3_plan_warm_begin(plan, k, &raw mut warmed))?;
                    if !warmed && (k <= 0 || sift_plan_tail_doomed(&*plan)) {
                        host_result!(sift_rs_r3_plan_widen(plan, f32::NEG_INFINITY))?;
                    }
                }
                let mut settled = false;
                host_result!(sift_rs_r3_plan_tail_settled(
                    &*plan,
                    f32::NEG_INFINITY,
                    &raw mut settled
                ))?;
                r.deferred = !settled;
                rank_open_rs(&mut r)?;
                *out_r = Box::into_raw(r);
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_r3_rank_parallel(
    r: *mut Ranker,
    par: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let r = &mut *r;
                let p = &*r.plan;
                if p.complement {
                    r.par = par;
                    crate::par_api::sift_par_attach(par.cast());
                    if crate::par_api::sift_par_units_claim(par.cast()) {
                        crate::par_api::sift_par_units_publish(par.cast(), 0);
                    } else {
                        crate::par_api::sift_par_units_attach(par.cast(), &raw mut r.nunit);
                    }
                    return Ok(());
                }
                if r.deferred {
                    rank_widen_rs(r, f32::NEG_INFINITY)?;
                }
                r.par = par;
                crate::par_api::sift_par_attach(par.cast());
                let f21 = p.nsegs > 0
                    && !(*(*p.seg)).hdr.is_null()
                    && (*(*p.seg)).entry.format >= SIFT_SEGFMT_F21;
                if r.windowed || f21 {
                    r.par_seg = true;
                    return Ok(());
                }
                if crate::par_api::sift_par_units_claim(par.cast()) {
                    rank_materialize_units_rs(r)?;
                    if r.nunit > 1 {
                        let sl =
                            sift_pg_base::guard::opt_slice_mut(r.unit_ptr, r.nunit.max(0) as usize);
                        sift_host::sort::sort_by(&mut sl[..], &mut |a, b| unit_cmp_rs(a, b));
                    }
                    crate::par_api::sift_par_units_publish(par.cast(), r.nunit);
                } else {
                    r.unit_ptr =
                        crate::par_api::sift_par_units_attach(par.cast(), &raw mut r.nunit).cast();
                    r.units_built = true;
                }
                r.by_maxub = true;
                Ok(())
            })(),
            err,
        )
    }
}
