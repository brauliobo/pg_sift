use crate::leaf::am::*;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::ValidateIndexState;
pub fn am_rewrite_rows_try(old: &HostRel, new: &HostRel, oldest: u32) -> Result<f64, SiftError> {
    let r = rw_run(old, new, oldest, false)?;
    Ok(r.live + r.recently_dead)
}
pub fn am_copy_for_cluster_try(old: &HostRel, new: &HostRel, oldest: u32) -> Result<(u32, f64, f64, f64), SiftError> {
    let info = crate::f2::pg::rewrite_info(old.as_ptr())?;
    let r = rw_run(old, new, oldest, info.major == SIFT_FORMAT2_MAJOR as u32)?;
    let after = crate::f2::pg::rewrite_info(old.as_ptr())?;
    Ok((after.oldest, r.live + r.recently_dead, r.vacuumed, r.recently_dead))
}
pub fn am_index_build_try(
    rels: (&HostRel, &HostRel, PgRef<'_, sift_abi::PgIndexInfo>),
    flags: (bool, bool),
    blk_range: (u32, u32),
    callback: Option<crate::f2::pg::IndexBuildCallback>,
    state: Option<core::ptr::NonNull<u8>>,
    scan: Option<PgRef<'_, sift_abi::HostScan>>,
) -> Result<f64, sift_host::SiftError> {
    let (tr, ir, ii) = (rels.0.as_ptr(), rels.1.as_ptr(), rels.2.as_ptr());
    let mut sc = scan.map_or(ptr::null_mut(), PgRef::as_ptr);
    let (allow_sync, progress) = flags;
    let (sb, nb) = blk_range;
    let sl = crate::f2::pg::create_slot(tr)?;
    let setup = crate::f2::pg::index_setup(tr, ii, ir, sl)?;
    let (es, pred, conc, ja, report_ok) =
        (setup.estate, setup.pred, setup.concurrent, !setup.concurrent && setup.unique, setup.other);
    let own = sc.is_null();
    let mut reg_snap = ptr::null_mut();
    let mut owned_any = ptr::null_mut();
    let mut rt = 0i64;
    let mut rep = 0i64;
    let mut saw_cd = false;
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            if own {
                if conc {
                    let ts = crate::f2::pg::transaction_snapshot()?;
                    reg_snap = crate::f2::pg::register_snapshot(ts)?;
                }
                sift_f2_pg_point(c"sift-tbl-index-build-snapshot")?;
                let sc_io = crate::f2::pg::begin_table_scan(tr, reg_snap, if conc { 0 } else { 2 }, true, allow_sync)?;
                sc = sc_io.scan.cast();
                owned_any = sc_io.owned;
                if sb != 0 || nb != INVALID_BLOCK_NUMBER {
                    let lo_u64 = (u64::from(sb) << 16) | 1;
                    let hi_b = if nb == INVALID_BLOCK_NUMBER { INVALID_BLOCK_NUMBER - 1 } else { sb + nb - 1 };
                    let hi_u64 = (u64::from(hi_b) << 16) | 0xFFFF;
                    crate::leaf::scan::sc_set_tidrange_try(&mut *sc, lo_u64, hi_u64)?;
                }
            } else {
                let snap =
                    crate::types::rd_at::<*mut sift_abi::HostSnap>(sc, sift_pg_base::sys::pg_layout().scan_snapshot);
                let par: *mut crate::leaf::scan_prune::CSiftTblF2Parallel =
                    crate::types::rd_at(sc, sift_pg_base::sys::pg_layout().scan_rs_parallel);
                if crate::leaf::snap_type_of(&*snap) == SNAPSHOT_ANY {
                    let sc_io = crate::f2::pg::begin_table_scan(tr, ptr::null_mut(), 2, false, false)?;
                    owned_any = sc_io.owned;
                    let _ = crate::f2::pg::end_table_scan(sc_io.scan);
                    crate::leaf::scan::sc_set_snapshot_try(&mut *sc, &*owned_any.cast())?;
                }
                let _ = par;
            }
            if ja {
                let ss = crate::leaf::snapshot_self()?;
                sift_tbl_f2_scan_judge_alive(&mut *sc, ss)?;
            }
            let par: *mut crate::leaf::scan_prune::CSiftTblF2Parallel =
                crate::types::rd_at(sc, sift_pg_base::sys::pg_layout().scan_rs_parallel);
            let pr = (progress || !par.is_null()) && report_ok;
            let (scan, slot) = (&*sc, &*sl);
            while scan_next_slot(scan, slot)? {
                rt += 1;
                if pr && rt - rep == SIFT_TBL_PROGRESS_ROWS {
                    crate::f2::pg::index_progress(rt - rep)?;
                    rep = rt;
                }
                let alive = !ja || sift_tbl_f2_scan_row_alive(scan);
                let _ = crate::f2::pg::index_row(
                    tr,
                    es,
                    pred,
                    ii,
                    sl,
                    callback,
                    ir,
                    state.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr),
                    0,
                    alive,
                )?;
            }
            if pr && rt > rep {
                crate::f2::pg::index_progress(rt - rep)?;
            }
            saw_cd = !conc && sift_tbl_f2_scan_saw_col_delta(scan);
            Ok(())
        })();
        let mut res = res;
        if !sc.is_null() {
            res = res.and(crate::f2::pg::end_table_scan(sc.cast()));
        }
        if !reg_snap.is_null() {
            res = res.and(crate::f2::pg::unregister_snapshot(reg_snap));
        }
        if !owned_any.is_null() {
            sift_host_free(owned_any);
        }
        res = res.and(crate::f2::pg::index_teardown(ii, es, saw_cd));
        res = res.and(crate::f2::pg::drop_slot(sl));
        res?;
    }
    Ok(rt as f64)
}
pub fn am_index_validate_try(
    table: &HostRel,
    index: &HostRel,
    info: PgRef<'_, sift_abi::PgIndexInfo>,
    snap: &sift_abi::HostSnap,
    state: PgRef<'_, ValidateIndexState>,
) -> Result<(), SiftError> {
    unsafe {
        let (tr, ir, ii) = (table.as_ptr(), index.as_ptr(), info.as_ptr());
        let st_in = state.as_ptr();
        let sl = crate::f2::pg::create_slot(tr)?;
        let setup = crate::f2::pg::index_setup(tr, ii, ir, sl)?;
        let (es, pred, is_derived) = (setup.estate, setup.pred, setup.derived != 0);
        if is_derived {
            let td = crate::f2::pg::index_teardown(ii, es, false);
            let ds = crate::f2::pg::drop_slot(sl);
            td?;
            ds?;
            return Ok(());
        }
        let sc_io = crate::f2::pg::begin_table_scan(tr, snap.as_ptr(), 0, false, false)?;
        let sc = sc_io.scan.cast::<sift_abi::HostScan>();
        let nb = crate::leaf::page_smp::virtual_blocks(table)?;
        let bd = ((sift_mem_maint_kb() as u64) * 1024 / 3).min(MAX_ALLOC_SIZE as u64) as usize;
        let mut bmp = F2ValidateBitmap::new(nb, bd);
        let step = bmp.step;
        let res = (|| -> Result<(), SiftError> {
            let ts = crate::f2::pg::validate_next(st_in)?;
            let mut hi_v = ts.ok;
            let mut iv = ts.key;
            let mut fr = 0u64;
            let mut htups = 0u64;
            let mut inserted = 0u64;
            loop {
                if fr >= nb {
                    break;
                }
                let f1 = if hi_v { iv >> 16 } else { nb };
                let to = if f1 > fr { f1 } else { (fr + step).min(nb) };
                let lo = CItemPointerData { bi_hi: (fr >> 16) as u16, bi_lo: fr as u16, ip_posid: 1 };
                let hi_b = to - 1;
                let hi = CItemPointerData {
                    bi_hi: (hi_b >> 16) as u16,
                    bi_lo: hi_b as u16,
                    ip_posid: SIFT_TBL_ROWS_PER_VBLOCK as u16,
                };
                if f1 == fr {
                    bmp.clear();
                }
                while hi_v && iv < (to << 16) {
                    let blk = (iv >> 16) as u32;
                    let off = (iv & 0xFFFF) as u16;
                    bmp.mark(blk, off, fr);
                    let nx = crate::f2::pg::validate_next(st_in)?;
                    hi_v = nx.ok;
                    iv = nx.key;
                }
                { crate::leaf::scan::sc_validate_window_try(&mut *sc, lo, hi) }?;
                let (scan, slot) = (&*sc, &*sl);
                while scan_next_slot(scan, slot)? {
                    htups += 1;
                    let tid = sift_f2_pg_slot_tid(slot);
                    if f1 == fr && bmp.is_set((tid >> 16) as u32, tid as u16, fr) {
                        continue;
                    }
                    if crate::f2::pg::index_row(tr, es, pred, ii, sl, None, ir, ptr::null_mut(), 1, false)? {
                        inserted += 1;
                    }
                }
                fr = to;
            }
            crate::f2::pg::validate_count(st_in, htups, inserted)?;
            Ok(())
        })();
        let res = res.and(crate::f2::pg::end_table_scan(sc.cast()));
        let res = res.and(crate::f2::pg::index_teardown(ii, es, false));
        let ds = crate::f2::pg::drop_slot(sl);
        res.and(ds)
    }
}
