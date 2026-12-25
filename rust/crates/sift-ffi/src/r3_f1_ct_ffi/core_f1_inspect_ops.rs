//! Split companion module for `core_f1_space_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_inspect_maint::{
    insp_fill_f1_rs, insp_long_words_rs, insp_maint_dir_rs, insp_maint_tbl_rs, insp_prog_rs,
    insp_q_mark_rs,
};
#[allow(unused_imports)]
use super::core_f1_space_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_space_ops::{
    CMaintainResult, CPartRow, CSiftApiRel, CSiftApiSpace, CSiftF1VerifyOps, CSiftIndexStats,
    CSiftTblMaintain, CSpaceMove, CSpaceShift, CStatusRow, CUT_LOCK_NAP_MS, CUT_LOCK_WAIT_MS,
    PC_BYTES, PC_DEAD_ROWS, PC_EXTENTS, PC_GRANULES, PC_HAS_DV, PC_KIND, PC_LEVEL, PC_MAX_XID,
    PC_MIN_XID, PC_NCOLS, PC_PART_GEN, PC_PREAGG_BYTES, PC_ROWS, PC_UNFROZEN, SIFT_API_BM25,
    SIFT_API_COL, SIFT_API_TABLE, SIFT_BUDGET_MAINT_MEM, SIFT_CHAIN_BELOW_DEFER,
    SIFT_CHAIN_BELOW_FALLBACK, SIFT_CHECK_WHOLE, SIFT_JOB_MERGE, SIFT_JOB_PROMOTE,
    SIFT_JOB_REWRITE, SIFT_META_LONG_WORDS, SIFT_META_QUARANTINED, SIFT_SHRINK_LOCK,
    SIFT_SHRINK_OPEN, SIFT_SHRINK_SNAPSHOT, SIFT_SHRINK_STANDBY, SIFT_TBL_SEG_TOMB,
    SIFT_TBL_SEG_WBUF, SIFT_UX_QUANTITY, SKIP_FALLBACK, SKIP_LOCK, SKIP_SNAPSHOT, SKIP_STANDBY,
    ST_DATA_BYTES, ST_GRANULES, ST_L0_PARTS, ST_L0_SLABS, ST_L1_PARTS, ST_LAST_MAINT_AT,
    ST_MAINT_DUE, ST_MAINT_FAILURES, ST_META_BYTES, ST_NCOLS, ST_UTIL_PCT, ShrinkNote,
    SiftMaintSwitch, SpaceChainArg, SpaceShrinkArg, cut_lock_mode, cut_lock_try_rs,
    cut_say_relocated_rs, cut_say_skipped_rs, cut_say_truncated_rs, f1s_cut_lock_rs,
    f1s_lock_for_cut_rs, f1s_note_shrink_rs, f1s_online_fallback_possible,
    f1s_read_checked_page_rs, f1s_remap_page_rs, fmt_bytes_str, stamp_shrink_cb,
};
#[allow(unused_imports)]
use super::core_f1_space_steps::{
    f1s_run_chain_step_rs, f1s_run_move_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs,
    f1s_test_space_error_rs, run_step_pg_op, space_chain_rs, space_move_rs, space_shift_rs,
    space_shrink_rs, space_step_cb_dispatch, wt_publish_switch,
};

pub(crate) unsafe fn f1s_orphan_sweep_rs(
    index: *mut c_void,
    freed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut seen: *mut c_void = ptr::null_mut();
    let mut cand: *mut c_void = ptr::null_mut();
    crate::r3_core_ffi::st_try!(unsafe {
        sift_rs_r3_store_orphans(index, &mut seen, &mut cand, err)
    });
    let mut ea = SiftF1PgArgs::default();
    ea.n[0] = 0;
    ea.p[0] = cand;
    crate::r3_core_ffi::st_try!(pg_op(17, &mut ea, err));
    if ea.b[0] {
        unsafe { *freed_out = 0 };
        return SiftStatus::Ok;
    }
    let mut got_load = false;
    let st = cond_lock_page(index, SIFT_LOAD_LOCK_BLKNO, true, &mut got_load, err);
    if !st.is_ok() || !got_load {
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand);
            *freed_out = 0;
        }
        return st;
    }
    let st = lock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO, true);
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand);
        }
        return st;
    }
    let mut snap = ptr::null_mut();
    let st = dir_read_rs(index, true, ptr::null(), &mut snap, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO, true);
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand);
        }
        return st;
    }
    let mut ref_bms: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_rs_r3_store_segment_blocks_since(index, snap.cast(), seen, &mut ref_bms, err)
    };
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO, true);
        unsafe {
            sift_dir_free(snap);
            sift_dir_free(seen.cast());
            bms_free(cand);
        }
        return st;
    }
    let mut da = SiftF1PgArgs::default();
    da.n[0] = 1;
    da.p[0] = cand;
    da.p[1] = ref_bms;
    let st = pg_op(17, &mut da, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO, true);
        unsafe {
            sift_dir_free(snap);
            sift_dir_free(seen.cast());
            bms_free(ref_bms);
            bms_free(cand);
        }
        return st;
    }
    let cand2 = da.p[2];
    let nmem = da.i[0];
    let mut n = 0i32;
    let mut ext: *mut crate::r3_core_ffi::verify::CExtent = ptr::null_mut();
    let st = unsafe { sift_rs_r3_store_block_extents(cand2, &mut n, &mut ext, err) };
    let st = if st.is_ok() && n > 0 {
        let mut chg = CSiftDirChange::default();
        chg.release = ext.cast();
        chg.nrelease = n;
        chg.extra = INVALID_BUFFER;
        dir_update_rs(index, &chg, err)
    } else {
        st
    };
    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
    unlock_page(index, SIFT_LOAD_LOCK_BLKNO, true);
    unsafe {
        sift_dir_free(snap);
        sift_dir_free(seen.cast());
        bms_free(ref_bms);
        bms_free(cand2);
        if !ext.is_null() {
            sift_host_free(ext.cast());
        }
        if st.is_ok() {
            *freed_out = nmem;
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1i_verify_run_rs(
    ck: *mut c_void,
    index: *mut c_void,
    heapallindexed: bool,
    ops_ptr: *const c_void,
    ctx: *mut c_void,
    snap_p: *mut *mut c_void,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    errctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = unsafe { &*(ops_ptr.cast::<CSiftF1VerifyOps>()) };
    let old_cx = current_mcxt();
    let mut sa = SiftF1PgArgs::default();
    sa.n[0] = 2;
    sa.p[0] = ops.cxt_name.cast_mut().cast();
    crate::r3_core_ffi::st_try!(pg_op(17, &mut sa, err));
    let snapshot = sa.p[2];
    let cxt = sa.p[3];
    unsafe {
        *cxt_out = cxt;
        *snap_out = snapshot;
    }
    switch_mcxt(cxt);
    let mut mt_buf = [0u8; 256];
    let budget = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as i32, 1, 1) };
    unsafe {
        sift_mem_init_sub(
            mt_buf.as_mut_ptr().cast(),
            ops.tracker_name,
            cxt,
            false,
            budget,
        );
        sift_errctx_push_diagnostic(errctx.cast(), rel_info(index).oid);
    }

    let check_step =
        |tag: u64, fn_p: *const c_void, eb: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 3;
            a.p[0] = ck;
            a.p[1] = fn_p.cast_mut();
            a.p[2] = ctx;
            a.u[0] = tag;
            let st = pg_op(17, &mut a, eb);
            if st.is_ok() { Ok(a.b[0]) } else { Err(st) }
        };
    let assert_mem = |mt_p: *mut c_void, eb: *mut SiftErrBuf| -> SiftStatus {
        let mut a = SiftF1PgArgs::default();
        a.n[0] = 9;
        a.p[0] = mt_p;
        pg_op(17, &mut a, eb)
    };

    let run_res: Result<(), SiftStatus> = (|| {
        let listed = check_step(SIFT_CHECK_WHOLE, ops.step_store, err)?;
        let mut sound = listed;
        if listed && !ops.after_store.is_null() {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 4;
            a.p[0] = ops.after_store.cast_mut();
            a.p[1] = ctx;
            let st = pg_op(17, &mut a, err);
            if !st.is_ok() {
                return Err(st);
            }
        }
        if listed {
            let snap = unsafe { &*((*snap_p).cast::<CSiftDirSnapshot>()) };
            for i in 0..snap.nsegs.max(0) as usize {
                let ep = unsafe { snap.segs_ptr().add(i) };
                unsafe { *seg_p = ep };
                let g = unsafe { (*ep).generation };
                let mut ea = SiftF1PgArgs::default();
                ea.n[0] = 6;
                ea.p[0] = errctx;
                ea.u[0] = g;
                let st = pg_op(17, &mut ea, err);
                if !st.is_ok() {
                    return Err(st);
                }
                sound &= check_step(g, ops.step_segment, err)?;
                if ops.seg_test_gate != 0 {
                    let mut ga = SiftF1PgArgs::default();
                    ga.n[0] = 8;
                    ga.i[0] = i64::from(ops.seg_test_gate);
                    let st = pg_op(17, &mut ga, err);
                    if !st.is_ok() {
                        return Err(st);
                    }
                }
                let st = assert_mem(mt_buf.as_mut_ptr().cast(), err);
                if !st.is_ok() {
                    return Err(st);
                }
            }
        }
        let mut wa = SiftF1PgArgs::default();
        wa.n[0] = 7;
        wa.p[0] = errctx;
        let st = pg_op(17, &mut wa, err);
        if !st.is_ok() {
            return Err(st);
        }
        if sound {
            sound = check_step(SIFT_CHECK_WHOLE, ops.step_totals, err)?;
        }
        if sound && !ops.step_extra.is_null() {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 5;
            a.p[0] = ops.step_extra.cast_mut();
            a.p[1] = ck;
            a.p[2] = ctx;
            let st = pg_op(17, &mut a, err);
            if !st.is_ok() {
                return Err(st);
            }
            sound = a.b[0];
        }
        if sound && heapallindexed {
            let _ = check_step(SIFT_CHECK_WHOLE, ops.step_heap, err)?;
        }
        let st = assert_mem(mt_buf.as_mut_ptr().cast(), err);
        if !st.is_ok() {
            return Err(st);
        }
        unsafe { sift_errctx_pop(errctx.cast()) };
        if !ops.cleanup.is_null() {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 4;
            a.p[0] = ops.cleanup.cast_mut();
            a.p[1] = ctx;
            let st = pg_op(17, &mut a, err);
            if !st.is_ok() {
                return Err(st);
            }
        }
        Ok(())
    })();

    unsafe {
        UnregisterSnapshot(snapshot);
        switch_mcxt(old_cx);
        MemoryContextDelete(cxt);
    }
    match run_res {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/* ---- Inspect ops (`sift_directory_inspect_ops`, `sift_f1_table_inspect_ops`) ---- */

pub(super) fn part_set(row: &mut CPartRow, col: usize, d: u64) {
    row.v[col] = d;
    row.nulls[col] = false;
}

pub(super) fn part_begin(row: &mut CPartRow, kind: &CStr, err: *mut SiftErrBuf) -> SiftStatus {
    row.v.fill(0);
    row.nulls.fill(true);
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 0;
    a.p[0] = kind.as_ptr().cast_mut().cast();
    let st = pg_op(19, &mut a, err);
    if st.is_ok() {
        part_set(row, PC_KIND, a.u[0]);
    }
    st
}

pub(super) fn part_emit(row: &mut CPartRow, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 1;
    a.p[0] = ptr::from_mut(row).cast();
    pg_op(19, &mut a, err)
}

pub(super) fn insp_seg_f1_rs(row: &mut CPartRow, e: &CSiftSegEntry, seg: *mut c_void) {
    let dead = e.ndocs.saturating_sub(unsafe { sift_cseg_live_rows(seg) });
    let mut qa = SiftF1PgArgs::default();
    qa.n[0] = 15;
    qa.p[0] = seg;
    pg_query(7, &mut qa);
    part_set(row, PC_PART_GEN, e.generation);
    part_set(row, PC_LEVEL, 1);
    part_set(row, PC_ROWS, e.ndocs);
    part_set(row, PC_DEAD_ROWS, dead);
    part_set(row, PC_BYTES, e.bytes);
    part_set(row, PC_GRANULES, u64::from(qa.n[1]));
    part_set(row, PC_EXTENTS, qa.i[0] as u64);
    part_set(row, PC_HAS_DV, u64::from(dead > 0));
    part_set(row, PC_PREAGG_BYTES, unsafe { sift_cseg_preagg_bytes(seg) });
}

pub(super) fn status_put(row: &mut CStatusRow, col: usize, d: u64) {
    row.v[col] = d;
    row.nulls[col] = false;
}

pub(crate) unsafe fn insp_cb_dispatch(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    b0: bool,
) -> i64 {
    let mut ret = 0i64;
    let rel_ctx = match id {
        4 | 5 | 9 | 10 => unsafe { (*(p0.cast::<CSiftApiRel>())).rel },
        6 | 7 => p1,
        8 => unsafe { (*(p1.cast::<CSiftApiRel>())).rel },
        11 | 12 | 13 => p0,
        _ => ptr::null_mut(),
    };
    unsafe {
        pg_rs_call(rel_ctx, |eb| match id {
            4 => insp_space_dir_rs(p0.cast(), p1.cast(), eb),
            5 => insp_space_tbl_rs(p0.cast(), p1.cast(), eb),
            6 => insp_parts_col_rs(p0.cast(), p1, eb),
            7 => insp_parts_tbl_rs(p0.cast(), p1, eb),
            8 => insp_fill_f1_rs(p0.cast(), p1.cast(), p2.cast(), eb),
            9 => insp_maint_dir_rs(p0.cast(), p1.cast(), b0, eb),
            10 => insp_maint_tbl_rs(p0.cast(), p1.cast(), b0, eb),
            11 => insp_prog_rs(p0, b0, &mut ret, eb),
            12 => insp_q_mark_rs(p0, b0, eb),
            13 => insp_long_words_rs(p0, &mut ret, eb),
            _ => SiftStatus::Ok,
        });
    }
    ret
}

pub(super) unsafe fn insp_space_dir_rs(
    r: *const CSiftApiRel,
    s_ptr: *mut CSiftApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rel, am) = unsafe { ((*r).rel, (*r).am) };
    let mut snap = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_rs(rel, true, ptr::null(), &mut snap, err));
    let mut fs = CFreeStats::default();
    let st = store_free_stats_rs(rel, &mut fs, err);
    if !st.is_ok() {
        unsafe { sift_dir_free(snap) };
        return st;
    }
    let mut ist = CSiftIndexStats::default();
    let mut sa = SiftF1PgArgs::default();
    sa.n[0] = 6;
    sa.p[0] = rel;
    sa.p[1] = snap.cast();
    sa.p[2] = ptr::from_mut(&mut ist).cast();
    sa.b[0] = am == SIFT_API_BM25;
    let st = pg_op(18, &mut sa, err);
    if !st.is_ok() {
        unsafe { sift_dir_free(snap) };
        return st;
    }
    let mut sum = CF1DirSummary::default();
    let sn = unsafe { &*snap };
    let flags = sn.meta_u32(20);
    unsafe { sift_rs_f1_inspect_dir_summary(sn.segs_ptr(), sn.nsegs, flags, false, &mut sum) };
    let s = unsafe { &mut *s_ptr };
    s.high_water = i64::from(sn.meta_u32(52));
    s.free_blocks = fs.blocks;
    s.reusable_blocks = fs.reusable;
    s.pending_blocks = fs.blocks - fs.reusable;
    s.used_blocks = if s.high_water > fs.blocks {
        s.high_water - fs.blocks
    } else {
        0
    };
    s.free_extents = fs.records;
    s.largest_free_extent = fs.largest;
    s.has_largest = true;
    s.parts = sn.nsegs;
    s.rows = ist.rows + ist.buffered_rows;
    s.dead_rows = ist.dead_rows;
    s.has_buffered = true;
    s.buffered_rows = ist.buffered_rows;
    s.has_dir_summary = true;
    s.maint_failures = sum.maint_failures;
    s.last_maint_at = i64::from_ne_bytes(sn.meta[672..680].try_into().unwrap_or([0; 8]));
    s.bytes += sum.data_bytes;
    s.l1_parts = sum.l1_parts;
    s.l0_sealed = sum.l0_sealed;
    s.l0_open = sum.l0_open;
    if am == SIFT_API_COL {
        s.granules = unsafe { sift_cseg_dir_units(snap.cast()) } as i64;
    }
    s.last_shrink = i64::from_ne_bytes(sn.meta[680..688].try_into().unwrap_or([0; 8]));
    let sb = u16::from_ne_bytes(sn.meta[698..700].try_into().unwrap_or([0; 2]));
    s.shrink_blocked_by = sift_api_shrink_blocked_by(sb);
    unsafe {
        sift_dir_free(snap);
        sift_inspect_set_busy(s_ptr.cast(), sift_maintenance_busy(rel));
    }
    SiftStatus::Ok
}

pub(super) unsafe fn insp_space_tbl_rs(
    r: *const CSiftApiRel,
    s_ptr: *mut CSiftApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*r).rel };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = match crate::r3_f1_ct_ffi::f1_host::tbl_refresh_dir_op(rel, st_rel, true, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut nblks = 0u32;
    crate::r3_core_ffi::st_try!(rel_nblocks(rel, &mut nblks, err));
    let mut fs = CFreeStats::default();
    if nblks > 0 {
        crate::r3_core_ffi::st_try!(store_free_stats_rs(rel, &mut fs, err));
    }
    let dir = unsafe { &*(dir_p.cast::<CSiftDirSnapshot>()) };
    let s = unsafe { &mut *s_ptr };
    s.high_water = i64::from(dir.meta_u32(52));
    s.free_blocks = fs.blocks;
    s.reusable_blocks = fs.reusable;
    s.pending_blocks = fs.blocks - fs.reusable;
    s.used_blocks = s.high_water - fs.blocks;
    s.free_extents = fs.records;
    s.parts = dir.nsegs;
    let mcxt = current_mcxt();
    for e in unsafe { dir.segs_slice() } {
        if e.kind != SiftSegKind::Immutable as u8 {
            continue;
        }
        let seg = match crate::r3_f1_ct_ffi::f1_host::cseg_open_op(
            rel,
            ptr::from_ref(e).cast(),
            mcxt,
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        s.rows += e.ndocs as i64;
        s.dead_rows += (e.ndocs - unsafe { sift_cseg_live_rows(seg) }) as i64;
        s.bytes += e.bytes as i64;
        unsafe { sift_cseg_close(seg) };
    }
    s.last_shrink = i64::from_ne_bytes(dir.meta[680..688].try_into().unwrap_or([0; 8]));
    let sb = u16::from_ne_bytes(dir.meta[698..700].try_into().unwrap_or([0; 2]));
    s.shrink_blocked_by = sift_api_shrink_blocked_by(sb);
    s.has_vblocks = true;
    // `SIFT_TBL_NEXT_VBLOCK(&meta)` == `meta.sum_dl` (offset 40)
    let next_vb = dir.meta_u64(40);
    s.vblocks_left = i64::from(0xFFFF_FFFEu32) - next_vb as i64;
    let mut ba = SiftF1PgArgs::default();
    ba.n[0] = 7;
    ba.p[0] = rel;
    pg_query(7, &mut ba);
    unsafe { sift_inspect_set_busy(s_ptr.cast(), ba.b[0]) };
    SiftStatus::Ok
}

pub(super) unsafe fn insp_parts_col_rs(
    row_p: *mut CPartRow,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let row = unsafe { &mut *row_p };
    let mut snap = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_rs(rel, true, ptr::null(), &mut snap, err));
    let mcxt = current_mcxt();
    let segs = unsafe { (*snap).segs_slice() };
    for e in segs {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg = match crate::r3_f1_ct_ffi::f1_host::cseg_open_op(
                rel,
                ptr::from_ref(e).cast(),
                mcxt,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let st = part_begin(row, c"immutable", err);
            if !st.is_ok() {
                unsafe { sift_cseg_close(seg) };
                return st;
            }
            insp_seg_f1_rs(row, e, seg);
            unsafe { sift_cseg_close(seg) };
        } else if e.kind == SiftSegKind::Tomb as u8 {
            crate::r3_core_ffi::st_try!(part_begin(row, c"tombstones", err));
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_ROWS, unsafe { sift_tomb_entries(rel, snap) });
        } else {
            let mut wa = SiftF1PgArgs::default();
            wa.n[0] = 5;
            wa.p[0] = rel;
            wa.p[1] = ptr::from_ref(e).cast_mut().cast();
            crate::r3_core_ffi::st_try!(pg_op(18, &mut wa, err));
            let kind = if e.kind == SiftSegKind::WbufOpen as u8 {
                c"buffer"
            } else {
                c"sealed buffer"
            };
            crate::r3_core_ffi::st_try!(part_begin(row, kind, err));
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_LEVEL, 0);
            part_set(row, PC_ROWS, wa.u[0]);
            part_set(row, PC_BYTES, wa.u[1] * SIFT_BLCKSZ as u64);
        }
        crate::r3_core_ffi::st_try!(part_emit(row, err));
    }
    SiftStatus::Ok
}

pub(super) unsafe fn insp_parts_tbl_rs(
    row_p: *mut CPartRow,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let row = unsafe { &mut *row_p };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = match crate::r3_f1_ct_ffi::f1_host::tbl_refresh_dir_op(rel, st_rel, false, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let dir = unsafe { &*(dir_p.cast::<CSiftDirSnapshot>()) };
    let mcxt = current_mcxt();
    for e in unsafe { dir.segs_slice() } {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg = match crate::r3_f1_ct_ffi::f1_host::cseg_open_op(
                rel,
                ptr::from_ref(e).cast(),
                mcxt,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let unf = unsafe { sift_tbl_seg_unfrozen(ptr::from_ref(e).cast()) };
            let st = part_begin(row, c"immutable", err);
            if !st.is_ok() {
                unsafe { sift_cseg_close(seg) };
                return st;
            }
            insp_seg_f1_rs(row, e, seg);
            part_set(row, PC_UNFROZEN, u64::from(unf));
            if unf {
                let mut lo = 0u32;
                let mut hi = 0u32;
                unsafe { sift_cseg_ver_range(seg, &mut lo, &mut hi) };
                part_set(row, PC_MIN_XID, u64::from(lo));
                part_set(row, PC_MAX_XID, u64::from(hi));
            }
            unsafe { sift_cseg_close(seg) };
        } else {
            let kind = if (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                c"tombstones"
            } else if e.kind == SiftSegKind::WbufOpen as u8 {
                c"buffer"
            } else {
                c"sealed buffer"
            };
            crate::r3_core_ffi::st_try!(part_begin(row, kind, err));
            part_set(row, PC_PART_GEN, e.generation);
            if (e.flags & SIFT_TBL_SEG_TOMB) == 0 {
                part_set(row, PC_LEVEL, 0);
            }
            if (e.flags & SIFT_TBL_SEG_WBUF) != 0 {
                let mut tseg = crate::r3_f1_ct_ffi::core_f1_eng::CSiftTblSeg {
                    generation: e.generation,
                    hdr: e.header_blk,
                    ..Default::default()
                };
                crate::r3_core_ffi::st_try!(tbl_seg_load_rs(rel, &mut tseg, err));
                part_set(row, PC_BYTES, u64::from(tseg.npages) * SIFT_BLCKSZ as u64);
            }
        }
        crate::r3_core_ffi::st_try!(part_emit(row, err));
    }
    SiftStatus::Ok
}
