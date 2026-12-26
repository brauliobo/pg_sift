//! Pure Rust Format 1 VACUUM, maintenance, auto-defrag, and background workers
//! — zero legacy `OP_F1_VAC_IO` / `OP_F1_MAINT_WK` / `OP_F1_COLW_IO` / `OP_F1_CORE_MISC`.

use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, NO_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_WK_TBL_SETTLE,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::abi::consts::{SIFT_PAGE_DATA_OFFSET, TBL_WBUF_HDR_PAGE_OFF};
use crate::f1_dml::aux_bulk::key_order_vacuum_rs;
use crate::f1_dml::c_prims::{
    UnlockReleaseBuffer, dir_off, emit_pg_msg, f1_buf, f1_stor_a, f1_tup, f1_xact, ptr_at, rd_at,
    rel_off, wr_at,
};
use crate::f1_dml::core_ops::{
    close_wbuf_rs, dir_pressure_rs, maint_lock_rs, refresh_rs, wbuf_page_rs,
};
use crate::f1_dml::core_orch::{sift_tbl_page_rec, tbl_rel_impl};
use crate::f1_dml::leaf::{
    BLCKSZ, CSiftTblAbortScan, CSiftTblKeyRuns, CSiftTblMaintain, CSiftTblRec, CSiftTblSeg,
    DEFRAG_IDLE_TRIES, DEFRAG_RELOCATE_BYTES, DEFRAG_TRIES, Q_F1_GUC_VAL, Q_F1_VAC_FIELDS,
    SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_SB_PAGES, SIFT_SEG_WBUF_SEALED,
    SIFT_TBL_OPT_ASYNC_PROMOTE, SIFT_TBL_OPT_AUTO_DEFRAG, SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET,
    SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE, SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT,
    SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES, SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF, SIFT_TBL_SEG_WBUF,
    SIFT_TBL_SETTLE_STEPS, VACUUM_CLOSE_PAGES,
};
use crate::f1_dml::maint_orch::{promote_rs, settle_rs};
use crate::f1_dml::seg_layout::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs,
    group_live_rows_rs, merge_rs, seg_is_unfrozen,
};
use crate::f1_dml::seg_maint::dir_segs;
use crate::f1_dml::table::sift_rs_f1_auto_defrag_eval;
use crate::f1_dml::vac::{
    CF1TombCtx, CF1VacSummary, CF1WbufSpan, sift_rs_f1_maint_get_flag, sift_rs_f1_maint_merge_done,
    sift_rs_f1_maint_pass_worked, sift_rs_f1_maint_set_flag, sift_rs_f1_maint_worker_idle,
    sift_rs_f1_tomb_is_older, sift_rs_f1_vac_batch_add_runs, sift_rs_f1_vac_batch_finish_drain,
    sift_rs_f1_vac_batch_free, sift_rs_f1_vac_batch_is_full, sift_rs_f1_vac_batch_new,
    sift_rs_f1_vac_batch_prepare_drain, sift_rs_f1_vac_batch_runs_room, sift_rs_f1_vac_dead_has,
    sift_rs_f1_vac_eval_wbuf_rec, sift_rs_f1_vac_group_dead_step, sift_rs_f1_vac_index_dead_has,
    sift_rs_f1_vac_note_and_live, sift_rs_f1_vac_note_passed_step, sift_rs_f1_vac_sort_passed,
    sift_rs_f1_vac_summary, sift_rs_f1_vac_tomb_keep,
};
use crate::pg::externs::IsInParallelMode;
use crate::r3_core_ffi::memtrack::sift_mem_trim_os;
use crate::r3_core_ffi::reads::sift_scans_paid;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::core_relocate::sift_store_relocated_block;
use crate::r3_f1_ct_ffi::core_space_ops::{sift_maint_cut_nowait, sift_maint_space_worth};
use crate::r3_f1_ct_ffi::core_tomb::{sift_tomb_over, sift_tomb_pressure};
use crate::r3_f1_ct_ffi::core_tomb_iter::sift_tomb_walk_end;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{
    sift_tomb_sync, sift_tomb_sync_all, sift_tomb_walk_begin, sift_tomb_walk_next,
};
use crate::r3_f1_ct_ffi::tbl_maint_load::sift_rs_f1_vac_dead_over;
use crate::r3_tbl2_ffi::tbl_leaf::{
    Q_REL_NAME, sift_tbl_is_table, syscat, syscat_ptr, tbl_q, tbl_q_cstr,
};
use crate::r3_tbl2_ffi::tbl_opts_leaf::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::r3_tbl2_ffi::{cstr_str, tbl_pg_void};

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
            let pages = ptr_at(page, TBL_WBUF_HDR_PAGE_OFF + 24).cast::<u32>();
            for i in 0..npages as usize {
                *pages.add(i) = sift_store_relocated_block(*pages.add(i), map);
            }
        } else if ptype == SIFT_PT_WBUFDATA {
            let flags: u16 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 6);
            if (flags & SIFT_TBL_PAGE_OVFDATA) != 0 {
                let ovf: u32 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 12);
                wr_at(
                    page,
                    SIFT_PAGE_DATA_OFFSET + 12,
                    sift_store_relocated_block(ovf, map),
                );
            } else {
                let nr: u16 = rd_at(page, SIFT_PAGE_DATA_OFFSET + 4);
                for i in 1..=u32::from(nr) {
                    let rec = sift_tbl_page_rec(page.cast(), pgen, i)
                        .cast_mut()
                        .cast::<CSiftTblRec>();
                    if !rec.is_null() && ((*rec).flags & SIFT_TBL_REC_OVF) != 0 {
                        (*rec).aux = sift_store_relocated_block((*rec).aux, map);
                    }
                }
            }
        }
    }
}

#[inline]
fn st_opts(st: *const c_void) -> *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs {
    unsafe { rd_at(st, rel_off::OPTS) }
}

fn batch_drain_rs(
    rel: *mut c_void,
    st: *mut c_void,
    batch: *mut c_void,
    irel: *mut c_void,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let (mut sb_lo, mut sb_hi, mut cleared) = (u32::MAX, 0u32, 0i64);
    if !unsafe { sift_rs_f1_vac_batch_prepare_drain(batch, &mut sb_lo, &mut sb_hi) } {
        return Ok(());
    }
    if sb_lo <= sb_hi {
        cleared = group_bulkdelete_rs(
            rel,
            st,
            sift_rs_f1_vac_dead_has as *mut c_void,
            batch,
            sb_lo,
            sb_hi,
        )?;
        refresh_rs(rel, st)?;
    }
    if nindexes > 0 {
        let _ = f1_tup(
            52,
            &[
                rel,
                irel,
                istat,
                bstrategy,
                sift_rs_f1_vac_index_dead_has as *mut c_void,
                batch,
            ],
            &[],
            1,
            i64::from(nindexes),
        )?;
    }
    unsafe { sift_rs_f1_vac_batch_finish_drain(batch, cleared) };
    Ok(())
}

fn batch_drain_full_rs(
    rel: *mut c_void,
    st: *mut c_void,
    batch: *mut c_void,
    irel: *mut c_void,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    if unsafe { sift_rs_f1_vac_batch_is_full(batch) } {
        batch_drain_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
    }
    Ok(())
}

fn group_dead_rs(
    rel: *mut c_void,
    st: *mut c_void,
    batch: *mut c_void,
    irel: *mut c_void,
    nindexes: c_int,
    istat: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *const CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    let spans: Vec<CF1WbufSpan> = if nwbuf > 0 {
        unsafe { core::slice::from_raw_parts(wbuf, nwbuf) }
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
    let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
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
                    batch,
                    st,
                    e.cast(),
                    if spans.is_empty() {
                        ptr::null()
                    } else {
                        spans.as_ptr()
                    },
                    nwbuf as c_int,
                );
            }
        }
        Ok(())
    })();
    unsafe { sift_tomb_walk_end(walk.as_mut_ptr().cast()) };
    res
}

fn merge_steps_rs(
    rel: *mut c_void,
    st: *mut c_void,
    oldest: u32,
    cap: u64,
) -> Result<c_int, SiftError> {
    let mut bytes = 0u64;
    let mut steps = 0;
    let max_active = sift_rs_f1_maint_get_flag(2) as c_int;
    while steps == 0 || bytes < cap {
        if f1_xact(47, &[], &[], i64::from(max_active))?.u[0] != 0 {
            break;
        }
        let done = merge_rs(rel, st, oldest)?;
        if done == 0 {
            break;
        }
        bytes += done;
        steps += 1;
        sift_mem_trim_os();
        let _ = f1_xact(25, &[], &[], 0)?;
    }
    sift_rs_f1_maint_merge_done(bytes, cap);
    Ok(steps)
}

fn relation_vacuum_rs(
    rel: *mut c_void,
    params: *mut c_void,
    bstrategy: *mut c_void,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let init = f1_tup(52, &[rel, params], &[], 3, 0)?;
    let oldest_xmin = init.u[0] as u32;
    let oldest_mxact = init.u[1] as u32;
    let start_ts = f1_xact(26, &[], &[], 0)?.u[0] as i64;
    let budget = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
    let elevel = init.i[0] as c_int;
    let aggressive = init.u[4] != 0;
    let do_trunc = init.u[5] != 0;

    let batch = sift_rs_f1_vac_batch_new(oldest_xmin, budget);
    let _ = maint_lock_rs(rel, st, true, oldest_xmin)?;
    sift_rs_f1_maint_set_flag(1, 1);

    let mut nindexes = 0;
    let mut sum = CF1VacSummary::default();
    let res: Result<(), SiftError> = (|| {
        let ix = f1_tup(52, &[rel], &[], 0, 0)?;
        nindexes = ix.i[0] as c_int;
        let irel = ix.p[0];
        let istat = ix.p[1];
        if unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            unsafe { sift_tomb_sync_all(rel, tomb_ptr.cast()) };
            let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
            let wbuf: *const CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
            for i in 0..nwbuf {
                let mut seg = unsafe { *wbuf.add(i) };
                seg.npages = 0;
                let _ = wbuf_page_rs(rel, &mut seg, 0)?;
                for p in 0..seg.npages {
                    let _ = f1_xact(24, &[], &[], 0)?;
                    batch_drain_full_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
                    let buf = f1_stor_a(38, &[rel, (&raw mut seg).cast()], &[u64::from(p)], 0)?.u[0]
                        as c_int;
                    let mut xs = [0u8; 80];
                    let p_res: Result<(), SiftError> = (|| {
                        let _ = f1_buf(12, &[rel, xs.as_mut_ptr().cast()], &[], 0)?;
                        let page = f1_buf(13, &[xs.as_mut_ptr().cast()], &[0], i64::from(buf))?.u[0]
                            as usize as *mut c_void;
                        let flags: u16 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 6) };
                        let mut ch = false;
                        if (flags & SIFT_TBL_PAGE_OVFDATA) == 0 {
                            let nr: u16 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 4) };
                            let vb: u32 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 8) };
                            let pgen: u64 = unsafe { rd_at(page, BLCKSZ - 8) };
                            for off in 1..=u32::from(nr) {
                                let rec = unsafe { sift_tbl_page_rec(page.cast(), pgen, off) }
                                    .cast_mut()
                                    .cast::<CSiftTblRec>();
                                if !rec.is_null()
                                    && unsafe {
                                        sift_rs_f1_vac_eval_wbuf_rec(
                                            batch,
                                            st,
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
                        let _ =
                            f1_buf(if ch { 14 } else { 15 }, &[xs.as_mut_ptr().cast()], &[], 0)?;
                        Ok(())
                    })();
                    unsafe { UnlockReleaseBuffer(buf) };
                    p_res?;
                    let _ = f1_xact(25, &[], &[], 0)?;
                }
            }
            group_dead_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
            let mut scan = CSiftTblAbortScan::default();
            let mut tmp_runs = CSiftTblKeyRuns {
                mcxt: tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 1) as usize as *mut c_void,
                n: 0,
                cap: 0,
                run: ptr::null_mut(),
            };
            loop {
                let (mut sb_lo, mut sb_hi) = (u32::MAX, 0u32);
                tmp_runs.n = 0;
                let room = unsafe { sift_rs_f1_vac_batch_runs_room(batch) };
                let done = aborted_runs_rs(
                    rel,
                    st,
                    &mut tmp_runs,
                    &mut scan,
                    room,
                    &mut sb_lo,
                    &mut sb_hi,
                )?;
                if tmp_runs.n > 0 {
                    unsafe {
                        sift_rs_f1_vac_batch_add_runs(batch, tmp_runs.run, tmp_runs.n, sb_lo, sb_hi)
                    };
                }
                batch_drain_full_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
                if done {
                    break;
                }
            }
            batch_drain_rs(rel, st, batch, irel, nindexes, istat, bstrategy)?;
            let glive = group_live_rows_rs(rel, st)?;
            unsafe { sift_rs_f1_vac_note_and_live(batch, 0, true, glive) };
        }
        unsafe { sift_rs_f1_vac_summary(batch, &mut sum) };
        let _ = f1_tup(
            52,
            &[rel, irel, istat, bstrategy],
            &[(sum.live + sum.dead).to_bits()],
            2,
            i64::from(nindexes),
        )?;
        if unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
            let rw_budget = f1_xact(48, &[], &[u64::from(aggressive)], 0)?.u[0];
            let mcap = sift_rs_f1_maint_get_flag(4);
            let scap = sift_rs_f1_maint_get_flag(3);
            let _ = drop_dead_groups_rs(rel, st)?;
            close_wbuf_rs(rel, st, VACUUM_CLOSE_PAGES)?;
            let _ = promote_rs(rel, st, oldest_xmin, true)?;
            let _ = freeze_groups_rs(rel, st, oldest_xmin)?;
            let _ = merge_steps_rs(rel, st, oldest_xmin, mcap.min(rw_budget))?;
            if sift_rs_f1_maint_get_flag(5) != 0 && rw_budget < mcap {
                let _ = f1_xact(46, &[], &[sift_rs_f1_maint_get_flag(6)], i64::from(elevel))?;
            }
            let _ = f1_stor_a(20, &[rel, st], &[], 0)?;
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            let mut tctx = CF1TombCtx {
                batch,
                st,
                tomb: tomb_ptr,
            };
            let mut w1 = [0u8; 72];
            unsafe { sift_tomb_walk_begin(w1.as_mut_ptr().cast(), tomb_ptr.cast()) };
            loop {
                let e = unsafe { sift_tomb_walk_next(w1.as_mut_ptr().cast()) };
                if e.is_null() {
                    break;
                }
                unsafe { sift_rs_f1_vac_note_passed_step(batch, st, tomb_ptr, e.cast()) };
            }
            unsafe { sift_tomb_walk_end(w1.as_mut_ptr().cast()) };
            unsafe { sift_rs_f1_vac_sort_passed(batch) };
            let mut changes = false;
            let mut w2 = [0u8; 72];
            unsafe { sift_tomb_walk_begin(w2.as_mut_ptr().cast(), tomb_ptr.cast()) };
            loop {
                let e = unsafe { sift_tomb_walk_next(w2.as_mut_ptr().cast()) };
                if e.is_null() {
                    break;
                }
                let ep = e.cast::<crate::f1_dml::tomb_dv::CSiftTomb>();
                let x_before = unsafe { (*ep).xid };
                let kept = unsafe { sift_rs_f1_vac_tomb_keep(ep, (&raw mut tctx).cast()) };
                let x_after = unsafe { (*ep).xid };
                if !kept || x_after != x_before {
                    changes = true;
                }
            }
            unsafe { sift_tomb_walk_end(w2.as_mut_ptr().cast()) };
            if changes {
                let _ = f1_stor_a(
                    34,
                    &[
                        rel,
                        tomb_ptr,
                        sift_rs_f1_vac_tomb_keep as *mut c_void,
                        (&raw mut tctx).cast(),
                    ],
                    &[],
                    0,
                )?;
                refresh_rs(rel, st)?;
            }
            let cap = f1_xact(49, &[], &[], 0)?.u[0].min(scap);
            let _ = f1_stor_a(
                35,
                &[rel, relocate_page_cb as *mut c_void],
                &[u64::from(do_trunc), cap],
                i64::from(elevel),
            )?;
            for s in unsafe { dir_segs(st) } {
                if seg_is_unfrozen(
                    u32::from(s.kind),
                    u32::from(s.flags),
                    u32::from(s.format),
                    s.reserved,
                ) {
                    unsafe { sift_rs_f1_vac_note_and_live(batch, s.reserved, false, 0.0) };
                }
            }
        }
        unsafe { sift_rs_f1_vac_summary(batch, &mut sum) };
        Ok(())
    })();
    sift_rs_f1_maint_set_flag(1, 0);
    unsafe { sift_rs_f1_vac_batch_free(batch) };
    let _ = f1_stor_a(13, &[rel], &[], 0);
    res?;
    let nblks = f1_buf(5, &[rel], &[], 0)?.u[0];
    let _ = f1_xact(
        27,
        &[rel],
        &[
            nblks,
            sum.live as u64,
            u64::from(sum.newest_kept),
            u64::from(oldest_mxact),
        ],
        i64::from(nindexes > 0),
    )?;
    let _ = f1_xact(
        28,
        &[rel],
        &[sum.live as u64, sum.dead as u64, start_ts as u64],
        0,
    )?;
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    emit_pg_msg(
        i64::from(elevel),
        &format!(
            "table \"{rname}\": rows: {} removed in {} batches, {:.0} remain, {:.0} are dead but not yet removable",
            sum.removed, sum.batches, sum.live, sum.dead
        ),
        None,
        None,
    )?;
    key_order_vacuum_rs(rel, st)?;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_relation_vacuum(
    rel: *mut c_void,
    params: *mut c_void,
    bstrategy: *mut c_void,
) {
    unsafe { tbl_pg_void(rel, || relation_vacuum_rs(rel, params, bstrategy)) };
}

pub(crate) fn maintain_rs(
    rel: *mut c_void,
    background: bool,
    clear: bool,
    r: &mut CSiftTblMaintain,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
    let rw_cap = f1_xact(49, &[], &[], 0)?.u[0];
    let nblks = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
    *r = CSiftTblMaintain {
        blocks_before: nblks,
        blocks_after: nblks,
        ..Default::default()
    };
    refresh_rs(rel, st)?;
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    if !maint_lock_rs(rel, st, false, oldest)? {
        r.busy = true;
        return Ok(());
    }
    sift_rs_f1_maint_set_flag(1, 1);
    let mut batch = ptr::null_mut();
    let res: Result<(), SiftError> = (|| {
        close_wbuf_rs(rel, st, VACUUM_CLOSE_PAGES)?;
        r.promoted = promote_rs(rel, st, oldest, false)?;
        if clear {
            let vbud = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 5);
            batch = sift_rs_f1_vac_batch_new(oldest, vbud);
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            unsafe { sift_tomb_sync_all(rel, tomb_ptr.cast()) };
            group_dead_rs(
                rel,
                st,
                batch,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            batch_drain_rs(
                rel,
                st,
                batch,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            let mut sum = CF1VacSummary::default();
            unsafe { sift_rs_f1_vac_summary(batch, &mut sum) };
            r.dead_rows = sum.cleared;
        }
        let _ = drop_dead_groups_rs(rel, st)?;
        let _ = freeze_groups_rs(rel, st, oldest)?;
        r.merged = merge_steps_rs(rel, st, oldest, sift_rs_f1_maint_get_flag(4))?;
        let space_cap = if background {
            rw_cap.min(DEFRAG_RELOCATE_BYTES)
        } else {
            rw_cap
        };
        sift_maint_cut_nowait(true);
        let trunc = f1_tup(52, &[rel], &[], 4, 0)?.u[0] != 0;
        let _ = f1_stor_a(
            35,
            &[rel, relocate_page_cb as *mut c_void],
            &[u64::from(trunc), space_cap],
            PG_DEBUG2,
        )?;
        Ok(())
    })();
    sift_maint_cut_nowait(false);
    sift_rs_f1_maint_set_flag(1, 0);
    if !batch.is_null() {
        unsafe { sift_rs_f1_vac_batch_free(batch) };
    }
    let _ = f1_stor_a(13, &[rel], &[], 0);
    res?;
    r.blocks_after = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_maintain(
    rel: *mut c_void,
    background: bool,
    clear: bool,
    r: *mut CSiftTblMaintain,
) {
    unsafe { tbl_pg_void(rel, || maintain_rs(rel, background, clear, &mut *r)) };
}

fn removable_tombs_rs(rel: *mut c_void, st: *mut c_void, all: bool) -> Result<u64, SiftError> {
    let horizon = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
    let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
    unsafe {
        if all {
            sift_tomb_sync_all(rel, tomb_ptr.cast());
        } else {
            sift_tomb_sync(rel, tomb_ptr.cast());
        }
    }
    let mut walk = [0u8; 72];
    unsafe { sift_tomb_walk_begin(walk.as_mut_ptr().cast(), tomb_ptr.cast()) };
    let mut n = 0u64;
    loop {
        let e = unsafe { sift_tomb_walk_next(walk.as_mut_ptr().cast()) };
        if e.is_null() {
            break;
        }
        let xid = unsafe { (*e.cast::<crate::f1_dml::tomb_dv::CSiftTomb>()).xid };
        if sift_rs_f1_tomb_is_older(xid, horizon) {
            n += 1;
        }
    }
    unsafe { sift_tomb_walk_end(walk.as_mut_ptr().cast()) };
    Ok(n)
}

pub(crate) fn scan_note_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    let dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
    let meta = unsafe { ptr_at(dir, dir_off::META) };
    let reads_scans = unsafe { ptr_at(dir, dir_off::META_READS) };
    let _ = f1_xact(42, &[rel, meta, reads_scans], &[], 0)?;
    Ok(())
}

pub(crate) fn settle_async_rs(rel: *mut c_void, st: *mut c_void) -> Result<bool, SiftError> {
    if !f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_ASYNC_PROMOTE)
        || sift_rs_f1_maint_get_flag(1) != 0
        || dir_pressure_rs(st)
    {
        return Ok(false);
    }
    if tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 6) == 0 {
        return Ok(false);
    }
    if f1_stor_a(15, &[rel], &[], i64::from(SIFT_WK_TBL_SETTLE))?.u[0] != 0 {
        let h = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
        unsafe { wr_at(st, rel_off::SETTLE_HORIZON, h) };
    }
    Ok(true)
}

pub(crate) fn auto_defrag_tick_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    if !f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG) || unsafe { IsInParallelMode() } {
        return Ok(());
    }
    let now = f1_xact(26, &[], &[], 0)?.u[0] as i64;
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
    let entries = f1_xact(50, &[rel, dir], &[], 0)?.u[0];
    let scans = unsafe { sift_scans_paid(rel, ptr_at(dir, dir_off::META)) };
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
    let nblocks = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
    let mut fs = [0u64; 5];
    let _ = f1_stor_a(17, &[rel, fs.as_mut_ptr().cast()], &[], 0)?;
    let free_blocks = fs[2] as i64;
    let space_worth = sift_maint_space_worth(free_blocks, nblocks);
    let mut wm_tombs: u64 = unsafe { rd_at(st, rel_off::DEFRAG_TOMBS) };
    let mut wm_free: i64 = unsafe { rd_at(st, rel_off::DEFRAG_FREE) };
    let mut wm_vblock: u64 = unsafe { rd_at(st, rel_off::DEFRAG_VBLOCK) };
    let dead_over = sift_rs_f1_vac_dead_over(next_vb, u64::from(SIFT_SB_PAGES), tombs, d_scans);
    let free_pct = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT);
    let fire = unsafe {
        sift_rs_f1_auto_defrag_eval(
            &mut wm_tombs,
            &mut wm_free,
            &mut wm_vblock,
            next_vb,
            entries,
            tombs,
            scans,
            nblocks,
            free_blocks,
            free_pct,
            tomb_press,
            dead_over,
            space_worth,
        )
    };
    unsafe {
        wr_at(st, rel_off::DEFRAG_TOMBS, wm_tombs);
        wr_at(st, rel_off::DEFRAG_FREE, wm_free);
        wr_at(st, rel_off::DEFRAG_VBLOCK, wm_vblock);
    }
    if !fire {
        let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
        let segs: *const CSiftSegEntry = unsafe { ptr_at(dir, dir_off::SEGS).cast() };
        let mut due = false;
        for i in 0..nsegs {
            let s = unsafe { &*segs.add(i) };
            if u32::from(s.kind) == SIFT_SEG_WBUF_SEALED
                && (u32::from(s.flags) & SIFT_TBL_SEG_WBUF) != 0
            {
                let sh: u32 = unsafe { rd_at(st, rel_off::SETTLE_HORIZON) };
                let cur_h = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
                due = sh != cur_h;
                break;
            }
        }
        if due {
            let _ = settle_async_rs(rel, st)?;
        }
        return Ok(());
    }
    if f1_stor_a(15, &[rel], &[], SIFT_WK_TBL_MAINT)?.u[0] != 0 {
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
    let _ = f1_xact(15, &[], &[], 0)?;
    let _ = f1_xact(12, &[], &[], 0)?;
    let mut rel = ptr::null_mut();
    let mut locked = false;
    if f1_xact(
        6,
        &[],
        &[u64::from(relid)],
        i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK),
    )?
    .u[0]
        != 0
    {
        rel = syscat_ptr(38, &[], &[u64::from(relid)], i64::from(NO_LOCK))?;
        if !rel.is_null() {
            locked = unsafe { sift_tbl_is_table(rel) }
                && f1_xact(
                    2,
                    &[rel],
                    &[SIFT_WORKER_LOCK_BLKNO],
                    i64::from(EXCLUSIVE_LOCK),
                )?
                .u[0]
                    != 0;
        }
    }
    let mut ran = false;
    let pass_res: Result<(), SiftError> = (|| {
        if !rel.is_null() && locked {
            let st = tbl_rel_impl(rel)?;
            let budget = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET);
            sift_rs_f1_maint_set_flag(
                4,
                if budget > 0 {
                    (budget as u64) << 20
                } else {
                    u64::MAX
                },
            );
            if !settle_only {
                let coal = f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE);
                let _ = tbl_q(
                    Q_F1_GUC_VAL,
                    ptr::null(),
                    ptr::null(),
                    101 | (i64::from(coal) << 8),
                );
            }
            refresh_rs(rel, st)?;
            let dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
            let entries = f1_xact(50, &[rel, dir], &[], 0)?.u[0];
            let scans = unsafe { sift_scans_paid(rel, ptr_at(dir, dir_off::META)) };
            let tomb_press = sift_tomb_pressure(entries);
            if settle_only {
                let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
                r.promoted = settle_rs(rel, st, oldest, false, SIFT_TBL_SETTLE_STEPS)?;
                r.blocks_after = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
            } else {
                let tombs = removable_tombs_rs(rel, st, true)?;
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
                    if f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES) {
                        let nblks = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
                        *r = CSiftTblMaintain {
                            blocks_before: nblks,
                            ..Default::default()
                        };
                        sift_rs_f1_maint_set_flag(3, DEFRAG_RELOCATE_BYTES);
                        let trunc = f1_tup(52, &[rel], &[], 4, 0)?.u[0];
                        let _ = f1_tup(52, &[rel], &[trunc], 5, 0)?;
                        r.blocks_after = f1_buf(5, &[rel], &[], 0)?.u[0] as u32;
                    } else {
                        maintain_rs(rel, true, true, r)?;
                    }
                    sift_rs_f1_maint_set_flag(5, 1);
                    refresh_rs(rel, st)?;
                    sift_rs_f1_maint_set_flag(6, removable_tombs_rs(rel, st, true)?);
                    let dir2: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
                    let sc2 = unsafe { sift_scans_paid(rel, ptr_at(dir2, dir_off::META)) };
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
            let _ = f1_xact(
                1,
                &[rel],
                &[SIFT_WORKER_LOCK_BLKNO],
                i64::from(EXCLUSIVE_LOCK),
            );
        }
        let _ = syscat(41, &[rel], &[], i64::from(NO_LOCK), 0);
    }
    let _ = f1_xact(13, &[], &[], 0);
    pass_res?;
    Ok(ran)
}

fn maint_worker_rs(main_arg: usize, settle_only: bool) -> Result<(), SiftError> {
    let start_ts = f1_xact(26, &[], &[], 0)?.u[0] as i64;
    let errcb = Box::into_raw(Box::new([0u8; 32]));
    let relid = f1_stor_a(16, &[errcb.cast()], &[main_arg as u64], 0)?.u[0] as u32;
    let cd =
        CString::new(format!("{}", unsafe { sift_maintenance_cost_delay })).unwrap_or_default();
    let _ = f1_xact(
        14,
        &[
            c"vacuum_cost_delay".as_ptr().cast_mut().cast(),
            cd.as_ptr().cast_mut().cast(),
        ],
        &[],
        0,
    )?;
    let _ = f1_xact(39, &[], &[], 0)?;
    if !settle_only {
        sift_rs_f1_maint_set_flag(2, unsafe { sift_tbl_auto_defrag_max_active } as u64);
    }
    let max_active = sift_rs_f1_maint_get_flag(2) as c_int;
    if f1_xact(47, &[], &[], i64::from(max_active))?.u[0] != 0 {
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
        let nap = (unsafe { sift_maintenance_naptime } / 4).max(100);
        let _ = f1_xact(40, &[], &[], i64::from(nap))?;
        if f1_xact(47, &[], &[], i64::from(max_active))?.u[0] != 0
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
    let _ = f1_xact(15, &[], &[], 0)?;
    let _ = f1_xact(12, &[], &[], 0)?;
    let rel = syscat_ptr(38, &[], &[u64::from(relid)], i64::from(ACCESS_SHARE_LOCK))?;
    if !rel.is_null() {
        let nb = f1_buf(5, &[rel], &[], 0)?.u[0];
        let _ = f1_xact(
            41,
            &[
                rel,
                c"table maintenance worker finished"
                    .as_ptr()
                    .cast_mut()
                    .cast(),
            ],
            &[start_ts as u64, nb * (BLCKSZ as u64)],
            -1,
        );
        let _ = syscat(41, &[rel], &[], i64::from(ACCESS_SHARE_LOCK), 0);
    }
    let _ = f1_xact(13, &[], &[], 0)?;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_maint_worker_main(main_arg: usize) {
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, false)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_settle_worker_main(main_arg: usize) {
    unsafe { tbl_pg_void(ptr::null_mut(), || maint_worker_rs(main_arg, true)) };
}
