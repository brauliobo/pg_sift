//! BM25 segment claims, write-buffer promotion, and tiered merge selection/execution
//! (migrated from `src/host_pg/bm25_step.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::wbuf_pack::{
    SmallestSeg, merge_hard_cap, pack_sorted_doc_payload, pick_merge_byte_cap,
    pick_smallest_tier_segs, vacuum_round,
};
use sift_host::SiftError;

use super::maint::{
    SIFT_GOAL_ANY, SIFT_GOAL_VACUUM, SIFT_STEP_DONE, SIFT_STEP_IDLE, merge_range_workers,
    merge_ranges, run_step,
};
use super::wread::{wbuf_close, wbuf_next, wbuf_open};
use super::{Bm25PgCall, pg_op};
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::opt_slice;
use crate::r3_bm25_ffi::eval_abi::CSiftWbufDoc;
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_blob_max, r3_host_dict_max, r3_host_dir_segs, r3_seg_maint_budget,
};
use crate::r3_bm25_ffi::host_ops::{
    r3_host_check_interrupts, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_switch,
    r3_host_pfree,
};
use crate::r3_bm25_ffi::seg_abi::CSiftScoreRef;

const PG_BLCKSZ_U64: u64 = sift_abi::pg::BLCKSZ as u64;
const SIFT_SEG_WBUF_SEALED: u8 = 3;
const SIFT_WBUF_FORMAT_POS: u8 = 10;
const SIFT_SEG_POSITIONS: u16 = 0x0002;
const MAX_MERGE_FANIN: usize = 256;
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

pub(crate) fn claim(index: *mut c_void, seg_gen: u64, wait: bool) -> Result<bool, SiftError> {
    let r = pg_op(14, 0, |c| {
        c.p[0] = index;
        c.u[0] = seg_gen;
        c.b[0] = wait;
    })?;
    Ok(r.b[0])
}

pub(crate) fn unclaim(index: *mut c_void, seg_gen: u64) -> Result<(), SiftError> {
    let _ = pg_op(14, 1, |c| {
        c.p[0] = index;
        c.u[0] = seg_gen;
    })?;
    Ok(())
}

fn has_segment(snap: *const c_void, seg_gen: u64, kind: u8) -> bool {
    let mut n: c_int = 0;
    let ptr = unsafe { r3_host_dir_segs(snap, &mut n) };
    let segs = unsafe { opt_slice(ptr, n.max(0) as usize) };
    segs.iter().any(|s| s.seg_gen == seg_gen && s.kind == kind)
}

fn still_there(index: *mut c_void, seg_gen: u64, kind: u8) -> Result<bool, SiftError> {
    let r = pg_op(10, 1, |c| c.p[0] = index)?;
    let found = has_segment(r.p[1], seg_gen, kind);
    let _ = pg_op(10, 2, |c| c.p[0] = r.p[1])?;
    Ok(found)
}

fn pack_doc_into(d: &CSiftWbufDoc, seq: u32, with_terms: bool, out: &mut Vec<u8>) {
    out.clear();
    let nterms = if with_terms { d.nterms as usize } else { 0 };
    let with_pos = with_terms && d.has_pos;
    let blk = (u32::from(d.tid.bi_hi) << 16) | u32::from(d.tid.bi_lo);
    let key = (u64::from(blk) << 16) | u64::from(d.tid.ip_posid);
    let hs = unsafe { opt_slice(d.hash, nterms) };
    let ts = unsafe { opt_slice(d.tf, nterms) };
    let ls = unsafe { opt_slice(d.len, nterms) };
    let tbytes: usize = ls.iter().map(|&l| usize::from(l)).sum();
    let pl_opt = with_pos.then(|| unsafe { opt_slice(d.poslen, nterms) });
    let pbytes: usize = pl_opt
        .map(|pl| pl.iter().map(|&p| usize::from(p)).sum())
        .unwrap_or(0);
    let tb = unsafe { opt_slice(d.terms, tbytes) };
    let pb = unsafe { opt_slice(d.pos, pbytes) };
    pack_sorted_doc_payload(key, seq, d.dl, hs, ts, ls, tb, pl_opt, pb, out);
}

fn sort_docs(
    index: *mut c_void,
    seg: &SiftSegEntry,
    with_terms: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    let mcxt = unsafe { r3_host_mcxt_current() };
    let r = wbuf_open(index, seg, mcxt, None, ptr::null_mut())?;
    let sort = pg_op(14, 2, |_| {})?.p[0];
    let mut doc = CSiftWbufDoc::zeroed();
    let mut seq = 0u32;
    let mut pos_ok = seg.format >= SIFT_WBUF_FORMAT_POS;
    let mut packed = Vec::with_capacity(1024);
    let loop_res = (|| -> Result<(), SiftError> {
        let rr = unsafe { &mut *r };
        while wbuf_next(rr, &mut doc)? {
            if !doc.deleted {
                pos_ok &= doc.has_pos;
                pack_doc_into(&doc, seq, with_terms, &mut packed);
                seq += 1;
                let _ = pg_op(14, 3, |c| {
                    c.p[0] = sort;
                    c.p[1] = packed.as_ptr().cast_mut().cast();
                    c.u[0] = packed.len() as u64;
                })?;
            }
        }
        Ok(())
    })();
    unsafe { wbuf_close(r) };
    loop_res?;
    let _ = pg_op(14, 4, |c| c.p[0] = sort)?;
    Ok((sort, pos_ok))
}

pub(crate) fn promote_one_cb(
    index: *mut c_void,
    wt: *mut c_void,
    sealed: &SiftSegEntry,
) -> Result<(), SiftError> {
    let beg = pg_op(14, 5, |c| {
        c.p[0] = index;
        c.p[1] = wt;
        c.p[2] = (sealed as *const SiftSegEntry).cast_mut().cast();
    })?;
    let cx = beg.p[3];
    let old = beg.p[4];
    let mt = beg.p[5];
    let pages = beg.p[6];
    let npages = beg.i[1];
    let start = beg.i[2];
    let wbuf_bytes = beg.u[0];
    let use_wbuf_pos = sealed.format >= SIFT_WBUF_FORMAT_POS
        && beg.b[0]
        && (beg.i[3] < 0 || wbuf_bytes.saturating_mul(2) <= beg.u[1] / 2);
    let inner = (|| -> Result<(), SiftError> {
        let (sort, dt, wbuf_pos) = if use_wbuf_pos {
            let (s, pok) = sort_docs(index, sealed, true)?;
            let dt = pg_op(14, 6, |c| {
                c.p[0] = index;
                c.b[0] = true;
                c.b[1] = !pok;
            })?
            .p[1];
            (s, dt, pok)
        } else {
            let dt = pg_op(14, 6, |c| {
                c.p[0] = index;
                c.b[0] = true;
                c.b[1] = true;
            })?
            .p[1];
            let (s, _) = sort_docs(index, sealed, dt.is_null())?;
            (s, dt, false)
        };
        let _ = pg_op(14, 7, |c| {
            c.p[0] = index;
            c.p[1] = wt;
            c.p[2] = sort;
            c.p[3] = dt;
            c.p[4] = mt;
            c.p[5] = pages;
            c.p[6] = (sealed as *const SiftSegEntry).cast_mut().cast();
            c.b[0] = wbuf_pos;
            c.i[1] = npages;
            c.i[2] = start;
        })?;
        Ok(())
    })();
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cx);
    }
    inner
}

pub(crate) fn promote_next(
    index: *mut c_void,
    propagate: bool,
    busy: &mut u64,
) -> Result<i32, SiftError> {
    if pg_op(14, 8, |c| c.p[0] = index)?.b[0] {
        return Ok(SIFT_STEP_IDLE);
    }
    let dr = pg_op(10, 1, |c| c.p[0] = index)?;
    let snap = dr.p[1];
    let mut n: c_int = 0;
    let segs = unsafe { opt_slice(r3_host_dir_segs(snap, &mut n), n.max(0) as usize) }.to_vec();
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
                        let cb = super::exports::bm25_promote_one_cb as *mut c_void;
                        let mut rethrow = ptr::null_mut();
                        let sr = run_step(
                            index,
                            propagate,
                            cb,
                            (&raw const s).cast_mut().cast(),
                            &mut rethrow,
                        )?;
                        if !rethrow.is_null() {
                            let _ = pg_op(12, 7, |c| c.p[0] = rethrow)?;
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
    let _ = pg_op(10, 2, |c| c.p[0] = snap);
    res?;
    Ok(r)
}

/* ---- Tiered merge selection & execution ---- */

struct MergeSel {
    selection: *mut c_void,
    n: usize,
    nworkers: i32,
    stream: bool,
    cut: bool,
    seg: Vec<SiftSegEntry>,
    snap: *mut c_void,
    queue: *mut c_void,
    busy: u64,
}

fn forget_selection(sel: &mut MergeSel) -> Result<(), SiftError> {
    if !sel.queue.is_null() {
        let _ = pg_op(15, 0, |c| c.p[0] = sel.queue)?;
    }
    if !sel.snap.is_null() {
        let _ = pg_op(10, 2, |c| c.p[0] = sel.snap)?;
        sel.snap = ptr::null_mut();
    }
    sel.n = 0;
    sel.nworkers = 0;
    sel.stream = false;
    sel.cut = false;
    sel.seg.clear();
    sel.busy = 0;
    Ok(())
}

fn calc_merge_hard_cap(index: *mut c_void) -> Result<u64, SiftError> {
    let r = pg_op(15, 1, |c| c.p[0] = index)?;
    let f21 = r.b[0];
    let bmax = unsafe { r3_host_blob_max(f21) };
    let dmax = unsafe { r3_host_dict_max(f21) };
    Ok(merge_hard_cap(
        f21,
        r.u[0],
        MERGE_MAX_BYTES,
        MERGE_MAX_BYTES_F21,
        bmax,
        dmax,
        r.i[1],
    ))
}

pub(crate) fn report_exhaustion(index: *mut c_void) -> Result<(), SiftError> {
    let dr = pg_op(10, 1, |c| c.p[0] = index)?;
    let snap = dr.p[1];
    let hard = calc_merge_hard_cap(index)?;
    let irred = unsafe { crate::flip1_bm25::caches_api::sift_merge_irreducible(snap, hard) };
    let mut nsegs: c_int = 0;
    let _ = unsafe { r3_host_dir_segs(snap, &mut nsegs) };
    let _ = pg_op(10, 2, |c| c.p[0] = snap)?;
    if irred > 0 {
        let _ = pg_op(15, 2, |c| {
            c.p[0] = index;
            c.i[1] = i64::from(irred);
            c.i[2] = i64::from(nsegs);
            c.u[0] = hard;
        })?;
    }
    Ok(())
}

fn pick_merge(
    index: *mut c_void,
    snap: *const c_void,
    force: bool,
    goal: i32,
    sel: &mut MergeSel,
) -> Result<usize, SiftError> {
    let opts = pg_op(15, 3, |c| {
        c.p[0] = index;
        c.i[1] = i64::from(goal);
    })?;
    let wb_limit = opts.u[0];
    let fanin = opts.i[1] as i32;
    let dead_pct = opts.i[2] as i32;
    let vac_segs = opts.i[3] as i32;
    let soft = opts.u[1];
    let lim_inputs = opts.i[4] as i32;
    let hard = calc_merge_hard_cap(index)?;
    let counted = goal != SIFT_GOAL_ANY && !force;
    let vacuum = counted && goal == SIFT_GOAL_VACUUM;
    let mut nsegs: c_int = 0;
    let segs_slice =
        unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) };
    let nimm = segs_slice
        .iter()
        .filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
        .count() as i32;
    let mut excess = nimm - vac_segs;
    if counted {
        excess -= unsafe { crate::flip1_bm25::caches_api::sift_merge_irreducible(snap, hard) };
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
        let picked = pg_op(15, 4, |c| {
            c.p[0] = index;
            c.p[1] = snap.cast_mut();
            c.p[2] = sel.queue;
            c.p[3] = sel.seg.as_mut_ptr().cast();
            c.u[0] = wb_limit * 1024;
            c.i[1] = i64::from(fanin);
            c.i[2] = i64::from(dead_pct);
            c.u[1] = hard;
            c.b[0] = force;
            c.b[1] = dead_only;
            c.b[2] = counted;
        })?;
        n = picked.i[3].max(0) as usize;
        sel.seg.truncate(n);
    }
    let sizes: Vec<u64> = sel.seg.iter().map(|s| s.bytes).collect();
    let m = pick_merge_byte_cap(&sizes, MAX_MERGE_FANIN, hard, soft);
    sel.nworkers = 0;
    sel.stream = false;
    let mut k = 0i32;
    if m > 0 {
        let nw = merge_range_workers()?;
        let adm = pg_op(13, 5, |c| {
            c.p[0] = sel.seg.as_ptr().cast_mut().cast();
            c.i[1] = m as i64;
            c.i[2] = i64::from(nw);
        })?;
        sel.nworkers = adm.i[2] as i32;
        sel.stream = adm.b[0];
        k = adm.i[3] as i32;
    }
    if !force && !vacuum && n > 1 {
        k = pg_op(15, 5, |c| {
            c.i[1] = i64::from(fanin);
            c.i[2] = i64::from(k);
        })?
        .i[3] as i32;
    } else {
        k = k.min(lim_inputs);
    }
    if k < (n.min(2) as i32) && k == lim_inputs {
        let _ = pg_op(15, 6, |_| {})?;
    }
    if vacuum && k > 1 {
        k = vacuum_round(n as i32, k);
    }
    let ku = k.max(0) as usize;
    sel.cut = ku < n;
    Ok(if ku < n.min(2) { 0 } else { ku })
}

pub(crate) fn merge_segments_cb(
    index: *mut c_void,
    wt: *mut c_void,
    sel_ptr: *mut c_void,
) -> Result<(), SiftError> {
    let sel = unsafe { &mut *sel_ptr.cast::<MergeSel>() };
    let ins = &sel.seg[..sel.n];
    let has_unpositioned = ins.iter().any(|s| (s.flags & SIFT_SEG_POSITIONS) == 0);
    let beg = pg_op(15, 7, |c| {
        c.p[0] = index;
        c.p[1] = wt;
        c.p[2] = ins.as_ptr().cast_mut().cast();
        c.i[1] = ins.len() as i64;
        c.b[0] = has_unpositioned;
    })?;
    let cx = beg.p[3];
    let old = beg.p[4];
    let mt = beg.p[5];
    let mi = beg.p[6];
    let dt = beg.p[7];
    let start = beg.i[2];
    let rf = CSiftScoreRef {
        k1: beg.f[0] as f32,
        b: beg.f[1] as f32,
        avgdl: 0.0,
        avgdl_ref: [0.0; 14],
    };
    let mut neu = SiftSegEntry::default();
    let inner = (|| -> Result<(), SiftError> {
        let written = if dt.is_null() {
            merge_ranges(index, wt, ins, &raw const rf, &raw mut neu)? > 0
        } else {
            pg_op(15, 8, |c| {
                c.p[0] = index;
                c.p[1] = wt;
                c.p[2] = ins.as_ptr().cast_mut().cast();
                c.i[1] = ins.len() as i64;
                c.p[3] = dt;
                c.p[4] = cx;
                c.p[5] = (&raw const rf).cast_mut().cast();
                c.p[6] = (&raw mut neu).cast();
            })?
            .b[0]
        };
        let _ = pg_op(15, 9, |c| {
            c.p[0] = index;
            c.p[1] = wt;
            c.p[2] = mt;
            c.p[3] = mi;
            c.p[4] = if written {
                (&raw const neu).cast_mut().cast()
            } else {
                ptr::null_mut()
            };
            c.i[1] = ins.len() as i64;
            c.i[2] = start;
            c.u[0] = if written { neu.ndocs } else { 0 };
        })?;
        #[cfg(feature = "testing")]
        crate::r3_bm25_ffi::host_ops::stats::update_merge_work(|m| {
            m.publications += 1;
            m.max_inputs = m.max_inputs.max(ins.len() as i64);
        });
        if !sel.selection.is_null() {
            unsafe {
                crate::flip1_bm25::caches_api::sift_merge_replace(
                    sel.queue.cast(),
                    sel.snap,
                    ins.len() as c_int,
                    if written { &raw const neu } else { ptr::null() },
                );
            }
            let _ = pg_op(15, 10, |c| c.p[0] = sel.snap)?;
        }
        Ok(())
    })();
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cx);
    }
    inner
}

fn claim_all(index: *mut c_void, sel: &mut MergeSel) -> Result<bool, SiftError> {
    let _ = pg_op(15, 11, |c| c.i[1] = 0)?;
    for i in 0..sel.n {
        let g = sel.seg[i].seg_gen;
        if !claim(index, g, false)? {
            if sel.busy == 0 {
                sel.busy = g;
            }
            for j in 0..i {
                let _ = unclaim(index, sel.seg[j].seg_gen);
            }
            let _ = pg_op(15, 12, |c| {
                c.p[0] = sel.queue;
                c.p[1] = sel.snap;
                c.i[1] = i as i64;
                c.u[0] = g;
            })?;
            return Ok(false);
        }
    }
    Ok(true)
}

fn all_there(index: *mut c_void, sel: &MergeSel) -> Result<bool, SiftError> {
    let r = pg_op(10, 1, |c| c.p[0] = index)?;
    let snap = r.p[1];
    let mut all = sel.selection.is_null()
        || unsafe {
            crate::r3_bm25_ffi::host_ops::io_ops::r3_host_dir_version(snap)
                == crate::r3_bm25_ffi::host_ops::io_ops::r3_host_dir_version(sel.snap)
        };
    for i in 0..sel.n {
        all &= has_segment(snap, sel.seg[i].seg_gen, SIFT_SEG_IMMUTABLE);
    }
    let _ = pg_op(10, 2, |c| c.p[0] = snap)?;
    Ok(all)
}

fn merge_once(
    index: *mut c_void,
    force: bool,
    goal: i32,
    propagate: bool,
    sel: &mut MergeSel,
) -> Result<i32, SiftError> {
    loop {
        let parent = unsafe { r3_host_mcxt_current() };
        #[cfg(feature = "testing")]
        let io_before = pg_op(16, 0, |_| {})?;
        crate::guard::host_try(|eb| unsafe { r3_host_check_interrupts(eb) })?;
        if !sel.selection.is_null() {
            unsafe { r3_host_mcxt_switch(sel.selection) };
        }
        if !sel.snap.is_null() {
            let cur_ver = pg_op(16, 1, |c| c.p[0] = index)?.u[0] as u32;
            let snap_ver =
                unsafe { crate::r3_bm25_ffi::host_ops::io_ops::r3_host_dir_version(sel.snap) };
            if cur_ver != snap_ver {
                forget_selection(sel)?;
            }
        }
        if sel.snap.is_null() {
            sel.snap = pg_op(10, 1, |c| c.p[0] = index)?.p[1];
            #[cfg(feature = "testing")]
            crate::r3_bm25_ffi::host_ops::stats::update_merge_work(|m| m.loads += 1);
        }
        let pick_res = pick_merge(index, sel.snap, force, goal, sel);
        #[cfg(feature = "testing")]
        if !sel.selection.is_null() {
            let io_after = pg_op(16, 2, |c| c.p[0] = sel.selection)?;
            crate::r3_bm25_ffi::host_ops::stats::update_merge_work(|m| {
                m.workspace = m.workspace.max(io_after.i[6]);
            });
            SEL_IO_WAL.with(|s| {
                let mut st = s.borrow_mut();
                st.shared_hit += io_after.i[1] - io_before.i[1];
                st.shared_read += io_after.i[2] - io_before.i[2];
                st.shared_dirtied += io_after.i[3] - io_before.i[3];
                st.shared_written += io_after.i[4] - io_before.i[4];
                st.temp_read += io_after.i[5] - io_before.i[5];
                st.temp_written += (io_after.u[0] as i64) - (io_before.u[0] as i64);
                st.wal_bytes += (io_after.u[1] as i64) - (io_before.u[1] as i64);
            });
        }
        unsafe { r3_host_mcxt_switch(parent) };
        sel.n = pick_res?;
        if sel.n == 0 {
            if sel.busy == 0 {
                let hard = calc_merge_hard_cap(index)?;
                let _ = pg_op(16, 3, |c| {
                    c.p[0] = index;
                    c.p[1] = sel.snap;
                    c.p[2] = sel.queue;
                    c.u[0] = hard;
                })?;
            }
            return Ok(SIFT_STEP_IDLE);
        }
        if !claim_all(index, sel)? {
            continue;
        }
        #[cfg(feature = "testing")]
        crate::r3_bm25_ffi::host_ops::stats::update_merge_work(|m| m.rechecks += 1);
        let step_res = (|| -> Result<i32, SiftError> {
            if all_there(index, sel)? {
                let cb = super::exports::bm25_merge_segments_cb as *mut c_void;
                let mut rethrow = ptr::null_mut();
                let sr = run_step(
                    index,
                    propagate,
                    cb,
                    (sel as *mut MergeSel).cast(),
                    &mut rethrow,
                )?;
                if !rethrow.is_null() {
                    let _ = pg_op(12, 7, |c| c.p[0] = rethrow)?;
                }
                return Ok(sr);
            }
            Ok(SIFT_STEP_IDLE)
        })();
        if let Ok(SIFT_STEP_DONE) = step_res {
            #[cfg(feature = "testing")]
            crate::r3_bm25_ffi::host_ops::stats::update_merge_work(|m| m.recycles += 1);
            let _ = pg_op(16, 5, |c| c.p[0] = index)?;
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

pub(crate) fn merge_locked(index: *mut c_void, mut force: bool) -> Result<i32, SiftError> {
    let _ = pg_op(15, 11, |c| c.i[1] = 1)?;
    let init = pg_op(16, 6, |c| c.b[0] = true)?;
    let cx = init.p[0];
    let queue = init.p[1];
    let mut sel = MergeSel {
        selection: cx,
        n: 0,
        nworkers: 0,
        stream: false,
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
        r3_host_mcxt_delete(cx);
        r3_host_pfree(queue);
    }
    res
}

pub(crate) fn merge_next(
    index: *mut c_void,
    force: bool,
    goal: i32,
    propagate: bool,
    busy: &mut u64,
) -> Result<i32, SiftError> {
    let init = pg_op(16, 6, |c| c.b[0] = false)?;
    let cx = init.p[0];
    let queue = if goal == SIFT_GOAL_VACUUM {
        ptr::null_mut()
    } else {
        init.p[1]
    };
    let old = unsafe { r3_host_mcxt_switch(cx) };
    let mut sel = MergeSel {
        selection: ptr::null_mut(),
        n: 0,
        nworkers: 0,
        stream: false,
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
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cx);
        r3_host_pfree(init.p[1]);
    }
    res
}

pub(crate) fn sql_test_merge_work(fcinfo: *mut c_void, out: *mut u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        let arg = pg_op(3, 4, |c| c.p[0] = fcinfo)?;
        let reset = arg.b[0];
        let mw = crate::r3_bm25_ffi::host_ops::stats::snapshot_merge_work(reset);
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

pub(crate) fn sql_test_merge_claim(fcinfo: *mut c_void, out: *mut u64) -> Result<(), SiftError> {
    let r = pg_op(16, 8, |c| c.p[0] = fcinfo)?;
    let claimed = claim(r.p[1], r.u[0], false)?;
    let _ = pg_op(30, 3, |c| {
        c.p[0] = r.p[1];
        c.b[0] = true;
    })?;
    unsafe { *out = u64::from(claimed) };
    Ok(())
}

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        51 => {
            c.b[0] = claim(c.p[0], c.u[0], c.b[0])?;
            Ok(())
        }
        52 => unclaim(c.p[0], c.u[0]),
        53 => {
            let mut busy = 0u64;
            c.i[0] = i64::from(promote_next(c.p[0], c.b[0], &mut busy)?);
            c.u[0] = busy;
            Ok(())
        }
        54 => report_exhaustion(c.p[0]),
        55 => {
            c.i[0] = i64::from(merge_locked(c.p[0], c.b[0])?);
            Ok(())
        }
        56 => {
            let mut busy = 0u64;
            c.i[0] = i64::from(merge_next(
                c.p[0],
                c.b[0],
                c.i[1] as i32,
                c.b[1],
                &mut busy,
            )?);
            c.u[0] = busy;
            Ok(())
        }
        57 => promote_one_cb(c.p[0], c.p[1], unsafe { &*c.p[2].cast() }),
        58 => merge_segments_cb(c.p[0], c.p[1], c.p[2]),
        _ => Err(SiftError::Invariant {
            msg: format!("unknown step entry id {id}"),
        }),
    }
}

#[allow(dead_code)]
fn _use_blcksz() -> u64 {
    PG_BLCKSZ_U64 + unsafe { r3_seg_maint_budget() as u64 }
}
