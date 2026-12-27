//! Top-K heap storage, tie/spill handling, candidate admission, and unit scoring.

use crate::status::status_ok;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use sift_pg_core::bm25_simd::SiftGrp;

use crate::eval_abi::{
    CSiftPageMatch, CSiftPlan, SIFT_TIDPROBE_NO, eval_phrases_hold, eval_tidbridge_probe_tid,
    sift_key_from_tid, sift_key_to_tid,
};
use crate::host::check_interrupts;
use crate::iter::{iter_begin_rs, iter_next_rs, sift_iter_end};
use crate::kernels::{
    SiftHit, SiftLazyHit, SiftTopK, sift_kern_topk_init, sift_kern_topk_push, sift_kern_topk_theta,
};
use crate::rank_abi::{
    CUnit, RankSeg, Ranker, SIFT_KERN_SLOTS, SIFT_RM_BATCH_BMW, rank_budget_check,
    rank_cur_is_at_gid, rank_cur_reset_ops, rank_cur_set_or_kids, rank_doc_pass_score,
    rank_hitspill_begin, rank_hitspill_end, rank_hitspill_next_pair, rank_hitspill_put,
    rank_post_clone, rank_stat_inc, rank_theta_rs, rank_visit_phase, rank_work_mem_kb,
    unit_block_mask, unit_mask_pages,
};
use crate::rank_bounds::rank_sort_units_rs;
use crate::rank_core::{
    block_live_rs, block_terms_rs, rank_seek_unit_pages_rs, score_block_rs, seg_rewind_rs,
    term_locate_bound,
};
use crate::rank_stream::{rank_seed_units_rs, unit_stream_batch_rs, unit_stream_open_range_rs};
use crate::seg_abi::{
    CSiftDocChunk, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_SB_PAGES, SIFT_SB_SHIFT, seg_cur_seek,
    seg_sr_release, sift_key_block,
};
use crate::segment::{seg_docs_rs, sift_rs_r3_seg_attr_excludes};

const RANK_FIRST_BATCH: usize = 4;
const RANK_BATCH: usize = 16;
pub(super) const RANK_INITIAL_K: i64 = 1024;
pub(super) const RANK_FAST_GROWTH_K: i64 = 4096;
pub(super) const STAT_TAIL_SETTLED: c_int = 2;
pub(super) const STAT_TAIL_WIDENED: c_int = 3;
const STAT_ZONE_DROPS: c_int = 7;
pub(super) const STAT_FLOOR_SEARCHES: c_int = 8;
const STAT_BMW_UNIT_SKIPS: c_int = 10;
const PHASE_RANK_UNITS_STREAMED: c_int = 0;

pub(super) struct TopKStorage {
    pub(super) tk: SiftTopK,
    pub(super) hits: Vec<SiftHit>,
    pub(super) ties: Vec<SiftHit>,
    pub(super) lazy: Vec<SiftLazyHit>,
}

impl TopKStorage {
    pub(super) fn new(cap: usize, k: i64, floor: f32) -> Self {
        let mut hits = vec![SiftHit { key: 0, score: 0.0 }; cap.max(1)];
        let mut tk = SiftTopK {
            hit: hits.as_mut_ptr(),
            k,
            n: 0,
            cap: cap as i64,
            tie: ptr::null_mut(),
            ntie: 0,
            tiecap: 0,
            lazy: ptr::null_mut(),
            nlazy: 0,
            lazycap: 0,
            floor,
        };
        // SAFETY: `tk` and `hits` are valid.
        unsafe { sift_kern_topk_init(&raw mut tk, hits.as_mut_ptr(), cap as i64, k) };
        tk.floor = floor;
        Self {
            tk,
            hits,
            ties: Vec::new(),
            lazy: Vec::new(),
        }
    }

    pub(super) fn sync_ptrs(&mut self) {
        fn opt_ptr<T>(v: &mut Vec<T>) -> (*mut T, i64, i64) {
            let p = if v.is_empty() {
                ptr::null_mut()
            } else {
                v.as_mut_ptr()
            };
            (p, v.capacity() as i64, v.len() as i64)
        }
        self.tk.hit = self.hits.as_mut_ptr();
        self.tk.cap = self.hits.len() as i64;
        (self.tk.tie, self.tk.tiecap, self.tk.ntie) = opt_ptr(&mut self.ties);
        (self.tk.lazy, self.tk.lazycap, self.tk.nlazy) = opt_ptr(&mut self.lazy);
    }
}

#[inline]
fn hit_better(s: f32, key: u64, h: &SiftHit) -> bool {
    s > h.score || (s == h.score && key < h.key)
}

#[inline]
fn topk_admits(tk: &SiftTopK, s: f32, key: u64) -> bool {
    if tk.n < tk.k {
        return true;
    }
    // SAFETY: `tk.hit` has at least 1 entry when `tk.n >= tk.k`.
    hit_better(s, key, unsafe { &*tk.hit })
}

#[inline]
fn tie_hit(r: &Ranker, tk: &SiftTopK, score: f32) -> bool {
    // SAFETY: `tk.hit` has root entry when `tk.n == tk.k`.
    r.ties && tk.n == tk.k && score == unsafe { (*tk.hit).score }
}

pub(super) fn rank_fits(bytes: usize) -> bool {
    // SAFETY: reads `work_mem` GUC.
    let wm = unsafe { rank_work_mem_kb().max(1) as usize };
    bytes <= wm * 1024 / 2
}

pub(super) unsafe fn rank_budget(
    st: &TopKStorage,
    hits: i64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let bytes = ((hits.max(0) as usize) + st.ties.capacity()) * size_of::<SiftHit>()
        + st.lazy.capacity() * size_of::<SiftLazyHit>();
    // SAFETY: wraps `sift_budget_check` in `PG_TRY`.
    let rc = unsafe { rank_budget_check(bytes, err) };
    if rc != SiftStatus::Ok {
        Err(rc)
    } else {
        Ok(())
    }
}

pub(super) fn hot_take(r: &mut Ranker, vis: u64) -> u64 {
    r.hot.remove(&vis).unwrap_or(vis)
}

pub(super) unsafe fn rank_spill_end_rs(r: &mut Ranker) {
    if !r.spill.is_null() {
        // SAFETY: `r.spill` is a valid `SiftHitSpill`.
        unsafe { rank_hitspill_end(r.spill) };
        r.spill = ptr::null_mut();
    }
    r.spill_ready = false;
}

pub(super) unsafe fn rank_spill_head(
    r: &mut Ranker,
    err: *mut SiftErrBuf,
) -> Result<SiftHit, SiftStatus> {
    if !r.spill_ready {
        let mut key = 0u64;
        let mut root = 0u64;
        let mut score = 0.0f32;
        let mut ok = false;
        // SAFETY: `r.spill` is valid.
        status_ok(unsafe {
            rank_hitspill_next_pair(
                r.spill,
                &raw mut key,
                &raw mut root,
                &raw mut score,
                &raw mut ok,
                err,
            )
        })?;
        r.spill_head = SiftHit { key: root, score };
        r.spill_ready = ok;
    }
    Ok(r.spill_head)
}

unsafe fn spill_hits_slice(
    r: &mut Ranker,
    hits: &[SiftHit],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        if r.spill.is_null() {
            status_ok(rank_hitspill_begin(
                (*r.plan).mcxt,
                rank_work_mem_kb() / 2,
                false,
                &raw mut r.spill,
                err,
            ))?;
            if r.spill.is_null() {
                r.spill_ok = false;
                return Ok(false);
            }
        }
        for &h in hits {
            let root = hot_take(r, h.key);
            status_ok(rank_hitspill_put(r.spill, h.key, root, h.score, err))?;
        }
    }
    Ok(true)
}

unsafe fn rank_spill_flush(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let next_cap = stg.tk.k.min(2 * stg.tk.cap) as usize;
    if !r.spill_ok || rank_fits(next_cap * size_of::<SiftHit>()) {
        return Ok(false);
    }
    // SAFETY: spills active heap entries into `r.spill`.
    if !unsafe { spill_hits_slice(r, &stg.hits[..(stg.tk.n as usize)], err)? } {
        return Ok(false);
    }
    r.nhit += stg.tk.n;
    stg.tk.n = 0;
    stg.tk.k = i64::MAX;
    Ok(true)
}

pub(super) unsafe fn tie_spill(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: spills ties into `r.spill`.
    if !unsafe { spill_hits_slice(r, &stg.ties, err)? } {
        return Ok(false);
    }
    r.nhit = stg.ties.len() as i64;
    stg.ties.clear();
    stg.sync_ptrs();
    Ok(true)
}

pub(super) unsafe fn tie_add(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    key: u64,
    root: u64,
    score: f32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: checks budget / spills if needed.
    unsafe {
        if r.spill.is_null() && stg.ties.len() == stg.ties.capacity() {
            let cap = (stg.ties.capacity() * 2).max(256);
            let need_bytes = ((stg.tk.cap as usize) + cap) * size_of::<SiftHit>()
                + stg.lazy.capacity() * size_of::<SiftLazyHit>();
            if !r.spill_ok || rank_fits(need_bytes) || !tie_spill(r, stg, err)? {
                stg.ties.reserve(cap - stg.ties.len());
                stg.sync_ptrs();
                rank_budget(stg, stg.tk.cap, err)?;
            }
        }
        if !r.spill.is_null() {
            status_ok(rank_hitspill_put(r.spill, key, root, score, err))?;
            r.nhit += 1;
            return Ok(false);
        }
        stg.ties.push(SiftHit { key, score });
        stg.sync_ptrs();
    }
    Ok(true)
}

unsafe fn rank_candidate(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    key: u64,
    mut score: f32,
    seg: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan`, `r.tmpcx`, `r.verify` are valid.
    unsafe {
        let p = &mut *r.plan;
        let heap = if seg == -1 {
            p.recheck || p.wbuf_heap
        } else {
            seg >= 0 && p.nphr > 0 && *p.segheap.add(seg as usize)
        };
        let min_key = (key & !0xFFFFu64) | 1;
        if !topk_admits(&stg.tk, score, min_key) && !tie_hit(r, &stg.tk, score) {
            return Ok(());
        }
        if seg >= 0 && r.posok {
            let mut ok_ph = false;
            status_ok(eval_phrases_hold(
                r.phrpos,
                seg,
                ((sift_key_block(key) as usize) & (SIFT_SB_PAGES - 1)) as c_int,
                ((key & 0xFFFF) as c_int) - 1,
                &raw mut ok_ph,
                err,
            ))?;
            if !ok_ph {
                return Ok(());
            }
        }
        if !heap && r.ties && !topk_admits(&stg.tk, score, min_key) && r.spill.is_null() {
            if stg.lazy.len() == stg.lazy.capacity() {
                let cap = (stg.lazy.capacity() * 2).max(256);
                let need_bytes = ((stg.tk.cap as usize) + stg.ties.capacity())
                    * size_of::<SiftHit>()
                    + cap * size_of::<SiftLazyHit>();
                if r.spill_ok && !rank_fits(need_bytes) && tie_spill(r, stg, err)? {
                    // fell through to verify below
                } else {
                    stg.lazy.reserve(cap - stg.lazy.len());
                    stg.sync_ptrs();
                    rank_budget(stg, stg.tk.cap, err)?;
                    stg.lazy.push(SiftLazyHit { key, score, seg });
                    stg.sync_ptrs();
                    return Ok(());
                }
            } else {
                stg.lazy.push(SiftLazyHit { key, score, seg });
                stg.sync_ptrs();
                return Ok(());
            }
        }
        let mut tid = sift_key_to_tid(key);
        p.stats.candidates += 1;
        r.verify_seg = seg;
        let verify_res = crate::count::pages::verify_candidate_in_tmpcx(
            r.tmpcx,
            r.verify,
            r.arg,
            &mut tid,
            heap,
            err,
            |doc, ok_ref| rank_doc_pass_score(r.plan, doc, &raw mut score, ok_ref, err),
        );
        r.verify_seg = -1;
        let ok = verify_res?;
        if !ok {
            return Ok(());
        }
        (*r.plan).stats.verified += 1;
        let vis = sift_key_from_tid(tid);
        if topk_admits(&stg.tk, score, vis) {
            let full = stg.tk.n == stg.tk.k;
            let evicted = if full {
                stg.hits[0]
            } else {
                SiftHit { key: 0, score: 0.0 }
            };
            if stg.tk.n == stg.tk.cap && stg.tk.n < stg.tk.k && !rank_spill_flush(r, stg, err)? {
                let ncap = stg.tk.k.min(2 * stg.tk.cap);
                rank_budget(stg, ncap, err)?;
                stg.hits
                    .resize(ncap as usize, SiftHit { key: 0, score: 0.0 });
                stg.sync_ptrs();
            }
            sift_kern_topk_push(&raw mut stg.tk, score, vis);
            if r.ties && full && stg.hits[0].score == evicted.score {
                let root = hot_take(r, evicted.key);
                if tie_add(r, stg, evicted.key, root, evicted.score, err)? && root != evicted.key {
                    r.hot.insert(evicted.key, root);
                }
            } else if full {
                hot_take(r, evicted.key);
                if r.ties {
                    for &h in &stg.ties {
                        hot_take(r, h.key);
                    }
                    stg.ties.clear();
                    stg.lazy.clear();
                    stg.sync_ptrs();
                    if !r.spill.is_null() {
                        rank_spill_end_rs(r);
                        r.nhit = 0;
                    }
                }
            }
        } else if !tie_hit(r, &stg.tk, score) || !tie_add(r, stg, vis, key, score, err)? {
            return Ok(());
        }
        if vis != key {
            r.hot.insert(vis, key);
        }
    }
    Ok(())
}

unsafe fn term_seek_rs(
    p: &CSiftPlan,
    rs: &mut RankSeg,
    ti: usize,
    gid: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.seg[rs.s]` and `rs.term[ti]` are valid.
    unsafe {
        let seg = *p.seg.add(rs.s);
        let hlb = rs.has_live_bounds;
        let epoch = rs.epoch;
        let t = &mut rs.term[ti];
        if !t.located {
            term_locate_bound(seg, hlb, t, gid, err)?;
        }
        t.sought = true;
        if t.bb.is_null() {
            return Ok(());
        }
        if rank_cur_is_at_gid(t.pc, gid) {
            t.gc = t.pc;
        } else {
            if t.sc.is_null() {
                status_ok(rank_post_clone(t.pc, p.mcxt, &raw mut t.sc, err))?;
            }
            if t.sce != epoch {
                crate::posting_tf_api::sift_post_rewind(t.sc.cast());
                t.sce = epoch;
            }
            t.gc = t.sc;
        }
        let mut g: *const SiftGrp = ptr::null();
        status_ok(seg_cur_seek(
            crate::posting_api::sift_post_cursor(t.gc.cast()).cast(),
            gid,
            &raw mut g,
            err,
        ))?;
        t.g = g;
    }
    Ok(())
}

pub(super) unsafe fn rank_unit_stg(
    r: &mut Ranker,
    u: &CUnit,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let s = u.seg as usize;
    // SAFETY: `r.plan` and `r.seg[s]` are valid.
    unsafe {
        let p = &mut *r.plan;
        let seg = *p.seg.add(s);
        let res = (|| -> Result<(), SiftStatus> {
            if p.nattrs > 0 {
                let mut excl = false;
                status_ok(sift_rs_r3_seg_attr_excludes(
                    seg,
                    u.gid,
                    p.attrs,
                    p.nattrs,
                    &raw mut excl,
                    err,
                ))?;
                if excl {
                    rank_stat_inc(STAT_ZONE_DROPS, 1);
                    p.stats.blocks_skipped += i64::from(u.nblk);
                    return Ok(());
                }
            }
            let bsb = if !p.bridge.is_null() {
                sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_sb(
                    p.bridge.cast(),
                    u.gid,
                )
                .cast()
            } else {
                ptr::null()
            };
            let fs = if !p.filter.is_null() {
                sift_pg_core::sys::root::filter::sift_filter_sb(p.filter.cast(), u.gid).cast()
            } else {
                ptr::null()
            };
            let theta0 = rank_theta_rs(r, &stg.tk);
            let blk_mask = unit_block_mask(u, theta0, fs, bsb);
            if blk_mask == 0 {
                rank_stat_inc(STAT_BMW_UNIT_SKIPS, 1);
                p.stats.blocks_skipped += i64::from(u.nblk);
                return Ok(());
            }
            if i64::from(u.gid) < r.seg[s].last {
                seg_rewind_rs(&mut r.seg[s]);
            }
            r.seg[s].last = i64::from(u.gid);
            // unit_terms
            let nl = p.nleaves as usize;
            let slack = crate::eval_abi::sum_ub_slack(p.nleaves);
            let total: f64 = r.seg[s].lmax.iter().map(|&v| f64::from(v)).sum();
            let epoch = r.seg[s].epoch;
            let mut kids_scratch = Vec::new();
            for (i, l) in sift_pg_base::guard::opt_slice(p.leaves, nl)
                .iter()
                .enumerate()
            {
                let orc = *r.seg[s].cs.leafor.add(i);
                let nt = *l.nterms.add(s) as usize;
                let other = total - f64::from(r.seg[s].lmax[i]);
                let first = r.seg[s].first[i];
                kids_scratch.clear();
                for j in 0..nt {
                    if !l.scoring {
                        break;
                    }
                    let t = &mut r.seg[s].term[first + j];
                    t.g = ptr::null();
                    t.based = false;
                    t.located = false;
                    t.sought = false;
                    t.live = nt == 1 || (other + f64::from(t.tub)) * slack > f64::from(theta0);
                    if !orc.is_null() && t.live {
                        if t.pce != epoch {
                            crate::posting_tf_api::sift_post_rewind(t.pc.cast());
                            t.pce = epoch;
                        }
                        kids_scratch.push(crate::posting_api::sift_post_cursor(t.pc.cast()).cast());
                    }
                }
                if !orc.is_null() {
                    if kids_scratch.is_empty() && nt > 0 {
                        let t0 = &mut r.seg[s].term[first];
                        if t0.pce != epoch {
                            crate::posting_tf_api::sift_post_rewind(t0.pc.cast());
                            t0.pce = epoch;
                        }
                        kids_scratch
                            .push(crate::posting_api::sift_post_cursor(t0.pc.cast()).cast());
                    }
                    rank_cur_set_or_kids(orc, kids_scratch.as_ptr(), kids_scratch.len() as c_int);
                }
            }
            rank_cur_reset_ops(r.seg[s].cs.ops);
            let mut g: *const SiftGrp = ptr::null();
            let mut pages = [0u64; 4];
            let mut have = rank_seek_unit_pages_rs(
                r, s, u.gid, blk_mask, theta0, fs, bsb, &mut g, &mut pages, err,
            )?;
            (*r.plan).stats.sb_scanned += 1;
            if have {
                have = unit_mask_pages(&mut *r.plan, u, blk_mask, theta0, &mut pages);
            }
            let mut dc = core::mem::zeroed::<CSiftDocChunk>();
            if !have || !seg_docs_rs(&mut *seg, u.gid, &mut dc, err)? {
                return Ok(());
            }
            let mut order = [0usize; SIFT_BLKS_PER_SB];
            let mut nblk = 0usize;
            for b in 0..SIFT_BLKS_PER_SB {
                if ((pages[b / 4] >> ((b % 4) * 16)) & 0xffff) != 0 {
                    order[nblk] = b;
                    nblk += 1;
                }
            }
            if nblk == 0 {
                return Ok(());
            }
            let p_ref = &*r.plan;
            for k in 0..(p_ref.npleaf as usize) {
                let pl = *p_ref.pleaf.add(k) as usize;
                let nt = *(*p_ref.leaves.add(pl)).nterms.add(s) as usize;
                let first = r.seg[s].first[pl];
                for j in 0..nt {
                    if r.seg[s].term[first + j].live && !r.seg[s].term[first + j].sought {
                        term_seek_rs(p_ref, &mut r.seg[s], first + j, u.gid, err)?;
                    }
                }
            }
            if !r.seg[s].phrase_score.is_empty() {
                for i in 0..r.seg[s].phrase_score.len() {
                    let ps = r.seg[s].phrase_score[i];
                    r.seg[s].phrase_group[i] = if !ps.is_null() {
                        let mut pg_out: *const SiftGrp = ptr::null();
                        status_ok(crate::eval_abi::eval_cur_seek_eq(
                            ps,
                            u.gid,
                            &raw mut pg_out,
                            err,
                        ))?;
                        pg_out
                    } else {
                        ptr::null()
                    };
                }
            }
            let mut posok = p_ref.npleaf > 0;
            for k in 0..(p_ref.npleaf as usize) {
                let pl = *p_ref.pleaf.add(k) as usize;
                let t = &r.seg[s].term[r.seg[s].first[pl]];
                if t.g.is_null() {
                    posok = false;
                    break;
                }
                crate::phrase_api::posctx_group(r.phrpos.cast(), pl as c_int, t.gc, t.g);
            }
            r.posok = posok;
            order[..nblk].sort_by(|&a, &b| u.ub[b].total_cmp(&u.ub[a]));
            for &b in &order[..nblk] {
                let theta = rank_theta_rs(r, &stg.tk);
                if u.ub[b] <= theta {
                    (*r.plan).stats.blocks_skipped += 1;
                    continue;
                }
                // block_seek
                let p_c = &*r.plan;
                for i in 0..(p_c.nleaves as usize) {
                    if !(*p_c.leaves.add(i)).scoring {
                        continue;
                    }
                    let nt = *(*p_c.leaves.add(i)).nterms.add(s) as usize;
                    let first = r.seg[s].first[i];
                    for j in 0..nt {
                        let ti = first + j;
                        if !r.seg[s].term[ti].live || r.seg[s].term[ti].sought {
                            continue;
                        }
                        if !r.seg[s].term[ti].located {
                            let hlb = r.seg[s].has_live_bounds;
                            term_locate_bound(seg, hlb, &mut r.seg[s].term[ti], u.gid, err)?;
                        }
                        if !r.seg[s].term[ti].bb.is_null() && r.seg[s].term[ti].eff_bb[b] > 0 {
                            term_seek_rs(p_c, &mut r.seg[s], ti, u.gid, err)?;
                        }
                    }
                }
                if !block_terms_rs(p_c, &mut r.seg[s], b, theta, &mut r.leafub, err)? {
                    (*r.plan).stats.blocks_skipped += 1;
                    continue;
                }
                let live = if theta > f32::NEG_INFINITY {
                    block_live_rs(p_c, &r.seg[s], b, theta)
                } else {
                    0xffff
                };
                if live == 0 {
                    (*r.plan).stats.blocks_skipped += 1;
                    continue;
                }
                (*r.plan).stats.blocks_scored += 1;
                let nsel = score_block_rs(r, s, g, fs, bsb, &dc, b, theta, live, err)?;
                seg_sr_release(&raw mut (*seg).sr);
                for j in 0..(nsel as usize) {
                    let slot = usize::from(r.wk.slot[j]);
                    let val = r.wk.vals[j];
                    let blk = (u.gid << SIFT_SB_SHIFT)
                        | ((b * SIFT_BLK_PAGES + slot / SIFT_KERN_SLOTS) as u32);
                    let key = (u64::from(blk) << 16) | ((slot % SIFT_KERN_SLOTS + 1) as u64);
                    rank_candidate(r, stg, key, val, u.seg, err)?;
                }
                if r.par_active {
                    crate::par_api::sift_par_raise_theta(
                        r.par.cast(),
                        sift_kern_topk_theta(&raw const stg.tk),
                    );
                }
            }
            Ok(())
        })();
        seg_sr_release(&raw mut (*seg).sr);
        res
    }
}

pub(super) unsafe fn rank_wbuf_rs(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        let p = &*r.plan;
        for &h in sift_pg_base::guard::opt_slice(p.mhit, p.nmhit as usize) {
            if (!p.score_root.is_null() && h.score <= 0.0)
                || (!p.filter.is_null()
                    && !sift_pg_core::sys::root::filter::sift_filter_has(p.filter.cast(), h.key))
                || (!p.bridge.is_null()
                    && eval_tidbridge_probe_tid(p.bridge, h.key) == SIFT_TIDPROBE_NO)
            {
                continue;
            }
            rank_candidate(r, stg, h.key, h.score, -1, err)?;
        }
    }
    Ok(())
}

pub(super) unsafe fn rank_zero_rs(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        let p = &*r.plan;
        if !p.score_root.is_null() && sift_kern_topk_theta(&raw const stg.tk) > 0.0 {
            return Ok(());
        }
        let it = iter_begin_rs(r.plan, !p.score_root.is_null(), err)?;
        let mut pm = core::mem::zeroed::<CSiftPageMatch>();
        let res = (|| -> Result<(), SiftStatus> {
            while iter_next_rs(&mut *it, &mut pm, err)? {
                for w in 0..SIFT_OFFMASK_WORDS {
                    let mut m = pm.offmask[w];
                    while m != 0 {
                        let off = w * 64 + m.trailing_zeros() as usize + 1;
                        let key = (u64::from(pm.blk) << 16) | (off as u64);
                        check_interrupts(err)?;
                        let p2 = &*r.plan;
                        let flt_ok = p2.filter.is_null()
                            || sift_pg_core::sys::root::filter::sift_filter_has(
                                p2.filter.cast(),
                                key,
                            );
                        let br_ok = p2.bridge.is_null()
                            || eval_tidbridge_probe_tid(p2.bridge, key) != SIFT_TIDPROBE_NO;
                        if flt_ok && br_ok {
                            let sure = ((pm.sure[(off - 1) / 64] >> ((off - 1) % 64)) & 1) != 0;
                            let seg_tag = if pm.recheck && !sure { -1 } else { -2 };
                            rank_candidate(r, stg, key, 0.0, seg_tag, err)?;
                        }
                        m &= m - 1;
                    }
                }
                if !r.ties && stg.tk.n == stg.tk.k && pm.blk >= sift_key_block(stg.hits[0].key) {
                    break;
                }
            }
            Ok(())
        })();
        sift_iter_end(it);
        res
    }
}

pub(super) unsafe fn rank_ready_unit(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    u: &CUnit,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    check_interrupts(err)?;
    // SAFETY: `stg.tk` is valid.
    unsafe {
        if u.maxub > sift_kern_topk_theta(&raw const stg.tk) {
            rank_unit_stg(r, u, stg, err)?;
        } else {
            (*r.plan).stats.blocks_skipped += i64::from(u.nblk);
        }
    }
    Ok(())
}

pub(super) unsafe fn rank_units_rs(
    r: &mut Ranker,
    stg: &mut TopKStorage,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `r.plan` is valid.
    unsafe {
        let p = &*r.plan;
        if p.complement && p.score_root.is_null() {
            return rank_zero_rs(r, stg, err);
        }
        rank_wbuf_rs(r, stg, err)?;
        if !r.windowed && (r.mode == SIFT_RM_BATCH_BMW || r.by_maxub) {
            rank_sort_units_rs(r, err)?;
            let nunit = r.nunit as usize;
            let mut u = 0usize;
            let mut size = RANK_FIRST_BATCH;
            if u < nunit {
                let u0 = *r.unit_ptr.add(u);
                if u0.maxub > sift_kern_topk_theta(&raw const stg.tk) {
                    u += 1;
                    rank_ready_unit(r, stg, &u0, err)?;
                }
            }
            while u < nunit {
                let theta = sift_kern_topk_theta(&raw const stg.tk);
                if (*r.unit_ptr.add(u)).maxub <= theta {
                    break;
                }
                let end = (u + size).min(nunit);
                let mut batch: Vec<CUnit> = Vec::with_capacity(end - u);
                while u < end {
                    let cur = *r.unit_ptr.add(u);
                    u += 1;
                    if cur.maxub > sift_kern_topk_theta(&raw const stg.tk) {
                        batch.push(cur);
                    } else {
                        (*r.plan).stats.blocks_skipped += i64::from(cur.nblk);
                    }
                }
                batch.sort_by_key(|c| (c.seg, c.gid));
                for cur in &batch {
                    rank_ready_unit(r, stg, cur, err)?;
                }
                size = RANK_BATCH;
            }
            for idx in u..nunit {
                (*r.plan).stats.blocks_skipped += i64::from((*r.unit_ptr.add(idx)).nblk);
            }
        } else {
            rank_visit_phase(PHASE_RANK_UNITS_STREAMED);
            let seed = if r.k > 0 {
                rank_seed_units_rs(r, err)?
            } else {
                Vec::new()
            };
            let size = if r.mode == SIFT_RM_BATCH_BMW {
                RANK_FIRST_BATCH
            } else {
                1
            };
            for u in &seed {
                rank_ready_unit(r, stg, u, err)?;
            }
            let ns = (*r.plan).nsegs as usize;
            for s in 0..ns {
                if !unit_stream_open_range_rs(r, s, 0, u32::MAX, &seed, err)? {
                    continue;
                }
                loop {
                    let batch = unit_stream_batch_rs(r, s, &stg.tk, size, err)?;
                    if batch.is_empty() {
                        break;
                    }
                    for u in &batch {
                        rank_ready_unit(r, stg, u, err)?;
                    }
                }
            }
        }
        if !(*r.plan).score_root.is_null() {
            rank_zero_rs(r, stg, err)?;
        }
    }
    Ok(())
}
