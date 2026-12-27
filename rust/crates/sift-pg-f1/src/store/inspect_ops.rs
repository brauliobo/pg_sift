//! Split companion module for `core_f1_space_ops.rs`.

use crate::store::host::{InspectRuntime, StoreBitmap, StoreCatalog, StoreColumn};
use crate::store::inspect_maint::{
    insp_fill_f1_rs, insp_long_words_rs, insp_maint_dir_rs, insp_maint_tbl_rs, insp_prog_rs,
    insp_q_mark_rs,
};
use crate::store::space_relocation::prelude::*;
use crate::store::space_relocation::{
    CApiSpace, CSiftF1VerifyOps, CSiftIndexStats, InspectRelation, PC_BYTES, PC_DEAD_ROWS,
    PC_EXTENTS, PC_GRANULES, PC_HAS_DV, PC_KIND, PC_LEVEL, PC_MAX_XID, PC_MIN_XID, PC_PART_GEN,
    PC_PREAGG_BYTES, PC_ROWS, PC_UNFROZEN, SIFT_API_BM25, SIFT_API_COL, SIFT_BUDGET_MAINT_MEM,
    SIFT_CHECK_WHOLE, SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF, SegmentPartRow, StoreStatusRow,
};
use sift_pg_base::pg_leaf;

pub(crate) unsafe fn f1s_orphan_sweep_rs(
    index: *mut sift_abi::HostRel,
    freed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut seen: *mut c_void = ptr::null_mut();
    let mut cand: *mut c_void = ptr::null_mut();
    crate::try_status!(unsafe { sift_rs_r3_store_orphans(index, &mut seen, &mut cand, err) });
    let mut ea = pg_leaf!(StoreBitmap; n0: 0, p0: cand);
    crate::try_status!(unsafe { ea.call(err) });
    if ea.b0 {
        unsafe { *freed_out = 0 };
        return SiftStatus::Ok;
    }
    let mut got_load = false;
    let st = cond_lock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true, &mut got_load, err);
    if !st.is_ok() || !got_load {
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand);
            *freed_out = 0;
        }
        return st;
    }
    let st = lock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand);
        }
        return st;
    }
    let mut snap = ptr::null_mut();
    let st = dir_read_rs(index, true, ptr::null(), &mut snap, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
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
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
        unsafe {
            sift_dir_free(snap);
            sift_dir_free(seen.cast());
            bms_free(cand);
        }
        return st;
    }
    let mut da = pg_leaf!(StoreBitmap; n0: 1, p0: cand, p1: ref_bms);
    let st = unsafe { da.call(err) };
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
        unsafe {
            sift_dir_free(snap);
            sift_dir_free(seen.cast());
            bms_free(ref_bms);
            bms_free(cand);
        }
        return st;
    }
    let cand2 = da.p2;
    let nmem = da.i0;
    let mut n = 0i32;
    let mut ext: *mut sift_abi::ffi::CSiftExtent = ptr::null_mut();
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
    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
    unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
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
    index: *mut sift_abi::HostRel,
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
    let mut sa = pg_leaf!(StoreBitmap; n0: 2, p0: ops.cxt_name.cast_mut().cast());
    crate::try_status!(unsafe { sa.call(err) });
    let snapshot = sa.p2;
    let cxt = sa.p3;
    unsafe {
        *cxt_out = cxt;
        *snap_out = snapshot;
    }
    switch_mcxt(cxt);
    let mut mt_buf = [0u8; 256];
    let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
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
            let mut a = pg_leaf!(StoreBitmap; n0: 3, p0: ck, p1: fn_p.cast_mut(), p2: ctx, u0: tag);
            let st = unsafe { a.call(eb) };
            if st.is_ok() { Ok(a.b0) } else { Err(st) }
        };
    let assert_mem = |mt_p: *mut c_void, eb: *mut SiftErrBuf| -> SiftStatus {
        let mut a = pg_leaf!(StoreBitmap; n0: 9, p0: mt_p);
        unsafe { a.call(eb) }
    };

    let run_res: Result<(), SiftStatus> = (|| {
        let listed = check_step(SIFT_CHECK_WHOLE, ops.step_store, err)?;
        let mut sound = listed;
        if listed && !ops.after_store.is_null() {
            let mut a = pg_leaf!(StoreBitmap; n0: 4, p0: ops.after_store.cast_mut(), p1: ctx);
            let st = unsafe { a.call(err) };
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
                let mut ea = pg_leaf!(StoreBitmap; n0: 6, p0: errctx, u0: g);
                let st = unsafe { ea.call(err) };
                if !st.is_ok() {
                    return Err(st);
                }
                sound &= check_step(g, ops.step_segment, err)?;
                if ops.seg_test_gate != 0 {
                    let mut ga = pg_leaf!(StoreBitmap; n0: 8, i0: i64::from(ops.seg_test_gate));
                    let st = unsafe { ga.call(err) };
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
        let mut wa = pg_leaf!(StoreBitmap; n0: 7, p0: errctx);
        let st = unsafe { wa.call(err) };
        if !st.is_ok() {
            return Err(st);
        }
        if sound {
            sound = check_step(SIFT_CHECK_WHOLE, ops.step_totals, err)?;
        }
        if sound && !ops.step_extra.is_null() {
            let mut a =
                pg_leaf!(StoreBitmap; n0: 5, p0: ops.step_extra.cast_mut(), p1: ck, p2: ctx);
            let st = unsafe { a.call(err) };
            if !st.is_ok() {
                return Err(st);
            }
            sound = a.b0;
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
            let mut a = pg_leaf!(StoreBitmap; n0: 4, p0: ops.cleanup.cast_mut(), p1: ctx);
            let st = unsafe { a.call(err) };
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

pub(crate) fn part_set(row: &mut SegmentPartRow, col: usize, d: u64) {
    row.v[col] = d;
    row.nulls[col] = false;
}

pub(crate) fn part_begin(
    row: &mut SegmentPartRow,
    kind: &CStr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    row.v.fill(0);
    row.nulls.fill(true);
    let mut a = pg_leaf!(StoreColumn; n0: 0, p0: kind.as_ptr().cast_mut().cast());
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        part_set(row, PC_KIND, a.u0);
    }
    st
}

pub(crate) fn part_emit(row: &mut SegmentPartRow, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreColumn; n0: 1, p0: ptr::from_mut(row).cast());
    unsafe { a.call(err) }
}

pub(crate) fn insp_seg_f1_rs(row: &mut SegmentPartRow, e: &CSiftSegEntry, seg: *mut c_void) {
    let dead = e.ndocs.saturating_sub(unsafe { sift_cseg_live_rows(seg) });
    let mut qa = pg_leaf!(InspectRuntime; n0: 15, p0: seg);
    unsafe { qa.read() };
    part_set(row, PC_PART_GEN, e.generation);
    part_set(row, PC_LEVEL, 1);
    part_set(row, PC_ROWS, e.ndocs);
    part_set(row, PC_DEAD_ROWS, dead);
    part_set(row, PC_BYTES, e.bytes);
    part_set(row, PC_GRANULES, u64::from(qa.n1));
    part_set(row, PC_EXTENTS, qa.i0 as u64);
    part_set(row, PC_HAS_DV, u64::from(dead > 0));
    part_set(row, PC_PREAGG_BYTES, unsafe { sift_cseg_preagg_bytes(seg) });
}

pub(crate) fn status_put(row: &mut StoreStatusRow, col: usize, d: u64) {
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
        4 | 5 | 9 | 10 => unsafe { (*(p0.cast::<InspectRelation>())).rel },
        6 | 7 => p1.cast(),
        8 => unsafe { (*(p1.cast::<InspectRelation>())).rel },
        11 | 12 | 13 => p0.cast(),
        _ => ptr::null_mut(),
    };
    unsafe {
        pg_rs_call(rel_ctx, |eb| match id {
            4 => insp_space_dir_rs(p0.cast(), p1.cast(), eb),
            5 => insp_space_tbl_rs(p0.cast(), p1.cast(), eb),
            6 => insp_parts_col_rs(p0.cast(), p1.cast(), eb),
            7 => insp_parts_tbl_rs(p0.cast(), p1.cast(), eb),
            8 => insp_fill_f1_rs(p0.cast(), p1.cast(), p2.cast(), eb),
            9 => insp_maint_dir_rs(p0.cast(), p1.cast(), b0, eb),
            10 => insp_maint_tbl_rs(p0.cast(), p1.cast(), b0, eb),
            11 => insp_prog_rs(p0.cast(), b0, &mut ret, eb),
            12 => insp_q_mark_rs(p0.cast(), b0, eb),
            13 => insp_long_words_rs(p0.cast(), &mut ret, eb),
            _ => SiftStatus::Ok,
        });
    }
    ret
}

pub(crate) unsafe fn insp_space_dir_rs(
    r: *const InspectRelation,
    s_ptr: *mut CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rel, am) = unsafe { ((*r).rel, (*r).am) };
    let mut snap = ptr::null_mut();
    crate::try_status!(dir_read_rs(rel, true, ptr::null(), &mut snap, err));
    let mut fs = CFreeStats::default();
    let st = store_free_stats_rs(rel, &mut fs, err);
    if !st.is_ok() {
        unsafe { sift_dir_free(snap) };
        return st;
    }
    let mut ist = CSiftIndexStats::default();
    let mut sa = pg_leaf!(StoreCatalog; n0: 6, p0: rel.cast(), p1: snap.cast(), p2: ptr::from_mut(&mut ist).cast(), b0: am == SIFT_API_BM25);
    let st = unsafe { sa.call(err) };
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

pub(crate) unsafe fn insp_space_tbl_rs(
    r: *const InspectRelation,
    s_ptr: *mut CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*r).rel };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = match crate::store::host::tbl_refresh_dir_op(rel, st_rel, true, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut nblks = 0u32;
    crate::try_status!(rel_nblocks(rel, &mut nblks, err));
    let mut fs = CFreeStats::default();
    if nblks > 0 {
        crate::try_status!(store_free_stats_rs(rel, &mut fs, err));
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
        let seg = match crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt, err) {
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
    let mut ba = pg_leaf!(InspectRuntime; n0: 7, p0: rel.cast());
    unsafe { ba.read() };
    unsafe { sift_inspect_set_busy(s_ptr.cast(), ba.b0) };
    SiftStatus::Ok
}

pub(crate) unsafe fn insp_parts_col_rs(
    row_p: *mut SegmentPartRow,
    rel: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let row = unsafe { &mut *row_p };
    let mut snap = ptr::null_mut();
    crate::try_status!(dir_read_rs(rel, true, ptr::null(), &mut snap, err));
    let mcxt = current_mcxt();
    let segs = unsafe { (*snap).segs_slice() };
    for e in segs {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg =
                match crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt, err) {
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
            crate::try_status!(part_begin(row, c"tombstones", err));
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_ROWS, unsafe { sift_tomb_entries(rel, snap) });
        } else {
            let mut wa = pg_leaf!(StoreCatalog; n0: 5, p0: rel.cast(), p1: ptr::from_ref(e).cast_mut().cast());
            crate::try_status!(unsafe { wa.call(err) });
            let kind = if e.kind == SiftSegKind::WbufOpen as u8 {
                c"buffer"
            } else {
                c"sealed buffer"
            };
            crate::try_status!(part_begin(row, kind, err));
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_LEVEL, 0);
            part_set(row, PC_ROWS, wa.u0);
            part_set(row, PC_BYTES, wa.u1 * SIFT_BLCKSZ as u64);
        }
        crate::try_status!(part_emit(row, err));
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn insp_parts_tbl_rs(
    row_p: *mut SegmentPartRow,
    rel: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let row = unsafe { &mut *row_p };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = match crate::store::host::tbl_refresh_dir_op(rel, st_rel, false, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let dir = unsafe { &*(dir_p.cast::<CSiftDirSnapshot>()) };
    let mcxt = current_mcxt();
    for e in unsafe { dir.segs_slice() } {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg =
                match crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt, err) {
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
            crate::try_status!(part_begin(row, kind, err));
            part_set(row, PC_PART_GEN, e.generation);
            if (e.flags & SIFT_TBL_SEG_TOMB) == 0 {
                part_set(row, PC_LEVEL, 0);
            }
            if (e.flags & SIFT_TBL_SEG_WBUF) != 0 {
                let mut tseg = crate::store::eng::CSiftTblSeg {
                    gen_id: e.generation,
                    hdr: e.header_blk,
                    ..Default::default()
                };
                crate::try_status!(tbl_seg_load_rs(rel, &mut tseg, err));
                part_set(row, PC_BYTES, u64::from(tseg.npages) * SIFT_BLCKSZ as u64);
            }
        }
        crate::try_status!(part_emit(row, err));
    }
    SiftStatus::Ok
}
