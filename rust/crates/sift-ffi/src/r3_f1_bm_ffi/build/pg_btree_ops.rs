//! `SIFT_HOST_TRY`-guarded btree-ordered build pricing, candidate discovery,
//! btree-ordered scan, and parallel btree build (`f1_leaf_a1.c` op 3 + `f1_leaf_a2.c` op 0).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::batch::{SiftColRowC, sift_cbatch_create};
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::BtCostsC;
use crate::r3_f1_bm_ffi::build::choose::{
    PickSimResultC, sift_rs_bld_clamp_us, sift_rs_bld_key_type_ordered, sift_rs_bld_price_files,
    sift_rs_pick_sim_bytes, sift_rs_pick_sim_entries, sift_rs_pick_sim_entry,
    sift_rs_pick_sim_finish, sift_rs_pick_sim_new,
};
use crate::r3_f1_bm_ffi::build::open_orch::{sift_rs_colb_key_leaf, sift_rs_colb_key_of};
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, INVALID_BLOCK_NUMBER, SIFT_COL_PHASE_SCAN,
    SIFT_COL_PHASE_WRITE, SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_WRITE_SHARED, build_env_info,
    col_rel_info, colb_scan_report, colb_scan_watch, pg_build_heap_total, pg_cbatch_add,
    pg_make_row, pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub, pg_progress_update,
    pg_rel_nblocks, pg_wt_begin,
};
use crate::r3_f1_bm_ffi::build::pg_build_run::{
    colb_begin, colb_end, colb_flush_batch, colb_report_rows, colb_write_run,
};
use crate::r3_f1_bm_ffi::build::pg_build_spill::colb_spill_price;
use crate::r3_f1_bm_ffi::build::pg_par_build::{
    colp_collect, colp_finish_part, colp_gate_await, colp_gate_counts, colp_gate_init,
    colp_gate_open, colp_part, colp_part_size,
};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::r3_f1_bm_ffi::build::run::{sift_rs_colb_budget, sift_rs_colb_segs_bound};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq, f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cur_mcxt, f1_limit_get, index_close,
    index_open, list_len, list_nth_oid, mcxt_allocated, mcxt_create, mcxt_delete, mcxt_reset,
    mcxt_switch, palloc_cur, pg_error, pstrdup, rel_meta_info,
};
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on;
use crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_aim_rows;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

use crate::r3_f1_ws_ffi::abi_src::INDEX_MAX_KEYS;
use crate::r3_f1_ws_ffi::wbuf::SIFT_COL_UNIT_MAX_ROWS;
use sift_abi::col::SIFT_COLD_DERIVED;

pub(crate) struct BtBound {
    pub key: usize,
    pub before: u64,
}

pub(crate) struct BtPlan {
    pub btree: u32,
    pub name: *const c_char,
    pub entries: u64,
    pub random_reads: f64,
    pub reads: f64,
    pub cost: BtCostsC,
    pub seq_blocks: f64,
    pub degree: f64,
    pub heap_blocks: u32,
    pub btree_us: f64,
    pub spool_mb: f64,
    pub spool_us: f64,
    pub break_even_us: f64,
    pub bound: Vec<BtBound>,
}

#[derive(Default)]
pub(crate) struct BtPricing {
    pub old_us: f64,
    pub heap_floor_us: f64,
    pub cost: BtCostsC,
    pub costed: bool,
    pub row_bytes: f64,
    pub files_priced: bool,
}

pub(crate) struct BtRange {
    pub nulls: bool,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: usize,
    pub hi: usize,
    pub unit_base: u32,
    pub unit_limit: u32,
}

struct ProbeFeed {
    blk: *const u32,
    n: usize,
    next: usize,
}

pub(super) unsafe fn btree_probe_next_cb(data: *mut c_void, _pb: *mut c_void) -> u32 {
    let f = unsafe { &mut *data.cast::<ProbeFeed>() };
    if f.next < f.n {
        let b = unsafe { *f.blk.add(f.next) };
        f.next += 1;
        b
    } else {
        INVALID_BLOCK_NUMBER
    }
}

unsafe fn probe_read_us(rel: *mut c_void, blk: &[u32]) -> Result<f64, SiftError> {
    let mut feed = ProbeFeed {
        blk: blk.as_ptr(),
        n: blk.len(),
        next: 0,
    };
    let mut rb = SiftF1APgReq::sub(0)
        .i(1, 1)
        .p(0, rel)
        .p(1, ptr::from_mut(&mut feed).cast())
        .b(0, true)
        .b(1, false);
    unsafe { call1(3, &mut rb)? };
    let strat = rb.p[2];
    let st = rb.p[3];
    let mut rt0 = SiftF1APgReq::sub(0).i(1, 4);
    unsafe { call1_infallible(3, &mut rt0) };
    let (bef_reads, t0) = (rt0.u64s[0], rt0.f64s[0]);
    let loop_res = (|| -> Result<(), SiftError> {
        loop {
            let mut rn = SiftF1APgReq::sub(0).i(1, 2).p(0, st).b(0, false);
            unsafe { call1(3, &mut rn)? };
            if !rn.b[1] {
                break;
            }
            let mut rr = SiftF1APgReq::sub(0).i(1, 3).i(2, rn.i32s[2]).b(0, true);
            unsafe { call1(3, &mut rr)? };
        }
        Ok(())
    })();
    let mut rt1 = SiftF1APgReq::sub(0).i(1, 4);
    unsafe { call1_infallible(3, &mut rt1) };
    let mut rend = SiftF1APgReq::sub(0).i(1, 3).p(0, st).p(1, strat);
    unsafe { call1_infallible(3, &mut rend) };
    loop_res?;
    let reads = rt1.u64s[0].saturating_sub(bef_reads);
    let dt = (rt1.f64s[0] - t0).max(0.0);
    Ok(if reads > 0 { dt / reads as f64 } else { 0.0 })
}

unsafe fn prng_range(lo: u64, hi: u64) -> u64 {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 4)
        .u64v(1, lo)
        .u64v(2, hi)
        .b(0, true);
    unsafe { call1_infallible(3, &mut r) };
    r.u64s[1]
}

unsafe fn seq_probe_us(rel: *mut c_void) -> Result<f64, SiftError> {
    let nb = unsafe { pg_rel_nblocks(rel)? };
    let n = (nb / 4).min(512) as usize;
    let first = if n > 0 {
        unsafe { prng_range(0, u64::from(nb - n as u32)) as u32 }
    } else {
        0
    };
    let blk: Vec<u32> = (0..n).map(|i| first + i as u32).collect();
    unsafe { probe_read_us(rel, &blk) }
}

pub(crate) unsafe fn colb_seq_us(rel: *mut c_void) -> Result<f64, SiftError> {
    #[cfg(feature = "testing")]
    {
        let ov = f64::from_bits(
            crate::r3_f1_bm_ffi::build::sift_test_col_pick_seq_us.load(Ordering::Relaxed),
        );
        if ov >= 0.0 {
            return Ok(ov);
        }
    }
    let us = unsafe { seq_probe_us(rel)? };
    Ok(unsafe { sift_rs_bld_clamp_us(us) })
}

unsafe fn colb_btree_costs(heap: *mut c_void) -> Result<BtCostsC, SiftError> {
    #[cfg(feature = "testing")]
    {
        let rv = f64::from_bits(
            crate::r3_f1_bm_ffi::build::sift_test_col_pick_random_us.load(Ordering::Relaxed),
        );
        let sv = f64::from_bits(
            crate::r3_f1_bm_ffi::build::sift_test_col_pick_seq_us.load(Ordering::Relaxed),
        );
        if rv >= 0.0 && sv >= 0.0 {
            return Ok(BtCostsC {
                random_us: rv,
                seq_us: sv,
                measured: false,
                _pad: [0; 7],
            });
        }
    }
    let nb = unsafe { pg_rel_nblocks(heap)? };
    let n = (nb / 4).min(512) as usize;
    let sq = unsafe { seq_probe_us(heap)? };
    let mut blk = Vec::with_capacity(n);
    for _ in 0..n {
        blk.push(unsafe { prng_range(0, u64::from(nb.saturating_sub(1))) as u32 });
    }
    let rd = unsafe { probe_read_us(heap, &blk)? };
    let seq_us = unsafe { sift_rs_bld_clamp_us(sq) };
    let random_us = unsafe { sift_rs_bld_clamp_us(rd) }.max(seq_us);
    Ok(BtCostsC {
        random_us,
        seq_us,
        measured: true,
        _pad: [0; 7],
    })
}

unsafe fn pg_datum_copy(val: usize, byval: bool, attlen: i32) -> Result<usize, SiftError> {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 4)
        .i(2, 3)
        .u64v(0, val as u64)
        .b(2, byval)
        .i(3, attlen);
    unsafe { call1(0, &mut r)? };
    Ok(r.u64s[0] as usize)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn colb_btree_best(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    cands: &[u32],
    tuples: u64,
    participants: c_int,
    plan_cx: *mut HostMemCtx,
    names: &mut String,
    price: &mut BtPricing,
) -> Result<Option<Box<BtPlan>>, SiftError> {
    let walk_cx = unsafe { cur_mcxt() };
    let pcx = unsafe { mcxt_create(plan_cx, c"sift_col build choice", false)? };
    let mut mt = SiftMemTrackerC::default();
    unsafe { pg_mem_init_sub(&mut mt, c"col_btree_pick", pcx, pg_mem_budget(1))? };
    unsafe { mcxt_switch(pcx) };
    let res = (|| -> Result<Option<Box<BtPlan>>, SiftError> {
        let heap_blks = unsafe { pg_rel_nblocks(heap)? };
        let env = unsafe { build_env_info() };
        let mut best: Option<Box<BtPlan>> = None;
        for &bt_oid in cands {
            let bt = unsafe { index_open(bt_oid, ACCESS_SHARE_LOCK)? };
            let one = (|| -> Result<(), SiftError> {
                let bt_blks = unsafe { pg_rel_nblocks(bt)? };
                if bt_blks <= (heap_blks / 8).max(4096) {
                    if !price.costed {
                        price.cost = unsafe { colb_btree_costs(heap)? };
                        price.costed = true;
                    }
                    let cx = unsafe { mcxt_create(pcx, c"sift_col build pick", false)? };
                    unsafe { mcxt_switch(cx) };
                    let pick_res = (|| -> Result<Box<BtPlan>, SiftError> {
                        let mut cblks = env.nbuffers as u32;
                        #[cfg(feature = "testing")]
                        {
                            let ov = crate::r3_f1_bm_ffi::build::sift_test_col_pick_cache_blocks
                                .load(Ordering::Relaxed);
                            if ov >= 0 {
                                cblks = ov as u32;
                            }
                        }
                        let sim = unsafe { sift_rs_pick_sim_new(cblks) };
                        let mut rproc = SiftF1APgReq::sub(0).i(1, 8).p(0, bt).b(0, true);
                        unsafe { call1(3, &mut rproc)? };
                        let cmp = rproc.p[1];
                        let btm = unsafe { rel_meta_info(bt)? };
                        let coll0 = unsafe { *btm.indcollation };
                        let mut rdesc = SiftF1APgReq::sub(1).p(0, bt);
                        unsafe { call3(4, &mut rdesc)? };
                        // Fetch attbyval/attlen for attribute 0 via `f1_leaf_a1.c`? Let's get via `pg_type` or `TupleDescAttr`:
                        // Wait: `f1_leaf_a3.c` op 1 gives `indcollation`, let's check `attbyval`/`attlen` via `sift_col_rel` or add 2 fields to `f1_leaf_a3.c` op 4!
                        // Wait: `f1_leaf_a3.c` op 4 currently returns `atttypid`, `attcollation`, `attnotnull`, `det`, `attname`.
                        // Let's check `r3_d_ord_tuples` (`f1_leaf_a1.c` op 0, k=2, m=1) — it takes `TupleDesc`, while `op 3` takes `Relation`!
                        // Even better: in `f1_leaf_a3.c` op 4, `r->i32[3] = a->attlen; r->b[3] = a->attbyval;` (2 lines, still < 1000 LOC!).
                        let (attlen, attbyval) = (rdesc.i32s[3], rdesc.b[3]);
                        let step = (tuples / 256).max(1);
                        let mut next_sample = 0u64;
                        let mut bound: Vec<BtBound> = Vec::with_capacity(512);
                        let mut rstr = SiftF1APgReq::sub(0).i(1, 8).b(1, true);
                        unsafe { call1(3, &mut rstr)? };
                        let strat = rstr.p[1];

                        let mut rbuf = SiftF1APgReq::sub(0).i(1, 5).p(0, bt).b(0, true);
                        unsafe { call1(3, &mut rbuf)? };
                        let mut cur_buf = rbuf.i32s[2];
                        let mut valid = rbuf.b[1];
                        let mut pg = rbuf.p[2];
                        let mut next_blk = rbuf.u32s[1];
                        let mut is_leaf = rbuf.b[2];
                        let mut first_off = rbuf.u32s[2];
                        let mut max_off = rbuf.u32s[3];

                        while valid {
                            if is_leaf {
                                for off in first_off..=max_off {
                                    let ent = unsafe { sift_rs_pick_sim_entries(sim) };
                                    let want_key = ent >= next_sample;
                                    let mut rit = SiftF1APgReq::sub(0)
                                        .i(1, 6)
                                        .p(0, pg)
                                        .u(0, off)
                                        .p(2, bt)
                                        .b(2, want_key);
                                    unsafe { call1(3, &mut rit)? };
                                    if rit.b[0] {
                                        continue;
                                    }
                                    if want_key {
                                        next_sample = ent + step;
                                        let key = rit.u64s[0] as usize;
                                        if !rit.b[3] && bound.len() < 512 {
                                            let gt = if let Some(prev) = bound.last() {
                                                let mut rcmp = SiftF1APgReq::sub(1)
                                                    .p(0, cmp)
                                                    .u(0, coll0)
                                                    .u64v(0, prev.key as u64)
                                                    .u64v(1, key as u64)
                                                    .b(4, true);
                                                unsafe { call3(20, &mut rcmp)? };
                                                rcmp.i32s[2] < 0
                                            } else {
                                                true
                                            };
                                            if gt {
                                                let kcopy = unsafe {
                                                    pg_datum_copy(key, attbyval, attlen)?
                                                };
                                                bound.push(BtBound {
                                                    key: kcopy,
                                                    before: ent,
                                                });
                                            }
                                        }
                                    }
                                    if rit.b[1] {
                                        let np = rit.i32s[2];
                                        for pi in 0..np {
                                            let mut rp = SiftF1APgReq::sub(0)
                                                .i(1, 7)
                                                .p(0, rit.p[1])
                                                .i(2, pi);
                                            unsafe { call1_infallible(3, &mut rp) };
                                            unsafe { sift_rs_pick_sim_entry(sim, rp.u32s[0]) };
                                        }
                                    } else {
                                        unsafe { sift_rs_pick_sim_entry(sim, rit.u32s[1]) };
                                    }
                                }
                            }
                            let mut runl = SiftF1APgReq::sub(0).i(1, 3).i(2, cur_buf).b(1, true);
                            unsafe { call1_infallible(3, &mut runl) };
                            if next_blk == 0 {
                                break;
                            }
                            let mut rnx = SiftF1APgReq::sub(0)
                                .i(1, 5)
                                .p(0, bt)
                                .p(1, strat)
                                .u(0, next_blk)
                                .b(0, false);
                            unsafe { call1(3, &mut rnx)? };
                            cur_buf = rnx.i32s[2];
                            valid = rnx.b[1];
                            pg = rnx.p[2];
                            next_blk = rnx.u32s[1];
                            is_leaf = rnx.b[2];
                            first_off = rnx.u32s[2];
                            max_off = rnx.u32s[3];
                            let mut rci = SiftF1APgReq::sub(1).i(1, 1).i(2, 4);
                            unsafe { call1(3, &mut rci)? };
                        }
                        let mut rfs = SiftF1APgReq::sub(0).i(1, 8).p(0, strat);
                        unsafe { call1_infallible(3, &mut rfs) };
                        #[cfg(feature = "testing")]
                        {
                            let wb = unsafe { mcxt_allocated(cx, true) } as usize
                                + unsafe { sift_rs_pick_sim_bytes(sim) };
                            crate::r3_f1_bm_ffi::build::sift_test_col_pick_walk_bytes
                                .store(wb as i32, Ordering::Relaxed);
                        }
                        let mut sr = PickSimResultC {
                            entries: 0,
                            blocks: 0,
                            random_reads: 0.0,
                            reads: 0.0,
                            seq_blocks: 0.0,
                            btree_us: 0.0,
                        };
                        unsafe {
                            sift_rs_pick_sim_finish(
                                sim,
                                bt_blks,
                                f64::from(participants),
                                &price.cost,
                                &mut sr,
                            );
                        }
                        unsafe { mcxt_switch(plan_cx) };
                        let nm_copy = unsafe { pstrdup(btm.name)? };
                        let mut out_bounds = Vec::with_capacity(bound.len());
                        for bd in &bound {
                            out_bounds.push(BtBound {
                                key: unsafe { pg_datum_copy(bd.key, attbyval, attlen)? },
                                before: bd.before,
                            });
                        }
                        #[cfg(feature = "testing")]
                        {
                            crate::r3_f1_bm_ffi::build::sift_test_col_pick_entries
                                .store(sr.entries as i32, Ordering::Relaxed);
                            crate::r3_f1_bm_ffi::build::sift_test_col_pick_blocks
                                .store(sr.blocks as i32, Ordering::Relaxed);
                            crate::r3_f1_bm_ffi::build::sift_test_col_pick_reads
                                .store(sr.reads as i32, Ordering::Relaxed);
                            crate::r3_f1_bm_ffi::build::sift_test_col_pick_random
                                .store(sr.random_reads as i32, Ordering::Relaxed);
                        }
                        Ok(Box::new(BtPlan {
                            btree: btm.oid,
                            name: nm_copy,
                            entries: sr.entries,
                            random_reads: sr.random_reads,
                            reads: sr.reads,
                            cost: price.cost,
                            seq_blocks: sr.seq_blocks,
                            degree: f64::from(participants),
                            heap_blocks: heap_blks,
                            btree_us: sr.btree_us,
                            spool_mb: 0.0,
                            spool_us: 0.0,
                            break_even_us: 0.0,
                            bound: out_bounds,
                        }))
                    })();
                    unsafe {
                        mcxt_switch(pcx);
                        mcxt_delete(cx);
                    }
                    let c = pick_res?;
                    let btm = unsafe { rel_meta_info(bt)? };
                    let bnm = unsafe { CStr::from_ptr(btm.name) }.to_str().unwrap_or("");
                    if !names.is_empty() {
                        names.push_str(", ");
                    }
                    names.push_str(&format!("{bnm} {:.0} reads", c.reads));
                    if best.as_ref().is_none_or(|b| c.btree_us < b.btree_us) {
                        best = Some(c);
                    }
                }
                Ok(())
            })();
            let _ = unsafe { index_close(bt, NO_LOCK) };
            one?;
        }
        if let Some(ref mut b) = best {
            if !(price.old_us <= b.btree_us && price.old_us <= price.heap_floor_us) {
                price.row_bytes = unsafe { colb_spill_price(heap, index, info, b.entries)? };
                price.files_priced = true;
                unsafe {
                    sift_rs_bld_price_files(
                        b.entries,
                        price.row_bytes,
                        f64::from(b.heap_blocks),
                        b.seq_blocks,
                        b.random_reads,
                        b.degree,
                        price.cost.seq_us,
                        &mut b.spool_mb,
                        &mut b.spool_us,
                        &mut b.break_even_us,
                    );
                }
                #[cfg(feature = "testing")]
                crate::r3_f1_bm_ffi::build::sift_test_col_pick_spool_bytes
                    .store((b.spool_mb * 1_048_576.0) as i32, Ordering::Relaxed);
            }
        }
        unsafe { pg_mem_assert_within(&mut mt)? };
        Ok(best)
    })();
    unsafe {
        mcxt_switch(walk_cx);
        mcxt_delete(pcx);
    }
    res
}

pub(crate) unsafe fn colb_btree_candidates(
    index: *mut c_void,
    heap: *mut c_void,
    info: *mut c_void,
) -> Result<Vec<u32>, SiftError> {
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    let leaf = unsafe { sift_rs_colb_key_leaf(cr.schema, cr.cut, cr.ncut) };
    let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
    unsafe { call1_infallible(2, &mut rii) };
    if leaf < 0 || rii.b[1] {
        return Ok(Vec::new());
    }
    let def = unsafe { &*(*cr.schema).cols.add(leaf as usize) };
    let im = unsafe { rel_meta_info(index)? };
    let attno = unsafe { *im.indkey.add((def.attno - 1) as usize) };
    let plain =
        (def.path.is_null() || unsafe { *def.path == 0 }) && (def.flags & SIFT_COLD_DERIVED) == 0;
    let typid = if attno > 0 {
        let mut rtd = SiftF1APgReq::sub(i32::from(attno)).p(0, heap);
        unsafe { call3(4, &mut rtd)? };
        let mut rbt = SiftF1APgReq::sub(1).i(1, 3).u(0, rtd.u32s[0]).b(0, true);
        unsafe { call1(3, &mut rbt)? };
        rbt.u32s[1]
    } else {
        0
    };
    if !plain || !unsafe { sift_rs_bld_key_type_ordered(typid) } {
        return Ok(Vec::new());
    }
    let mut ropc = SiftF1APgReq::sub(1).i(1, 3).u(0, typid).b(0, true);
    unsafe { call1(3, &mut ropc)? };
    let opc = ropc.u32s[2];
    let opc_fam = if opc != 0 {
        let mut rf = SiftF1APgReq::sub(0).i(1, 3).i(2, 4).u(0, opc);
        unsafe { call1(1, &mut rf)? };
        rf.u32s[1]
    } else {
        0
    };
    let mut ril = SiftF1APgReq::sub(7).p(0, heap);
    unsafe { call3(2, &mut ril)? };
    let ilist = ril.p[1];
    let nidx = unsafe { list_len(ilist) };
    let mut found = Vec::new();
    for i in 0..nidx {
        let oid = unsafe { list_nth_oid(ilist, i) };
        let bt = unsafe { index_open(oid, ACCESS_SHARE_LOCK)? };
        let mut rbt = SiftF1APgReq::sub(1).i(1, 3).p(0, bt);
        unsafe { call1(3, &mut rbt)? };
        #[cfg(feature = "testing")]
        let gate_open =
            crate::r3_f1_bm_ffi::build::sift_test_col_btree_gate_open.load(Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        let gate_open = false;
        let ord = rbt.b[1]
            && (gate_open
                || (rbt.i32s[2] == i32::from(attno)
                    && rbt.i32s[3] == 0
                    && opc != 0
                    && opc_fam == rbt.u32s[3]));
        let keep = ord && rbt.b[2];
        if keep {
            found.push(oid);
        }
        let _ = unsafe { index_close(bt, if keep { NO_LOCK } else { ACCESS_SHARE_LOCK }) };
    }
    Ok(found)
}

#[repr(C)]
struct BtRunHdr {
    n: u16,
    off: [u16; 1],
}

struct BtFeed {
    scan: *mut c_void,
    entries: i32,
    have: bool,
    done: bool,
    next_blk: u32,
    next_off: u16,
    max_per_page: usize,
}

unsafe fn feed_peek(f: &mut BtFeed) -> Result<bool, SiftError> {
    if f.have {
        return Ok(true);
    }
    if f.done {
        return Ok(false);
    }
    let mut r = SiftF1APgReq::sub(6).p(0, f.scan);
    unsafe { call3(20, &mut r)? };
    if !r.b[0] {
        f.done = true;
        return Ok(false);
    }
    f.entries += 1;
    f.next_blk = r.u32s[0];
    f.next_off = r.u32s[1] as u16;
    f.have = true;
    Ok(true)
}

pub(super) unsafe fn btree_feed_next_cb(
    arg: *mut c_void,
    pb: *mut c_void,
) -> Result<u32, SiftError> {
    let f = unsafe { &mut *arg.cast::<BtFeed>() };
    if !unsafe { feed_peek(f)? } {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let blk = f.next_blk;
    let run = pb.cast::<BtRunHdr>();
    let offs = unsafe { ptr::addr_of_mut!((*run).off).cast::<u16>() };
    let mut n = 0usize;
    while unsafe { feed_peek(f)? } && f.next_blk == blk && n < f.max_per_page {
        unsafe { *offs.add(n) = f.next_off };
        n += 1;
        f.have = false;
    }
    unsafe { (*run).n = n as u16 };
    Ok(blk)
}

pub(super) unsafe fn colb_btree_scan(
    b: &mut ColBuild,
    heap: *mut c_void,
    info: *mut c_void,
    snap: *mut c_void,
    btree: u32,
    rg: Option<&BtRange>,
) -> Result<f64, SiftError> {
    let bt = unsafe { index_open(btree, ACCESS_SHARE_LOCK)? };
    let old = unsafe { mcxt_switch(b.cxt) };
    let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
    unsafe { f1a2_try(0, &mut rsz)? };
    let btrun_sz = rsz.u64s[5] as usize;
    let max_per_page = btrun_sz.saturating_sub(2) / 2;

    let res = (|| -> Result<f64, SiftError> {
        let kleaf = unsafe { sift_rs_colb_key_leaf(b.r.schema, b.r.cut, b.r.ncut) };
        let kdef = unsafe { (*b.r.schema).cols.add(kleaf as usize) };
        let mut rsl = SiftF1APgReq::sub(8).p(0, heap).b(1, true);
        unsafe { call3(20, &mut rsl)? };
        let slot = rsl.p[1];
        let mut res_st = SiftF1APgReq::sub(1).i(1, 1).i(2, 0).p(0, slot);
        unsafe { call1(3, &mut res_st)? };
        let (estate, ec) = (res_st.p[1], res_st.p[2]);

        let mut rsc = SiftF1APgReq::sub(1).i(1, 4).p(0, heap).p(1, bt).p(2, snap);
        if let Some(r) = rg {
            rsc = rsc
                .b(0, r.nulls)
                .b(1, r.has_lo)
                .b(2, r.has_hi)
                .u64v(0, r.lo as u64)
                .u64v(1, r.hi as u64);
        }
        unsafe { call1(3, &mut rsc)? };
        let mut feed = BtFeed {
            scan: rsc.p[3],
            entries: 0,
            have: false,
            done: false,
            next_blk: 0,
            next_off: 0,
            max_per_page,
        };
        let mut rst = SiftF1APgReq::sub(0)
            .i(1, 1)
            .p(0, heap)
            .p(1, ptr::from_mut(&mut feed).cast())
            .u64v(0, btrun_sz as u64)
            .b(0, false)
            .b(1, true);
        unsafe { call1(3, &mut rst)? };
        let stream = rst.p[3];

        b.spill_tried = true;
        b.spill_final = true;
        let mut aim = unsafe { sift_colk_aim_rows(b.index) };
        if aim == 0 && b.heap_pages > 0 {
            let lim = unsafe { f1_limit_get(c"unit_rows".as_ptr(), SIFT_COL_UNIT_MAX_ROWS as i64) }
                as f64;
            aim = ((b.total_rows as f64 / f64::from(b.heap_pages) * f64::from(SIFT_SB_PAGES))
                .min(lim)) as u32;
        }
        b.spill_aim = aim;
        if let Some(r) = rg {
            b.unit_base = r.unit_base;
        }
        unsafe {
            (*b.batch).keyed = true;
            (*b.batch).unsorted = true;
        }

        let mut vals = [0usize; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        let (mut kstart, mut ktail, mut kval) = (false, false, 0i64);
        let mut tuples = 0.0f64;
        #[cfg(feature = "testing")]
        let mut blocks = 0i32;

        let loop_res = (|| -> Result<(), SiftError> {
            loop {
                let mut rnx = SiftF1APgReq::sub(0).i(1, 2).p(0, stream).b(0, true);
                unsafe { call1(3, &mut rnx)? };
                if !rnx.b[1] {
                    break;
                }
                let buf = rnx.i32s[2];
                let blk = rnx.u32s[0];
                let run = rnx.p[1].cast::<BtRunHdr>();
                let n = unsafe { (*run).n } as usize;
                let offs = unsafe { ptr::addr_of!((*run).off).cast::<u16>() };
                #[cfg(feature = "testing")]
                {
                    blocks += 1;
                }
                for i in 0..n {
                    let off = unsafe { *offs.add(i) };
                    let mut rhot = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, buf)
                        .u(0, blk)
                        .u(1, u32::from(off))
                        .p(0, heap)
                        .p(1, snap)
                        .p(2, slot)
                        .p(3, info)
                        .p(4, estate)
                        .p(5, vals.as_mut_ptr().cast())
                        .p(6, isnull.as_mut_ptr().cast());
                    unsafe { call1(3, &mut rhot)? };
                    if !rhot.b[0] {
                        continue;
                    }
                    let root = CItemPointerData {
                        bi_hi: (blk >> 16) as u16,
                        bi_lo: (blk & 0xFFFF) as u16,
                        ip_posid: off,
                    };
                    let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
                    unsafe {
                        pg_make_row(
                            b.r.cr,
                            &root,
                            vals.as_ptr(),
                            isnull.as_ptr(),
                            &mut row,
                            b.tmpcxt,
                        )?;
                        let v = &*row.val.add(kleaf as usize);
                        let t = v.isnull || v.overflow;
                        let kv = if t { 0 } else { sift_rs_colb_key_of(kdef, v) };
                        let same = kstart && t == ktail && kv == kval;
                        let bn = (*b.batch).nrows;
                        let flush = if same {
                            bn >= 1024
                                && bn % 1024 == 0
                                && (mcxt_allocated(b.heldcxt, true) as usize) > b.run_cap
                        } else {
                            bn >= 2048
                        };
                        if flush {
                            colb_flush_batch(b)?;
                            (*b.batch).keyed = true;
                            (*b.batch).unsorted = true;
                        }
                        kstart = true;
                        ktail = t;
                        kval = kv;
                        pg_cbatch_add(b.batch, &row)?;
                        mcxt_reset(b.tmpcxt);
                        let mut rec = SiftF1APgReq::sub(1).i(1, 1).i(2, 1).p(0, ec);
                        call1_infallible(3, &mut rec);
                    }
                    b.indexed += 1.0;
                    if b.indexed - b.reported >= 1024.0 {
                        unsafe { colb_report_rows(b) };
                    }
                    tuples += 1.0;
                }
                let mut rclr = SiftF1APgReq::sub(1).i(1, 1).i(2, 3).p(0, slot);
                let mut rrel = SiftF1APgReq::sub(0).i(1, 3).i(2, buf).b(0, true);
                unsafe {
                    call1_infallible(3, &mut rclr);
                    call1_infallible(3, &mut rrel);
                }
                if let Some(r) = rg {
                    if r.unit_limit > 0 && b.unit_base > r.unit_limit {
                        return unsafe {
                            pg_error(
                                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                                &format!(
                                    "sift_col build: a range of the btree needs more units than the {} reserved for it",
                                    r.unit_limit.wrapping_sub(r.unit_base)
                                ),
                                None,
                                Some(
                                    "Drop the btree and build again: the key ranges number their units themselves.",
                                ),
                            )
                        };
                    }
                }
                let mut rci = SiftF1APgReq::sub(1).i(1, 1).i(2, 4);
                unsafe { call1(3, &mut rci)? };
            }
            Ok(())
        })();

        let mut rend_st = SiftF1APgReq::sub(0).i(1, 3).p(0, stream);
        let mut rend_sc = SiftF1APgReq::sub(7).p(0, feed.scan);
        let mut rdrp_sl = SiftF1APgReq::sub(7).p(0, slot).b(1, true);
        let mut rfre_es = SiftF1APgReq::sub(1).i(1, 1).i(2, 2).p(0, estate);
        unsafe {
            call1_infallible(3, &mut rend_st);
            call3_infallible(20, &mut rend_sc);
            call3_infallible(20, &mut rdrp_sl);
            call1_infallible(3, &mut rfre_es);
        }
        loop_res?;

        if let Some(r) = rg {
            unsafe { colb_flush_batch(b)? };
            if !b.held.is_empty() {
                unsafe { colb_write_run(b, false)? };
                b.batch = unsafe { sift_cbatch_create(b.heldcxt, b.r.schema) };
            }
            unsafe {
                (*b.batch).keyed = true;
                (*b.batch).unsorted = true;
            }
            if r.unit_limit > 0 && b.unit_base > r.unit_limit {
                return unsafe {
                    pg_error(
                        ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                        &format!(
                            "sift_col build: a range of the btree needs more units than the {} reserved for it",
                            r.unit_limit.wrapping_sub(r.unit_base)
                        ),
                        None,
                        Some("Drop the btree and build again: the key ranges number their units themselves."),
                    )
                }
                .map(|()| 0.0);
            }
        }
        #[cfg(feature = "testing")]
        {
            crate::r3_f1_bm_ffi::build::sift_test_col_btree_entries
                .store(feed.entries, Ordering::Relaxed);
            crate::r3_f1_bm_ffi::build::sift_test_col_btree_visible
                .store(tuples as i32, Ordering::Relaxed);
            crate::r3_f1_bm_ffi::build::sift_test_col_btree_blocks.store(blocks, Ordering::Relaxed);
        }
        unsafe { colb_report_rows(b) };
        Ok(tuples)
    })();
    let _ = unsafe { index_close(bt, NO_LOCK) };
    unsafe { mcxt_switch(old) };
    res
}

/// Public C entrypoint `sift_col_build_define_gucs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_build_define_gucs() {
    let mut r = SiftF1APgReq::sub(0).i(1, 0);
    // SAFETY: registers `sift.col_build_source` GUC under `SIFT_TESTING`.
    unsafe { call1_infallible(3, &mut r) };
}

/// Public PG parallel worker entrypoint `sift_col_btree_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_btree_worker(seg: *mut c_void, toc: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::build::choose::sift_rs_col_btree_worker(seg, toc, eb)
        });
    }
}

pub(super) use super::pg_btree_old::{btree_old_pgclass_cb, sift_cpg_bt_op};
pub(crate) use super::pg_par_build::{colb_btree_build_par, sift_r3_bld_btree_worker_exec};
