use crate::leaf::am::*;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::ValidateIndexState;
pub fn am_rewrite_rows_try(old: &HostRel, new: &HostRel, oldest: u32) -> Result<f64, SiftError> {
    let r = rw_run(old, new, oldest, false)?;
    Ok(r.live + r.recently_dead)
}
pub fn am_copy_for_cluster_try(old: &HostRel, new: &HostRel, oldest: u32) -> Result<(u32, f64, f64, f64), SiftError> {
    let mut info = CSiftF2PgIo { p0: old.as_ptr().cast(), ..Default::default() };
    c_op(9, &mut info)?;
    let r = rw_run(old, new, oldest, info.c == SIFT_FORMAT2_MAJOR as u32)?;
    c_op(9, &mut info)?;
    Ok((info.b, r.live + r.recently_dead, r.vacuumed, r.recently_dead))
}
pub unsafe fn am_index_build_try(
    rels: (&HostRel, &HostRel, PgRef<'_, sift_abi::PgIndexInfo>),
    flags: (bool, bool),
    blk_range: (u32, u32),
    mut insert: impl FnMut(&mut CSiftF2PgIo) -> Result<(), SiftError>,
    scan: Option<PgRef<'_, sift_abi::HostScan>>,
) -> Result<f64, sift_host::SiftError> {
    let (tr, ir, ii) = (rels.0.as_ptr().cast(), rels.1.as_ptr().cast(), rels.2.as_ptr().cast());
    let mut sc = scan.map_or(ptr::null_mut(), PgRef::as_ptr);
    let (allow_sync, progress) = flags;
    let (sb, nb) = blk_range;
    let mut setup = CSiftF2PgIo { p0: tr, p1: ii, p2: ir, ..Default::default() };
    c_op(17, &mut setup)?;
    let (es, sl, pred, conc, ja, report_ok) = (setup.p3, setup.p4, setup.p2, setup.b0, !setup.b0 && setup.b1, setup.b2);
    let own = sc.is_null();
    let mut reg_snap = ptr::null_mut();
    let mut owned_any = ptr::null_mut();
    let mut rt = 0i64;
    let mut rep = 0i64;
    let mut saw_cd = false;
    let res = (|| -> Result<(), SiftError> {
        if own {
            if conc {
                let mut rs = CSiftF2PgIo::default();
                c_op(20, &mut rs)?;
                reg_snap = rs.p1;
            }
            sift_f2_pg_point(c"sift-tbl-index-build-snapshot");
            let mut sc_io = CSiftF2PgIo {
                p0: tr,
                p1: reg_snap,
                a: if conc { 0 } else { 2 },
                b0: true,
                b1: allow_sync,
                ..Default::default()
            };
            c_op(12, &mut sc_io)?;
            sc = sc_io.p2.cast();
            owned_any = sc_io.p3;
            if sb != 0 || nb != INVALID_BLOCK_NUMBER {
                let lo_u64 = (u64::from(sb) << 16) | 1;
                let hi_b = if nb == INVALID_BLOCK_NUMBER { INVALID_BLOCK_NUMBER - 1 } else { sb + nb - 1 };
                let hi_u64 = (u64::from(hi_b) << 16) | 0xFFFF;
                unsafe { crate::leaf::scan::sc_set_tidrange_try(&mut *sc, lo_u64, hi_u64) }?;
            }
        } else {
            let mut si = CSiftF2PgIo { p1: sc.cast(), ..Default::default() };
            c_op(45, &mut si)?;
            if si.a as i32 == SNAPSHOT_ANY {
                let mut sc_io = CSiftF2PgIo { p0: tr, a: 2, ..Default::default() };
                c_op(12, &mut sc_io)?;
                owned_any = sc_io.p3;
                let _ = c_op(14, &mut CSiftF2PgIo { p1: sc_io.p2, ..Default::default() });
                unsafe { crate::leaf::scan::sc_set_snapshot_try(&mut *sc, &*owned_any.cast()) }?;
            }
        }
        if ja {
            let ss = crate::leaf::snapshot_self()?;
            unsafe { sift_tbl_f2_scan_judge_alive(&mut *sc, ss) };
        }
        let mut si = CSiftF2PgIo { p1: sc.cast(), ..Default::default() };
        c_op(45, &mut si)?;
        let pr = (progress || si.b0) && report_ok;
        let (scan, slot) = unsafe { (&*sc, &*sl.cast()) };
        while scan_next_slot(scan, slot)? {
            rt += 1;
            if pr && rt - rep == SIFT_TBL_PROGRESS_ROWS {
                c_op(22, &mut CSiftF2PgIo { i0: rt - rep, ..Default::default() })?;
                rep = rt;
            }
            let alive = !ja || unsafe { sift_tbl_f2_scan_row_alive(scan) };
            let mut ins_io =
                CSiftF2PgIo { p1: es, p2: pred, p3: ii, p4: sl, cp1: ir, a: 0, b1: alive, ..Default::default() };
            insert(&mut ins_io)?;
        }
        if pr && rt > rep {
            c_op(22, &mut CSiftF2PgIo { i0: rt - rep, ..Default::default() })?;
        }
        saw_cd = !conc && unsafe { sift_tbl_f2_scan_saw_col_delta(scan) };
        Ok(())
    })();
    if !sc.is_null() {
        let _ = c_op(14, &mut CSiftF2PgIo { p1: sc.cast(), ..Default::default() });
    }
    if !reg_snap.is_null() {
        let _ = c_op(21, &mut CSiftF2PgIo { p1: reg_snap, ..Default::default() });
    }
    if !owned_any.is_null() {
        unsafe { sift_host_free(owned_any) };
    }
    let _ = c_op(18, &mut CSiftF2PgIo { p1: ii, p2: es, p3: sl, b0: saw_cd, ..Default::default() });
    res?;
    Ok(rt as f64)
}
pub unsafe fn am_index_validate_try(
    table: &HostRel,
    index: &HostRel,
    info: PgRef<'_, sift_abi::PgIndexInfo>,
    snap: &sift_abi::HostSnap,
    state: PgRef<'_, ValidateIndexState>,
) -> Result<(), SiftError> {
    let (tr, ir, ii) = (table.as_ptr().cast(), index.as_ptr().cast(), info.as_ptr().cast());
    let st_in = state.as_ptr().cast();
    let mut setup = CSiftF2PgIo { p0: tr, p1: ii, p2: ir, ..Default::default() };
    c_op(17, &mut setup)?;
    let (es, sl, pred, is_derived) = (setup.p3, setup.p4, setup.p2, setup.a != 0);
    if is_derived {
        let _ = c_op(18, &mut CSiftF2PgIo { p1: ii, p2: es, p3: sl, ..Default::default() });
        return Ok(());
    }
    let mut sc_io = CSiftF2PgIo { p0: tr, p1: snap.as_ptr().cast(), a: 0, ..Default::default() };
    c_op(12, &mut sc_io)?;
    let sc = sc_io.p2.cast::<sift_abi::HostScan>();
    let nb = crate::leaf::page_smp::virtual_blocks(table)?;
    let bd = ((sift_mem_maint_kb() as u64) * 1024 / 3).min(MAX_ALLOC_SIZE as u64) as usize;
    let mut bmp = F2ValidateBitmap::new(nb, bd);
    let step = bmp.step;
    let res = (|| -> Result<(), SiftError> {
        let mut ts = CSiftF2PgIo { p1: st_in, a: 0, ..Default::default() };
        c_op(23, &mut ts)?;
        let mut hi_v = ts.b0;
        let mut iv = ts.u0;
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
                let mut dec = CSiftF2PgIo { p1: st_in, a: 1, u0: iv, ..Default::default() };
                c_op(23, &mut dec)?;
                let blk = (dec.u1 >> 16) as u32;
                let off = (dec.u1 & 0xFFFF) as u16;
                bmp.mark(blk, off, fr);
                let mut nx = CSiftF2PgIo { p1: st_in, a: 0, ..Default::default() };
                c_op(23, &mut nx)?;
                hi_v = nx.b0;
                iv = nx.u0;
            }
            unsafe { crate::leaf::scan::sc_validate_window_try(&mut *sc, lo, hi) }?;
            let (scan, slot) = unsafe { (&*sc, &*sl.cast()) };
            while scan_next_slot(scan, slot)? {
                htups += 1;
                let tid = sift_f2_pg_slot_tid(slot);
                if f1 == fr && bmp.is_set((tid >> 16) as u32, tid as u16, fr) {
                    continue;
                }
                let mut ins_io =
                    CSiftF2PgIo { p0: tr, p1: es, p2: pred, p3: ii, p4: sl, cp1: ir, a: 1, ..Default::default() };
                c_op(19, &mut ins_io)?;
                if ins_io.b0 {
                    inserted += 1;
                }
            }
            fr = to;
        }
        c_op(23, &mut CSiftF2PgIo { p1: st_in, a: 2, u0: htups, u1: inserted, ..Default::default() })?;
        Ok(())
    })();
    let _ = c_op(14, &mut CSiftF2PgIo { p1: sc.cast(), ..Default::default() });
    let _ = c_op(18, &mut CSiftF2PgIo { p1: ii, p2: es, p3: sl, ..Default::default() });
    res
}
