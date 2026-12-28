use super::maint::{
    SIFT_GOAL_ANY, SIFT_GOAL_VACUUM, SIFT_STEP_DONE, SIFT_STEP_IDLE, merge_admission, merge_ranges,
    run_step,
};
use super::wread::{wbuf_close, wbuf_next, wbuf_open};
use super::{hook_dispatch, host, sql_workers};
use crate::SiftSegEntry;
use crate::consts::{
    MAX_MERGE_FANIN, SIFT_SEG_POSITIONS, SIFT_SEG_WBUF_SEALED, SIFT_WBUF_FORMAT_POS,
};
use crate::dispatch::io::{pg_blob_max, pg_dict_max, pg_dir_segs};
use crate::dispatch::{
    pg_check_interrupts, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_switch, pg_pfree,
};
use crate::eval_abi::CSiftWbufDoc;
use crate::guard::opt_slice;
use crate::planner_maintenance::{maintenance, write_buffer};
use crate::seg_abi::CSiftScoreRef;
#[cfg(feature = "testing")]
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::wbuf_pack::{
    PackSortedDocPayloadArgs, SmallestSeg, merge_hard_cap, pack_sorted_doc_payload,
    pick_merge_byte_cap, pick_smallest_tier_segs, vacuum_round,
};
use sift_host::SiftError;
const MERGE_MAX_BYTES: u64 = 16u64 << 30;
const MERGE_MAX_BYTES_F21: u64 = 256u64 << 30;
#[cfg(feature = "testing")]
#[derive(Copy, Clone, Default)]
struct SelectionIoWal {
    shared_hit: i64,
    shared_read: i64,
    shared_dirtied: i64,
    shared_written: i64,
    temp_read: i64,
    temp_written: i64,
    wal_bytes: i64,
}
#[cfg(feature = "testing")]
thread_local! {
    static SEL_IO_WAL: RefCell<SelectionIoWal> = const { RefCell::new(SelectionIoWal {
        shared_hit: 0,
        shared_read: 0,
        shared_dirtied: 0,
        shared_written: 0,
        temp_read: 0,
        temp_written: 0,
        wal_bytes: 0,
    }) };
}
pub(crate) fn claim(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    wait: bool,
) -> Result<bool, SiftError> {
    Ok(host::claim_segment(index, seg_gen, wait)?)
}
pub(crate) fn unclaim(index: *mut sift_abi::HostRel, seg_gen: u64) -> Result<(), SiftError> {
    host::release_segment(index, seg_gen)?;
    Ok(())
}
fn has_segment(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    seg_gen: u64,
    kind: u8,
) -> bool {
    unsafe {
        let mut n: c_int = 0;
        let ptr = pg_dir_segs(snap, &mut n);
        let segs = opt_slice(ptr, n.max(0) as usize);
        segs.iter().any(|s| s.seg_gen == seg_gen && s.kind == kind)
    }
}
fn still_there(index: *mut sift_abi::HostRel, seg_gen: u64, kind: u8) -> Result<bool, SiftError> {
    let r = maintenance::read_dir(index)?;
    let found = has_segment(r.snap, seg_gen, kind);
    maintenance::free_dir(r.snap)?;
    Ok(found)
}
fn pack_doc_into(d: &CSiftWbufDoc, seq: u32, with_terms: bool, out: &mut Vec<u8>) {
    unsafe {
        out.clear();
        let nterms = if with_terms { d.nterms as usize } else { 0 };
        let with_pos = with_terms && d.has_pos;
        let blk = (u32::from(d.tid.bi_hi) << 16) | u32::from(d.tid.bi_lo);
        let key = (u64::from(blk) << 16) | u64::from(d.tid.ip_posid);
        let (hs, ts, ls) = (
            opt_slice(d.hash, nterms),
            opt_slice(d.tf, nterms),
            opt_slice(d.len, nterms),
        );
        let tbytes: usize = ls.iter().map(|&l| usize::from(l)).sum();
        let pl_opt = with_pos.then(|| opt_slice(d.poslen, nterms));
        let pbytes: usize = pl_opt
            .map(|pl| pl.iter().map(|&p| usize::from(p)).sum())
            .unwrap_or(0);
        let (tb, pb) = (opt_slice(d.terms, tbytes), opt_slice(d.pos, pbytes));
        pack_sorted_doc_payload(PackSortedDocPayloadArgs {
            key,
            seq,
            dl: d.dl,
            hashes: hs,
            tfs: ts,
            lens: ls,
            terms_bytes: tb,
            poslens: pl_opt,
            pos_bytes: pb,
            dst: out,
        });
    }
}
fn sort_docs(
    index: *mut sift_abi::HostRel,
    seg: &SiftSegEntry,
    with_terms: bool,
) -> Result<(*mut sift_abi::handles::Tuplesortstate, bool), SiftError> {
    let mcxt = unsafe { pg_mcxt_current() };
    let r = wbuf_open(index, seg, mcxt, None, ptr::null_mut())?;
    let sort = maintenance::begin_sort()?;
    let mut doc = CSiftWbufDoc::zero();
    let mut seq = 0u32;
    let mut pos_ok = seg.format >= SIFT_WBUF_FORMAT_POS as u8;
    let mut packed = Vec::with_capacity(1024);
    let loop_res = (|| -> Result<(), SiftError> {
        let rr = unsafe { &mut *r };
        while wbuf_next(rr, &mut doc)? {
            if !doc.deleted {
                pos_ok &= doc.has_pos;
                pack_doc_into(&doc, seq, with_terms, &mut packed);
                seq += 1;
                hook_dispatch::sort_put(
                    sort,
                    packed.as_ptr().cast_mut().cast(),
                    packed.len() as u64,
                )?;
            }
        }
        Ok(())
    })();
    unsafe { wbuf_close(r) };
    loop_res?;
    maintenance::perform_sort(sort)?;
    Ok((sort, pos_ok))
}
pub(crate) fn promote_one_cb(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    sealed: &SiftSegEntry,
) -> Result<(), SiftError> {
    let beg =
        sql_workers::begin_promotion(index, wt, core::ptr::from_ref(sealed).cast_mut().cast())?;
    let cx = beg.context;
    let old = beg.previous;
    let mt = beg.tracker;
    let pages = beg.pages;
    let npages = beg.count;
    let start = beg.start;
    let wbuf_bytes = beg.bytes;
    let use_wbuf_pos = sealed.format >= SIFT_WBUF_FORMAT_POS as u8
        && beg.positions
        && (beg.temp_limit < 0 || wbuf_bytes.saturating_mul(2) <= beg.budget / 2);
    let inner = (|| -> Result<(), SiftError> {
        let (sort, dt, wbuf_pos) = if use_wbuf_pos {
            let (s, pok) = sort_docs(index, sealed, true)?;
            let dt = maintenance::open_docs(index, true, !pok)?;
            (s, dt, pok)
        } else {
            let dt = maintenance::open_docs(index, true, true)?;
            let (s, _) = sort_docs(index, sealed, dt.is_null())?;
            (s, dt, false)
        };
        maintenance::finish_promotion(maintenance::FinishPromotionArgs {
            index,
            writer: wt,
            sort,
            docs: dt,
            tracker: mt,
            pages,
            sealed: core::ptr::from_ref(sealed).cast_mut().cast(),
            count: npages,
            start,
            positions: wbuf_pos,
        })?;
        Ok(())
    })();
    unsafe {
        pg_mcxt_switch(old.cast());
        pg_mcxt_delete(cx);
    }
    inner
}
pub(crate) fn promote_next(
    index: *mut sift_abi::HostRel,
    propagate: bool,
    busy: &mut u64,
) -> Result<i32, SiftError> {
    if maintenance::writers_busy(index)? {
        return Ok(SIFT_STEP_IDLE);
    }
    let dr = maintenance::read_dir(index)?;
    let snap = dr.snap;
    let mut n: c_int = 0;
    let segs = unsafe { opt_slice(pg_dir_segs(snap, &mut n), n.max(0) as usize) }.to_vec();
    let mut r = SIFT_STEP_IDLE;
    let res = (|| -> Result<(), SiftError> {
        for s in segs {
            if r != SIFT_STEP_IDLE {
                break;
            }
            if s.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            if !claim(index, s.seg_gen, false)? {
                *busy = s.seg_gen;
            } else {
                let step_res = (|| -> Result<i32, SiftError> {
                    if still_there(index, s.seg_gen, SIFT_SEG_WBUF_SEALED)? {
                        let cb = super::exports::bm25_promote_one_cb as *mut u8;
                        let mut rethrow = ptr::null_mut();
                        let sr = run_step(
                            index,
                            propagate,
                            cb.cast(),
                            (&raw const s).cast_mut().cast(),
                            &mut rethrow,
                        )?;
                        if !rethrow.is_null() {
                            maintenance::rethrow(rethrow)?;
                        }
                        return Ok(sr);
                    }
                    Ok(SIFT_STEP_IDLE)
                })();
                let _ = unclaim(index, s.seg_gen);
                r = step_res?;
            }
        }
        Ok(())
    })();
    let _ = maintenance::free_dir(snap);
    res?;
    Ok(r)
}
/* ---- Tiered merge selection & execution ---- */
pub(crate) struct MergeSel {
    selection: *mut sift_abi::HostMemCtx,
    n: usize,
    cut: bool,
    seg: Vec<SiftSegEntry>,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    queue: *mut c_void,
    busy: u64,
}
fn forget_selection(sel: &mut MergeSel) -> Result<(), SiftError> {
    if !sel.queue.is_null() {
        maintenance::reset_queue(sel.queue.cast())?;
    }
    if !sel.snap.is_null() {
        maintenance::free_dir(sel.snap)?;
        sel.snap = ptr::null_mut();
    }
    sel.n = 0;
    sel.cut = false;
    sel.seg.clear();
    sel.busy = 0;
    Ok(())
}
fn calc_merge_hard_cap(index: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let r = host::merge_limits(index)?;
    let f21 = r.wide;
    let bmax = pg_blob_max(f21);
    let dmax = pg_dict_max(f21);
    Ok(merge_hard_cap(
        f21,
        r.max_bytes,
        MERGE_MAX_BYTES,
        MERGE_MAX_BYTES_F21,
        bmax,
        dmax,
        r.temp_limit,
    ))
}
pub(crate) fn report_exhaustion(index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    let dr = maintenance::read_dir(index)?;
    let snap = dr.snap;
    let hard = calc_merge_hard_cap(index)?;
    let irred = unsafe { crate::caches_api::sift_merge_irreducible(snap, hard) };
    let mut nsegs: c_int = 0;
    let _ = unsafe { pg_dir_segs(snap, &mut nsegs) };
    maintenance::free_dir(snap)?;
    if irred > 0 {
        maintenance::exhausted(index, hard, i64::from(irred), i64::from(nsegs))?;
    }
    Ok(())
}
fn pick_merge(
    index: *mut sift_abi::HostRel,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    force: bool,
    goal: i32,
    sel: &mut MergeSel,
) -> Result<usize, SiftError> {
    let opts = host::merge_options(index, i64::from(goal));
    let wb_limit = opts.buffer_limit;
    let fanin = opts.fanin as i32;
    let dead_pct = opts.rewrite_pct as i32;
    let vac_segs = opts.vacuum_segments as i32;
    let soft = opts.budget;
    let lim_inputs = opts.input_limit as i32;
    let hard = calc_merge_hard_cap(index)?;
    let counted = goal != SIFT_GOAL_ANY && !force;
    let vacuum = counted && goal == SIFT_GOAL_VACUUM;
    let mut nsegs: c_int = 0;
    let segs_slice = unsafe { opt_slice(pg_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) };
    let nimm = segs_slice
        .iter()
        .filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
        .count() as i32;
    let mut excess = nimm - vac_segs;
    if counted {
        excess -= unsafe { crate::caches_api::sift_merge_irreducible(snap, hard) };
    }
    sel.seg.clear();
    let mut n = 0usize;
    if vacuum && excess > 0 {
        let items: Vec<SmallestSeg> = segs_slice
            .iter()
            .enumerate()
            .filter(|(_, s)| s.kind == SIFT_SEG_IMMUTABLE)
            .map(|(i, s)| SmallestSeg {
                orig_idx: i,
                bytes: s.bytes,
                ndocs: s.ndocs,
                dirty: (s.flags & 0x0001) != 0,
            })
            .collect();
        let chosen = pick_smallest_tier_segs(
            items,
            (fanin.max(0) as usize).min(MAX_MERGE_FANIN),
            fanin,
            vac_segs.max(0),
            hard,
        );
        for idx in chosen {
            sel.seg.push(segs_slice[idx]);
        }
        n = sel.seg.len();
    }
    if n == 0 {
        sel.seg
            .resize(segs_slice.len().max(1), SiftSegEntry::default());
        let dead_only = counted && (vacuum || excess <= 0);
        let picked = maintenance::pick_merge(maintenance::PickMergeArgs {
            index,
            snap,
            queue: sel.queue,
            output: sel.seg.as_mut_ptr().cast(),
            base: wb_limit * 1024,
            max_bytes: hard,
            fanin: i64::from(fanin),
            dead_pct: i64::from(dead_pct),
            force,
            dead: dead_only,
            ratio: counted,
        })?;
        n = picked.max(0) as usize;
        sel.seg.truncate(n);
    }
    let sizes: Vec<u64> = sel.seg.iter().map(|s| s.bytes).collect();
    let m = pick_merge_byte_cap(&sizes, MAX_MERGE_FANIN, hard, soft);
    let mut k = if m == 0 {
        0
    } else {
        merge_admission(&sel.seg[..m])?.0
    };
    if !force && !vacuum && n > 1 {
        k = host::merge_bound(i64::from(fanin), i64::from(k)) as i32;
    } else {
        k = k.min(lim_inputs);
    }
    if k < (n.min(2) as i32) && k == lim_inputs {
        maintenance::no_merge()?;
    }
    if vacuum && k > 1 {
        k = vacuum_round(n as i32, k);
    }
    let ku = k.max(0) as usize;
    sel.cut = ku < n;
    Ok(if ku < n.min(2) { 0 } else { ku })
}
pub(crate) fn merge_segments_cb(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    sel_ptr: *mut MergeSel,
) -> Result<(), SiftError> {
    let sel = unsafe { &mut *sel_ptr };
    let ins = &sel.seg[..sel.n];
    let has_unpositioned = ins.iter().any(|s| (s.flags & SIFT_SEG_POSITIONS) == 0);
    let beg = sql_workers::begin_merge(
        index,
        wt,
        ins.as_ptr().cast_mut().cast(),
        ins.len() as i64,
        has_unpositioned,
    )?;
    let cx = beg.context;
    let old = beg.previous;
    let mt = beg.tracker;
    let mi = beg.inputs;
    let dt = beg.docs;
    let start = beg.start;
    let rf = CSiftScoreRef {
        k1: beg.k1 as f32,
        b: beg.b as f32,
        avgdl: 0.0,
        avgdl_ref: [0.0; 14],
    };
    let mut neu = SiftSegEntry::default();
    let inner = (|| -> Result<(), SiftError> {
        let written = if dt.is_null() {
            merge_ranges(index, wt, ins, &raw const rf, &raw mut neu)? > 0
        } else {
            maintenance::heal(maintenance::HealArgs {
                index,
                writer: wt,
                entries: ins.as_ptr().cast_mut().cast(),
                docs: dt,
                score: cx,
                output: (&raw const rf).cast_mut().cast(),
                context: (&raw mut neu).cast(),
                count: ins.len() as i64,
            })?
        };
        maintenance::finish_merge(maintenance::FinishMergeArgs {
            index: index,
            writer: wt,
            tracker: mt,
            inputs: mi.cast(),
            output: if written {
                (&raw const neu).cast_mut().cast()
            } else {
                ptr::null_mut()
            },
            bytes: if written { neu.ndocs } else { 0 },
            count: ins.len() as i64,
            start: start,
        })?;
        #[cfg(feature = "testing")]
        crate::dispatch::stats::update_merge_work(|m| {
            m.publications += 1;
            m.max_inputs = m.max_inputs.max(ins.len() as i64);
        });
        if !sel.selection.is_null() {
            unsafe {
                crate::caches_api::sift_merge_replace(
                    sel.queue.cast(),
                    sel.snap.cast(),
                    ins.len() as c_int,
                    if written { &raw const neu } else { ptr::null() },
                );
            }
            host::advance_version(sel.snap);
        }
        Ok(())
    })();
    unsafe {
        pg_mcxt_switch(old.cast());
        pg_mcxt_delete(cx);
    }
    inner
}
fn claim_all(index: *mut sift_abi::HostRel, sel: &mut MergeSel) -> Result<bool, SiftError> {
    host::visit_merge_phase(true);
    for i in 0..sel.n {
        let g = sel.seg[i].seg_gen;
        if !claim(index, g, false)? {
            if sel.busy == 0 {
                sel.busy = g;
            }
            for j in 0..i {
                let _ = unclaim(index, sel.seg[j].seg_gen);
            }
            maintenance::exclude(sel.queue.cast(), sel.snap, g, i as i64)?;
            return Ok(false);
        }
    }
    Ok(true)
}
fn all_there(index: *mut sift_abi::HostRel, sel: &MergeSel) -> Result<bool, SiftError> {
    let r = maintenance::read_dir(index)?;
    let snap = r.snap;
    let mut all = sel.selection.is_null()
        || unsafe {
            crate::dispatch::io::pg_dir_version(snap.cast())
                == crate::dispatch::io::pg_dir_version(sel.snap.cast())
        };
    for i in 0..sel.n {
        all &= has_segment(snap, sel.seg[i].seg_gen, SIFT_SEG_IMMUTABLE);
    }
    maintenance::free_dir(snap)?;
    Ok(all)
}
fn merge_once(
    index: *mut sift_abi::HostRel,
    force: bool,
    goal: i32,
    propagate: bool,
    sel: &mut MergeSel,
) -> Result<i32, SiftError> {
    loop {
        let parent = unsafe { pg_mcxt_current() };
        #[cfg(feature = "testing")]
        let io_before = host::io_usage(core::ptr::null_mut());
        unsafe { host_status!(pg_check_interrupts) }?;
        if !sel.selection.is_null() {
            unsafe { pg_mcxt_switch(sel.selection) };
        }
        if !sel.snap.is_null() {
            let cur_ver = maintenance::version(index)? as u32;
            let snap_ver = unsafe { crate::dispatch::io::pg_dir_version(sel.snap.cast()) };
            if cur_ver != snap_ver {
                forget_selection(sel)?;
            }
        }
        if sel.snap.is_null() {
            sel.snap = maintenance::read_dir(index)?.snap;
            #[cfg(feature = "testing")]
            crate::dispatch::stats::update_merge_work(|m| m.loads += 1);
        }
        let pick_res = pick_merge(index, sel.snap, force, goal, sel);
        #[cfg(feature = "testing")]
        if !sel.selection.is_null() {
            let io_after = host::io_usage(sel.selection);
            crate::dispatch::stats::update_merge_work(|m| {
                m.workspace = m.workspace.max(io_after.allocated);
            });
            SEL_IO_WAL.with(|s| {
                let mut st = s.borrow_mut();
                st.shared_hit += io_after.hits - io_before.hits;
                st.shared_read += io_after.reads - io_before.reads;
                st.shared_dirtied += io_after.dirtied - io_before.dirtied;
                st.shared_written += io_after.written - io_before.written;
                st.temp_read += io_after.temp_reads - io_before.temp_reads;
                st.temp_written += (io_after.temp_writes as i64) - (io_before.temp_writes as i64);
                st.wal_bytes += (io_after.wal as i64) - (io_before.wal as i64);
            });
        }
        unsafe { pg_mcxt_switch(parent) };
        sel.n = pick_res?;
        if sel.n == 0 {
            if sel.busy == 0 {
                let hard = calc_merge_hard_cap(index)?;
                hook_dispatch::report_exhaustion(index, sel.snap, sel.queue, hard)?;
            }
            return Ok(SIFT_STEP_IDLE);
        }
        if !claim_all(index, sel)? {
            continue;
        }
        #[cfg(feature = "testing")]
        crate::dispatch::stats::update_merge_work(|m| m.rechecks += 1);
        let step_res = (|| -> Result<i32, SiftError> {
            if all_there(index, sel)? {
                let cb = super::exports::bm25_merge_segments_cb as *mut u8;
                let mut rethrow = ptr::null_mut();
                let sr = run_step(
                    index,
                    propagate,
                    cb.cast(),
                    core::ptr::from_mut(sel).cast(),
                    &mut rethrow,
                )?;
                if !rethrow.is_null() {
                    maintenance::rethrow(rethrow)?;
                }
                return Ok(sr);
            }
            Ok(SIFT_STEP_IDLE)
        })();
        if let Ok(SIFT_STEP_DONE) = step_res {
            #[cfg(feature = "testing")]
            crate::dispatch::stats::update_merge_work(|m| m.recycles += 1);
            maintenance::recycle(index)?;
        }
        for i in 0..sel.n {
            let _ = unclaim(index, sel.seg[i].seg_gen);
        }
        let r = step_res?;
        if r != SIFT_STEP_IDLE {
            return Ok(r);
        }
        forget_selection(sel)?;
    }
}
pub(crate) fn merge_locked(
    index: *mut sift_abi::HostRel,
    mut force: bool,
) -> Result<i32, SiftError> {
    host::visit_merge_phase(false);
    let init = maintenance::selection(true)?;
    let cx = init.context;
    let queue = init.queue;
    let mut sel = MergeSel {
        selection: cx,
        n: 0,
        cut: false,
        seg: Vec::new(),
        snap: ptr::null_mut(),
        queue,
        busy: 0,
    };
    let mut n = 0i32;
    let res = (|| -> Result<i32, SiftError> {
        while merge_once(index, force, SIFT_GOAL_ANY, true, &mut sel)? == SIFT_STEP_DONE {
            if !force || n == 0 {
                n += 1;
            }
            force = force && sel.cut;
            if sel.busy != 0 {
                forget_selection(&mut sel)?;
            }
        }
        Ok(n)
    })();
    unsafe {
        pg_mcxt_delete(cx);
        pg_pfree(queue);
    }
    res
}
pub(crate) fn merge_next(
    index: *mut sift_abi::HostRel,
    force: bool,
    goal: i32,
    propagate: bool,
    busy: &mut u64,
) -> Result<i32, SiftError> {
    let init = maintenance::selection(false)?;
    let cx = init.context;
    let queue = if goal == SIFT_GOAL_VACUUM {
        ptr::null_mut()
    } else {
        init.queue
    };
    let old = unsafe { pg_mcxt_switch(cx) };
    let mut sel = MergeSel {
        selection: ptr::null_mut(),
        n: 0,
        cut: false,
        seg: Vec::new(),
        snap: ptr::null_mut(),
        queue,
        busy: 0,
    };
    let res = (|| -> Result<i32, SiftError> {
        let mut r = SIFT_STEP_IDLE;
        loop {
            let step = merge_once(index, force, goal, propagate, &mut sel)?;
            if r == SIFT_STEP_IDLE {
                r = step;
            }
            if step == SIFT_STEP_IDLE && sel.busy != 0 {
                *busy = sel.busy;
            }
            let more = force && sel.cut && step == SIFT_STEP_DONE;
            forget_selection(&mut sel)?;
            if !more {
                break;
            }
        }
        Ok(r)
    })();
    unsafe {
        pg_mcxt_switch(old);
        pg_mcxt_delete(cx);
        pg_pfree(init.queue);
    }
    res
}
pub(crate) fn sql_test_merge_work(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        let arg = host::bool_arg(fcinfo);
        let reset = arg;
        let mw = crate::dispatch::stats::snapshot_merge_work(reset);
        let io = SEL_IO_WAL.with(|s| {
            let mut st = s.borrow_mut();
            let cur = *st;
            if reset {
                *st = SelectionIoWal::default();
            }
            cur
        });
        let vals: [i64; 18] = [
            mw.loads,
            mw.visits,
            mw.orderings,
            mw.comparisons,
            mw.additions,
            mw.removals,
            mw.rechecks,
            mw.publications,
            mw.recycles,
            mw.max_inputs,
            mw.workspace,
            io.shared_hit,
            io.shared_read,
            io.shared_dirtied,
            io.shared_written,
            io.temp_read,
            io.temp_written,
            io.wal_bytes,
        ];
        let kinds = [super::COL_I64; 18];
        let uvals: [u64; 18] = vals.map(|v| v as u64);
        let d = super::pg_result_row(fcinfo, &kinds, &uvals, &[false; 18])?;
        unsafe { *out = d };
        Ok(())
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (fcinfo, out);
        Ok(())
    }
}
pub(crate) fn sql_test_merge_claim(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let r = host::open_claim(fcinfo)?;
    let claimed = claim(r.index, r.generation, false)?;
    write_buffer::close_index(r.index, true)?;
    unsafe { *out = u64::from(claimed) };
    Ok(())
}
