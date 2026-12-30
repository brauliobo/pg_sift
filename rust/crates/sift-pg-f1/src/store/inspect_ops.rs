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
use core::ffi::c_void;
use sift_pg_base::pg_leaf;
pub(crate) unsafe fn f1s_orphan_sweep_rs(index: *mut sift_abi::HostRel) -> Result<i64, SiftError> {
    let (mut seen, mut cand) = (ptr::null_mut(), ptr::null_mut());
    crate::guard::call_host(|err| unsafe {
        sift_rs_r3_store_orphans(index, &mut seen, &mut cand, err)
    })?;
    if unsafe { pg_leaf!(StoreBitmap; n0: 0, p0: cand).try_run()? }.b0 {
        return Ok(0);
    }
    let got_load = match try_cond_lock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true) {
        Ok(g) => g,
        Err(e) => {
            unsafe {
                sift_dir_free(seen.cast());
                bms_free(cand.cast());
            }
            return Err(e);
        }
    };
    if !got_load {
        unsafe {
            sift_dir_free(seen.cast());
            bms_free(cand.cast());
        }
        return Ok(0);
    }
    let run = (|| -> Result<i64, SiftError> {
        try_lock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true)?;
        let res = (|| -> Result<i64, SiftError> {
            let snap = try_dir_read(index, true, ptr::null())?;
            let mut ref_bms = ptr::null_mut();
            if let Err(e) = crate::guard::call_host(|err| unsafe {
                sift_rs_r3_store_segment_blocks_since(index, snap, seen, &mut ref_bms, err)
            }) {
                unsafe { sift_dir_free(snap) };
                return Err(e);
            }
            let da = match unsafe { pg_leaf!(StoreBitmap; n0: 1, p0: cand, p1: ref_bms).try_run() }
            {
                Ok(da) => da,
                Err(e) => {
                    unsafe {
                        sift_dir_free(snap);
                        bms_free(ref_bms.cast());
                    }
                    return Err(e);
                }
            };
            let (cand2, nmem, mut n, mut ext) = (da.p2, da.i0, 0i32, ptr::null_mut());
            cand = cand2;
            let step = crate::guard::call_host(|err| unsafe {
                sift_rs_r3_store_block_extents(cand2, &mut n, &mut ext, err)
            })
            .and_then(|()| {
                if n > 0 {
                    let chg = CSiftDirChange {
                        release: ext,
                        nrelease: n,
                        extra: INVALID_BUFFER,
                        ..CSiftDirChange::default()
                    };
                    try_dir_update(index, &chg)
                } else {
                    Ok(())
                }
            });
            unsafe {
                sift_dir_free(snap);
                bms_free(ref_bms.cast());
                sift_pg_base::guard::free_opt(ext);
            }
            step?;
            Ok(nmem)
        })();
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        res
    })();
    unlock_page(index, SIFT_LOAD_LOCK_BLKNO as u32, true);
    unsafe {
        sift_dir_free(seen.cast());
        bms_free(cand.cast());
    }
    run
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1i_verify_run_rs(
    ck: *mut c_void,
    index: *mut sift_abi::HostRel,
    heapallindexed: bool,
    ops_ptr: *const CSiftF1VerifyOps,
    ctx: *mut c_void,
    snap_p: *mut *mut c_void,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut c_void,
    snap_out: *mut *mut sift_abi::HostSnap,
    errctx: *mut c_void,
) -> Result<(), SiftError> {
    let ops = unsafe { &*(ops_ptr) };
    let old_cx = current_mcxt();
    let sa = unsafe { pg_leaf!(StoreBitmap; n0: 2, p0: ops.cxt_name.cast_mut()).try_run()? };
    let (snapshot, cxt) = (sa.p2, sa.p3);
    unsafe {
        *cxt_out = cxt.cast();
        *snap_out = snapshot.cast();
    }
    switch_mcxt(cxt.cast());
    let mut mt_buf = [0u8; 256];
    let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
    unsafe {
        sift_mem_init_sub(
            mt_buf.as_mut_ptr().cast(),
            ops.tracker_name,
            cxt.cast(),
            false,
            budget,
        );
        sift_errctx_push_diagnostic(errctx.cast(), rel_info(index).oid);
    }
    let check_step = |tag: u64, fn_p: *const c_void| -> Result<bool, SiftError> {
        Ok(unsafe {
            pg_leaf!(StoreBitmap; n0: 3, p0: ck, p1: fn_p.cast_mut(), p2: ctx, u0: tag).try_run()?
        }
        .b0)
    };
    let assert_mem = |mt_p: *mut c_void| -> Result<(), SiftError> {
        unsafe { pg_leaf!(StoreBitmap; n0: 9, p0: mt_p).try_call() }
    };
    let run_res: Result<(), SiftError> = (|| {
        let listed = check_step(SIFT_CHECK_WHOLE, ops.step_store)?;
        let mut sound = listed;
        if listed && !ops.after_store.is_null() {
            unsafe {
                pg_leaf!(StoreBitmap; n0: 4, p0: ops.after_store.cast_mut(), p1: ctx).try_call()?
            };
        }
        if listed {
            let snap = unsafe { &*((*snap_p).cast::<CSiftDirSnapshot>()) };
            for i in 0..snap.nsegs.max(0) as usize {
                let ep = unsafe { snap.segs_ptr().add(i) };
                unsafe { *seg_p = ep };
                let g = unsafe { (*ep).generation };
                unsafe { pg_leaf!(StoreBitmap; n0: 6, p0: errctx, u0: g).try_call()? };
                sound &= check_step(g, ops.step_segment)?;
                if ops.seg_test_gate != 0 {
                    unsafe {
                        pg_leaf!(StoreBitmap; n0: 8, i0: i64::from(ops.seg_test_gate)).try_call()?
                    };
                }
                assert_mem(mt_buf.as_mut_ptr().cast())?;
            }
        }
        unsafe { pg_leaf!(StoreBitmap; n0: 7, p0: errctx).try_call()? };
        if sound {
            sound = check_step(SIFT_CHECK_WHOLE, ops.step_totals)?;
        }
        if sound && !ops.step_extra.is_null() {
            sound = unsafe {
                pg_leaf!(StoreBitmap; n0: 5, p0: ops.step_extra.cast_mut(), p1: ck, p2: ctx)
                    .try_run()?
            }
            .b0;
        }
        if sound && heapallindexed {
            let _ = check_step(SIFT_CHECK_WHOLE, ops.step_heap)?;
        }
        assert_mem(mt_buf.as_mut_ptr().cast())?;
        Ok(())
    })();
    unsafe { sift_errctx_pop(errctx.cast()) };
    let run_res = if run_res.is_ok() && !ops.cleanup.is_null() {
        unsafe { pg_leaf!(StoreBitmap; n0: 4, p0: ops.cleanup.cast_mut(), p1: ctx).try_call() }
    } else {
        run_res
    };
    unsafe {
        UnregisterSnapshot(snapshot.cast());
        switch_mcxt(old_cx);
        MemoryContextDelete(cxt.cast());
    }
    run_res
}
/* ---- Inspect ops (`sift_directory_inspect_ops`, `sift_f1_table_inspect_ops`) ---- */
pub(crate) fn part_set(row: &mut SegmentPartRow, col: usize, d: u64) {
    row.v[col] = d;
    row.nulls[col] = false;
}
pub(crate) fn part_begin(row: &mut SegmentPartRow, kind: &CStr) -> Result<(), SiftError> {
    row.v.fill(0);
    row.nulls.fill(true);
    let a = unsafe { pg_leaf!(StoreColumn; n0: 0, p0: kind.as_ptr().cast_mut()).try_run()? };
    part_set(row, PC_KIND, a.u0);
    Ok(())
}
pub(crate) fn part_emit(row: &mut SegmentPartRow) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreColumn; n0: 1, p0: ptr::from_mut(row)).try_call() }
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
    let rel_ctx = match id {
        4 | 5 | 9 | 10 => unsafe { (*(p0.cast::<InspectRelation>())).rel },
        6 | 7 => p1.cast(),
        8 => unsafe { (*(p1.cast::<InspectRelation>())).rel },
        11 | 12 | 13 => p0.cast(),
        _ => ptr::null_mut(),
    };
    unsafe {
        pg_result_out(rel_ctx, 0i64, |ret| match id {
            4 => insp_space_dir_rs(p0.cast(), p1.cast()),
            5 => insp_space_tbl_rs(p0.cast(), p1.cast()),
            6 => insp_parts_col_rs(p0.cast(), p1.cast()),
            7 => insp_parts_tbl_rs(p0.cast(), p1.cast()),
            8 => insp_fill_f1_rs(p0.cast(), p1.cast(), p2.cast()),
            9 => insp_maint_dir_rs(p0.cast(), p1.cast(), b0),
            10 => insp_maint_tbl_rs(p0.cast(), p1.cast(), b0),
            11 => {
                *ret = insp_prog_rs(p0.cast(), b0)?;
                Ok(())
            }
            12 => insp_q_mark_rs(p0.cast(), b0),
            13 => {
                *ret = insp_long_words_rs(p0.cast())?;
                Ok(())
            }
            _ => Ok(()),
        })
    }
}
pub(crate) unsafe fn insp_space_dir_rs(
    r: *const InspectRelation,
    s_ptr: *mut CApiSpace,
) -> Result<(), SiftError> {
    let (rel, am) = unsafe { ((*r).rel, (*r).am) };
    let snap = try_dir_read(rel, true, ptr::null())?;
    let res = (|| -> Result<(), SiftError> {
        let fs = try_store_free_stats(rel)?;
        let mut ist = CSiftIndexStats::default();
        unsafe {
            pg_leaf!(StoreCatalog; n0: 6, p0: rel, p1: snap, p2: ptr::from_mut(&mut ist), b0: am == SIFT_API_BM25)
                .try_call()?
        };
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
        Ok(())
    })();
    unsafe { sift_dir_free(snap) };
    res?;
    unsafe { sift_inspect_set_busy(s_ptr, sift_maintenance_busy(rel)) };
    Ok(())
}
pub(crate) unsafe fn insp_space_tbl_rs(
    r: *const InspectRelation,
    s_ptr: *mut CApiSpace,
) -> Result<(), SiftError> {
    let rel = unsafe { (*r).rel };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = crate::store::host::tbl_refresh_dir_op(rel, st_rel, true)?;
    let nblks = try_rel_nblocks(rel)?;
    let fs = if nblks > 0 {
        try_store_free_stats(rel)?
    } else {
        CFreeStats::default()
    };
    let (dir, s) = unsafe { (&*(dir_p.cast::<CSiftDirSnapshot>()), &mut *s_ptr) };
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
        let seg = crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt)?;
        s.rows += e.ndocs as i64;
        s.dead_rows += (e.ndocs - unsafe { sift_cseg_live_rows(seg) }) as i64;
        s.bytes += e.bytes as i64;
        unsafe { sift_cseg_close(seg.cast()) };
    }
    s.last_shrink = i64::from_ne_bytes(dir.meta[680..688].try_into().unwrap_or([0; 8]));
    let sb = u16::from_ne_bytes(dir.meta[698..700].try_into().unwrap_or([0; 2]));
    s.shrink_blocked_by = sift_api_shrink_blocked_by(sb);
    s.has_vblocks = true;
    let next_vb = dir.meta_u64(40);
    s.vblocks_left = i64::from(0xFFFF_FFFEu32) - next_vb as i64;
    let mut ba = pg_leaf!(InspectRuntime; n0: 7, p0: rel);
    unsafe {
        ba.read();
        sift_inspect_set_busy(s_ptr, ba.b0);
    }
    Ok(())
}
pub(crate) unsafe fn insp_parts_col_rs(
    row_p: *mut SegmentPartRow,
    rel: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    let row = unsafe { &mut *row_p };
    let snap = try_dir_read(rel, true, ptr::null())?;
    let mcxt = current_mcxt();
    let segs = unsafe { (*snap).segs_slice() };
    for e in segs {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg = crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt)?;
            let res = part_begin(row, c"immutable");
            if res.is_ok() {
                insp_seg_f1_rs(row, e, seg);
            }
            unsafe { sift_cseg_close(seg.cast()) };
            res?;
        } else if e.kind == SiftSegKind::Tomb as u8 {
            part_begin(row, c"tombstones")?;
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_ROWS, unsafe { sift_tomb_entries(rel, snap) });
        } else {
            let wa = unsafe {
                pg_leaf!(StoreCatalog; n0: 5, p0: rel, p1: ptr::from_ref(e).cast_mut()).try_run()?
            };
            let kind = if e.kind == SiftSegKind::WbufOpen as u8 {
                c"buffer"
            } else {
                c"sealed buffer"
            };
            part_begin(row, kind)?;
            part_set(row, PC_PART_GEN, e.generation);
            part_set(row, PC_LEVEL, 0);
            part_set(row, PC_ROWS, wa.u0);
            part_set(row, PC_BYTES, wa.u1 * SIFT_BLCKSZ as u64);
        }
        part_emit(row)?;
    }
    Ok(())
}
pub(crate) unsafe fn insp_parts_tbl_rs(
    row_p: *mut SegmentPartRow,
    rel: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    let row = unsafe { &mut *row_p };
    let st_rel = unsafe { sift_tbl_rel(rel) };
    let dir_p = crate::store::host::tbl_refresh_dir_op(rel, st_rel, false)?;
    let dir = unsafe { &*(dir_p.cast::<CSiftDirSnapshot>()) };
    let mcxt = current_mcxt();
    for e in unsafe { dir.segs_slice() } {
        if e.kind == SiftSegKind::Immutable as u8 {
            let seg = crate::store::host::cseg_open_op(rel, ptr::from_ref(e).cast(), mcxt)?;
            let unf = unsafe { sift_tbl_seg_unfrozen(ptr::from_ref(e).cast()) };
            let res = part_begin(row, c"immutable");
            if res.is_ok() {
                insp_seg_f1_rs(row, e, seg);
                part_set(row, PC_UNFROZEN, u64::from(unf));
                if unf {
                    let (mut lo, mut hi) = (0u32, 0u32);
                    unsafe { sift_cseg_ver_range(seg, &mut lo, &mut hi) };
                    part_set(row, PC_MIN_XID, u64::from(lo));
                    part_set(row, PC_MAX_XID, u64::from(hi));
                }
            }
            unsafe { sift_cseg_close(seg.cast()) };
            res?;
        } else {
            let kind = if (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                c"tombstones"
            } else if e.kind == SiftSegKind::WbufOpen as u8 {
                c"buffer"
            } else {
                c"sealed buffer"
            };
            part_begin(row, kind)?;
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
                tbl_seg_load_rs(rel, &mut tseg)?;
                part_set(row, PC_BYTES, u64::from(tseg.npages) * SIFT_BLCKSZ as u64);
            }
        }
        part_emit(row)?;
    }
    Ok(())
}
