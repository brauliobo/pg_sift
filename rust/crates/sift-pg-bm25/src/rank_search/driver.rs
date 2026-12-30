use super::topk::{
    RANK_FAST_GROWTH_K, RANK_INITIAL_K, STAT_FLOOR_SEARCHES, STAT_TAIL_SETTLED, STAT_TAIL_WIDENED,
    TopKStorage, hot_take, rank_budget, rank_fits, rank_spill_end_rs, rank_spill_head,
    rank_unit_stg, rank_units_rs, rank_wbuf_rs, tie_add, tie_spill,
};
use crate::eval_abi::{eval_call_verify, sift_key_from_tid, sift_key_to_tid};
use crate::host::{
    check_interrupts_err, pg_mcxt_reset, pg_pfree, res_out_to_status, res_to_status,
};
use crate::kernels::{SiftHit, sift_kern_topk_sort, sift_kern_topk_theta};
use crate::liveness::seg_live_rank_rs;
use crate::par_api::{
    par_merge_stream_res, par_stream_finish_res, sift_par_finish, sift_par_publish,
};
use crate::rank_abi::{
    CSiftParHit, Ranker, rank_budget_check, rank_hitspill_begin, rank_hitspill_end,
    rank_hitspill_finish, rank_hitspill_next_pair, rank_hitspill_put, rank_stat_inc, rank_theta_rs,
    rank_work_mem_kb,
};
use crate::rank_bounds::rank_widen_rs;
use crate::rank_stream::{rank_par_seg_plan_rs, unit_stream_open_range_rs};
use crate::seg_abi::CItemPointerData;
use crate::tail::{sift_plan_remember_theta, sift_rs_r3_plan_tail_settled};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
struct ParMergeCtx {
    spill: *mut c_void,
    big_k: i64,
    ties: bool,
    npub: i64,
    kth: f32,
    ptheta: f32,
    err: Option<SiftError>,
}
unsafe extern "C" fn par_spill_next_cb(
    arg: *mut c_void,
    buf: *mut CSiftParHit,
    max: c_int,
) -> c_int {
    unsafe {
        let ctx = &mut *arg.cast::<ParMergeCtx>();
        let mut n: c_int = 0;
        for idx in 0..max {
            let (mut key, mut root, mut score) = (0u64, 0u64, 0.0f32);
            let ok = match rank_hitspill_next_pair(
                ctx.spill,
                &raw mut key,
                &raw mut root,
                &raw mut score,
            ) {
                Ok(v) => v,
                Err(e) => {
                    ctx.err = Some(e);
                    break;
                }
            };
            if !ok
                || score <= ctx.ptheta
                || !(ctx.npub < ctx.big_k || (ctx.ties && score == ctx.kth))
            {
                break;
            }
            if ctx.npub == ctx.big_k - 1 {
                ctx.kth = score;
            }
            *buf.add(idx as usize) = CSiftParHit { key, root, score };
            n = idx + 1;
            ctx.npub += 1;
        }
        n
    }
}
unsafe extern "C" fn par_merge_emit_cb(arg: *mut c_void, h: *const CSiftParHit) -> bool {
    unsafe {
        let ctx = &mut *arg.cast::<ParMergeCtx>();
        let hr = &*h;
        if ctx.npub >= ctx.big_k && (!ctx.ties || hr.score != ctx.kth) {
            return false;
        }
        if ctx.npub == ctx.big_k - 1 {
            ctx.kth = hr.score;
        }
        if let Err(e) = rank_hitspill_put(ctx.spill, hr.key, hr.root, hr.score) {
            ctx.err = Some(e);
            return false;
        }
        ctx.npub += 1;
        true
    }
}
unsafe fn rank_search_once(r: &mut Ranker) -> Result<(), SiftError> {
    unsafe {
        let shared = !r.par.is_null() && !r.searched;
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
        if shared {
            r.par_active = true;
            if crate::dispatch::par::par_claim_wbuf_raw(r.par.cast()) {
                if (*r.plan).complement {
                    rank_units_rs(r, &mut stg)?;
                } else {
                    rank_wbuf_rs(r, &mut stg)?;
                }
                crate::par_api::sift_par_raise_theta(
                    r.par.cast(),
                    sift_kern_topk_theta(&raw const stg.tk),
                );
            }
            if !(*r.plan).complement && r.par_seg {
                let (ntasks, nchunks) = rank_par_seg_plan_rs(r);
                let mut task = 0i64;
                while crate::par_api::sift_par_next_task(r.par.cast(), ntasks, &raw mut task) {
                    let s = (task / i64::from(nchunks)) as usize;
                    let c = (task % i64::from(nchunks)) as u64;
                    let h = &*(*(*(*r.plan).seg.add(s))).hdr;
                    let span = u64::from(h.sb_hi) - u64::from(h.sb_lo) + 1;
                    let width: u64 = if r.windowed { 8 } else { 1 };
                    let windows = span.div_ceil(width);
                    let nc = nchunks as u64;
                    let lo = u64::from(h.sb_lo) + (windows * c / nc) * width;
                    let hi = u64::from(h.sb_lo) + span.min((windows * (c + 1) / nc) * width);
                    if lo < hi && unit_stream_open_range_rs(r, s, lo as u32, (hi - 1) as u32, &[]) {
                        loop {
                            let theta = rank_theta_rs(r, &stg.tk);
                            let Some(u) =
                                crate::rank_stream::unit_stream_next_theta_rs(r, s, theta)?
                            else {
                                break;
                            };
                            rank_unit_stg(r, &u, &mut stg)?;
                        }
                    }
                }
            } else if !(*r.plan).complement {
                let (mut lo, mut hi, mut reachable) = (0i64, 0i64, true);
                while reachable
                    && crate::par_api::sift_par_next_units(
                        r.par.cast(),
                        r.nunit,
                        &raw mut lo,
                        &raw mut hi,
                    )
                {
                    for u in lo..hi {
                        if !reachable {
                            break;
                        }
                        check_interrupts_err()?;
                        let unit = *r.unit_ptr.add(u as usize);
                        if unit.maxub > rank_theta_rs(r, &stg.tk) {
                            rank_unit_stg(r, &unit, &mut stg)?;
                        } else {
                            reachable = false;
                            for sk in u..hi {
                                (*r.plan).stats.blocks_skipped +=
                                    i64::from((*r.unit_ptr.add(sk as usize)).nblk);
                            }
                        }
                    }
                }
            }
            r.par_active = false;
        } else {
            rank_units_rs(r, &mut stg)?;
        }
        let theta_final = sift_kern_topk_theta(&raw const stg.tk);
        (*r.plan).stats.theta = theta_final;
        if !r.group_floor.is_null()
            && !r.searched
            && stg.tk.n == stg.tk.k
            && theta_final > *r.group_floor
        {
            *r.group_floor = theta_final;
        }
        r.spill_all = !shared && !r.spill.is_null() && stg.tk.k == i64::MAX;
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
            let mut doc = ptr::null_mut();
            (*r.plan).stats.candidates += 1;
            let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(r.tmpcx);
            r.verify_seg = c.seg;
            let vres = if let Some(vcb) = r.verify {
                eval_call_verify(vcb, r.arg, &raw mut tid, false, &raw mut doc)
            } else {
                Ok(false)
            };
            r.verify_seg = -1;
            drop(_old_mcxt);
            pg_mcxt_reset(r.tmpcx);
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
            let need =
                ((stg.tk.n as usize) + stg.ties.len() + stg.ties.capacity()) * size_of::<SiftHit>();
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
        if shared {
            let mut sctx = ParMergeCtx {
                spill: r.spill,
                big_k: r.big_k,
                ties: r.ties,
                npub: 0,
                kth: 0.0,
                ptheta: if !r.spill.is_null() {
                    crate::par_api::sift_par_theta(r.par.cast())
                } else {
                    f32::NEG_INFINITY
                },
                err: None,
            };
            let emitter;
            if !r.spill.is_null() {
                let res = par_stream_finish_res(
                    r.par.cast(),
                    Some(par_spill_next_cb),
                    (&raw mut sctx).cast(),
                );
                if let Some(e) = sctx.err.take() {
                    return Err(e);
                }
                emitter = res?;
            } else {
                let mine: Vec<CSiftParHit> = r
                    .hit
                    .iter()
                    .map(|h| CSiftParHit {
                        key: h.key,
                        root: *r.hot.get(&h.key).unwrap_or(&h.key),
                        score: h.score,
                    })
                    .collect();
                sift_par_publish(r.par.cast(), mine.as_ptr(), mine.len() as i64);
                emitter = sift_par_finish(r.par.cast());
            }
            if !emitter {
                rank_spill_end_rs(r);
                r.nhit = 0;
                r.complete = true;
                return Ok(());
            }
            r.hot.clear();
            let wm_hits =
                ((rank_work_mem_kb().max(1) as i64) * 1024 / 2) / (size_of::<SiftHit>() as i64);
            let mut out_sp = ptr::null_mut();
            let use_stream = r.spill_ok
                && (!r.spill.is_null()
                    || crate::par_api::sift_par_needs_stream(r.par.cast(), wm_hits))
                && {
                    out_sp = rank_hitspill_begin((*r.plan).mcxt, rank_work_mem_kb() / 2, true)?;
                    !out_sp.is_null()
                };
            if use_stream {
                let in_sp = r.spill;
                let mut ectx = ParMergeCtx {
                    spill: out_sp,
                    big_k: r.big_k,
                    ties: r.ties,
                    npub: 0,
                    kth: 0.0,
                    ptheta: f32::NEG_INFINITY,
                    err: None,
                };
                r.nhit = 0;
                let merge_res = par_merge_stream_res(
                    r.par.cast(),
                    if !in_sp.is_null() {
                        Some(par_spill_next_cb)
                    } else {
                        None
                    },
                    (&raw mut sctx).cast(),
                    Some(par_merge_emit_cb),
                    (&raw mut ectx).cast(),
                );
                r.nhit = ectx.npub;
                if !in_sp.is_null() {
                    rank_hitspill_end(in_sp);
                }
                if let Some(e) = sctx.err.take().or_else(|| ectx.err.take()) {
                    rank_hitspill_end(out_sp);
                    return Err(e);
                }
                if let Err(e) = merge_res {
                    rank_hitspill_end(out_sp);
                    return Err(e);
                }
                r.spill = out_sp;
                r.spill_ready = false;
                rank_hitspill_finish(r.spill)?;
                r.hit.clear();
                r.complete = r.ties || r.nhit < r.big_k;
            } else {
                let (n, all_p) = crate::par_api::par_collect_res(r.par.cast())?;
                let all = sift_pg_base::guard::opt_slice_mut(all_p, n.max(0) as usize);
                sift_host::sort::sort_by(&mut all[..], &mut |a, b| {
                    if a.score != b.score {
                        if a.score > b.score {
                            core::cmp::Ordering::Less
                        } else {
                            core::cmp::Ordering::Greater
                        }
                    } else {
                        a.key.cmp(&b.key)
                    }
                });
                let mut nh = n.min(r.big_k) as usize;
                while r.ties && nh < all.len() && all[nh].score == all[(r.big_k - 1) as usize].score
                {
                    nh += 1;
                }
                r.nhit = nh as i64;
                r.complete = r.ties || n < r.big_k;
                if let Err(e) = rank_budget_check(nh * size_of::<SiftHit>()) {
                    pg_pfree(all_p);
                    return Err(e);
                }
                r.hit.clear();
                r.hit.reserve(nh);
                for h in &all[..nh] {
                    r.hit.push(SiftHit {
                        key: h.key,
                        score: h.score,
                    });
                    if h.root != h.key {
                        r.hot.insert(h.key, h.root);
                    }
                }
                pg_pfree(all_p);
            }
            if !(*r.plan).complement && !r.par_seg {
                let claimed = crate::par_api::sift_par_units_claimed(r.par.cast(), r.nunit);
                for idx in claimed..r.nunit {
                    (*r.plan).stats.blocks_skipped +=
                        i64::from((*r.unit_ptr.add(idx as usize)).nblk);
                }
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
            let (mut settled, theta) = (false, (*r.plan).stats.theta);
            host_result!(sift_rs_r3_plan_tail_settled(
                &*r.plan,
                theta,
                &raw mut settled
            ))?;
            if settled {
                rank_stat_inc(STAT_TAIL_SETTLED, 1);
            } else {
                rank_stat_inc(STAT_TAIL_WIDENED, 1);
                rank_widen_rs(r, theta)?;
                r.floor = if !r.par.is_null() || (*r.plan).rescore {
                    f32::NEG_INFINITY
                } else {
                    theta
                };
                rank_search_once(r)?;
                r.floor = f32::NEG_INFINITY;
            }
        }
        if r.big_k == r.k && r.par.is_null() && r.group_floor.is_null() && !(*r.plan).complement {
            sift_plan_remember_theta(r.plan, r.big_k, (*r.plan).stats.theta);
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
/* ---- Direct infallible C-ABI exports ---- */
pub fn sift_rank_next_k(k: i64) -> i64 {
    k * if k < RANK_FAST_GROWTH_K { 16 } else { 4 }
}
pub fn sift_rs_r3_rank_reopen(rk: &mut Ranker) {
    if !rk.ties || rk.spill_all {
        return;
    }
    rk.ties = false;
    rk.complete = false;
    rk.big_k = rk.big_k.max(rk.nhit);
}
pub fn sift_rs_r3_rank_feedback(rk: &mut Ranker, read: i64, kept: i64, want: i64) {
    rk.dropping = true;
    rk.fb_read = read;
    rk.fb_kept = kept;
    rk.fb_want = want;
}
/* ---- Fallible C-ABI entrypoints ---- */
pub unsafe fn sift_rs_r3_rank_dead_tid(
    r: *mut Ranker,
    tid: *mut CItemPointerData,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let rk = &*r;
                let key = sift_key_from_tid(*tid);
                let p = &*rk.plan;
                if rk.verify_seg >= 0 {
                    let seg = *p.seg.add(rk.verify_seg as usize);
                    if seg_live_rank_rs(&mut *seg, key)? >= 0 {
                        crate::caches_api::sift_deadkeys_note(seg, key);
                        return Ok(());
                    }
                }
                for &seg in sift_pg_base::guard::opt_slice(p.seg, p.nsegs.max(0) as usize) {
                    if seg_live_rank_rs(&mut *seg, key)? >= 0 {
                        crate::caches_api::sift_deadkeys_note(seg, key);
                    }
                }
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_r3_rank_next(
    r: *mut Ranker,
    tid: *mut CItemPointerData,
    score: *mut f32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_out_to_status(
            (|| -> Result<bool, SiftError> {
                let rk = &mut *r;
                rank_ensure(rk)?;
                if rk.pos >= rk.nhit {
                    return Ok(false);
                }
                let hit = if !rk.spill.is_null() {
                    rank_spill_head(rk)?
                } else {
                    rk.hit[rk.pos as usize]
                };
                let key = if rk.spill.is_null() {
                    *rk.hot.get(&hit.key).unwrap_or(&hit.key)
                } else {
                    hit.key
                };
                *tid = sift_key_to_tid(key);
                *score = hit.score;
                rk.pos += 1;
                rk.spill_ready = false;
                Ok(true)
            })(),
            out_ok,
            err,
        )
    }
}
pub unsafe fn sift_rs_r3_rank_max_score(
    rk: &mut Ranker,
    out_score: &mut f32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_out_to_status(
            (|| -> Result<f32, SiftError> {
                rank_ensure(rk)?;
                Ok(if rk.nhit == 0 {
                    0.0
                } else if !rk.spill.is_null() {
                    rank_spill_head(rk)?.score
                } else {
                    rk.hit[0].score
                })
            })(),
            out_score,
            err,
        )
    }
}
