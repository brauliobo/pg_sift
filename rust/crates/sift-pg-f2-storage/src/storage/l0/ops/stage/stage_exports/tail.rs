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
                stage_row_impl(rel, st, &*keys.add(i), head, c_ptr.cast(), e_ptr.cast(), ptr::null())?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_stage_delete(
    st: *mut CTxnStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_base::guard::run_ffi(err, || add_delete_impl(st, key, tid, 0, by, false)) }
}
pub unsafe fn sift_r3_stage_delete_update(
    st: *mut CTxnStage,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_base::guard::run_ffi(err, || add_delete_impl(st, key, old_tid, new_tid, by, true)) }
}
pub unsafe fn sift_r3_stage_delete_spec_abort(st: *mut CTxnStage, key: *const u8, tid: u64) -> Result<(), SiftError> {
    let by = CStageBy { xid: FROZEN_XID, cid: u32::MAX, sub: 0, ..CStageBy::default() };
    unsafe { add_delete_impl(st, key, tid, 0, by, false) }
}
pub unsafe fn sift_r3_stage_cancel_tid(st: *mut CTxnStage, tid: u64, out: *mut bool) -> Result<(), SiftError> {
    unsafe { *out = rows_of(st).drop_at(tid)? };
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
        let st = stage_of(rel);
        let version = if st.is_null() { None } else { rows_of(st).version_at(tid)? };
        if let Some(version) = version {
            (*xmin, *cmin) = version;
        }
        *out = version.is_some();
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_holds_in(rel: *mut HostRel, lo: u64, hi: u64, out: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        *out = !st.is_null()
            && (!(*st).updates.is_null()
                || ((*st).host_pending > 0 && sift_r3_stg_host_holds_in(st, lo, hi))
                || rows_of(st).holds_in(lo, hi)?);
        Ok(())
    }
}
/// Marks the addresses that a row held back has; one with offset 0xFFFF stands for its whole page.
pub unsafe fn sift_r3_stage_rows_among(
    rel: *mut HostRel,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if st.is_null() {
            return Ok(());
        }
        for (at, &tid) in opt_slice(tids, n.max(0) as usize).iter().enumerate() {
            let first = if tid & 0xFFFF == 0xFFFF { tid & !0xFFFF } else { tid };
            if rows_of(st).holds_in(first, tid)? {
                *held.add(at) = true;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_stream_dead(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_del_stream(stage_of(rel), snap, emit) }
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
        let st = stage_of(rel);
        if st.is_null() {
            return Ok(());
        }
        if (*st).ndels == 0 {
            return Ok(());
        }
        let dead = scope_alloc(dels_of(st).len() * 8, false)?.cast::<u64>();
        let mut n = 0;
        for del in dels_of(st).iter().filter(|del| sift_vis_deleted(del.xmax, del.cmax, snap)) {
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
        let st = stage_of(rel);
        if !st.is_null() {
            sift_r3_stage_drain_updates(rel, st)?;
            flush_stage_rows_impl(rel, st, false)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_flush_host_pending(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if !st.is_null() && (*st).host_pending > 0 { sift_r3_stage_flush(rel) } else { Ok(()) }
    }
}
pub unsafe fn sift_r3_stage_flush_with_deletes(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let st = stage_of(rel);
        if st.is_null() { Ok(()) } else { flush_rows_and_deletes_impl(rel, st, false, true) }
    }
}
pub unsafe fn sift_r3_stage_flush_all() -> Result<(), SiftError> {
    unsafe {
        for st in stages() {
            let rel = sift_r3_stg_stage_rel_open_try(st)?;
            if rel.is_null() {
                continue;
            }
            let done = flush_rows_and_deletes_impl(rel.cast(), st, false, true);
            sift_r3_stg_rel_close(rel.cast());
            done?;
        }
        Ok(())
    }
}
