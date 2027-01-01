use super::units::{cand_sb_count_rs, rank_make_units};
use crate::eval_abi::{CIterCurs, CSegCurs, CSiftPlan, EN_AND, EN_LEAF, eval_leaf_ub_weight};
use crate::host::{ContextBox, alloc_typed, check_interrupts_err, mcxt_create};
use crate::iter::{rank_cursor, seg_cursor_rs};
use crate::parallel::CSiftPar;
use crate::posting_api::{CSiftPostingCursor, RankPosting};
use crate::rank_abi::{
    BLK_SLOTS, CUnit, RankSeg, RankWork, Ranker, RkTerm, SIFT_POST_WINDOW, SIFT_RM_BATCH_BMW, SIFT_RM_CONJUNCTIVE,
    SIFT_RM_MAXSCORE_SB, Units, Verification, rank_has_live_bounds, rank_limit_batch_leaves, rank_limit_batch_units,
    rank_note_stream, rank_stat_inc, rank_test_mode, rank_work_mem_kb,
};
use crate::seg_abi::{SIFT_SEGFMT_F21, SIFT_TERM_INLINE, seg_sr_release};
use crate::tail::{sift_plan_tail_doomed, tail_settled, warm_begin, widen};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

use std::collections::HashMap;
const RANK_SKEW: f32 = 2.5;
const STAT_INVERTED_SEGS: c_int = 0;
unsafe fn rank_open_seg(r: &mut Ranker<'_>, s: usize) -> Result<(), SiftError> {
    unsafe {
        let p = &mut *r.plan;
        let nl = p.nleaves.max(0) as usize;
        let ns = p.segments.len();
        let mcxt = p.mcxt;

        let mut rs =
            RankSeg { s, last: -1, has_live_bounds: rank_has_live_bounds(p.segments.get_mut(s)), ..RankSeg::default() };
        rs.cs.leafpc = alloc_typed::<*mut *mut c_void>(mcxt.as_ref(), nl.max(1), true, false)?
            .as_mut_ptr()
            .cast::<*mut *mut c_void>();
        rs.cs.leafor =
            alloc_typed::<*mut c_void>(mcxt.as_ref(), nl.max(1), true, false)?.as_mut_ptr().cast::<*mut c_void>();
        let ic = if p.nphr > 0 && !opt_slice(p.segheap, ns)[s] {
            let ic_p =
                alloc_typed::<CIterCurs<'_>>(mcxt.as_ref(), 1, false, false)?.as_mut_ptr().cast::<CIterCurs<'_>>();
            *ic_p = CIterCurs { leafpc: rs.cs.leafpc, pos: r.phrpos };
            ic_p.cast_const()
        } else {
            ptr::null()
        };
        rs.root = rank_cursor(p, s, &mut rs.cs, ic.as_ref(), mcxt.as_ref())?;
        let Some(root) = rs.root.get() else {
            r.seg[s] = rs;
            return Ok(());
        };
        let leaves = opt_slice(p.leaves, nl);
        if !ic.is_null() && p.rescore {
            let mut cs2 = CSegCurs {
                leafpc: alloc_typed::<*mut *mut c_void>(mcxt.as_ref(), nl.max(1), true, false)?
                    .as_mut_ptr()
                    .cast::<*mut *mut c_void>(),
                ..rs.cs.take_cursors()
            };
            let ic2_p =
                alloc_typed::<CIterCurs<'_>>(mcxt.as_ref(), 1, false, false)?.as_mut_ptr().cast::<CIterCurs<'_>>();
            *ic2_p = CIterCurs { leafpc: cs2.leafpc, pos: r.phrpos };
            rs.phrase_score = vec![Default::default(); p.nphr as usize];
            rs.phrase_group = vec![None; p.nphr as usize];
            for (i, ph) in opt_slice(p.phr, p.nphr.max(0) as usize).iter().enumerate() {
                let lf0 = *ph.leaf as usize;
                if leaves[lf0].optional == i as i32 {
                    let mut phrase =
                        seg_cursor_rs(p, s, ph.node.as_ref(), Some(&mut cs2), ic2_p.as_ref(), mcxt.as_ref())?;
                    rs.phrase_score[i] = crate::cursor_ops::CursorLink::bind(phrase.as_mut().map(|c| c.write()));
                }
            }
            rs.cs.restore_cursors(cs2);
        }
        let kids = crate::bitmap_api::sift_cur_or_kids(root.read());
        if !kids.is_empty() {
            rs.ug = vec![None; kids.len()];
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
        rs.term = Vec::with_capacity(nterms);
        let leafpc_sl = opt_slice(rs.cs.leafpc, nl);
        for (i, l) in leaves.iter().enumerate() {
            if !l.scoring {
                continue;
            }
            let nt = opt_slice(l.nterms, ns)[s] as usize;
            let lts = opt_slice(opt_slice(l.terms, ns)[s], nt);
            let pcs = opt_slice(leafpc_sl[i], nt);
            for (lt, &pc_j) in lts.iter().zip(pcs) {
                let cursor = &mut *pc_j.cast::<CSiftPostingCursor<'_>>();
                let gb = crate::posting_tf_api::post_bounds(cursor);
                let ngb = gb.as_ref().map_or(cursor.ng as i32, |groups| groups.len() as i32);
                if gb.is_none() {
                    r.windowed = true;
                    rank_note_stream();
                }
                let top = if ngb > 0 { crate::posting_api::sift_post_max_bound(cursor) } else { 0 };
                let mut win_max = Vec::new();
                if let Some(gbs) = gb.as_ref().filter(|g| g.len() >= SIFT_POST_WINDOW as usize) {
                    let maxima: Vec<_> = gbs
                        .chunks(SIFT_POST_WINDOW as usize)
                        .map(|window| window.iter().fold(0u8, |m, g| m.max(g.bound)))
                        .collect();
                    if maxima.iter().any(|&bound| bound < top) {
                        win_max = maxima;
                    }
                }
                let ubw = eval_leaf_ub_weight(p, l, s as i32, lt.w);
                let tub = ubw * f32::from(top);
                rs.lmax[i] = rs.lmax[i].max(tub);
                let pc = RankPosting::bind(cursor);
                rs.term.push(RkTerm {
                    pc,
                    sc: None,
                    gc: pc,
                    gb,
                    ngb,
                    win_max,
                    ubw,
                    tub,
                    w: lt.w,
                    post_off: if lt.info.flags & SIFT_TERM_INLINE != 0 { u64::MAX } else { lt.info.post_off },
                    blk_ub: 0.0,
                    present: false,
                    eff_bb: [0; crate::seg_abi::SIFT_BLKS_PER_SB],
                    located: false,
                    sought: false,
                    live: false,
                    act: false,
                    pce: 0,
                    sce: 0,
                    g: None,
                    tf: Vec::new(),
                    based: false,
                    tf_whole: false,
                    nblk_tf: 0,
                    all_tf1: false,
                    base: [0; crate::seg_abi::SIFT_BLKS_PER_SB + 1],
                });
            }
        }
        if !p.filter.is_null() || !p.bridge.is_null() {
            let h = p.segments.get(s).header();
            let seg_sbs = if h.sb_hi >= h.sb_lo { u64::from(h.sb_hi) - u64::from(h.sb_lo) + 1 } else { 0 };
            let cand = cand_sb_count_rs(p.filter.as_ref(), p.bridge.as_ref(), h.sb_lo, h.sb_hi);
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
            let mut lcs = Vec::new();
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
                    lcs.push((lc.cast::<crate::SiftCur<'_>>(), i));
                }
            }
            lcs.sort_unstable();
            for (k, &kp) in kids.iter().enumerate() {
                let addr = kp.0.as_ptr();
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
fn choose_mode_fast(r: &Ranker<'_>) -> c_int {
    unsafe {
        let forced = rank_test_mode();
        if forced >= 0 {
            return forced;
        }
        let p = &*r.plan;
        let nl = p.nleaves.max(0) as usize;
        let ns = p.segments.len();
        let leaves = opt_slice(p.leaves, nl);
        let leaf_sbs = |leaf: usize| -> u64 {
            let nterms = opt_slice(leaves[leaf].nterms, ns);
            let mut n = 0u64;
            for (s, &nt) in nterms.iter().enumerate() {
                if r.seg[s].root.get().is_some() {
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
                    if seg.root.get().is_some() && seg.lmax[i] > gmax {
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
            return if root.kind == EN_AND { SIFT_RM_CONJUNCTIVE } else { SIFT_RM_MAXSCORE_SB };
        }
        if nrequired >= 2 {
            return SIFT_RM_CONJUNCTIVE;
        }
        let wm_units = ((rank_work_mem_kb().max(1) as u64) * 1024) / (size_of::<CUnit>() as u64) / 8;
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
pub(crate) unsafe fn rank_open_rs(r: &mut Ranker<'_>) -> Result<(), SiftError> {
    unsafe {
        let p = &*r.plan;
        let ns = p.segments.len();

        r.seg = (0..ns).map(|_| RankSeg::default()).collect();
        r.units = None;
        r.windowed = false;
        crate::eval::prefetch_blobs(&*r.plan)?;
        for s in 0..ns {
            check_interrupts_err()?;
            rank_open_seg(r, s)?;
            seg_sr_release(&mut (&mut *r.plan).segments.get_mut(s).sr);
        }
        r.mode = choose_mode_fast(r);
    }
    Ok(())
}
pub(crate) unsafe fn rank_widen_rs(r: &mut Ranker<'_>, theta: f32) -> Result<(), SiftError> {
    unsafe {
        widen(&mut *r.plan, theta)?;
        r.deferred = !tail_settled(&mut *r.plan, f32::NEG_INFINITY)?;
        rank_open_rs(r)
    }
}
/// Begins a search that ends with the context of its plan, or earlier through `rank_end`.
///
/// # Safety
/// The plan and the verifier stay live through the search.
pub(crate) unsafe fn rank_begin<'cx>(
    p: &mut CSiftPlan,
    k: i64,
    verify: crate::count::Verifier,
) -> Result<ContextBox<Ranker<'cx>>, SiftError> {
    unsafe {
        let plan = core::ptr::from_mut(p);
        let tmpcx = mcxt_create(p.mcxt.as_ref(), c"sift candidate", false)?;
        let mut wk = RankWork::new_boxed();
        for f in 0..(p.nfields as usize) {
            if p.scoring && ((p.fmask >> f) & 1) != 0 {
                wk.fknorm[f] = Some(Box::new(crate::rank_abi::AlignedF32Block([0.0f32; BLK_SLOTS])));
            }
        }
        let nl = p.nleaves.max(1) as usize;
        let mut rank = ContextBox::new(
            p.mcxt.as_ref(),
            Ranker {
                plan,
                verify,
                tmpcx: tmpcx.as_ptr(),
                seg: Vec::new(),
                units: None,
                windowed: false,
                floor: f32::NEG_INFINITY,
                deferred: false,
                mode: SIFT_RM_BATCH_BMW,
                wk,
                leafub: vec![0.0; nl],
                ord: vec![0; nl],
                rest: vec![0.0; nl],
                leaf_has: vec![false; nl],
                ubp: vec![None; nl],
                k,
                big_k: 0,
                hit: Vec::new(),
                hot: HashMap::new(),
                nhit: 0,
                pos: 0,
                spill_all: false,
                spill: None,
                spill_ok: false,
                spill_head: None,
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
                par: None,
                par_active: false,
                par_seg: false,
                phrpos: ptr::null_mut(),
                verification: std::rc::Rc::new(Verification { plan, segment: core::cell::Cell::new(-1) }),
                posok: false,
            },
        )?;
        let r = &mut *rank;
        if p.nphr > 0 {
            r.phrpos = crate::phrase_api::posctx_create(p);
        }
        if p.complement {
            widen(p, f32::NEG_INFINITY)?;
            if p.score_root.is_null() {
                return Ok(rank);
            }
        } else {
            let warmed = warm_begin(p, k)?;
            if !warmed && (k <= 0 || sift_plan_tail_doomed(p)) {
                widen(p, f32::NEG_INFINITY)?;
            }
        }
        r.deferred = !tail_settled(p, f32::NEG_INFINITY)?;
        rank_open_rs(r)?;
        Ok(rank)
    }
}
/// # Safety
/// The ranker is live, and the search of `par` outlives it.
pub(crate) unsafe fn rank_parallel(r: &mut Ranker<'_>, par: &CSiftPar) -> Result<(), SiftError> {
    // SAFETY: the caller's.
    let Some(mut par) = (unsafe { par.participant() }) else { return Ok(()) };
    // SAFETY: a ranker keeps its plan.
    let p = unsafe { &*r.plan };
    if !p.complement && r.deferred {
        // SAFETY: as above.
        unsafe { rank_widen_rs(r, f32::NEG_INFINITY)? };
    }
    par.attach()?;
    r.par = Some(par);
    if p.complement {
        return Ok(());
    }
    // SAFETY: the first of the segments of a live plan.
    let f21 = p.segments.len() > 0 && p.segments.get(0).entry.format >= SIFT_SEGFMT_F21;
    r.par_seg = r.windowed || f21;
    if !r.par_seg {
        // SAFETY: as above.
        r.units = Some(Units::Shared(par.units(|| unsafe { rank_make_units(r) })?));
    }
    Ok(())
}
