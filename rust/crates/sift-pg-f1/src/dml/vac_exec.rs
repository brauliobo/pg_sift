use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, NO_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_PAGE_DATA_OFFSET,
    SIFT_WK_TBL_SETTLE, TBL_WBUF_HDR_PAGE_OFF,
};
use crate::dml::aux_bulk::key_order_vacuum_rs;
use crate::dml::c_prims::{
    UnlockReleaseBuffer, dir_off, emit_pg_msg, ptr_at, rd_at, rel_off, wr_at,
};
use crate::dml::core::{close_wbuf_rs, dir_pressure_rs, maint_lock_rs, refresh_rs, wbuf_page_rs};
use crate::dml::core_orch::{sift_tbl_page_rec, tbl_rel_impl};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblAbortScan, CSiftTblKeyRuns, CSiftTblMaintain, CSiftTblRec, CSiftTblSeg,
    DEFRAG_IDLE_TRIES, DEFRAG_RELOCATE_BYTES, DEFRAG_TRIES, Q_F1_GUC_VAL, Q_F1_VAC_FIELDS,
    SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_SB_PAGES, SIFT_SEG_WBUF_SEALED,
    SIFT_TBL_OPT_ASYNC_PROMOTE, SIFT_TBL_OPT_AUTO_DEFRAG, SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET,
    SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE, SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT,
    SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES, SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF, SIFT_TBL_SEG_WBUF,
    SIFT_TBL_SETTLE_STEPS, VACUUM_CLOSE_PAGES,
};
use crate::dml::maint_load::sift_rs_f1_vac_dead_over;
use crate::dml::maint_orch::{promote_rs, settle_rs};
use crate::dml::seg_layout::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs,
    group_live_rows_rs, merge_rs, seg_is_unfrozen,
};
use crate::dml::seg_maint::dir_segs;
use crate::dml::vac::{
    CF1TombCtx, CF1VacSummary, CF1WbufSpan, sift_rs_f1_maint_get_flag, sift_rs_f1_maint_merge_done,
    sift_rs_f1_maint_pass_worked, sift_rs_f1_maint_set_flag, sift_rs_f1_maint_worker_idle,
    sift_rs_f1_tomb_is_older, sift_rs_f1_vac_batch_add_runs, sift_rs_f1_vac_batch_finish_drain,
    sift_rs_f1_vac_batch_free, sift_rs_f1_vac_batch_is_full, sift_rs_f1_vac_batch_new,
    sift_rs_f1_vac_batch_prepare_drain, sift_rs_f1_vac_batch_runs_room, sift_rs_f1_vac_dead_has,
    sift_rs_f1_vac_eval_wbuf_rec, sift_rs_f1_vac_group_dead_step, sift_rs_f1_vac_index_dead_has,
    sift_rs_f1_vac_note_and_live, sift_rs_f1_vac_note_passed_step, sift_rs_f1_vac_sort_passed,
    sift_rs_f1_vac_summary, sift_rs_f1_vac_tomb_keep,
};
use crate::host::{sift_mem_trim_os, sift_scans_paid};
use crate::pg::externs::IsInParallelMode;
use crate::store::relocate::sift_store_relocated_block;
use crate::store::space_ops::{sift_maint_cut_nowait, sift_maint_space_worth};
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{cstr_str, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_NAME, sift_tbl_is_table, tbl_q, tbl_q_cstr};
use crate::tomb::entry::{
    sift_tomb_sync, sift_tomb_sync_all, sift_tomb_walk_begin, sift_tomb_walk_next,
};
use crate::tomb::iter::sift_tomb_walk_end;
use crate::tomb::tomb::{sift_tomb_over, sift_tomb_pressure};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_table_f1::relcache::{
    F1AutoDefragTickInput, F1AutoDefragWatermark, eval_auto_defrag_tick,
};
use std::ffi::CString;
const SIFT_WORKER_LOCK_BLKNO: u64 = 3;
const SIFT_WK_TBL_MAINT: i64 = 7;
const PG_DEBUG2: i64 = 13;
unsafe extern "C" {
    static sift_maintenance_naptime: c_int;
    static sift_maintenance_cost_delay: c_int;
    static sift_tbl_auto_defrag_max_active: c_int;
}
unsafe extern "C" fn relocate_page_cb(page: *mut c_void, map: *const c_void) {
    unsafe {
        let ptype: u16 = rd_at(page, BLCKSZ - 16);
        let pgen: u64 = rd_at(page, BLCKSZ - 8);
        if ptype == SIFT_PT_WBUFHEADER {
            let npages: u32 = rd_at(page, TBL_WBUF_HDR_PAGE_OFF + 20);
            let pages = ptr_at(page.cast(), TBL_WBUF_HDR_PAGE_OFF + 24).cast::<u32>();
            for i in 0..npages as usize {
                *pages.add(i) = sift_store_relocated_block(*pages.add(i), map.cast());
            }
        } else if ptype == SIFT_PT_WBUFDATA {
            let flags: u16 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 6);
            if (flags & SIFT_TBL_PAGE_OVFDATA) != 0 {
                let ovf: u32 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 12);
                wr_at(
                    page,
                    SIFT_PAGE_DATA_OFFSET + 12,
                    sift_store_relocated_block(ovf, map.cast()),
                );
            } else {
                let nr: u16 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 4);
                for i in 1..=u32::from(nr) {
                    let rec = sift_tbl_page_rec(page.cast(), pgen, i)
                        .cast::<CSiftTblRec>()
                        .cast_mut();
                    if !rec.is_null() && ((*rec).flags & SIFT_TBL_REC_OVF) != 0 {
                        (*rec).aux = sift_store_relocated_block((*rec).aux, map.cast());
                    }
                }
            }
        }
    }
}
use crate::dml::core::st_opts;
fn batch_drain_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    batch: *mut c_void,
    irel: *mut sift_abi::HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let (mut sb_lo, mut sb_hi, mut cleared) = (u32::MAX, 0u32, 0i64);
    if !unsafe { sift_rs_f1_vac_batch_prepare_drain(batch.cast(), &mut sb_lo, &mut sb_hi) } {
        return Ok(());
    }
    if sb_lo <= sb_hi {
        cleared = group_bulkdelete_rs(
            rel,
            st,
            (sift_rs_f1_vac_dead_has as *mut u8).cast(),
            batch,
            sb_lo,
            sb_hi,
        )?;
        refresh_rs(rel, st)?;
    }
    if nindexes > 0 {
        crate::table::f2::pg::bulk_delete(
            rel,
            irel.cast(),
            istat.cast(),
            bstrategy.cast(),
            (sift_rs_f1_vac_index_dead_has as *mut u8).cast(),
            batch,
            nindexes,
        )?;
    }
    unsafe { sift_rs_f1_vac_batch_finish_drain(batch.cast(), cleared) };
    Ok(())
}
fn batch_drain_full_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    batch: *mut c_void,
    irel: *mut sift_abi::HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    if unsafe { sift_rs_f1_vac_batch_is_full(batch.cast()) } {
        batch_drain_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
    }
    Ok(())
}
fn group_dead_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    batch: *mut c_void,
    irel: *mut sift_abi::HostRel,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *const CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    let spans: Vec<CF1WbufSpan> = if nwbuf > 0 {
        unsafe { crate::guard::opt_slice(wbuf, nwbuf) }
            .iter()
            .map(|s| CF1WbufSpan {
                vbase: s.vbase,
                vcap: s.vcap,
                pad: 0,
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut walk = [0u8; 72];
    let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
    unsafe { sift_tomb_walk_begin(walk.as_mut_ptr().cast(), tomb_ptr.cast()) };
    let res: Result<(), SiftError> = (|| {
        loop {
            let e = unsafe { sift_tomb_walk_next(walk.as_mut_ptr().cast()) };
            if e.is_null() {
                break;
            }
            batch_drain_full_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
            unsafe {
                sift_rs_f1_vac_group_dead_step(
                    batch.cast(),
                    st,
                    e,
                    opt_slice(
                        if spans.is_empty() {
                            ptr::null()
                        } else {
                            spans.as_ptr()
                        },
                        (nwbuf as c_int).max(0) as usize,
                    ),
                );
            }
        }
        Ok(())
    })();
    unsafe { sift_tomb_walk_end(walk.as_mut_ptr().cast()) };
    res
}
fn merge_steps_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    cap: u64,
) -> Result<c_int, SiftError> {
    let (mut bytes, mut steps) = (0u64, 0);
    let max_active = sift_rs_f1_maint_get_flag(2) as c_int;
    while steps == 0 || bytes < cap {
        if crate::table::f2::leaf_fast::maint_busy(i64::from(max_active))? != 0 {
            break;
        }
        let done = merge_rs(rel, st, oldest)?;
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
fn relation_vacuum_rs(
    rel: *mut sift_abi::HostRel,
    params: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let init = crate::table::f2::pg::vacuum_cutoffs(rel, params.cast())?;
    let oldest_xmin = init.xmin;
    let oldest_mxact = init.oldest;
    let start_ts = crate::table::f2::leaf_fast::timestamp()? as i64;
    let budget = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
    let elevel = init.level;
    let aggressive = init.aggressive;
    let do_trunc = init.truncate;
    let batch = sift_rs_f1_vac_batch_new(oldest_xmin, budget);
    let _ = maint_lock_rs(rel, st.cast(), true, oldest_xmin)?;
    sift_rs_f1_maint_set_flag(1, 1);
    let mut nindexes = 0;
    let mut sum = CF1VacSummary::default();
    let res: Result<(), SiftError> = (|| {
        let ix = crate::table::f2::pg::vacuum_indexes(rel)?;
        nindexes = ix.count;
        let irel = ix.indexes;
        let istat = ix.stats;
        if unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_sync_all(rel, tomb_ptr.cast()) };
            let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
            let wbuf: *const CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
            for i in 0..nwbuf {
                let mut seg = unsafe { *wbuf.add(i) };
                seg.npages = 0;
                let _ = wbuf_page_rs(rel, &mut seg, 0)?;
                for p in 0..seg.npages {
                    crate::table::f2::leaf_fast::check_interrupts()?;
                    batch_drain_full_rs(
                        rel,
                        st.cast(),
                        batch,
                        irel.cast(),
                        nindexes,
                        istat,
                        bstrategy,
                    )?;
                    let buf = crate::table::f2::pg::lock_segment(rel, (&raw mut seg).cast(), p)?;
                    let mut xs = [0u8; 80];
                    let p_res: Result<(), SiftError> = (|| {
                        crate::table::f2::pg::xlog_start(rel, xs.as_mut_ptr().cast())?;
                        let page =
                            crate::table::f2::pg::xlog_register(xs.as_mut_ptr().cast(), 0, buf)?;
                        let flags: u16 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 6) };
                        let mut ch = false;
                        if (flags & SIFT_TBL_PAGE_OVFDATA) == 0 {
                            let nr: u16 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 4) };
                            let vb: u32 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 8) };
                            let pgen: u64 = unsafe { rd_at(page, BLCKSZ - 8) };
                            for off in 1..=u32::from(nr) {
                                let rec = unsafe { sift_tbl_page_rec(page.cast(), pgen, off) }
                                    .cast::<CSiftTblRec>()
                                    .cast_mut();
                                if !rec.is_null()
                                    && unsafe {
                                        sift_rs_f1_vac_eval_wbuf_rec(
                                            batch.cast(),
                                            st.cast(),
                                            vb,
                                            off as u16,
                                            &mut (*rec).flags,
                                            &mut (*rec).xmin,
                                        )
                                    }
                                {
                                    ch = true;
                                }
                            }
                        }
                        let _ = if ch {
                            crate::table::f2::pg::xlog_finish(xs.as_mut_ptr().cast())
                        } else {
                            crate::table::f2::pg::xlog_abort(xs.as_mut_ptr().cast())
                        }?;
                        Ok(())
                    })();
                    unsafe { UnlockReleaseBuffer(buf) };
                    p_res?;
                    crate::table::f2::pg::vacuum_delay()?;
                }
            }
            group_dead_rs(
                rel,
                st.cast(),
                batch,
                irel.cast(),
                nindexes,
                istat,
                bstrategy,
            )?;
            let mut scan = CSiftTblAbortScan::default();
            let mut tmp_runs = CSiftTblKeyRuns {
                mcxt: core::ptr::with_exposed_provenance_mut::<sift_abi::HostMemCtx>(tbl_q(
                    Q_F1_VAC_FIELDS,
                    ptr::null(),
                    ptr::null(),
                    1,
                )
                    as usize),
                n: 0,
                cap: 0,
                run: ptr::null_mut(),
            };
            loop {
                let (mut sb_lo, mut sb_hi) = (u32::MAX, 0u32);
                tmp_runs.n = 0;
                let room = unsafe { sift_rs_f1_vac_batch_runs_room(batch.cast()) };
                let done = aborted_runs_rs(
                    rel,
                    st.cast(),
                    &mut tmp_runs,
                    &mut scan,
                    room,
                    &mut sb_lo,
                    &mut sb_hi,
                )?;
                if tmp_runs.n > 0 {
                    unsafe {
                        sift_rs_f1_vac_batch_add_runs(
                            batch.cast(),
                            tmp_runs.run,
                            tmp_runs.n,
                            sb_lo,
                            sb_hi,
                        )
                    };
                }
                batch_drain_full_rs(
                    rel,
                    st.cast(),
                    batch,
                    irel.cast(),
                    nindexes,
                    istat,
                    bstrategy,
                )?;
                if done {
                    break;
                }
            }
            batch_drain_rs(
                rel,
                st.cast(),
                batch,
                irel.cast(),
                nindexes,
                istat,
                bstrategy,
            )?;
            let glive = group_live_rows_rs(rel, st.cast())?;
            unsafe { sift_rs_f1_vac_note_and_live(batch.cast(), 0, true, glive) };
        }
        unsafe { sift_rs_f1_vac_summary(batch.cast(), &mut sum) };
        crate::table::f2::pg::cleanup_indexes(
            rel,
            irel.cast(),
            istat.cast(),
            bstrategy.cast(),
            sum.live + sum.dead,
            nindexes,
        )?;
        if unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
            let rw_budget = crate::table::f2::leaf_fast::rewrite_budget(u64::from(aggressive))?;
            let mcap = sift_rs_f1_maint_get_flag(4);
            let scap = sift_rs_f1_maint_get_flag(3);
            let _ = drop_dead_groups_rs(rel, st.cast())?;
            close_wbuf_rs(rel, st.cast(), VACUUM_CLOSE_PAGES)?;
            let _ = promote_rs(rel, st.cast(), oldest_xmin, true)?;
            let _ = freeze_groups_rs(rel, st.cast(), oldest_xmin)?;
            let _ = merge_steps_rs(rel, st.cast(), oldest_xmin, mcap.min(rw_budget))?;
            if sift_rs_f1_maint_get_flag(5) != 0 && rw_budget < mcap {
                crate::table::f2::pg::vacuum_deferred(sift_rs_f1_maint_get_flag(6), elevel)?;
            }
            crate::table::f2::pg::net_refresh(rel, st.cast())?;
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
            let mut tctx = CF1TombCtx {
                batch,
                st: st.cast(),
                tomb: tomb_ptr,
            };
            let mut w1 = [0u8; 72];
            unsafe { sift_tomb_walk_begin(w1.as_mut_ptr().cast(), tomb_ptr.cast()) };
            loop {
                let e = unsafe { sift_tomb_walk_next(w1.as_mut_ptr().cast()) };
                if e.is_null() {
                    break;
                }
                unsafe { sift_rs_f1_vac_note_passed_step(batch.cast(), st.cast(), tomb_ptr, e) };
            }
            unsafe {
                sift_tomb_walk_end(w1.as_mut_ptr().cast());
                sift_rs_f1_vac_sort_passed(batch.cast());
            }
            let mut changes = false;
            let mut w2 = [0u8; 72];
            unsafe { sift_tomb_walk_begin(w2.as_mut_ptr().cast(), tomb_ptr.cast()) };
            loop {
                let e = unsafe { sift_tomb_walk_next(w2.as_mut_ptr().cast()) };
                if e.is_null() {
                    break;
                }
                let ep = e;
                let x_before = unsafe { (*ep).xid };
                let kept = unsafe { sift_rs_f1_vac_tomb_keep(ep, (&raw mut tctx).cast()) };
                let x_after = unsafe { (*ep).xid };
                if !kept || x_after != x_before {
                    changes = true;
                }
            }
            unsafe { sift_tomb_walk_end(w2.as_mut_ptr().cast()) };
            if changes {
                crate::table::f2::pg::tomb_rewrite(
                    rel,
                    tomb_ptr.cast(),
                    (sift_rs_f1_vac_tomb_keep as *mut u8).cast(),
                    (&raw mut tctx).cast(),
                )?;
                refresh_rs(rel, st.cast())?;
            }
            let cap = crate::table::f2::leaf_fast::rewrite_cap()?.min(scap);
            crate::table::f2::pg::recycle(
                rel,
                (relocate_page_cb as *mut u8).cast(),
                do_trunc,
                cap,
                elevel,
            )?;
            for s in unsafe { dir_segs(st.cast()) } {
                if seg_is_unfrozen(
                    u32::from(s.kind),
                    u32::from(s.flags),
                    u32::from(s.format),
                    s.reserved,
                ) {
                    unsafe { sift_rs_f1_vac_note_and_live(batch.cast(), s.reserved, false, 0.0) };
                }
            }
        }
        unsafe { sift_rs_f1_vac_summary(batch.cast(), &mut sum) };
        Ok(())
    })();
    sift_rs_f1_maint_set_flag(1, 0);
    unsafe {
        sift_rs_f1_vac_batch_free(batch.cast());
        crate::table::f2::pg::sift_table_pg_maint_unlock(rel.cast());
    }
    res?;
    let nblks = crate::table::f2::pg::blocks(rel)? as u64;
    crate::table::f2::pg::update_relstats(
        rel,
        nblks as u32,
        sum.live,
        sum.newest_kept,
        oldest_mxact,
        nindexes > 0,
    )?;
    crate::table::f2::pg::report_vacuum(rel, sum.live, sum.dead, start_ts)?;
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
    emit_pg_msg(
        i64::from(elevel),
        &format!(
            "table \"{rname}\": rows: {} removed in {} batches, {:.0} remain, {:.0} are dead but not yet removable",
            sum.removed, sum.batches, sum.live, sum.dead
        ),
        None,
        None,
    )?;
    key_order_vacuum_rs(rel, st.cast())?;
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_relation_vacuum(
    rel: *mut sift_abi::HostRel,
    params: *mut c_void,
    bstrategy: *mut sift_abi::handles::BufferAccessStrategyData,
) {
    unsafe { tbl_pg_void(rel, || relation_vacuum_rs(rel, params, bstrategy.cast())) };
}
pub(crate) fn maintain_rs(
    rel: *mut sift_abi::HostRel,
    background: bool,
    clear: bool,
    r: &mut CSiftTblMaintain,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let oldest = crate::table::f2::pg::oldest_xid(rel)?;
    let rw_cap = crate::table::f2::leaf_fast::rewrite_cap()?;
    let nblks = crate::table::f2::pg::blocks(rel)?;
    *r = CSiftTblMaintain {
        blocks_before: nblks,
        blocks_after: nblks,
        ..Default::default()
    };
    refresh_rs(rel, st.cast())?;
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    if !maint_lock_rs(rel, st.cast(), false, oldest)? {
        r.busy = true;
        return Ok(());
    }
    sift_rs_f1_maint_set_flag(1, 1);
    let mut batch = ptr::null_mut();
    let res: Result<(), SiftError> = (|| {
        close_wbuf_rs(rel, st.cast(), VACUUM_CLOSE_PAGES)?;
        r.promoted = promote_rs(rel, st.cast(), oldest, false)?;
        if clear {
            let vbud = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
            batch = sift_rs_f1_vac_batch_new(oldest, vbud);
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_sync_all(rel, tomb_ptr.cast()) };
            group_dead_rs(
                rel,
                st.cast(),
                batch,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            batch_drain_rs(
                rel,
                st.cast(),
                batch,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            let mut sum = CF1VacSummary::default();
            unsafe { sift_rs_f1_vac_summary(batch.cast(), &mut sum) };
            r.dead_rows = sum.cleared;
        }
        let _ = drop_dead_groups_rs(rel, st.cast())?;
        let _ = freeze_groups_rs(rel, st.cast(), oldest)?;
        r.merged = merge_steps_rs(rel, st.cast(), oldest, sift_rs_f1_maint_get_flag(4))?;
        let space_cap = if background {
            rw_cap.min(DEFRAG_RELOCATE_BYTES)
        } else {
            rw_cap
        };
        sift_maint_cut_nowait(true);
        let trunc = crate::table::f2::tuple::vacuum_truncate(rel.cast())? != 0;
        crate::table::f2::pg::recycle(
            rel,
            (relocate_page_cb as *mut u8).cast(),
            trunc,
            space_cap,
            PG_DEBUG2 as i32,
        )?;
        Ok(())
    })();
    sift_maint_cut_nowait(false);
    sift_rs_f1_maint_set_flag(1, 0);
    if !batch.is_null() {
        unsafe { sift_rs_f1_vac_batch_free(batch.cast()) };
    }
    unsafe { crate::table::f2::pg::sift_table_pg_maint_unlock(rel.cast()) };
    res?;
    r.blocks_after = crate::table::f2::pg::blocks(rel)?;
    Ok(())
}
pub unsafe extern "C" fn sift_tbl_maintain(
    rel: *mut sift_abi::HostRel,
    background: bool,
    clear: bool,
    r: *mut CSiftTblMaintain,
) {
    unsafe { tbl_pg_void(rel, || maintain_rs(rel, background, clear, &mut *r)) };
}
fn removable_tombs_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    all: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let horizon = crate::table::f2::pg::oldest_xid(rel)?;
        let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
        if all {
            sift_tomb_sync_all(rel, tomb_ptr.cast());
        } else {
            sift_tomb_sync(rel, tomb_ptr.cast());
        }
        let mut walk = [0u8; 72];
        sift_tomb_walk_begin(walk.as_mut_ptr().cast(), tomb_ptr.cast());
        let mut n = 0u64;
        loop {
            let e = sift_tomb_walk_next(walk.as_mut_ptr().cast());
            if e.is_null() {
                break;
            }
            let xid = (*e).xid;
            if sift_rs_f1_tomb_is_older(xid, horizon) {
                n += 1;
            }
        }
        sift_tomb_walk_end(walk.as_mut_ptr().cast());
        Ok(n)
    }
}
pub(crate) fn scan_note_rs(rel: *mut sift_abi::HostRel, st: *mut c_void) -> Result<(), SiftError> {
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    let dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
    let (meta, reads_scans) = unsafe {
        (
            ptr_at(dir.cast(), dir_off::META),
            ptr_at(dir.cast(), dir_off::META_READS),
        )
    };
    crate::table::f2::pg::flush_reads(rel, meta.cast(), reads_scans.cast())?;
    Ok(())
}
pub(crate) fn settle_async_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<bool, SiftError> {
    if !f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_ASYNC_PROMOTE)
        || sift_rs_f1_maint_get_flag(1) != 0
        || dir_pressure_rs(st)
    {
        return Ok(false);
    }
    if tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 6) == 0 {
        return Ok(false);
    }
    if crate::table::f2::pg::request_worker(rel, SIFT_WK_TBL_SETTLE as i32)? {
        let h = crate::table::f2::pg::oldest_xid(rel)?;
        unsafe { wr_at(st, rel_off::SETTLE_HORIZON, h) };
    }
    Ok(true)
}
pub(crate) fn auto_defrag_tick_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<(), SiftError> {
    if !f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG) || unsafe { IsInParallelMode() } {
        return Ok(());
    }
    let now = crate::table::f2::leaf_fast::timestamp()? as i64;
    let last_at: i64 = unsafe { rd_at(st, rel_off::DEFRAG_AT) };
    let nap = i64::from(unsafe { sift_maintenance_naptime }) * 1000;
    if now - last_at < nap {
        return Ok(());
    }
    unsafe { wr_at(st, rel_off::DEFRAG_AT, now) };
    if sift_rs_f1_maint_get_flag(1) != 0 || tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 6) == 0
    {
        return Ok(());
    }
    refresh_rs(rel, st)?;
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    let dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
    let entries = crate::table::f2::pg::tomb_entries(rel, dir.cast())?;
    let scans = unsafe { sift_scans_paid(rel, ptr_at(dir.cast(), dir_off::META).cast()) };
    let tomb_over = sift_tomb_over(entries);
    let tomb_press = sift_tomb_pressure(entries);
    let defrag_scans: u64 = unsafe { rd_at(st, rel_off::DEFRAG_SCANS) };
    let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
    let d_scans = scans - scans.min(defrag_scans);
    let tombs = if tomb_over {
        entries
    } else if tomb_press
        || sift_rs_f1_vac_dead_over(next_vb, u64::from(SIFT_SB_PAGES), entries, d_scans)
    {
        removable_tombs_rs(rel, st, false)?
    } else {
        unsafe {
            wr_at::<u64>(st, rel_off::DEFRAG_TOMBS, 0);
            if entries == 0 {
                wr_at::<u64>(st, rel_off::DEFRAG_SCANS, scans);
            }
        }
        0
    };
    let nblocks = crate::table::f2::pg::blocks(rel)?;
    let mut fs = [0u64; 5];
    crate::table::f2::pg::free_stats(rel, fs.as_mut_ptr().cast())?;
    let free_blocks = fs[2] as i64;
    let space_worth = sift_maint_space_worth(free_blocks, nblocks);
    let previous = unsafe {
        F1AutoDefragWatermark {
            defrag_tombs: rd_at(st, rel_off::DEFRAG_TOMBS),
            defrag_scans: 0,
            defrag_free: rd_at(st, rel_off::DEFRAG_FREE),
            defrag_vblock: rd_at(st, rel_off::DEFRAG_VBLOCK),
        }
    };
    let dead_over = sift_rs_f1_vac_dead_over(next_vb, u64::from(SIFT_SB_PAGES), tombs, d_scans);
    let free_pct = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT);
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
    unsafe {
        wr_at(st, rel_off::DEFRAG_TOMBS, decision.watermark.defrag_tombs);
        wr_at(st, rel_off::DEFRAG_FREE, decision.watermark.defrag_free);
        wr_at(st, rel_off::DEFRAG_VBLOCK, decision.watermark.defrag_vblock);
        if !decision.request_maint {
            let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
            let segs: *const CSiftSegEntry = ptr_at(dir.cast(), dir_off::SEGS).cast();
            let mut due = false;
            for s in opt_slice(segs, nsegs) {
                if u32::from(s.kind) == SIFT_SEG_WBUF_SEALED as u32
                    && (u32::from(s.flags) & SIFT_TBL_SEG_WBUF as u32) != 0
                {
                    let sh: u32 = rd_at(st, rel_off::SETTLE_HORIZON);
                    let cur_h = crate::table::f2::pg::oldest_xid(rel)?;
                    due = sh != cur_h;
                    break;
                }
            }
            if due {
                let _ = settle_async_rs(rel, st)?;
            }
            return Ok(());
        }
    }
    if crate::table::f2::pg::request_worker(rel, SIFT_WK_TBL_MAINT as i32)? {
        unsafe {
            wr_at(st, rel_off::DEFRAG_TOMBS, tombs);
            wr_at(st, rel_off::DEFRAG_SCANS, scans);
            wr_at(st, rel_off::DEFRAG_FREE, free_blocks);
        }
        refresh_rs(rel, st)?;
    }
    Ok(())
}
fn worker_pass_rs(
    relid: u32,
    settle_only: bool,
    r: &mut CSiftTblMaintain,
) -> Result<bool, SiftError> {
    *r = CSiftTblMaintain {
        busy: true,
        ..Default::default()
    };
    sift_rs_f1_maint_set_flag(5, 0);
    crate::table::f2::leaf_fast::statement_start()?;
    crate::table::f2::pg::start_transaction()?;
    let mut rel = ptr::null_mut();
    let mut locked = false;
    if crate::table::f2::pg::try_lock_relation(relid, SHARE_UPDATE_EXCLUSIVE_LOCK)? {
        rel = crate::table::f2::pg::try_open_table(relid, NO_LOCK)?;
        if !rel.is_null() {
            locked = unsafe { sift_tbl_is_table(rel) }
                && crate::table::f2::pg::try_lock_page(
                    rel,
                    SIFT_WORKER_LOCK_BLKNO as u32,
                    EXCLUSIVE_LOCK,
                )?;
        }
    }
    let mut ran = false;
    let pass_res: Result<(), SiftError> = (|| {
        if !rel.is_null() && locked {
            let st = tbl_rel_impl(rel)?;
            let budget = f1_opt_int_rs(st_opts(st.cast()), SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET);
            sift_rs_f1_maint_set_flag(
                4,
                if budget > 0 {
                    (budget as u64) << 20
                } else {
                    u64::MAX
                },
            );
            if !settle_only {
                let coal = f1_opt_bool_rs(st_opts(st.cast()), SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE);
                let _ = tbl_q(
                    Q_F1_GUC_VAL,
                    ptr::null(),
                    ptr::null(),
                    101 | (i64::from(coal) << 8),
                );
            }
            refresh_rs(rel, st.cast())?;
            let dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
            let entries = crate::table::f2::pg::tomb_entries(rel, dir.cast())?;
            let scans = unsafe { sift_scans_paid(rel, ptr_at(dir.cast(), dir_off::META).cast()) };
            let tomb_press = sift_tomb_pressure(entries);
            if settle_only {
                let oldest = crate::table::f2::pg::oldest_xid(rel)?;
                r.promoted = settle_rs(rel, st.cast(), oldest, false, SIFT_TBL_SETTLE_STEPS)?;
                r.blocks_after = crate::table::f2::pg::blocks(rel)?;
            } else {
                let tombs = removable_tombs_rs(rel, st.cast(), true)?;
                let wtombs = sift_rs_f1_maint_get_flag(7);
                let wscans = sift_rs_f1_maint_get_flag(8);
                let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
                if tombs > wtombs
                    && (tomb_press
                        || sift_rs_f1_vac_dead_over(
                            next_vb,
                            u64::from(SIFT_SB_PAGES),
                            tombs,
                            scans - scans.min(wscans),
                        ))
                {
                    if f1_opt_bool_rs(st_opts(st.cast()), SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES) {
                        let nblks = crate::table::f2::pg::blocks(rel)?;
                        *r = CSiftTblMaintain {
                            blocks_before: nblks,
                            ..Default::default()
                        };
                        sift_rs_f1_maint_set_flag(3, DEFRAG_RELOCATE_BYTES);
                        let trunc = crate::table::f2::tuple::vacuum_truncate(rel.cast())?;
                        crate::table::f2::pg::vacuum_relation(rel, (trunc) != 0)?;
                        r.blocks_after = crate::table::f2::pg::blocks(rel)?;
                    } else {
                        maintain_rs(rel, true, true, r)?;
                    }
                    sift_rs_f1_maint_set_flag(5, 1);
                    refresh_rs(rel, st.cast())?;
                    sift_rs_f1_maint_set_flag(6, removable_tombs_rs(rel, st.cast(), true)?);
                    let dir2: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
                    let sc2 =
                        unsafe { sift_scans_paid(rel, ptr_at(dir2.cast(), dir_off::META).cast()) };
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
            let _ = crate::table::f2::pg::unlock_page(
                rel,
                SIFT_WORKER_LOCK_BLKNO as u32,
                EXCLUSIVE_LOCK,
            );
        }
        let _ = crate::table::f2::pg::close_table(rel, NO_LOCK);
    }
    pass_res?;
    let _ = crate::table::f2::pg::commit_transaction();
    Ok(ran)
}
fn maint_worker_rs(main_arg: usize, settle_only: bool) -> Result<(), SiftError> {
    unsafe {
        let start_ts = crate::table::f2::leaf_fast::timestamp()? as i64;
        let errcb = Box::into_raw(Box::new([0u8; 32]));
        let relid = crate::table::f2::pg::worker_connect(errcb.cast(), main_arg)?;
        let cd = CString::new(format!("{}", sift_maintenance_cost_delay)).unwrap_or_default();
        crate::table::f2::pg::set_config(
            c"vacuum_cost_delay".as_ptr().cast_mut(),
            cd.as_ptr().cast_mut(),
        )?;
        crate::table::f2::pg::vacuum_costs()?;
        if !settle_only {
            sift_rs_f1_maint_set_flag(2, sift_tbl_auto_defrag_max_active as u64);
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
            let nap = (sift_maintenance_naptime / 4).max(100);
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
}
pub unsafe extern "C" fn sift_tbl_maint_worker_main(main_arg: usize) {
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, false)) };
}
pub unsafe extern "C" fn sift_tbl_settle_worker_main(main_arg: usize) {
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, true)) };
}
