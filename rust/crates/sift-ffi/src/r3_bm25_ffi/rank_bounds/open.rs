//! Ranker initialization, walk mode selection, adaptive widening, and parallel attachment.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{
    CIterCurs, CSegCurs, CSiftPlan, EN_AND, EN_LEAF, r3_eval_leaf_ub_weight, r3_eval_posctx_create,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_mcxt_create};
use crate::r3_bm25_ffi::iter::{seg_cursor_rs, sift_rs_r3_seg_rank_cursor};
use crate::r3_bm25_ffi::rank_abi::{
    BLK_SLOTS, CUnit, RankSeg, RankWork, Ranker, RkTerm, SIFT_POST_WINDOW, SIFT_RM_BATCH_BMW,
    SIFT_RM_CONJUNCTIVE, SIFT_RM_MAXSCORE_SB, r3_rank_cur_or_kids, r3_rank_has_live_bounds,
    r3_rank_limit_batch_leaves, r3_rank_limit_batch_units, r3_rank_note_stream, r3_rank_par_attach,
    r3_rank_par_units_attach, r3_rank_par_units_claim, r3_rank_par_units_publish,
    r3_rank_post_bounds, r3_rank_post_max_bound, r3_rank_stat_inc, r3_rank_test_mode,
    r3_rank_work_mem_kb,
};
use crate::r3_bm25_ffi::seg_abi::{
    SIFT_SEGFMT_F21, SIFT_TERM_INLINE, r3_seg_post_cursor, r3_seg_sr_release,
};
use crate::r3_bm25_ffi::tail::{
    sift_plan_tail_doomed, sift_rs_r3_plan_tail_settled, sift_rs_r3_plan_warm_begin,
    sift_rs_r3_plan_widen,
};

use super::units::{cand_sb_count_rs, rank_materialize_units_rs, unit_cmp_rs};

const RANK_SKEW: f32 = 2.5;
const STAT_INVERTED_SEGS: c_int = 0;

unsafe fn rank_open_seg(r: &mut Ranker, s: usize, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` and `r.seg[s]` are valid.
    unsafe {
        let p = &mut *r.plan;
        let nl = p.nleaves.max(0) as usize;
        let mcxt = p.mcxt;
        let seg = *p.seg.add(s);
        let mut rs = RankSeg {
            s,
            last: -1,
            has_live_bounds: r3_rank_has_live_bounds(seg),
            ..RankSeg::default()
        };
        rs.cs.leafpc = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut *mut c_void>(
            mcxt,
            nl.max(1),
            true,
            false,
            err,
        )?;
        rs.cs.leafor = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
            mcxt,
            nl.max(1),
            true,
            false,
            err,
        )?;
        let ic = if p.nphr > 0 && !*p.segheap.add(s) {
            let ic_p = crate::r3_bm25_ffi::host::host_alloc_typed::<CIterCurs>(
                mcxt, 1, false, false, err,
            )?;
            *ic_p = CIterCurs {
                leafpc: rs.cs.leafpc,
                pos: r.phrpos,
            };
            ic_p.cast_const()
        } else {
            ptr::null()
        };
        let mut root: *mut c_void = ptr::null_mut();
        status_ok(sift_rs_r3_seg_rank_cursor(
            p,
            s as c_int,
            &raw mut rs.cs,
            ic,
            mcxt,
            &raw mut root,
            err,
        ))?;
        rs.root = root;
        if root.is_null() {
            r.seg[s] = rs;
            return Ok(());
        }
        if !ic.is_null() && p.rescore {
            let mut cs2 = CSegCurs {
                posting: rs.cs.posting,
                ops: rs.cs.ops,
                leafpc: crate::r3_bm25_ffi::host::host_alloc_typed::<*mut *mut c_void>(
                    mcxt,
                    nl.max(1),
                    true,
                    false,
                    err,
                )?,
                leafor: ptr::null_mut(),
            };
            let ic2_p = crate::r3_bm25_ffi::host::host_alloc_typed::<CIterCurs>(
                mcxt, 1, false, false, err,
            )?;
            *ic2_p = CIterCurs {
                leafpc: cs2.leafpc,
                pos: r.phrpos,
            };
            rs.phrase_score = vec![ptr::null_mut(); p.nphr as usize];
            rs.phrase_group = vec![ptr::null(); p.nphr as usize];
            for i in 0..(p.nphr as usize) {
                let ph = &*p.phr.add(i);
                let lf0 = *ph.leaf as usize;
                if (*p.leaves.add(lf0)).optional == i as c_int {
                    rs.phrase_score[i] =
                        seg_cursor_rs(p, s, ph.node, &raw mut cs2, ic2_p.cast(), mcxt, err)?;
                }
            }
            rs.cs.ops = cs2.ops;
            rs.cs.posting = cs2.posting;
        }
        let mut nk = 0;
        let kid_ptr = r3_rank_cur_or_kids(rs.root, &raw mut nk);
        if !kid_ptr.is_null() && nk > 0 {
            rs.ug = vec![ptr::null(); nk as usize];
        }
        rs.lmax = vec![0.0; nl];
        rs.first = vec![0; nl];
        let mut nterms = 0usize;
        for i in 0..nl {
            rs.first[i] = nterms;
            if (*p.leaves.add(i)).scoring {
                nterms += *(*p.leaves.add(i)).nterms.add(s) as usize;
            }
        }
        rs.term = (0..nterms).map(|_| RkTerm::default()).collect();
        for i in 0..nl {
            let l = &*p.leaves.add(i);
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(s) as usize;
            let lts = *l.terms.add(s);
            let pcs = *rs.cs.leafpc.add(i);
            for j in 0..nt {
                let lt = &*lts.add(j);
                let t = &mut rs.term[rs.first[i] + j];
                t.pc = *pcs.add(j);
                t.w = lt.w;
                t.post_off = if (lt.info.flags & SIFT_TERM_INLINE) != 0 {
                    u64::MAX
                } else {
                    lt.info.post_off
                };
                status_ok(r3_rank_post_bounds(
                    t.pc,
                    &raw mut t.ngb,
                    &raw mut t.gb,
                    err,
                ))?;
                if t.gb.is_null() {
                    r.windowed = true;
                    r3_rank_note_stream();
                }
                let top = if t.ngb > 0 {
                    r3_rank_post_max_bound(t.pc)
                } else {
                    0
                };
                if !t.gb.is_null() && (t.ngb as u32) >= SIFT_POST_WINDOW {
                    let nwin = (t.ngb as u32).div_ceil(SIFT_POST_WINDOW);
                    let mut wmax = Vec::with_capacity(nwin as usize);
                    let mut varies = false;
                    for wi in 0..nwin {
                        let lo = (wi * SIFT_POST_WINDOW) as usize;
                        let hi = ((lo as u32) + SIFT_POST_WINDOW).min(t.ngb as u32) as usize;
                        let mut wm = 0u8;
                        for g in lo..hi {
                            wm = wm.max((*t.gb.add(g)).bound);
                        }
                        if wm < top {
                            varies = true;
                        }
                        wmax.push(wm);
                    }
                    if varies {
                        t.win_max = wmax;
                    }
                }
                status_ok(r3_eval_leaf_ub_weight(
                    p,
                    l,
                    s as c_int,
                    t.w,
                    &raw mut t.ubw,
                    err,
                ))?;
                t.tub = t.ubw * f32::from(top);
                if t.tub > rs.lmax[i] {
                    rs.lmax[i] = t.tub;
                }
            }
        }
        // cand_drives check
        if !p.filter.is_null() || !p.bridge.is_null() {
            let h = &*(*seg).hdr;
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
                let conj = (*p.root).kind == EN_AND;
                for i in 0..nl {
                    if !(*p.leaves.add(i)).scoring {
                        continue;
                    }
                    let nt = *(*p.leaves.add(i)).nterms.add(s) as usize;
                    let mut lsbs = 0u64;
                    for j in 0..nt {
                        lsbs += rs.term[rs.first[i] + j].ngb.max(0) as u64;
                    }
                    lsbs = lsbs.min(seg_sbs);
                    driver = (driver + lsbs).min(seg_sbs);
                    if conj {
                        let root_n = &*p.root;
                        for c in 0..(root_n.nchild as usize) {
                            let ch = &*(*root_n.child.add(c));
                            if ch.kind == EN_LEAF && ch.leaf == i as c_int {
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
            r3_rank_stat_inc(STAT_INVERTED_SEGS, 1);
        }
        if !rs.ug.is_empty() {
            let nku = rs.ug.len();
            rs.kidleaf = vec![-1; nku];
            rs.kidskip = vec![false; nku];
            let mut lcs: Vec<(usize, usize)> = Vec::new();
            for i in 0..nl {
                let l = &*p.leaves.add(i);
                let lor = *rs.cs.leafor.add(i);
                let lc = if !lor.is_null() {
                    lor
                } else if l.scoring && *l.nterms.add(s) == 1 {
                    r3_seg_post_cursor(*(*rs.cs.leafpc.add(i)))
                } else {
                    ptr::null_mut()
                };
                if !lc.is_null() {
                    lcs.push((lc as usize, i));
                }
            }
            lcs.sort_unstable();
            for k in 0..nku {
                let addr = (*kid_ptr.add(k)) as usize;
                let idx = lcs.partition_point(|&(a, _)| a <= addr);
                if idx > 0 && lcs[idx - 1].0 == addr {
                    rs.kidleaf[k] = lcs[idx - 1].1 as c_int;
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

unsafe fn choose_mode_fast(r: &Ranker) -> c_int {
    // SAFETY: `r.plan` is valid.
    unsafe {
        let forced = r3_rank_test_mode();
        if forced >= 0 {
            return forced;
        }
        let p = &*r.plan;
        let nl = p.nleaves as usize;
        let leaf_sbs = |leaf: usize| -> u64 {
            let mut n = 0u64;
            for s in 0..(p.nsegs as usize) {
                if !r.seg[s].root.is_null() {
                    let nt = *(*p.leaves.add(leaf)).nterms.add(s) as usize;
                    for j in 0..nt {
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
        for i in 0..nl {
            if (*p.leaves.add(i)).scoring {
                nscoring += 1;
                sum += leaf_sbs(i);
                let mut gmax = 0.0f32;
                for s in 0..(p.nsegs as usize) {
                    if !r.seg[s].root.is_null() && r.seg[s].lmax[i] > gmax {
                        gmax = r.seg[s].lmax[i];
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
        if (*p.root).kind == EN_AND {
            let root = &*p.root;
            for i in 0..(root.nchild as usize) {
                let ch = &*(*root.child.add(i));
                if ch.kind == EN_LEAF && (*p.leaves.add(ch.leaf as usize)).scoring {
                    nrequired += 1;
                    required_min = required_min.min(leaf_sbs(ch.leaf as usize));
                }
            }
        }
        if r.k <= 0 {
            return if (*p.root).kind == EN_AND {
                SIFT_RM_CONJUNCTIVE
            } else {
                SIFT_RM_MAXSCORE_SB
            };
        }
        if nrequired >= 2 {
            return SIFT_RM_CONJUNCTIVE;
        }
        let wm_units =
            ((r3_rank_work_mem_kb().max(1) as u64) * 1024) / (size_of::<CUnit>() as u64) / 8;
        let max_u = (r3_rank_limit_batch_units() as u64).min(wm_units);
        let skew = hi / lo.max(1e-6f32);
        if nscoring > r3_rank_limit_batch_leaves()
            || (if nrequired == 1 { required_min } else { sum }) > max_u
            || (nscoring >= 3 && skew >= RANK_SKEW)
        {
            return SIFT_RM_MAXSCORE_SB;
        }
        SIFT_RM_BATCH_BMW
    }
}

pub(crate) unsafe fn rank_open_rs(r: &mut Ranker, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        let p = &*r.plan;
        let ns = p.nsegs.max(0) as usize;
        r.seg = (0..ns).map(|_| RankSeg::default()).collect();
        r.unit_own.clear();
        r.unit_ptr = ptr::null_mut();
        r.nunit = 0;
        r.units_built = false;
        r.by_maxub = false;
        r.windowed = false;
        status_ok(crate::r3_bm25_ffi::eval::sift_rs_r3_plan_prefetch_blobs(
            r.plan, err,
        ))?;
        for s in 0..ns {
            check_interrupts(err)?;
            rank_open_seg(r, s, err)?;
            r3_seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
        r.mode = choose_mode_fast(r);
    }
    Ok(())
}

pub(crate) unsafe fn rank_widen_rs(
    r: &mut Ranker,
    theta: f32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        status_ok(sift_rs_r3_plan_widen(r.plan, theta, err))?;
        let mut settled = false;
        status_ok(sift_rs_r3_plan_tail_settled(
            r.plan,
            f32::NEG_INFINITY,
            &raw mut settled,
            err,
        ))?;
        r.deferred = !settled;
        rank_open_rs(r, err)
    }
}

/// # Safety
/// Caller provides valid `plan`, `verify`, `arg`, `out_r`.
pub unsafe extern "C" fn sift_rs_r3_rank_begin(
    plan: *mut CSiftPlan,
    k: i64,
    verify: crate::r3_bm25_ffi::rank_abi::VerifyFn,
    arg: *mut c_void,
    out_r: *mut *mut Ranker,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `Ranker` on Rust heap; caller binds lifetime to `plan.mcxt`.
    unsafe {
        let p = &*plan;
        let mut tmpcx: *mut c_void = ptr::null_mut();
        st_try!(r3_host_mcxt_create(
            p.mcxt,
            c"sift candidate".as_ptr(),
            false,
            &raw mut tmpcx,
            err,
        ));
        let mut wk = RankWork::new_boxed();
        for f in 0..(p.nfields as usize) {
            if p.scoring && ((p.fmask >> f) & 1) != 0 {
                wk.fknorm[f] = Some(Box::new(crate::r3_bm25_ffi::rank_abi::AlignedF32Block(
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
            spill_head: crate::r3_bm25_ffi::kernels::SiftHit { key: 0, score: 0.0 },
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
            st_try!(r3_eval_posctx_create(plan, &raw mut r.phrpos, err));
        }
        if p.complement {
            st_try!(sift_rs_r3_plan_widen(plan, f32::NEG_INFINITY, err));
            if p.score_root.is_null() {
                *out_r = Box::into_raw(r);
                return SiftStatus::Ok;
            }
        } else {
            let mut warmed = false;
            st_try!(sift_rs_r3_plan_warm_begin(plan, k, &raw mut warmed, err));
            if !warmed && (k <= 0 || sift_plan_tail_doomed(plan)) {
                st_try!(sift_rs_r3_plan_widen(plan, f32::NEG_INFINITY, err));
            }
        }
        let mut settled = false;
        let st = sift_rs_r3_plan_tail_settled(plan, f32::NEG_INFINITY, &raw mut settled, err);
        crate::try_status!(st);
        r.deferred = !settled;
        if let Err(st) = rank_open_rs(&mut r, err) {
            return st;
        }
        *out_r = Box::into_raw(r);
    }
    SiftStatus::Ok
}

/// # Safety
/// `r` and `par` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_parallel(
    r: *mut Ranker,
    par: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` and `par` are valid.
    unsafe {
        let r = &mut *r;
        let p = &*r.plan;
        if p.complement {
            r.par = par;
            r3_rank_par_attach(par);
            if r3_rank_par_units_claim(par) {
                r3_rank_par_units_publish(par, 0);
            } else {
                let _ = r3_rank_par_units_attach(par, &raw mut r.nunit);
            }
            return SiftStatus::Ok;
        }
        if r.deferred
            && let Err(st) = rank_widen_rs(r, f32::NEG_INFINITY, err)
        {
            return st;
        }
        r.par = par;
        r3_rank_par_attach(par);
        let f21 = p.nsegs > 0
            && !(*(*p.seg)).hdr.is_null()
            && (*(*p.seg)).entry.format >= SIFT_SEGFMT_F21;
        if r.windowed || f21 {
            r.par_seg = true;
            return SiftStatus::Ok;
        }
        if r3_rank_par_units_claim(par) {
            if let Err(st) = rank_materialize_units_rs(r, err) {
                return st;
            }
            if r.nunit > 1 {
                let sl = core::slice::from_raw_parts_mut(r.unit_ptr, r.nunit as usize);
                sl.sort_by(unit_cmp_rs);
            }
            r3_rank_par_units_publish(par, r.nunit);
        } else {
            r.unit_ptr = r3_rank_par_units_attach(par, &raw mut r.nunit);
            r.units_built = true;
        }
        r.by_maxub = true;
    }
    SiftStatus::Ok
}
