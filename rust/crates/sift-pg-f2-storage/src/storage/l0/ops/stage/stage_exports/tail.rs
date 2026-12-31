use super::*;
#[derive(Debug)]
pub struct SiftR3StageAddBatchArgs {
    pub rel: *mut HostRel,
    pub st: *mut CTxnStage,
    pub n: c_int,
    pub keys: *const [u8; SIFT_BOUND_BYTES],
    pub tids: *const u64,
    pub by: CStageBy,
    pub cells: *const u8,
    pub elem: *const *const u8,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_stage_add_batch(
    SiftR3StageAddBatchArgs { rel, st, n, keys, tids, by, cells, elem, err }: SiftR3StageAddBatchArgs,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let nc = (*st).spec.ncols as usize;
            for i in 0..n as usize {
                let head = RowHead { tid: *tids.add(i), xmin: by.xid, cmin: by.cid, subxid: by.sub };
                let c_ptr = cells.add(i * nc * SIZEOF_SIFT_CELL);
                let e_ptr = if !elem.is_null() { elem.add(i * nc) } else { ptr::null() };
                stage_row_impl(&*rel, &mut *st, &*keys.add(i), head, c_ptr.cast(), e_ptr.cast(), ptr::null())?;
                bound_stages(ptr::null())?;
            }
            Ok(())
        })
    }
}
unsafe fn staged_delete(key: *const u8, tid: u64, by: &CStageBy) -> StagedDelete {
    StagedDelete::new(unsafe { *key.cast() }, tid, (by.xid, by.cid, by.sub))
}
pub unsafe fn sift_r3_stage_delete(
    st: *mut CTxnStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_base::guard::run_ffi(err, || add_delete_impl(&mut *st, staged_delete(key, tid, &by))) }
}
pub unsafe fn sift_r3_stage_delete_update(
    st: *mut CTxnStage,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            add_delete_impl(&mut *st, staged_delete(key, old_tid, &by).replaced_by(new_tid))
        })
    }
}
pub unsafe fn sift_r3_stage_delete_spec_abort(st: *mut CTxnStage, key: *const u8, tid: u64) -> Result<(), SiftError> {
    let by = CStageBy { xid: FROZEN_XID, cid: u32::MAX, sub: 0, ..CStageBy::default() };
    unsafe { add_delete_impl(&mut *st, staged_delete(key, tid, &by)) }
}
pub unsafe fn sift_r3_stage_cancel_tid(st: *mut CTxnStage, tid: u64, out: *mut bool) -> Result<(), SiftError> {
    unsafe { *out = (*st).rows.drop_at(tid)? };
    Ok(())
}
pub unsafe fn sift_r3_stage_find_insert(
    rel: *mut HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(&*rel);
        let version = if st.is_null() { None } else { (*st).rows.version_at(tid)? };
        if let Some(version) = version {
            (*xmin, *cmin) = version;
        }
        *out = version.is_some();
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_holds_in(rel: *mut HostRel, lo: u64, hi: u64, out: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(&*rel);
        *out = !st.is_null()
            && (!(*st).updates.is_empty()
                || ((*st).host_pending > 0 && sift_r3_stg_host_holds_in(st, lo, hi))
                || (*st).rows.holds_in(lo, hi)?);
        Ok(())
    }
}
/// Marks the addresses that a row held back has; one with offset 0xFFFF stands for its whole page.
pub unsafe fn sift_r3_stage_rows_among(rel: &HostRel, tids: &[u64], held: &mut [bool]) -> Result<(), SiftError> {
    let Some(st) = (unsafe { stage_of(rel).as_mut() }) else { return Ok(()) };
    for (&tid, flag) in tids.iter().zip(&mut held[..tids.len()]) {
        let first = if tid & 0xFFFF == 0xFFFF { tid & !0xFFFF } else { tid };
        *flag |= st.rows.holds_in(first, tid)?;
    }
    Ok(())
}
pub unsafe fn sift_r3_stage_stream_dead(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_del_stream(stage_of(&*rel).as_mut().map(|st| &mut st.dels), snap, emit) }
}
pub unsafe fn sift_r3_stage_dead(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    n_out: *mut c_int,
    out: *mut *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        *n_out = 0;
        *out = ptr::null_mut();
        let Some(st) = stage_of(&*rel).as_ref().filter(|st| !st.dels.is_empty()) else {
            return Ok(());
        };
        let dead = scope_alloc(st.dels.len() * 8, false)?.cast::<u64>();
        let mut n = 0;
        for del in st.dels.iter().filter(|del| sift_vis_deleted(del.xmax, del.cmax, snap)) {
            *dead.add(n) = del.tid;
            n += 1;
        }
        sift_pg_base::guard::opt_slice_mut(dead, n).sort_unstable();
        *n_out = n as i32;
        *out = dead;
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_flush(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(&*rel);
        if !st.is_null() {
            sift_r3_stage_drain_updates(Some(&*rel), &mut *st)?;
            flush_stage_rows_impl(&*rel, &mut *st, false)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_flush_host_pending(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(&*rel);
        if !st.is_null() && (*st).host_pending > 0 { sift_r3_stage_flush(rel) } else { Ok(()) }
    }
}
pub unsafe fn sift_r3_stage_flush_with_deletes(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(&*rel);
        if st.is_null() { Ok(()) } else { flush_rows_and_deletes_impl(&*rel, &mut *st, false, true) }
    }
}
pub unsafe fn sift_r3_stage_flush_all() -> Result<(), SiftError> {
    unsafe {
        for st in stages() {
            let Some(rel) = open_stage_rel(st)? else {
                continue;
            };
            let done = flush_rows_and_deletes_impl(&rel, &mut *st, false, true);
            rel.keep_lock();
            done?;
        }
        Ok(())
    }
}
