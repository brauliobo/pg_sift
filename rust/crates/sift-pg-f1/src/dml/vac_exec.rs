use crate::abi::consts::{ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, NO_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_WK_TBL_SETTLE};
use crate::dml::aux_bulk::key_order_vacuum_rs;
use crate::dml::c_prims::emit_pg_msg;
use crate::dml::core::{close_wbuf, load_wbuf_rs, maint_lock, refresh};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblAbortScan, CSiftTblKeyRuns, CSiftTblMaintain, DEFRAG_IDLE_TRIES, DEFRAG_RELOCATE_BYTES,
    DEFRAG_TRIES, Q_F1_GUC_VAL, Q_F1_VAC_FIELDS, SIFT_SB_PAGES, SIFT_TBL_OPT_ASYNC_PROMOTE, SIFT_TBL_OPT_AUTO_DEFRAG,
    SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET, SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE, SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT,
    SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES, SIFT_TBL_SETTLE_STEPS, VACUUM_CLOSE_PAGES, wbuf_page_id,
};
use crate::dml::maint_load::sift_rs_f1_vac_dead_over;
use crate::dml::maint_orch::{promote_rs, settle_rs};
use crate::dml::seg_layout::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs, group_live_rows_rs, merge_rs,
    seg_is_unfrozen,
};
use crate::dml::vac::{
    TombKeep, VacOracle, sift_rs_f1_maint_get_flag, sift_rs_f1_maint_merge_done, sift_rs_f1_maint_pass_worked,
    sift_rs_f1_maint_set_flag, sift_rs_f1_maint_worker_idle, sift_rs_f1_tomb_is_older, tomb_view, vac_dead_has,
    vac_index_dead_has, vac_tomb_keep,
};
use crate::host::{sift_mem_trim_os, sift_scans_paid};
use crate::pg::externs::IsInParallelMode;
use crate::store::pages::{change_page, f1_pages};
use crate::store::space_ops::{sift_maint_cut_nowait, sift_maint_space_worth};
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{cstr_str, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_NAME, sift_tbl_is_table, tbl_q, tbl_q_cstr};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt_current;
use sift_pg_sys::pg::DEBUG2;
use sift_table_f1::relcache::{F1AutoDefragTickInput, F1AutoDefragWatermark, eval_auto_defrag_tick};
use sift_table_f1::vac_engine::{F1VacBatch, FROZEN_XID, SIFT_TBL_REC_DEAD, WbufRecAction};
use sift_table_f1::wbuf::{RecEdit, edit_page_rec, is_overflow_page, page_nrows, page_vblock};
use std::ffi::CString;
const SIFT_WORKER_LOCK_BLKNO: u64 = 3;
const SIFT_WK_TBL_MAINT: i64 = 7;
unsafe extern "C" {
    static sift_maintenance_naptime: c_int;
    static sift_maintenance_cost_delay: c_int;
    static sift_tbl_auto_defrag_max_active: c_int;
}
fn batch_drain_rs(
    rel: *mut HostRel,
    st: &F1TblRel,
    batch: &mut F1VacBatch,
    irel: *mut HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let (any, sb_lo, sb_hi) = batch.prepare_drain();
    if !any {
        return Ok(());
    }
    let mut cleared = 0;
    if sb_lo <= sb_hi {
        cleared = group_bulkdelete_rs(
            rel,
            st.as_host(),
            (vac_dead_has as *mut u8).cast(),
            ptr::from_mut(batch).cast(),
            sb_lo,
            sb_hi,
        )?;
        refresh(rel, st)?;
    }
    if nindexes > 0 {
        crate::table::f2::pg::bulk_delete(
            rel,
            irel.cast(),
            istat.cast(),
            bstrategy.cast(),
            (vac_index_dead_has as *mut u8).cast(),
            ptr::from_mut(batch).cast(),
            nindexes,
        )?;
    }
    batch.finish_drain(cleared);
    Ok(())
}
fn batch_drain_full_rs(
    rel: *mut HostRel,
    st: &F1TblRel,
    batch: &mut F1VacBatch,
    irel: *mut HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    if batch.is_full() {
        batch_drain_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
    }
    Ok(())
}
fn group_dead_rs(
    rel: *mut HostRel,
    st: &F1TblRel,
    batch: &mut F1VacBatch,
    irel: *mut HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let spans: Vec<(u64, u32)> = st.wbufs_copy().iter().map(|s| (s.vbase, s.vcap)).collect();
    let mut oracle = VacOracle::new(st);
    let mut walk = oracle.walk()?;
    while let Some(e) = walk.next_entry()?.map(|e| tomb_view(&e)) {
        batch_drain_full_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
        batch.eval_group_dead_entry(&mut oracle, &e, &spans)?;
    }
    Ok(())
}
fn merge_steps_rs(rel: *mut HostRel, st: &F1TblRel, oldest: u32, cap: u64) -> Result<c_int, SiftError> {
    let (mut bytes, mut steps) = (0u64, 0);
    let max_active = sift_rs_f1_maint_get_flag(2) as c_int;
    while steps == 0 || bytes < cap {
        if crate::table::f2::leaf_fast::maint_busy(i64::from(max_active))? != 0 {
            break;
        }
        let done = merge_rs(rel, st.as_host(), oldest)?;
        if done == 0 {
            break;
        }
        bytes += done;
        steps += 1;
        sift_mem_trim_os();
        crate::table::f2::pg::vacuum_delay()?;
    }
    sift_rs_f1_maint_merge_done(bytes, cap);
    Ok(steps)
}
/// Marks the dead rows of a data page and freezes the old ones; true when it changed the page.
fn vacuum_wbuf_page(
    page: &mut PageBytes,
    generation: u64,
    batch: &mut F1VacBatch,
    oracle: &mut VacOracle<'_>,
) -> Result<bool, SiftError> {
    if is_overflow_page(page) {
        return Ok(false);
    }
    let (vblock, mut changed) = (page_vblock(page), false);
    for off in 1..=page_nrows(page) {
        changed |= edit_page_rec(page, generation, off, |rec| {
            Ok(match batch.eval_wbuf_record(oracle, vblock, off, rec.flags, rec.xmin)? {
                WbufRecAction::Unchanged => None,
                WbufRecAction::MarkDead => Some(RecEdit::Flags(rec.flags | SIFT_TBL_REC_DEAD)),
                WbufRecAction::FreezeXmin => Some(RecEdit::Xmin(FROZEN_XID)),
            })
        })?;
    }
    Ok(changed)
}
fn relation_vacuum_rs(rel: *mut HostRel, params: *mut c_void, bstrategy: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `rel` is open.
    let st = tbl_rel(unsafe { &*rel })?;
    let init = crate::table::f2::pg::vacuum_cutoffs(rel, params.cast())?;
    let (oldest_xmin, oldest_mxact) = (init.xmin, init.oldest);
    let start_ts = crate::table::f2::leaf_fast::timestamp()? as i64;
    let budget = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
    let (elevel, aggressive, do_trunc) = (init.level, init.aggressive, init.truncate);
    let mut batch = F1VacBatch::new(oldest_xmin, budget);
    let mut oracle = VacOracle::new(st);
    let _ = maint_lock(rel, st, true, oldest_xmin)?;
    sift_rs_f1_maint_set_flag(1, 1);
    let mut nindexes = 0;
    let res: Result<(), SiftError> = (|| {
        let ix = crate::table::f2::pg::vacuum_indexes(rel)?;
        nindexes = ix.count;
        let (irel, istat) = (ix.indexes, ix.stats);
        if st.initialized.get() {
            st.tomb_sync_all_res(rel, true)?;
            // SAFETY: `rel` is open.
            let pages = unsafe { f1_pages(rel) };
            for mut seg in st.wbufs_copy() {
                load_wbuf_rs(&pages, &mut seg)?;
                for &blk in &seg.page[..seg.npages as usize] {
                    crate::table::f2::leaf_fast::check_interrupts()?;
                    batch_drain_full_rs(rel, st, &mut batch, irel.cast(), nindexes, istat, bstrategy)?;
                    change_page(&pages, blk, wbuf_page_id(seg.gen_id), |page| {
                        vacuum_wbuf_page(page, seg.gen_id, &mut batch, &mut oracle)
                    })?;
                    crate::table::f2::pg::vacuum_delay()?;
                }
            }
            group_dead_rs(rel, st, &mut batch, irel.cast(), nindexes, istat, bstrategy)?;
            let mut scan = CSiftTblAbortScan::default();
            // SAFETY: reads PostgreSQL's `CurrentMemoryContext`.
            let mut tmp_runs = CSiftTblKeyRuns { mcxt: unsafe { mcxt_current() }, n: 0, cap: 0, run: ptr::null_mut() };
            loop {
                let (mut sb_lo, mut sb_hi) = (u32::MAX, 0u32);
                tmp_runs.n = 0;
                let room = batch.runs_room();
                let done = aborted_runs_rs(rel, st.as_host(), &mut tmp_runs, &mut scan, room, &mut sb_lo, &mut sb_hi)?;
                // SAFETY: `aborted_runs_rs` filled the first `n` runs.
                let runs: Vec<_> = unsafe { opt_slice(tmp_runs.run, tmp_runs.n.max(0) as usize) }
                    .iter()
                    .map(|&[lo, hi]| (lo, hi))
                    .collect();
                if !runs.is_empty() {
                    batch.push_dead_runs(&runs, sb_lo, sb_hi);
                }
                batch_drain_full_rs(rel, st, &mut batch, irel.cast(), nindexes, istat, bstrategy)?;
                if done {
                    break;
                }
            }
            batch_drain_rs(rel, st, &mut batch, irel.cast(), nindexes, istat, bstrategy)?;
            let glive = group_live_rows_rs(rel, st.as_host())?;
            batch.live += glive - batch.group_dead;
        }
        crate::table::f2::pg::cleanup_indexes(
            rel,
            irel.cast(),
            istat.cast(),
            bstrategy.cast(),
            batch.live + batch.dead,
            nindexes,
        )?;
        if st.initialized.get() {
            let rw_budget = crate::table::f2::leaf_fast::rewrite_budget(u64::from(aggressive))?;
            let mcap = sift_rs_f1_maint_get_flag(4);
            let scap = sift_rs_f1_maint_get_flag(3);
            let _ = drop_dead_groups_rs(rel, st.as_host())?;
            close_wbuf(rel, st, VACUUM_CLOSE_PAGES)?;
            let _ = promote_rs(rel, st.as_host(), oldest_xmin, true)?;
            let _ = freeze_groups_rs(rel, st.as_host(), oldest_xmin)?;
            let _ = merge_steps_rs(rel, st, oldest_xmin, mcap.min(rw_budget))?;
            if sift_rs_f1_maint_get_flag(5) != 0 && rw_budget < mcap {
                crate::table::f2::pg::vacuum_deferred(sift_rs_f1_maint_get_flag(6), elevel)?;
            }
            crate::table::f2::pg::net_refresh(rel, st.as_host().cast())?;
            let mut walk = oracle.walk()?;
            while let Some(e) = walk.next_entry()?.map(|e| tomb_view(&e)) {
                batch.note_passed_entry(&mut oracle, &e)?;
            }
            drop(walk);
            batch.sort_passed();
            let mut changes = false;
            let mut keep = TombKeep { batch: &mut batch, oracle };
            let mut walk = oracle.walk()?;
            while let Some(e) = walk.next_entry()? {
                changes |= keep.keep(e)? != Some(e);
            }
            drop(walk);
            if changes {
                crate::table::f2::pg::tomb_rewrite(
                    rel,
                    oracle.tomb_log().cast(),
                    (vac_tomb_keep as *mut u8).cast(),
                    (&raw mut keep).cast(),
                )?;
                refresh(rel, st)?;
            }
            let cap = crate::table::f2::leaf_fast::rewrite_cap()?.min(scap);
            crate::table::f2::pg::recycle(rel, do_trunc, cap, elevel)?;
            for s in st.dir_segs_copy() {
                if seg_is_unfrozen(u32::from(s.kind), u32::from(s.flags), u32::from(s.format), s.reserved) {
                    batch.note_xid(s.reserved);
                }
            }
        }
        Ok(())
    })();
    sift_rs_f1_maint_set_flag(1, 0);
    // SAFETY: matches `maint_lock` above.
    unsafe { crate::table::f2::pg::sift_table_pg_maint_unlock(rel.cast()) };
    res?;
    let nblks = crate::table::f2::pg::blocks(rel)? as u64;
    crate::table::f2::pg::update_relstats(
        rel,
        nblks as u32,
        batch.live,
        batch.newest_kept,
        oldest_mxact,
        nindexes > 0,
    )?;
    crate::table::f2::pg::report_vacuum(rel, batch.live, batch.dead, start_ts)?;
    // SAFETY: `rel` is open.
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
    emit_pg_msg(
        i64::from(elevel),
        &format!(
            "table \"{rname}\": rows: {} removed in {} batches, {:.0} remain, {:.0} are dead but not yet removable",
            batch.removed, batch.batches, batch.live, batch.dead
        ),
        None,
        None,
    )?;
    key_order_vacuum_rs(rel, st.as_host())?;
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_relation_vacuum(
    rel: *mut HostRel,
    params: *mut c_void,
    bstrategy: *mut sift_pg_base::sys::pg::BufferAccessStrategyData,
) {
    // SAFETY: PostgreSQL passes an open relation and valid vacuum parameters.
    unsafe { tbl_pg_void(rel, || relation_vacuum_rs(rel, params, bstrategy.cast())) };
}
pub(crate) fn maintain_rs(
    rel: *mut HostRel,
    background: bool,
    clear: bool,
    r: &mut CSiftTblMaintain,
) -> Result<(), SiftError> {
    // SAFETY: `rel` is open.
    let st = tbl_rel(unsafe { &*rel })?;
    let oldest = crate::table::f2::pg::oldest_xid(rel)?;
    let rw_cap = crate::table::f2::leaf_fast::rewrite_cap()?;
    let nblks = crate::table::f2::pg::blocks(rel)?;
    *r = CSiftTblMaintain { blocks_before: nblks, blocks_after: nblks, ..Default::default() };
    refresh(rel, st)?;
    if !st.initialized.get() {
        return Ok(());
    }
    if !maint_lock(rel, st, false, oldest)? {
        r.busy = true;
        return Ok(());
    }
    sift_rs_f1_maint_set_flag(1, 1);
    let res: Result<(), SiftError> = (|| {
        close_wbuf(rel, st, VACUUM_CLOSE_PAGES)?;
        r.promoted = promote_rs(rel, st.as_host(), oldest, false)?;
        if clear {
            let vbud = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
            let mut batch = F1VacBatch::new(oldest, vbud);
            st.tomb_sync_all_res(rel, true)?;
            group_dead_rs(rel, st, &mut batch, ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut())?;
            batch_drain_rs(rel, st, &mut batch, ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut())?;
            r.dead_rows = batch.cleared;
        }
        let _ = drop_dead_groups_rs(rel, st.as_host())?;
        let _ = freeze_groups_rs(rel, st.as_host(), oldest)?;
        r.merged = merge_steps_rs(rel, st, oldest, sift_rs_f1_maint_get_flag(4))?;
        let space_cap = if background { rw_cap.min(DEFRAG_RELOCATE_BYTES) } else { rw_cap };
        sift_maint_cut_nowait(true);
        let trunc = crate::table::f2::tuple::vacuum_truncate(rel.cast())? != 0;
        crate::table::f2::pg::recycle(rel, trunc, space_cap, DEBUG2)?;
        Ok(())
    })();
    sift_maint_cut_nowait(false);
    sift_rs_f1_maint_set_flag(1, 0);
    // SAFETY: matches `maint_lock` above.
    unsafe { crate::table::f2::pg::sift_table_pg_maint_unlock(rel.cast()) };
    res?;
    r.blocks_after = crate::table::f2::pg::blocks(rel)?;
    Ok(())
}
pub unsafe extern "C" fn sift_tbl_maintain(rel: *mut HostRel, background: bool, clear: bool, r: *mut CSiftTblMaintain) {
    // SAFETY: caller passes an open relation and valid `CSiftTblMaintain`.
    unsafe { tbl_pg_void(rel, || maintain_rs(rel, background, clear, &mut *r)) };
}
fn removable_tombs_rs(rel: *mut HostRel, st: &F1TblRel, all: bool) -> Result<u64, SiftError> {
    let horizon = crate::table::f2::pg::oldest_xid(rel)?;
    st.tomb_sync_void(rel, all);
    let mut walk = VacOracle::new(st).walk()?;
    let mut n = 0u64;
    while let Some(e) = walk.next_entry()? {
        n += u64::from(sift_rs_f1_tomb_is_older(e.xid, horizon));
    }
    Ok(n)
}
pub(crate) fn scan_note(rel: *mut HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    if !st.initialized.get() {
        return Ok(());
    }
    crate::table::f2::pg::flush_reads(rel, st.dir_meta_ptr().cast(), st.dir_meta_reads_ptr().cast())?;
    Ok(())
}
pub(crate) fn scan_note_rs(rel: *mut HostRel, st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    scan_note(rel, unsafe { F1TblRel::from_host(st.cast()) })
}
pub(crate) fn settle_async(rel: *mut HostRel, st: &F1TblRel) -> Result<bool, SiftError> {
    if !f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_ASYNC_PROMOTE)
        || sift_rs_f1_maint_get_flag(1) != 0
        || st.dir_pressure()
    {
        return Ok(false);
    }
    if tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 6) == 0 {
        return Ok(false);
    }
    if crate::table::f2::pg::request_worker(rel, SIFT_WK_TBL_SETTLE as i32)? {
        st.settle_horizon.set(crate::table::f2::pg::oldest_xid(rel)?);
    }
    Ok(true)
}
pub(crate) fn auto_defrag_tick(rel: *mut HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    // SAFETY: `IsInParallelMode` is a read-only PostgreSQL backend query.
    if !f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_AUTO_DEFRAG) || unsafe { IsInParallelMode() } {
        return Ok(());
    }
    let now = crate::table::f2::leaf_fast::timestamp()? as i64;
    // SAFETY: `sift_maintenance_naptime` is a plain `c_int` GUC.
    let nap = i64::from(unsafe { sift_maintenance_naptime }) * 1000;
    if now - st.defrag_at.get() < nap {
        return Ok(());
    }
    st.defrag_at.set(now);
    if sift_rs_f1_maint_get_flag(1) != 0 || tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 6) == 0 {
        return Ok(());
    }
    refresh(rel, st)?;
    if !st.initialized.get() {
        return Ok(());
    }
    let entries = crate::table::f2::pg::tomb_entries(rel, st.dir.get().cast())?;
    // SAFETY: `rel` is open and `st.dir` holds a live metapage.
    let scans = unsafe { sift_scans_paid(rel, st.dir_meta_ptr().cast()) };
    let tomb_over = crate::tomb::tomb::sift_tomb_over(entries);
    let tomb_press = crate::tomb::tomb::sift_tomb_pressure(entries);
    let defrag_scans = st.defrag_scans.get();
    let next_vb = st.dir_next_vb();
    let d_scans = scans - scans.min(defrag_scans);
    let tombs = if tomb_over {
        entries
    } else if tomb_press || sift_rs_f1_vac_dead_over(next_vb, u64::from(SIFT_SB_PAGES), entries, d_scans) {
        removable_tombs_rs(rel, st, false)?
    } else {
        st.defrag_tombs.set(0);
        if entries == 0 {
            st.defrag_scans.set(scans);
        }
        0
    };
    let nblocks = crate::table::f2::pg::blocks(rel)?;
    let mut fs = [0u64; 5];
    crate::table::f2::pg::free_stats(rel, fs.as_mut_ptr().cast())?;
    let free_blocks = fs[2] as i64;
    let space_worth = sift_maint_space_worth(free_blocks, nblocks);
    let previous = F1AutoDefragWatermark {
        defrag_tombs: st.defrag_tombs.get(),
        defrag_scans: 0,
        defrag_free: st.defrag_free.get(),
        defrag_vblock: st.defrag_vblock.get(),
    };
    let dead_over = sift_rs_f1_vac_dead_over(next_vb, u64::from(SIFT_SB_PAGES), tombs, d_scans);
    let free_pct = f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT);
    let decision = eval_auto_defrag_tick(
        previous,
        F1AutoDefragTickInput {
            next_vblock: next_vb,
            entries,
            tombs,
            scans,
            nblocks,
            free_blocks,
            free_pct,
            tomb_pressure: tomb_press,
            dead_over,
            space_worth,
        },
    );
    st.defrag_tombs.set(decision.watermark.defrag_tombs);
    st.defrag_free.set(decision.watermark.defrag_free);
    st.defrag_vblock.set(decision.watermark.defrag_vblock);
    if !decision.request_maint {
        if st.has_sealed_wbuf() && st.settle_horizon.get() != crate::table::f2::pg::oldest_xid(rel)? {
            let _ = settle_async(rel, st)?;
        }
        return Ok(());
    }
    if crate::table::f2::pg::request_worker(rel, SIFT_WK_TBL_MAINT as i32)? {
        st.defrag_tombs.set(tombs);
        st.defrag_scans.set(scans);
        st.defrag_free.set(free_blocks);
        refresh(rel, st)?;
    }
    Ok(())
}
pub(crate) fn auto_defrag_tick_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    auto_defrag_tick(rel, unsafe { F1TblRel::from_host(st) })
}
fn worker_pass_rs(relid: u32, settle_only: bool, r: &mut CSiftTblMaintain) -> Result<bool, SiftError> {
    *r = CSiftTblMaintain { busy: true, ..Default::default() };
    sift_rs_f1_maint_set_flag(5, 0);
    crate::table::f2::leaf_fast::statement_start()?;
    crate::table::f2::pg::start_transaction()?;
    let mut rel = ptr::null_mut();
    let mut locked = false;
    if crate::table::f2::pg::try_lock_relation(relid, SHARE_UPDATE_EXCLUSIVE_LOCK)? {
        rel = crate::table::f2::pg::try_open_table(relid, NO_LOCK)?;
        if !rel.is_null() {
            // SAFETY: `rel` was just opened by `try_open_table`.
            locked = unsafe { sift_tbl_is_table(rel) }
                && crate::table::f2::pg::try_lock_page(rel, SIFT_WORKER_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
        }
    }
    let mut ran = false;
    let pass_res: Result<(), SiftError> = (|| {
        if !rel.is_null() && locked {
            // SAFETY: `rel` is open.
            let st = tbl_rel(unsafe { &*rel })?;
            let budget = f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET);
            sift_rs_f1_maint_set_flag(4, if budget > 0 { (budget as u64) << 20 } else { u64::MAX });
            if !settle_only {
                let coal = f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE);
                let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 101 | (i64::from(coal) << 8));
            }
            refresh(rel, st)?;
            let entries = crate::table::f2::pg::tomb_entries(rel, st.dir.get().cast())?;
            // SAFETY: `rel` is open and `st.dir` holds a live metapage.
            let scans = unsafe { sift_scans_paid(rel, st.dir_meta_ptr().cast()) };
            let tomb_press = crate::tomb::tomb::sift_tomb_pressure(entries);
            if settle_only {
                let oldest = crate::table::f2::pg::oldest_xid(rel)?;
                r.promoted = settle_rs(rel, st.as_host(), oldest, false, SIFT_TBL_SETTLE_STEPS)?;
                r.blocks_after = crate::table::f2::pg::blocks(rel)?;
            } else {
                let tombs = removable_tombs_rs(rel, st, true)?;
                let wtombs = sift_rs_f1_maint_get_flag(7);
                let wscans = sift_rs_f1_maint_get_flag(8);
                let next_vb = st.dir_next_vb();
                if tombs > wtombs
                    && (tomb_press
                        || sift_rs_f1_vac_dead_over(
                            next_vb,
                            u64::from(SIFT_SB_PAGES),
                            tombs,
                            scans - scans.min(wscans),
                        ))
                {
                    if f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES) {
                        let nblks = crate::table::f2::pg::blocks(rel)?;
                        *r = CSiftTblMaintain { blocks_before: nblks, ..Default::default() };
                        sift_rs_f1_maint_set_flag(3, DEFRAG_RELOCATE_BYTES);
                        let trunc = crate::table::f2::tuple::vacuum_truncate(rel.cast())?;
                        crate::table::f2::pg::vacuum_relation(rel, trunc != 0)?;
                        r.blocks_after = crate::table::f2::pg::blocks(rel)?;
                    } else {
                        maintain_rs(rel, true, true, r)?;
                    }
                    sift_rs_f1_maint_set_flag(5, 1);
                    refresh(rel, st)?;
                    sift_rs_f1_maint_set_flag(6, removable_tombs_rs(rel, st, true)?);
                    // SAFETY: `rel` is open and `st.dir` holds a live metapage.
                    let sc2 = unsafe { sift_scans_paid(rel, st.dir_meta_ptr().cast()) };
                    sift_rs_f1_maint_set_flag(7, sc2);
                } else {
                    maintain_rs(rel, true, false, r)?;
                }
            }
            ran = true;
        }
        Ok(())
    })();
    if !rel.is_null() {
        if locked {
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_WORKER_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
        }
        let _ = crate::table::f2::pg::close_table(rel, NO_LOCK);
    }
    pass_res?;
    let _ = crate::table::f2::pg::commit_transaction();
    Ok(ran)
}
fn maint_worker_rs(main_arg: usize, settle_only: bool) -> Result<(), SiftError> {
    let start_ts = crate::table::f2::leaf_fast::timestamp()? as i64;
    let errcb = Box::into_raw(Box::new([0u8; 32]));
    let relid = crate::table::f2::pg::worker_connect(errcb.cast(), main_arg)?;
    // SAFETY: `sift_maintenance_cost_delay` is a plain `c_int` GUC.
    let cd = CString::new(format!("{}", unsafe { sift_maintenance_cost_delay })).unwrap_or_default();
    crate::table::f2::pg::set_config(c"vacuum_cost_delay".as_ptr().cast_mut(), cd.as_ptr().cast_mut())?;
    crate::table::f2::pg::vacuum_costs()?;
    if !settle_only {
        // SAFETY: `sift_tbl_auto_defrag_max_active` is a plain `c_int` GUC.
        sift_rs_f1_maint_set_flag(2, unsafe { sift_tbl_auto_defrag_max_active } as u64);
    }
    let max_active = sift_rs_f1_maint_get_flag(2) as c_int;
    if crate::table::f2::leaf_fast::maint_busy(i64::from(max_active))? != 0 {
        return Ok(());
    }
    let mut r = CSiftTblMaintain::default();
    if !worker_pass_rs(relid, settle_only, &mut r)? {
        return Ok(());
    }
    let mut idle = sift_rs_f1_maint_worker_idle(
        true,
        !settle_only,
        sift_rs_f1_maint_pass_worked(r.promoted, r.merged, r.blocks_before, r.blocks_after),
        0,
    );
    for _ in 0..DEFRAG_TRIES {
        if idle >= DEFRAG_IDLE_TRIES {
            break;
        }
        let before = r.blocks_after;
        // SAFETY: `sift_maintenance_naptime` is a plain `c_int` GUC.
        let nap = (unsafe { sift_maintenance_naptime } / 4).max(100);
        crate::table::f2::pg::worker_nap(nap)?;
        if crate::table::f2::leaf_fast::maint_busy(i64::from(max_active))? != 0
            || !worker_pass_rs(relid, settle_only, &mut r)?
        {
            break;
        }
        idle = sift_rs_f1_maint_worker_idle(
            false,
            false,
            sift_rs_f1_maint_pass_worked(r.promoted, r.merged, before, r.blocks_after),
            idle,
        );
    }
    crate::table::f2::leaf_fast::statement_start()?;
    crate::table::f2::pg::start_transaction()?;
    let rel = crate::table::f2::pg::try_open_table(relid, ACCESS_SHARE_LOCK)?;
    if !rel.is_null() {
        let nb = crate::table::f2::pg::blocks(rel)? as u64;
        let _ = crate::table::f2::pg::log_maintenance(
            rel,
            c"table maintenance worker finished".as_ptr().cast_mut(),
            start_ts,
            (nb * (BLCKSZ as u64)) as i64,
            -1,
        );
        let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
    }
    crate::table::f2::pg::commit_transaction()?;
    Ok(())
}
pub unsafe extern "C" fn sift_tbl_maint_worker_main(main_arg: usize) {
    // SAFETY: PostgreSQL invokes this background worker entry point.
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, false)) };
}
pub unsafe extern "C" fn sift_tbl_settle_worker_main(main_arg: usize) {
    // SAFETY: PostgreSQL invokes this background worker entry point.
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, true)) };
}
