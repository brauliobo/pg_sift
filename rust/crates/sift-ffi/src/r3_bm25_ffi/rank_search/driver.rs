//! Ranked search driver, parallel merge callbacks, adaptive `k` growth, and C-ABI exports.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{r3_eval_call_verify, sift_key_from_tid, sift_key_to_tid};
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_pfree,
};
use crate::r3_bm25_ffi::kernels::{SiftHit, sift_kern_topk_sort, sift_kern_topk_theta};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_live_rank;
use crate::r3_bm25_ffi::rank_abi::{
    CSiftParHit, Ranker, r3_rank_budget_check, r3_rank_deadkeys_note, r3_rank_hitspill_begin,
    r3_rank_hitspill_end, r3_rank_hitspill_finish, r3_rank_hitspill_next_pair,
    r3_rank_hitspill_put, r3_rank_par_claim_wbuf, r3_rank_par_collect, r3_rank_par_finish,
    r3_rank_par_merge_stream, r3_rank_par_needs_stream, r3_rank_par_next_task,
    r3_rank_par_next_units, r3_rank_par_publish, r3_rank_par_raise_theta,
    r3_rank_par_stream_finish, r3_rank_par_theta, r3_rank_par_units_claimed, r3_rank_stat_inc,
    r3_rank_work_mem_kb, rank_theta_rs,
};
use crate::r3_bm25_ffi::rank_bounds::rank_widen_rs;
use crate::r3_bm25_ffi::rank_stream::{rank_par_seg_plan_rs, unit_stream_open_range_rs};
use crate::r3_bm25_ffi::seg_abi::CItemPointerData;
use crate::r3_bm25_ffi::tail::{sift_plan_remember_theta, sift_rs_r3_plan_tail_settled};

use super::topk::{
    RANK_FAST_GROWTH_K, RANK_INITIAL_K, STAT_FLOOR_SEARCHES, STAT_TAIL_SETTLED, STAT_TAIL_WIDENED,
    TopKStorage, hot_take, rank_budget, rank_fits, rank_spill_end_rs, rank_spill_head,
    rank_unit_stg, rank_units_rs, rank_wbuf_rs, tie_add, tie_spill,
};

struct ParMergeCtx {
    r: *mut Ranker,
    out: *mut c_void,
    npub: i64,
    kth: f32,
    ptheta: f32,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

unsafe extern "C" fn par_spill_next_cb(
    arg: *mut c_void,
    buf: *mut CSiftParHit,
    max: c_int,
) -> c_int {
    // SAFETY: `arg` points to `ParMergeCtx`.
    unsafe {
        let ctx = &mut *arg.cast::<ParMergeCtx>();
        let r = &mut *ctx.r;
        let mut n: c_int = 0;
        while n < max {
            let mut key = 0u64;
            let mut root = 0u64;
            let mut score = 0.0f32;
            let mut ok = false;
            let st = r3_rank_hitspill_next_pair(
                r.spill,
                &raw mut key,
                &raw mut root,
                &raw mut score,
                &raw mut ok,
                ctx.err,
            );
            if st != SiftStatus::Ok {
                ctx.status = st;
                break;
            }
            if !ok || score <= ctx.ptheta || !(ctx.npub < r.big_k || (r.ties && score == ctx.kth)) {
                break;
            }
            if ctx.npub == r.big_k - 1 {
                ctx.kth = score;
            }
            *buf.add(n as usize) = CSiftParHit { key, root, score };
            n += 1;
            ctx.npub += 1;
        }
        n
    }
}

unsafe extern "C" fn par_merge_emit_cb(arg: *mut c_void, h: *const CSiftParHit) -> bool {
    // SAFETY: `arg` points to `ParMergeCtx`.
    unsafe {
        let ctx = &mut *arg.cast::<ParMergeCtx>();
        let r = &mut *ctx.r;
        let hr = &*h;
        if r.nhit >= r.big_k && (!r.ties || hr.score != ctx.kth) {
            return false;
        }
        if r.nhit == r.big_k - 1 {
            ctx.kth = hr.score;
        }
        let st = r3_rank_hitspill_put(ctx.out, hr.key, hr.root, hr.score, ctx.err);
        if st != SiftStatus::Ok {
            ctx.status = st;
            return false;
        }
        r.nhit += 1;
        true
    }
}

unsafe fn rank_search_once(r: &mut Ranker, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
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
                r3_rank_stat_inc(STAT_FLOOR_SEARCHES, 1);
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
            if r3_rank_par_claim_wbuf(r.par) {
                if (*r.plan).complement {
                    rank_units_rs(r, &mut stg, err)?;
                } else {
                    rank_wbuf_rs(r, &mut stg, err)?;
                }
                r3_rank_par_raise_theta(r.par, sift_kern_topk_theta(&raw const stg.tk));
            }
            if !(*r.plan).complement && r.par_seg {
                let (ntasks, nchunks) = rank_par_seg_plan_rs(r);
                let mut task = 0i64;
                while r3_rank_par_next_task(r.par, ntasks, &raw mut task) {
                    let s = (task / i64::from(nchunks)) as usize;
                    let c = (task % i64::from(nchunks)) as u64;
                    let h = &*(*(*(*r.plan).seg.add(s))).hdr;
                    let span = u64::from(h.sb_hi) - u64::from(h.sb_lo) + 1;
                    let width: u64 = if r.windowed { 8 } else { 1 };
                    let windows = span.div_ceil(width);
                    let nc = nchunks as u64;
                    let lo = u64::from(h.sb_lo) + (windows * c / nc) * width;
                    let hi = u64::from(h.sb_lo) + span.min((windows * (c + 1) / nc) * width);
                    if lo < hi
                        && unit_stream_open_range_rs(r, s, lo as u32, (hi - 1) as u32, &[], err)?
                    {
                        loop {
                            let theta = rank_theta_rs(r, &stg.tk);
                            let Some(u) =
                                crate::r3_bm25_ffi::rank_stream::unit_stream_next_theta_rs(
                                    r, s, theta, err,
                                )?
                            else {
                                break;
                            };
                            rank_unit_stg(r, &u, &mut stg, err)?;
                        }
                    }
                }
            } else if !(*r.plan).complement {
                let mut lo = 0i64;
                let mut hi = 0i64;
                let mut reachable = true;
                while reachable && r3_rank_par_next_units(r.par, r.nunit, &raw mut lo, &raw mut hi)
                {
                    for u in lo..hi {
                        if !reachable {
                            break;
                        }
                        check_interrupts(err)?;
                        let unit = *r.unit_ptr.add(u as usize);
                        if unit.maxub > rank_theta_rs(r, &stg.tk) {
                            rank_unit_stg(r, &unit, &mut stg, err)?;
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
            rank_units_rs(r, &mut stg, err)?;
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
        // Close deferred ties
        let lazy_list = core::mem::take(&mut stg.lazy);
        for c in lazy_list {
            if stg.tk.n != stg.tk.k {
                break;
            }
            if c.score != stg.hits[0].score {
                continue;
            }
            check_interrupts(err)?;
            let mut tid = sift_key_to_tid(c.key);
            let mut doc: *mut c_void = ptr::null_mut();
            (*r.plan).stats.candidates += 1;
            let old = r3_host_mcxt_switch(r.tmpcx);
            r.verify_seg = c.seg;
            let mut ok = false;
            let st = if let Some(vcb) = r.verify {
                r3_eval_call_verify(
                    vcb,
                    r.arg,
                    &raw mut tid,
                    false,
                    &raw mut doc,
                    &raw mut ok,
                    err,
                )
            } else {
                SiftStatus::Ok
            };
            r.verify_seg = -1;
            r3_host_mcxt_switch(old);
            r3_host_mcxt_reset(r.tmpcx);
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !ok {
                continue;
            }
            (*r.plan).stats.verified += 1;
            let vis = sift_key_from_tid(tid);
            if tie_add(r, &mut stg, vis, c.key, c.score, err)? && vis != c.key {
                r.hot.insert(vis, c.key);
            }
        }
        if r.spill.is_null() && !stg.ties.is_empty() && r.spill_ok {
            let need =
                ((stg.tk.n as usize) + stg.ties.len() + stg.ties.capacity()) * size_of::<SiftHit>();
            if !rank_fits(need) {
                tie_spill(r, &mut stg, err)?;
            }
        }
        if !r.spill.is_null() {
            for i in 0..(stg.tk.n as usize) {
                let h = stg.hits[i];
                let root = hot_take(r, h.key);
                status_ok(r3_rank_hitspill_put(r.spill, h.key, root, h.score, err))?;
            }
            r.nhit += stg.tk.n;
            status_ok(r3_rank_hitspill_finish(r.spill, err))?;
            r.hit.clear();
        } else {
            sift_kern_topk_sort(&raw mut stg.tk);
            stg.hits.truncate(stg.tk.n as usize);
            if !stg.ties.is_empty() {
                stg.ties.sort_by_key(|h| h.key);
                rank_budget(&stg, (stg.hits.len() + stg.ties.len()) as i64, err)?;
                stg.hits.extend_from_slice(&stg.ties);
            }
            r.nhit = stg.hits.len() as i64;
            r.hit = stg.hits;
        }
        r.searched = true;
        if shared {
            let mut sctx = ParMergeCtx {
                r,
                out: ptr::null_mut(),
                npub: 0,
                kth: 0.0,
                ptheta: if !r.spill.is_null() {
                    r3_rank_par_theta(r.par)
                } else {
                    f32::NEG_INFINITY
                },
                err,
                status: SiftStatus::Ok,
            };
            let mut emitter = false;
            if !r.spill.is_null() {
                let st = r3_rank_par_stream_finish(
                    r.par,
                    par_spill_next_cb,
                    (&raw mut sctx).cast(),
                    &raw mut emitter,
                    err,
                );
                if sctx.status != SiftStatus::Ok {
                    return Err(sctx.status);
                }
                if st != SiftStatus::Ok {
                    return Err(st);
                }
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
                status_ok(r3_rank_par_publish(
                    r.par,
                    mine.as_ptr(),
                    mine.len() as i64,
                    err,
                ))?;
                status_ok(r3_rank_par_finish(r.par, &raw mut emitter, err))?;
            }
            if !emitter {
                rank_spill_end_rs(r);
                r.nhit = 0;
                r.complete = true;
                return Ok(());
            }
            r.hot.clear();
            let wm_hits =
                ((r3_rank_work_mem_kb().max(1) as i64) * 1024 / 2) / (size_of::<SiftHit>() as i64);
            let mut out_sp: *mut c_void = ptr::null_mut();
            let use_stream =
                r.spill_ok && (!r.spill.is_null() || r3_rank_par_needs_stream(r.par, wm_hits)) && {
                    status_ok(r3_rank_hitspill_begin(
                        (*r.plan).mcxt,
                        r3_rank_work_mem_kb() / 2,
                        true,
                        &raw mut out_sp,
                        err,
                    ))?;
                    !out_sp.is_null()
                };
            if use_stream {
                let in_sp = r.spill;
                let mut ectx = ParMergeCtx {
                    r,
                    out: out_sp,
                    npub: 0,
                    kth: 0.0,
                    ptheta: f32::NEG_INFINITY,
                    err,
                    status: SiftStatus::Ok,
                };
                r.nhit = 0;
                let st = r3_rank_par_merge_stream(
                    r.par,
                    if !in_sp.is_null() {
                        Some(par_spill_next_cb)
                    } else {
                        None
                    },
                    (&raw mut sctx).cast(),
                    par_merge_emit_cb,
                    (&raw mut ectx).cast(),
                    err,
                );
                if !in_sp.is_null() {
                    r3_rank_hitspill_end(in_sp);
                }
                if sctx.status != SiftStatus::Ok {
                    r3_rank_hitspill_end(out_sp);
                    return Err(sctx.status);
                }
                if ectx.status != SiftStatus::Ok {
                    r3_rank_hitspill_end(out_sp);
                    return Err(ectx.status);
                }
                if st != SiftStatus::Ok {
                    r3_rank_hitspill_end(out_sp);
                    return Err(st);
                }
                r.spill = out_sp;
                r.spill_ready = false;
                status_ok(r3_rank_hitspill_finish(r.spill, err))?;
                r.hit.clear();
                r.complete = r.ties || r.nhit < r.big_k;
            } else {
                let mut n = 0i64;
                let mut all_p: *mut CSiftParHit = ptr::null_mut();
                status_ok(r3_rank_par_collect(r.par, &raw mut n, &raw mut all_p, err))?;
                let all = core::slice::from_raw_parts_mut(all_p, n.max(0) as usize);
                all.sort_by(|a, b| {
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
                let st = r3_rank_budget_check(nh * size_of::<SiftHit>(), err);
                if st != SiftStatus::Ok {
                    r3_host_pfree(all_p.cast());
                    return Err(st);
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
                r3_host_pfree(all_p.cast());
            }
            if !(*r.plan).complement && !r.par_seg {
                let claimed = r3_rank_par_units_claimed(r.par, r.nunit);
                for idx in claimed..r.nunit {
                    (*r.plan).stats.blocks_skipped +=
                        i64::from((*r.unit_ptr.add(idx as usize)).nblk);
                }
            }
        }
    }
    Ok(())
}

unsafe fn rank_search_rs(r: &mut Ranker, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        (*r.plan).stats.searches += 1;
        rank_search_once(r, err)?;
        if r.deferred {
            let mut settled = false;
            let theta = (*r.plan).stats.theta;
            status_ok(sift_rs_r3_plan_tail_settled(
                r.plan,
                theta,
                &raw mut settled,
                err,
            ))?;
            if settled {
                r3_rank_stat_inc(STAT_TAIL_SETTLED, 1);
            } else {
                r3_rank_stat_inc(STAT_TAIL_WIDENED, 1);
                rank_widen_rs(r, theta, err)?;
                r.floor = if !r.par.is_null() || (*r.plan).rescore {
                    f32::NEG_INFINITY
                } else {
                    theta
                };
                rank_search_once(r, err)?;
                r.floor = f32::NEG_INFINITY;
            }
        }
        if r.big_k == r.k && r.par.is_null() && r.group_floor.is_null() && !(*r.plan).complement {
            sift_plan_remember_theta(r.plan, r.big_k, (*r.plan).stats.theta);
        }
    }
    Ok(())
}

unsafe fn rank_ensure(r: &mut Ranker, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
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
    // SAFETY: forwarded to `rank_search_rs`.
    unsafe { rank_search_rs(r, err) }
}

/* ---- Direct infallible C-ABI exports ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_rank_next_k(k: i64) -> i64 {
    k * if k < RANK_FAST_GROWTH_K { 16 } else { 4 }
}

/// # Safety
/// `r` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_reopen(r: *mut Ranker) {
    // SAFETY: caller provides valid `r`.
    unsafe {
        let rk = &mut *r;
        if !rk.ties || rk.spill_all {
            return;
        }
        rk.ties = false;
        rk.complete = false;
        rk.big_k = rk.big_k.max(rk.nhit);
    }
}

/// # Safety
/// `r` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_feedback(r: *mut Ranker, read: i64, kept: i64, want: i64) {
    // SAFETY: caller provides valid `r`.
    unsafe {
        let rk = &mut *r;
        rk.dropping = true;
        rk.fb_read = read;
        rk.fb_kept = kept;
        rk.fb_want = want;
    }
}

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// `r` and `tid` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_dead_tid(
    r: *mut Ranker,
    tid: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` and `tid` are valid.
    unsafe {
        let rk = &*r;
        let key = sift_key_from_tid(*tid);
        let p = &*rk.plan;
        if rk.verify_seg >= 0 {
            let seg = *p.seg.add(rk.verify_seg as usize);
            let mut rank = -1i64;
            st_try!(sift_rs_r3_seg_live_rank(seg, key, &raw mut rank, err));
            if rank >= 0 {
                r3_rank_deadkeys_note(seg, key);
                return SiftStatus::Ok;
            }
        }
        for s in 0..(p.nsegs as usize) {
            let seg = *p.seg.add(s);
            let mut rank = -1i64;
            st_try!(sift_rs_r3_seg_live_rank(seg, key, &raw mut rank, err));
            if rank >= 0 {
                r3_rank_deadkeys_note(seg, key);
            }
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `r`, `tid`, `score`, `out_ok` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_next(
    r: *mut Ranker,
    tid: *mut CItemPointerData,
    score: *mut f32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let rk = &mut *r;
        if let Err(st) = rank_ensure(rk, err) {
            return st;
        }
        if rk.pos >= rk.nhit {
            *out_ok = false;
            return SiftStatus::Ok;
        }
        let hit = if !rk.spill.is_null() {
            match rank_spill_head(rk, err) {
                Ok(h) => h,
                Err(st) => return st,
            }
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
        *out_ok = true;
    }
    SiftStatus::Ok
}

/// # Safety
/// `r` and `out_score` must be valid.
pub unsafe extern "C" fn sift_rs_r3_rank_max_score(
    r: *mut Ranker,
    out_score: *mut f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let rk = &mut *r;
        if let Err(st) = rank_ensure(rk, err) {
            return st;
        }
        *out_score = if rk.nhit == 0 {
            0.0
        } else if !rk.spill.is_null() {
            match rank_spill_head(rk, err) {
                Ok(h) => h.score,
                Err(st) => return st,
            }
        } else {
            rk.hit[0].score
        };
    }
    SiftStatus::Ok
}
