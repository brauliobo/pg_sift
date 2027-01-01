use super::topk::{
    RANK_FAST_GROWTH_K, RANK_INITIAL_K, STAT_FLOOR_SEARCHES, STAT_TAIL_SETTLED, STAT_TAIL_WIDENED, TopKStorage,
    hot_take, rank_budget, rank_fits, rank_spill_end_rs, rank_spill_head, rank_unit_stg, rank_units_rs, rank_wbuf_rs,
    tie_add, tie_spill,
};
use crate::eval_abi::{sift_key_from_tid, sift_key_to_tid};
use crate::host::check_interrupts_err;
use crate::kernels::{SiftHit, sift_kern_topk_sort, sift_kern_topk_theta};
use crate::liveness::seg_live_rank_rs;
use crate::rank_abi::{
    CSiftParHit, Ranker, rank_budget_check, rank_hitspill_begin, rank_hitspill_end, rank_hitspill_finish,
    rank_hitspill_next_pair, rank_hitspill_put, rank_stat_inc, rank_theta_rs, rank_work_mem_kb,
};
use crate::rank_bounds::rank_widen_rs;
use crate::rank_stream::{rank_par_seg_plan_rs, unit_stream_open_range_rs};
use crate::seg_abi::CItemPointerData;
use crate::tail::{sift_plan_remember_theta, tail_settled};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

/// Which hits of a stream in descending order belong to the result.
struct Cut {
    big_k: i64,
    ties: bool,
    taken: i64,
    kth: f32,
}
impl Cut {
    fn new(r: &Ranker) -> Self {
        Self { big_k: r.big_k, ties: r.ties, taken: 0, kth: 0.0 }
    }
    fn takes(&mut self, score: f32) -> bool {
        if self.taken >= self.big_k && !(self.ties && score == self.kth) {
            return false;
        }
        if self.taken == self.big_k - 1 {
            self.kth = score;
        }
        self.taken += 1;
        true
    }
}
/// Appends the next hits of a spill that pass `cut` and `theta`.
unsafe fn next_spilled(
    spill: *mut c_void,
    theta: f32,
    cut: &mut Cut,
    hits: &mut Vec<CSiftParHit>,
    most: usize,
) -> Result<(), SiftError> {
    while hits.len() < most {
        let mut hit = CSiftParHit::default();
        // SAFETY: the caller's spill.
        let found = unsafe { rank_hitspill_next_pair(spill, &raw mut hit.key, &raw mut hit.root, &raw mut hit.score)? };
        if !found || hit.score <= theta || !cut.takes(hit.score) {
            break;
        }
        hits.push(hit);
    }
    Ok(())
}
unsafe fn rank_search_once(r: &mut Ranker) -> Result<(), SiftError> {
    unsafe {
        let shared = r.par.filter(|_| !r.searched);
        r.hot.clear();
        rank_spill_end_rs(r);
        r.hit.clear();
        r.spill_ok = true;
        r.nhit = 0;
        let cap = r.big_k.min(RANK_INITIAL_K) as usize;
        let floor = if !r.group_floor.is_null() && !r.searched {
            let gf = *r.group_floor;
            if gf > f32::NEG_INFINITY {
                rank_stat_inc(STAT_FLOOR_SEARCHES, 1);
            }
            r.floor.max(gf)
        } else {
            r.floor
        };
        let mut stg = TopKStorage::new(cap, r.big_k, floor);
        {
            let st_ref = &mut (*r.plan).stats;
            st_ref.blocks_scored = 0;
            st_ref.blocks_skipped = 0;
            st_ref.candidates = 0;
            st_ref.verified = 0;
        }
        if let Some(par) = shared {
            r.par_active = true;
            if par.board().take_buffer() {
                if (*r.plan).complement {
                    rank_units_rs(r, &mut stg)?;
                } else {
                    rank_wbuf_rs(r, &mut stg)?;
                }
                par.board().raise_theta(sift_kern_topk_theta(&raw const stg.tk));
            }
            if !(*r.plan).complement && r.par_seg {
                let (ntasks, nchunks) = rank_par_seg_plan_rs(r);
                while let Some(task) = par.next_task(ntasks as u64) {
                    let s = (task / nchunks as u64) as usize;
                    let c = task % nchunks as u64;
                    let h = (&*r.plan).segments.get(s).header();
                    let span = u64::from(h.sb_hi) - u64::from(h.sb_lo) + 1;
                    let width: u64 = if r.windowed { 8 } else { 1 };
                    let windows = span.div_ceil(width);
                    let nc = nchunks as u64;
                    let lo = u64::from(h.sb_lo) + (windows * c / nc) * width;
                    let hi = u64::from(h.sb_lo) + span.min((windows * (c + 1) / nc) * width);
                    if lo < hi && unit_stream_open_range_rs(r, s, lo as u32, (hi - 1) as u32, &[]) {
                        loop {
                            let theta = rank_theta_rs(r, &stg.tk);
                            let Some(u) = crate::rank_stream::unit_stream_next_theta_rs(r, s, theta)? else {
                                break;
                            };
                            rank_unit_stg(r, &u, &mut stg)?;
                        }
                    }
                }
            } else if !(*r.plan).complement {
                let mut reachable = true;
                while let Some(range) = reachable.then(|| par.next_units(r.units().len())).flatten() {
                    for u in range.clone() {
                        check_interrupts_err()?;
                        let unit = r.units()[u];
                        if unit.maxub <= rank_theta_rs(r, &stg.tk) {
                            reachable = false;
                            let rest = &r.units()[u..range.end];
                            (*r.plan).stats.blocks_skipped += rest.iter().map(|unit| i64::from(unit.nblk)).sum::<i64>();
                            break;
                        }
                        rank_unit_stg(r, &unit, &mut stg)?;
                    }
                }
            }
            r.par_active = false;
        } else {
            rank_units_rs(r, &mut stg)?;
        }
        let theta_final = sift_kern_topk_theta(&raw const stg.tk);
        (*r.plan).stats.theta = theta_final;
        if !r.group_floor.is_null() && !r.searched && stg.tk.n == stg.tk.k && theta_final > *r.group_floor {
            *r.group_floor = theta_final;
        }
        r.spill_all = shared.is_none() && !r.spill.is_null() && stg.tk.k == i64::MAX;
        r.complete = r.ties || r.spill_all || stg.tk.n < r.big_k;
        let lazy_list = core::mem::take(&mut stg.lazy);
        for c in lazy_list {
            if stg.tk.n != stg.tk.k {
                break;
            }
            if c.score != stg.hits[0].score {
                continue;
            }
            check_interrupts_err()?;
            let mut tid = sift_key_to_tid(c.key);
            (*r.plan).stats.candidates += 1;
            r.verification.segment.set(c.seg);
            let vres = crate::count::in_scratch(r.tmpcx.as_ref(), || {
                crate::count::verify_candidate(r.verify, r.arg, &mut tid, false, |_| true)
            });
            r.verification.segment.set(-1);
            if !vres? {
                continue;
            }
            (*r.plan).stats.verified += 1;
            let vis = sift_key_from_tid(tid);
            if tie_add(r, &mut stg, vis, c.key, c.score)? && vis != c.key {
                r.hot.insert(vis, c.key);
            }
        }
        if r.spill.is_null() && !stg.ties.is_empty() && r.spill_ok {
            let need = ((stg.tk.n as usize) + stg.ties.len() + stg.ties.capacity()) * size_of::<SiftHit>();
            if !rank_fits(need) {
                tie_spill(r, &mut stg)?;
            }
        }
        if !r.spill.is_null() {
            for i in 0..(stg.tk.n as usize) {
                let h = stg.hits[i];
                let root = hot_take(r, h.key);
                rank_hitspill_put(r.spill, h.key, root, h.score)?;
            }
            r.nhit += stg.tk.n;
            rank_hitspill_finish(r.spill)?;
            r.hit.clear();
        } else {
            sift_kern_topk_sort(&raw mut stg.tk);
            stg.hits.truncate(stg.tk.n as usize);
            if !stg.ties.is_empty() {
                sift_host::sort::sort_by_key(&mut stg.ties[..], |h| h.key);
                rank_budget(&stg, (stg.hits.len() + stg.ties.len()) as i64)?;
                stg.hits.extend_from_slice(&stg.ties);
            }
            r.nhit = stg.hits.len() as i64;
            r.hit = stg.hits;
        }
        r.searched = true;
        if let Some(par) = shared {
            let (own, theta, mut own_cut) = (r.spill, par.board().theta(), Cut::new(r));
            let mut next =
                |hits: &mut Vec<CSiftParHit>, most: usize| next_spilled(own, theta, &mut own_cut, hits, most);
            let emitter = if !own.is_null() {
                par.finish_streaming(&mut next)?
            } else {
                let root = |key| *r.hot.get(&key).unwrap_or(&key);
                let mine = r.hit.iter().map(|h| CSiftParHit { key: h.key, root: root(h.key), score: h.score });
                par.finish(&mine.collect::<Vec<_>>())?
            };
            if !emitter {
                rank_spill_end_rs(r);
                r.nhit = 0;
                r.complete = true;
                return Ok(());
            }
            r.hot.clear();
            let wm_hits = rank_work_mem_kb().max(1) as usize * 1024 / 2 / size_of::<SiftHit>();
            let mut out_sp = ptr::null_mut();
            let use_stream = r.spill_ok && (!r.spill.is_null() || par.needs_stream(wm_hits)) && {
                out_sp = rank_hitspill_begin(&*(*r.plan).mcxt, rank_work_mem_kb() / 2, true)?;
                !out_sp.is_null()
            };
            if use_stream {
                let mut cut = Cut::new(r);
                let merged = par.merge((!own.is_null()).then_some(&mut next), |hit| {
                    let takes = cut.takes(hit.score);
                    if takes {
                        rank_hitspill_put(out_sp, hit.key, hit.root, hit.score)?;
                    }
                    Ok(takes)
                });
                r.nhit = cut.taken;
                rank_spill_end_rs(r);
                if let Err(e) = merged {
                    rank_hitspill_end(out_sp);
                    return Err(e);
                }
                r.spill = out_sp;
                r.spill_ready = false;
                rank_hitspill_finish(r.spill)?;
                r.hit.clear();
                r.complete = r.ties || r.nhit < r.big_k;
            } else {
                let mut all = par.collect()?;
                let n = all.len() as i64;
                sift_host::sort::sort_by(&mut all[..], &mut |a, b| a.rank_cmp(b));
                let mut nh = n.min(r.big_k) as usize;
                while r.ties && nh < all.len() && all[nh].score == all[(r.big_k - 1) as usize].score {
                    nh += 1;
                }
                r.nhit = nh as i64;
                r.complete = r.ties || n < r.big_k;
                rank_budget_check(nh * size_of::<SiftHit>())?;
                r.hit.clear();
                r.hit.reserve(nh);
                for h in &all[..nh] {
                    r.hit.push(SiftHit { key: h.key, score: h.score });
                    if h.root != h.key {
                        r.hot.insert(h.key, h.root);
                    }
                }
            }
            if !(*r.plan).complement && !r.par_seg {
                let unclaimed = &r.units()[par.board().units_claimed(r.units().len())..];
                (*r.plan).stats.blocks_skipped += unclaimed.iter().map(|unit| i64::from(unit.nblk)).sum::<i64>();
            }
        }
    }
    Ok(())
}
unsafe fn rank_search_rs(r: &mut Ranker) -> Result<(), SiftError> {
    unsafe {
        (*r.plan).stats.searches += 1;
        rank_search_once(r)?;
        if r.deferred {
            let theta = (*r.plan).stats.theta;
            if tail_settled(&mut *r.plan, theta)? {
                rank_stat_inc(STAT_TAIL_SETTLED, 1);
            } else {
                rank_stat_inc(STAT_TAIL_WIDENED, 1);
                rank_widen_rs(r, theta)?;
                r.floor = if r.par.is_some() || (*r.plan).rescore { f32::NEG_INFINITY } else { theta };
                rank_search_once(r)?;
                r.floor = f32::NEG_INFINITY;
            }
        }
        if r.big_k == r.k && r.par.is_none() && r.group_floor.is_null() && !(*r.plan).complement {
            let theta = (*r.plan).stats.theta;
            sift_plan_remember_theta(&mut *r.plan, r.big_k, theta);
        }
    }
    Ok(())
}
unsafe fn rank_ensure(r: &mut Ranker) -> Result<(), SiftError> {
    if !r.searched {
        r.big_k = if r.k > 0 { r.k } else { i64::MAX };
    } else if r.pos >= r.nhit && !r.complete {
        r.big_k = if r.dropping {
            let added = (r.fb_read - r.fb_read0).max(1) as f64;
            let rate = ((r.fb_kept - r.fb_kept0) as f64).max(0.5) / added;
            let need = (r.fb_want.max(1) as f64) / rate;
            r.fb_read0 = r.fb_read;
            r.fb_kept0 = r.fb_kept;
            (r.big_k * 4).max((r.fb_read as f64 + need + 3.0 * need.sqrt()).ceil() as i64)
        } else {
            sift_rank_next_k(r.big_k)
        };
    } else {
        return Ok(());
    }
    unsafe { rank_search_rs(r) }
}
pub fn sift_rank_next_k(k: i64) -> i64 {
    k * if k < RANK_FAST_GROWTH_K { 16 } else { 4 }
}
pub fn rank_reopen(rk: &mut Ranker) {
    if !rk.ties || rk.spill_all {
        return;
    }
    rk.ties = false;
    rk.complete = false;
    rk.big_k = rk.big_k.max(rk.nhit);
}
pub fn rank_feedback(rk: &mut Ranker, read: i64, kept: i64, want: i64) {
    rk.dropping = true;
    rk.fb_read = read;
    rk.fb_kept = kept;
    rk.fb_want = want;
}
pub(crate) unsafe fn rank_dead_tid(
    verification: &crate::rank_abi::Verification,
    tid: CItemPointerData,
) -> Result<(), SiftError> {
    unsafe {
        let key = sift_key_from_tid(tid);
        let p = &mut *verification.plan;
        if let Ok(i) = usize::try_from(verification.segment.get()) {
            let seg = p.segments.get_mut(i);
            if seg_live_rank_rs(seg, key)? >= 0 {
                crate::caches_api::sift_deadkeys_note(seg, key);
                return Ok(());
            }
        }
        for seg in p.segments.iter_mut() {
            if seg_live_rank_rs(seg, key)? >= 0 {
                crate::caches_api::sift_deadkeys_note(seg, key);
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn rank_next(rk: &mut Ranker) -> Result<Option<(CItemPointerData, f32)>, SiftError> {
    unsafe {
        rank_ensure(rk)?;
        if rk.pos >= rk.nhit {
            return Ok(None);
        }
        let hit = if !rk.spill.is_null() { rank_spill_head(rk)? } else { rk.hit[rk.pos as usize] };
        let key = if rk.spill.is_null() { *rk.hot.get(&hit.key).unwrap_or(&hit.key) } else { hit.key };
        rk.pos += 1;
        rk.spill_ready = false;
        Ok(Some((sift_key_to_tid(key), hit.score)))
    }
}
pub(crate) unsafe fn rank_max_score(rk: &mut Ranker) -> Result<f32, SiftError> {
    unsafe {
        rank_ensure(rk)?;
        Ok(if rk.nhit == 0 {
            0.0
        } else if !rk.spill.is_null() {
            rank_spill_head(rk)?.score
        } else {
            rk.hit[0].score
        })
    }
}
