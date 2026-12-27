//! `SIFT_HOST_TRY`-guarded btree-ordered build pricing, candidate discovery,
//! btree-ordered scan, and parallel btree build.

use crate::abi::pg_req::{ParallelWorker, RootDescriptor, RootFormat, RootPage};
use crate::leaf::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ERRCODE_PROGRAM_LIMIT_EXCEEDED;

use crate::build::BtCostsC;
#[cfg(feature = "testing")]
use crate::build::choose::sift_rs_pick_sim_bytes;
use crate::build::choose::{
    PickSimResultC, sift_rs_bld_clamp_us, sift_rs_bld_key_type_ordered, sift_rs_bld_price_files,
    sift_rs_pick_sim_entries, sift_rs_pick_sim_entry, sift_rs_pick_sim_finish,
    sift_rs_pick_sim_new,
};
use crate::build::open_orch::{sift_rs_colb_key_leaf, sift_rs_colb_key_of};
use crate::build::pg::ops::ColBuild;
use crate::build::pg::ops::INVALID_BLOCK_NUMBER;
use crate::build::pg::ops::build_env_info;
use crate::build::pg::ops::col_rel_info;
use crate::build::pg::ops::pg_cbatch_add;
use crate::build::pg::ops::pg_make_row;
use crate::build::pg::ops::pg_mem_assert_within;
use crate::build::pg::ops::pg_mem_budget;
use crate::build::pg::ops::pg_mem_init_sub;
use crate::build::pg::ops::pg_rel_nblocks;
use crate::build::pg::run::colb_flush_batch;
use crate::build::pg::run::colb_report_rows;
use crate::build::pg::run::colb_write_run;
use crate::build::pg::spill::colb_spill_price;
use crate::core::batch::{SiftColRowC, sift_cbatch_create};
use crate::dml::leaf::SIFT_SB_PAGES;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cur_mcxt, f1_limit_get, index_close, index_open, list_len,
    list_nth_oid, mcxt_allocated, mcxt_create, mcxt_delete, mcxt_reset, mcxt_switch, pg_error,
    pstrdup, rel_meta_info,
};
use crate::store::eng::sift_colk_aim_rows;

use crate::abi::src::INDEX_MAX_KEYS;
use crate::wbuf::SIFT_COL_UNIT_MAX_ROWS;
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

pub(crate) unsafe fn btree_probe_next_cb(data: *mut c_void, _pb: *mut c_void) -> u32 {
    let f = unsafe { &mut *data.cast::<ProbeFeed>() };
    if f.next < f.n {
        let b = unsafe { *f.blk.add(f.next) };
        f.next += 1;
        b
    } else {
        INVALID_BLOCK_NUMBER
    }
}

unsafe fn probe_read_us(rel: *mut HostRel, blk: &[u32]) -> Result<f64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut feed = ProbeFeed {
            blk: blk.as_ptr(),
            n: blk.len(),
            next: 0,
        };
        let rb =
            pg::scan_get_access_strategy(true, rel, false, ptr::from_mut(&mut feed).cast(), 0)?;
        let strat = rb.0;
        let st = rb.1;
        let rt0 = pg::instr_time_set_current(0, false, 0);
        let (bef_reads, t0) = (rt0.0, rt0.1);
        let loop_res = (|| -> Result<(), SiftError> {
            loop {
                let rn = pg::read_stream_next_buffer(st, false)?;
                if !rn.1 {
                    break;
                }

                pg::read_stream_end(
                    true,
                    false,
                    rn.0,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            }
            Ok(())
        })();
        let rt1 = pg::instr_time_set_current(0, false, 0);

        {
            {
                let _ = pg::read_stream_end(false, false, 0, st, strat);
            }
        };
        loop_res?;
        let reads = rt1.0.saturating_sub(bef_reads);
        let dt = (rt1.1 - t0).max(0.0);
        Ok(if reads > 0 { dt / reads as f64 } else { 0.0 })
    }
}

fn prng_range(lo: u64, hi: u64) -> u64 {
    let r = unsafe { pg::instr_time_set_current(lo, true, hi) };
    r.2
}

unsafe fn seq_probe_us(rel: *mut HostRel) -> Result<f64, SiftError> {
    let nb = unsafe { pg_rel_nblocks(rel)? };
    let n = (nb / 4).min(512) as usize;
    let first = if n > 0 {
        prng_range(0, u64::from(nb - n as u32)) as u32
    } else {
        0
    };
    let blk: Vec<u32> = (0..n).map(|i| first + i as u32).collect();
    unsafe { probe_read_us(rel, &blk) }
}

pub(crate) unsafe fn colb_seq_us(rel: *mut HostRel) -> Result<f64, SiftError> {
    #[cfg(feature = "testing")]
    {
        let ov = f64::from_bits(crate::build::sift_test_col_pick_seq_us.load(Ordering::Relaxed));
        if ov >= 0.0 {
            return Ok(ov);
        }
    }
    let us = unsafe { seq_probe_us(rel)? };
    Ok(sift_rs_bld_clamp_us(us))
}

unsafe fn colb_btree_costs(heap: *mut HostRel) -> Result<BtCostsC, SiftError> {
    #[cfg(feature = "testing")]
    {
        let rv = f64::from_bits(crate::build::sift_test_col_pick_random_us.load(Ordering::Relaxed));
        let sv = f64::from_bits(crate::build::sift_test_col_pick_seq_us.load(Ordering::Relaxed));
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
        blk.push(prng_range(0, u64::from(nb.saturating_sub(1))) as u32);
    }
    let rd = unsafe { probe_read_us(heap, &blk)? };
    let seq_us = sift_rs_bld_clamp_us(sq);
    let random_us = sift_rs_bld_clamp_us(rd).max(seq_us);
    Ok(BtCostsC {
        random_us,
        seq_us,
        measured: true,
        _pad: [0; 7],
    })
}

fn pg_datum_copy(val: usize, byval: bool, attlen: i32) -> Result<usize, SiftError> {
    let r = unsafe {
        pg::f4_datum(
            val as u64,
            false,
            0.0,
            false,
            core::ptr::null_mut(),
            0,
            byval,
            attlen,
        )
    }?;
    Ok(r as usize)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn colb_btree_best(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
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
    unsafe {
        pg_mem_init_sub(&mut mt, c"col_btree_pick", pcx, pg_mem_budget(1))?;
        mcxt_switch(pcx);
    }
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
                        let cblks = env.nbuffers as u32;
                        #[cfg(feature = "testing")]
                        let cblks = {
                            let ov = crate::build::sift_test_col_pick_cache_blocks
                                .load(Ordering::Relaxed);
                            if ov >= 0 { ov as u32 } else { cblks }
                        };
                        let sim = sift_rs_pick_sim_new(cblks);
                        let rproc = unsafe { pg::index_getprocinfo(bt.cast()) }?;
                        let cmp = rproc;
                        let btm = unsafe { rel_meta_info(bt)? };
                        let coll0 = unsafe { *btm.indcollation };
                        // SAFETY: caller upholds PG leaf call invariants.
                        let rdesc =
                            unsafe { pg_leaf!(RootDescriptor; i32s_0: 1, p0: bt).try_run()? };
                        // Fetch attbyval/attlen for attribute 0 via `f1_pg_index_scan.c`? Let's get via `pg_type` or `TupleDescAttr`:
                        // Wait: `f1_pg_root_hooks.c` op 1 gives `indcollation`, let's check `attbyval`/`attlen` via `sift_col_rel` or add 2 fields to `f1_pg_root_hooks.c` op 4!
                        // Wait: `f1_pg_root_hooks.c` op 4 currently returns `atttypid`, `attcollation`, `attnotnull`, `det`, `attname`.
                        // Even better: in `f1_pg_root_hooks.c` op 4, `r->i32[3] = a->attlen; r->b[3] = a->attbyval;` (2 lines, still < 1000 LOC!).
                        let (attlen, attbyval) = (rdesc.i32s_3, rdesc.b3);
                        let step = (tuples / 256).max(1);
                        let mut next_sample = 0u64;
                        let mut bound: Vec<BtBound> = Vec::with_capacity(512);
                        let rstr = unsafe { pg::bulk_strategy() }?;
                        let strat = rstr;

                        let rbuf = unsafe {
                            pg::bt_get_endpoint(true, bt.cast(), 0, core::ptr::null_mut())
                        }?;
                        let mut cur_buf = rbuf.0;
                        let mut valid = rbuf.1;
                        let mut pg = rbuf.2;
                        let mut next_blk = rbuf.3;
                        let mut is_leaf = rbuf.4;
                        let mut first_off = rbuf.5;
                        let mut max_off = rbuf.6;

                        while valid {
                            if is_leaf {
                                for off in first_off..=max_off {
                                    let ent = unsafe { sift_rs_pick_sim_entries(sim) };
                                    let want_key = ent >= next_sample;
                                    let rit = unsafe {
                                        pg::page_get_item_id(pg, off, want_key, bt.cast())
                                    };
                                    if rit.0 {
                                        continue;
                                    }
                                    if want_key {
                                        next_sample = ent + step;
                                        let key = rit.5 as usize;
                                        if !rit.6 && bound.len() < 512 {
                                            let gt = if let Some(prev) = bound.last() {
                                                // SAFETY: caller upholds PG leaf call invariants.
                                                let rcmp = unsafe {
                                                    pg_leaf!(RootPage; i32s_0: 1, p0: cmp, u32s_0: coll0, u64s_0: prev.key as u64, u64s_1: key as u64, b4: true).try_run()?
                                                };
                                                rcmp.i32s_2 < 0
                                            } else {
                                                true
                                            };
                                            if gt {
                                                let kcopy = pg_datum_copy(key, attbyval, attlen)?;
                                                bound.push(BtBound {
                                                    key: kcopy,
                                                    before: ent,
                                                });
                                            }
                                        }
                                    }
                                    if rit.2 {
                                        let np = rit.3;
                                        for pi in 0..np {
                                            let rp = unsafe {
                                                pg::item_pointer_get_block_number(rit.1, pi)
                                            };
                                            unsafe { sift_rs_pick_sim_entry(sim, rp) };
                                        }
                                    } else {
                                        unsafe { sift_rs_pick_sim_entry(sim, rit.4) };
                                    }
                                }
                            }

                            {
                                {
                                    let _ = unsafe {
                                        pg::read_stream_end(
                                            false,
                                            true,
                                            cur_buf,
                                            core::ptr::null_mut(),
                                            core::ptr::null_mut(),
                                        )
                                    };
                                }
                            };
                            if next_blk == 0 {
                                break;
                            }
                            let rnx =
                                unsafe { pg::bt_get_endpoint(false, bt.cast(), next_blk, strat) }?;
                            cur_buf = rnx.0;
                            valid = rnx.1;
                            pg = rnx.2;
                            next_blk = rnx.3;
                            is_leaf = rnx.4;
                            first_off = rnx.5;
                            max_off = rnx.6;

                            unsafe { pg::scan_check_for_interrupts() }?;
                        }
                        unsafe { pg::release_strategy(strat) };
                        #[cfg(feature = "testing")]
                        {
                            let wb = unsafe { mcxt_allocated(cx, true) } as usize
                                + unsafe { sift_rs_pick_sim_bytes(sim) };
                            crate::build::sift_test_col_pick_walk_bytes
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
                            mcxt_switch(plan_cx);
                        }
                        let nm_copy = unsafe { pstrdup(btm.name)? };
                        let mut out_bounds = Vec::with_capacity(bound.len());
                        for bd in &bound {
                            out_bounds.push(BtBound {
                                key: pg_datum_copy(bd.key, attbyval, attlen)?,
                                before: bd.before,
                            });
                        }
                        #[cfg(feature = "testing")]
                        {
                            crate::build::sift_test_col_pick_entries
                                .store(sr.entries as i32, Ordering::Relaxed);
                            crate::build::sift_test_col_pick_blocks
                                .store(sr.blocks as i32, Ordering::Relaxed);
                            crate::build::sift_test_col_pick_reads
                                .store(sr.reads as i32, Ordering::Relaxed);
                            crate::build::sift_test_col_pick_random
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
                #[cfg(feature = "testing")]
                crate::build::sift_test_col_pick_spool_bytes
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
    index: *mut HostRel,
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
) -> Result<Vec<u32>, SiftError> {
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    let leaf = unsafe { sift_rs_colb_key_leaf(cr.schema, cr.cut, cr.ncut) };
    let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
    if leaf < 0 || rii.1 {
        return Ok(Vec::new());
    }
    let def = unsafe { &*(*cr.schema).cols.add(leaf as usize) };
    let im = unsafe { rel_meta_info(index)? };
    let attno = unsafe { *im.indkey.add((def.attno - 1) as usize) };
    let plain =
        (def.path.is_null() || unsafe { *def.path == 0 }) && (def.flags & SIFT_COLD_DERIVED) == 0;
    let typid = if attno > 0 {
        // SAFETY: caller upholds PG leaf call invariants.
        let rtd =
            unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: heap).try_run()? };
        let rbt = unsafe { pg::scan_get_base_type(core::ptr::null_mut(), rtd.u32s_0, true) }?;
        rbt.0
    } else {
        0
    };
    if !plain || !sift_rs_bld_key_type_ordered(typid) {
        return Ok(Vec::new());
    }
    let ropc = unsafe { pg::scan_get_base_type(core::ptr::null_mut(), typid, true) }?;
    let opc = ropc.1;
    let opc_fam = if opc != 0 {
        let rf = unsafe { pg::get_opclass_family(opc) }?;
        rf
    } else {
        0
    };
    // SAFETY: caller upholds PG leaf call invariants.
    let ril = unsafe { pg_leaf!(RootFormat; i32s_0: 7, p0: heap).try_run()? };
    let ilist = ril.p1;
    let nidx = unsafe { list_len(ilist.cast()) };
    let mut found = Vec::new();
    for i in 0..nidx {
        let oid = unsafe { list_nth_oid(ilist.cast(), i) };
        let bt = unsafe { index_open(oid, ACCESS_SHARE_LOCK)? };
        let rbt = unsafe { pg::scan_get_base_type(bt.cast(), 0, false) }?;
        #[cfg(feature = "testing")]
        let gate_open = crate::build::sift_test_col_btree_gate_open.load(Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        let gate_open = false;
        let ord = rbt.2
            && (gate_open
                || (rbt.3 == i32::from(attno) && rbt.4 == 0 && opc != 0 && opc_fam == rbt.5));
        let keep = ord && rbt.6;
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

fn feed_peek(f: &mut BtFeed) -> Result<bool, SiftError> {
    if f.have {
        return Ok(true);
    }
    if f.done {
        return Ok(false);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe { pg_leaf!(RootPage; i32s_0: 6, p0: f.scan).try_run()? };
    if !r.b0 {
        f.done = true;
        return Ok(false);
    }
    f.entries += 1;
    f.next_blk = r.u32s_0;
    f.next_off = r.u32s_1 as u16;
    f.have = true;
    Ok(true)
}

pub(crate) unsafe fn btree_feed_next_cb(
    arg: *mut c_void,
    pb: *mut c_void,
) -> Result<u32, SiftError> {
    let f = unsafe { &mut *arg.cast::<BtFeed>() };
    if !feed_peek(f)? {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let blk = f.next_blk;
    let run = pb.cast::<BtRunHdr>();
    let offs = unsafe { ptr::addr_of_mut!((*run).off).cast::<u16>() };
    let mut n = 0usize;
    while feed_peek(f)? && f.next_blk == blk && n < f.max_per_page {
        unsafe { *offs.add(n) = f.next_off };
        n += 1;
        f.have = false;
    }
    unsafe { (*run).n = n as u16 };
    Ok(blk)
}

pub(crate) unsafe fn colb_btree_scan(
    b: &mut ColBuild,
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    snap: *mut sift_abi::HostSnap,
    btree: u32,
    rg: Option<&BtRange>,
) -> Result<f64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let bt = index_open(btree, ACCESS_SHARE_LOCK)?;
        let old = mcxt_switch(b.cxt);
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let btrun_sz = rsz.u64s_5 as usize;
        let max_per_page = btrun_sz.saturating_sub(2) / 2;

        let res = (|| -> Result<f64, SiftError> {
            let kleaf = sift_rs_colb_key_leaf(b.r.schema, b.r.cut, b.r.ncut);
            let kdef = (*b.r.schema).cols.add(kleaf as usize);
            let rsl = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true).try_run()?;
            let slot = rsl.p1;
            let res_st = pg::create_executor_state(slot)?;
            let (estate, ec) = (res_st.0, res_st.1);

            let rsc = pg::scan_scan_key_entry_initialize(
                bt.cast(),
                rg.is_some_and(|r| r.nulls),
                rg.is_some_and(|r| r.has_lo),
                rg.map_or(0, |r| r.lo as u64),
                rg.is_some_and(|r| r.has_hi),
                rg.map_or(0, |r| r.hi as u64),
                heap,
                snap,
            )?;
            let mut feed = BtFeed {
                scan: rsc,
                entries: 0,
                have: false,
                done: false,
                next_blk: 0,
                next_off: 0,
                max_per_page,
            };
            let rst = pg::scan_get_access_strategy(
                false,
                heap,
                true,
                ptr::from_mut(&mut feed).cast(),
                btrun_sz as u64,
            )?;
            let stream = rst.1;

            b.spill_tried = true;
            b.spill_final = true;
            let mut aim = sift_colk_aim_rows(b.index);
            if aim == 0 && b.heap_pages > 0 {
                let lim = f1_limit_get(c"unit_rows".as_ptr(), SIFT_COL_UNIT_MAX_ROWS as i64) as f64;
                aim = ((b.total_rows as f64 / f64::from(b.heap_pages) * f64::from(SIFT_SB_PAGES))
                    .min(lim)) as u32;
            }
            b.spill_aim = aim;
            if let Some(r) = rg {
                b.unit_base = r.unit_base;
            }

            (*b.batch).keyed = true;
            (*b.batch).unsorted = true;

            let mut vals = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            let (mut kstart, mut ktail, mut kval) = (false, false, 0i64);
            let mut tuples = 0.0f64;
            #[cfg(feature = "testing")]
            let mut blocks = 0i32;

            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let rnx = pg::read_stream_next_buffer(stream, true)?;
                    if !rnx.1 {
                        break;
                    }
                    let buf = rnx.0;
                    let blk = rnx.3;
                    let run = rnx.2.cast::<BtRunHdr>();
                    let n = (*run).n as usize;
                    let offs = ptr::addr_of!((*run).off).cast::<u16>();
                    #[cfg(feature = "testing")]
                    {
                        blocks += 1;
                    }
                    for &off in sift_pg_base::guard::opt_slice(offs, n) {
                        let rhot = pg::scan_item_pointer_set(
                            buf,
                            blk,
                            u32::from(off),
                            heap,
                            snap,
                            slot,
                            info,
                            estate.cast(),
                            vals.as_mut_ptr().cast(),
                            isnull.as_mut_ptr().cast(),
                        )?;
                        if !rhot {
                            continue;
                        }
                        let root = CItemPointerData {
                            bi_hi: (blk >> 16) as u16,
                            bi_lo: (blk & 0xFFFF) as u16,
                            ip_posid: off,
                        };
                        let mut row: SiftColRowC = core::mem::zeroed();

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

                        {
                            let _ = pg::reset_expr_context(ec);
                        };

                        b.indexed += 1.0;
                        if b.indexed - b.reported >= 1024.0 {
                            colb_report_rows(b);
                        }
                        tuples += 1.0;
                    }

                    {
                        {
                            let _ = pg::exec_clear_tuple(slot);
                        };
                        {
                            let _ = pg::read_stream_end(
                                true,
                                false,
                                buf,
                                core::ptr::null_mut(),
                                core::ptr::null_mut(),
                            );
                        };
                    }
                    if let Some(r) = rg {
                        if r.unit_limit > 0 && b.unit_base > r.unit_limit {
                            return pg_error(
                                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                                &format!(
                                    "sift_col build: a range of the btree needs more units than the {} reserved for it",
                                    r.unit_limit.wrapping_sub(r.unit_base)
                                ),
                                None,
                                Some(
                                    "Drop the btree and build again: the key ranges number their units themselves.",
                                ),
                            );
                        }
                    }

                    pg::scan_check_for_interrupts()?;
                }
                Ok(())
            })();

            let mut rend_sc = pg_leaf!(RootPage; i32s_0: 7, p0: feed.scan);
            let mut rdrp_sl = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);

            {
                {
                    let _ = pg::read_stream_end(false, false, 0, stream, core::ptr::null_mut());
                };
                let _ = rend_sc.try_call();
                let _ = rdrp_sl.try_call();
                {
                    let _ = pg::scan_free_executor_state(estate.cast());
                };
            }
            loop_res?;

            if let Some(r) = rg {
                colb_flush_batch(b)?;
                if !b.held.is_empty() {
                    colb_write_run(b, false)?;
                    b.batch = sift_cbatch_create(b.heldcxt, b.r.schema);
                }

                (*b.batch).keyed = true;
                (*b.batch).unsorted = true;

                if r.unit_limit > 0 && b.unit_base > r.unit_limit {
                    return
                    pg_error(
                        ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                        &format!(
                            "sift_col build: a range of the btree needs more units than the {} reserved for it",
                            r.unit_limit.wrapping_sub(r.unit_base)
                        ),
                        None,
                        Some("Drop the btree and build again: the key ranges number their units themselves."),
                    )

                .map(|()| 0.0);
                }
            }
            #[cfg(feature = "testing")]
            {
                crate::build::sift_test_col_btree_entries.store(feed.entries, Ordering::Relaxed);
                crate::build::sift_test_col_btree_visible.store(tuples as i32, Ordering::Relaxed);
                crate::build::sift_test_col_btree_blocks.store(blocks, Ordering::Relaxed);
            }
            colb_report_rows(b);
            Ok(tuples)
        })();
        let _ = index_close(bt, NO_LOCK);
        mcxt_switch(old);
        res
    }
}

/// Public C entrypoint `sift_col_build_define_gucs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_build_define_gucs() {
    // SAFETY: registers `sift.col_build_source` GUC under `SIFT_TESTING`.
    {
        {
            let _ = unsafe { pg::define_custom_enum_variable() };
        }
    };
}

/// Public PG parallel worker entrypoint `sift_col_btree_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_btree_worker(seg: *mut c_void, toc: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_result(ptr::null_mut(), || {
            crate::build::choose::sift_rs_col_btree_worker(seg, toc)
        });
    }
}

pub(crate) use crate::build::btree_reuse::btree_old_pgclass_cb;
pub(crate) use crate::build::pg::par_build::colb_btree_build_par;
