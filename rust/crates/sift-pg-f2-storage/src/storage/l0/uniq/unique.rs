use crate::f2::storage::common::{err_from_buf, scope_alloc};
use crate::f2::storage::granule::part::write_abi::SIFT_CELL_INT;
use crate::f2::storage::l0::uniq::shm::{sift_uniq_shm_release, uniq_shm_reserve_impl};
use crate::f2::storage::l0::uniq::{
    CItemPointerData, CUniqConflict, CUniqKey, CUniqLookup, SIFT_UNIQUE_LOCK_BASE,
    SIFT_UNIQUE_LOCK_SLOTS, SiftR3UniqFindConflictTryArgs, SiftR3UniqInsertPrepTryArgs,
    SiftR3UniqWarmProbeTryArgs, UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_PARTIAL,
    sift_r3_uniq_build_add_try, sift_r3_uniq_build_begin_try, sift_r3_uniq_build_end_try,
    sift_r3_uniq_check_live_self_try, sift_r3_uniq_cur_xid_try, sift_r3_uniq_find_conflict_try,
    sift_r3_uniq_index_nkeyatts, sift_r3_uniq_index_nulls_not_distinct,
    sift_r3_uniq_insert_prep_try, sift_r3_uniq_insert_state_try, sift_r3_uniq_key_exact,
    sift_r3_uniq_key_violation_try, sift_r3_uniq_lock_page_try, sift_r3_uniq_lookup_try,
    sift_r3_uniq_order_matches_try, sift_r3_uniq_order_violation_try, sift_r3_uniq_rel_locator,
    sift_r3_uniq_reset_probe_cx, sift_r3_uniq_stage_flush_try, sift_r3_uniq_stage_has_pending,
    sift_r3_uniq_stage_row_try, sift_r3_uniq_unlock_page, sift_r3_uniq_wait_conflict_try,
    sift_r3_uniq_warm_probe_try,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const FOUND_NONE: c_int = 0;
const FOUND_LIVE: c_int = 1;
const FOUND_RUNNING: c_int = 2;
#[repr(C)]
#[derive(Debug)]
pub struct CUniqueOrdered {
    heap: *mut HostRel,
    index: *mut HostRel,
    f: *const c_void,
    n: c_int,
    nulls_not_distinct: bool,
    prev_ptr: *mut u8,
    prev_len: usize,
    prev_cap: usize,
    cur_ptr: *mut u8,
    cur_len: usize,
    cur_cap: usize,
}
fn buf_ensure(ptr_p: &mut *mut u8, cap: &mut usize, need: usize) -> Result<(), SiftError> {
    if need <= *cap {
        return Ok(());
    }
    let mut ncap = if *cap == 0 { 64 } else { *cap };
    while ncap < need {
        ncap *= 2;
    }
    let nb = scope_alloc(ncap, false)?.cast::<u8>();
    if !ptr_p.is_null() && *cap > 0 {
        unsafe { ptr::copy_nonoverlapping(*ptr_p, nb, *cap) };
    }
    *ptr_p = nb;
    *cap = ncap;
    Ok(())
}
fn buf_push(
    ptr_p: &mut *mut u8,
    len: &mut usize,
    cap: &mut usize,
    data: &[u8],
) -> Result<(), SiftError> {
    buf_ensure(ptr_p, cap, *len + data.len())?;
    unsafe { sift_pg_base::guard::write_slice(ptr_p.add(*len), data.as_ref()) };
    *len += data.len();
    Ok(())
}
fn spill(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let rc = sift_r3_uniq_stage_flush_try(index, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let loc = sift_r3_uniq_rel_locator(index);
        sift_uniq_shm_release(&loc);
        Ok(())
    }
}
pub fn sift_f2_unique_key_exact(typid: u32, collation: u32) -> bool {
    sift_r3_uniq_key_exact(typid, collation)
}
pub unsafe fn sift_r3_f2_unique_order_matches(
    index: *mut HostRel,
    f: *const c_void,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_uniq_order_matches_try(index, f, out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_f2_unique_order_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
    f: *const c_void,
    out: *mut *mut CUniqueOrdered,
) -> Result<(), SiftError> {
    let u = scope_alloc(core::mem::size_of::<CUniqueOrdered>(), true)?.cast::<CUniqueOrdered>();
    unsafe {
        (*u).heap = heap;
        (*u).index = index;
        (*u).f = f;
        (*u).n = sift_r3_uniq_index_nkeyatts(index);
        (*u).nulls_not_distinct = sift_r3_uniq_index_nulls_not_distinct(index);
        *out = u;
    }
    Ok(())
}
pub unsafe fn sift_r3_f2_unique_order_visit(
    u_ptr: *mut CUniqueOrdered,
    cur: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let u = &mut *u_ptr;
        let cp = cur.cast::<u8>();
        let (row, ndels) = (*cp.add(196).cast::<u32>(), *cp.add(240).cast::<u32>());
        let del_at_ptr = cp.add(244).cast::<u32>();
        let del_at = *del_at_ptr;
        if del_at < ndels {
            let dels = { *cp.add(248).cast::<*const u8>() };
            let del_row = *dels.add((del_at as usize) * 12).cast::<u32>();
            if del_row == row {
                *del_at_ptr = del_at + 1;
                return Ok(());
            }
        }
        let (cols, spec) = (
            *cp.add(232).cast::<*const u8>(),
            *cp.add(8).cast::<*const u8>(),
        );
        let kinds = { *spec.add(8).cast::<*const c_int>() };
        u.cur_len = 0;
        for k in 0..u.n as usize {
            let v = cols.add(k * 80);
            let all_null = *v != 0;
            let isnull_p = { *v.add(8).cast::<*const bool>() };
            let isnull = all_null || (!isnull_p.is_null() && *isnull_p.add(row as usize));
            if isnull && !u.nulls_not_distinct {
                return Ok(());
            }
            let integer = *kinds.add(k) == (SIFT_CELL_INT as i32);
            let len: u32 = if isnull {
                u32::MAX
            } else if integer {
                8
            } else {
                let slen_p = { *v.add(48).cast::<*const u32>() };
                *slen_p.add(row as usize)
            };
            buf_push(
                &mut u.cur_ptr,
                &mut u.cur_len,
                &mut u.cur_cap,
                &len.to_ne_bytes(),
            )?;
            if !isnull && len > 0 {
                if integer {
                    let ip = { *v.add(24).cast::<*const i64>() };
                    let iv = *ip.add(row as usize);
                    buf_push(
                        &mut u.cur_ptr,
                        &mut u.cur_len,
                        &mut u.cur_cap,
                        &iv.to_ne_bytes(),
                    )?;
                } else {
                    let sp = { *v.add(40).cast::<*const *const u8>() };
                    let sbytes = core::slice::from_raw_parts(*sp.add(row as usize), len as usize);
                    buf_push(&mut u.cur_ptr, &mut u.cur_len, &mut u.cur_cap, sbytes)?;
                }
            }
        }
        if !u.prev_ptr.is_null()
            && u.cur_len == u.prev_len
            && core::slice::from_raw_parts(u.cur_ptr, u.cur_len)
                == core::slice::from_raw_parts(u.prev_ptr, u.prev_len)
        {
            sift_r3_uniq_order_violation_try(u.heap, u.index, u.f, u.cur_ptr)?;
        }
        core::mem::swap(&mut u.prev_ptr, &mut u.cur_ptr);
        core::mem::swap(&mut u.prev_len, &mut u.cur_len);
        core::mem::swap(&mut u.prev_cap, &mut u.cur_cap);
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_f2_unique_lookup(
    scan: *mut sift_abi::HostIndexScan,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CUniqLookup,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_uniq_lookup_try(scan, cx, out, ok_out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
#[derive(Debug)]
pub struct SiftR3F2UniqueInsertArgs {
    pub index: *mut HostRel,
    pub heap: *mut HostRel,
    pub values: *const usize,
    pub isnull: *const bool,
    pub heap_tid: *const CItemPointerData,
    pub check: c_int,
    pub info: *mut sift_abi::PgIndexInfo,
    pub out: *mut bool,
}
pub unsafe fn sift_r3_f2_unique_insert(
    SiftR3F2UniqueInsertArgs {
        index,
        heap,
        values,
        isnull,
        heap_tid,
        check,
        info,
        out,
    }: SiftR3F2UniqueInsertArgs,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut u = ptr::null_mut();
        let rc = sift_r3_uniq_insert_state_try(index, info, &mut u, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let mut skip_null = false;
        let mut hash = 0u32;
        let mut rk = CUniqKey::default();
        let rc = sift_r3_uniq_insert_prep_try(SiftR3UniqInsertPrepTryArgs {
            u_ptr: u,
            index,
            values,
            isnull,
            skip_null_out: &mut skip_null,
            hash_out: &mut hash,
            rk_out: &mut rk,
            err: &mut eb,
        });
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let write = check != UNIQUE_CHECK_EXISTING;
        if skip_null {
            if write {
                let rc = sift_r3_uniq_stage_row_try(index, values, isnull, heap_tid, &mut eb);
                sift_pg_base::pg::error::check_status(rc, &eb)?;
            }
            *out = true;
            return Ok(());
        }
        let lock = SIFT_UNIQUE_LOCK_BASE.wrapping_add(hash % SIFT_UNIQUE_LOCK_SLOTS);
        let mut spilled = false;
        let mut published = false;
        let mut warm_buf = [0u64; 24];
        use crate::f2::storage::root::stor::sift_r3_retry_tries;
        let tries = (sift_r3_retry_tries()).max(0) as usize;
        for _ in 0..tries {
            let rc = sift_r3_uniq_warm_probe_try(SiftR3UniqWarmProbeTryArgs {
                u_ptr: u,
                heap,
                rk: &rk,
                values,
                isnull,
                allow_cover: true,
                warm_buf: warm_buf.as_mut_ptr().cast(),
                err: &mut eb,
            });
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            let rc = sift_r3_uniq_lock_page_try(index, lock, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            let mut c = CUniqConflict::default();
            let find_rc = sift_r3_uniq_find_conflict_try(SiftR3UniqFindConflictTryArgs {
                u_ptr: u,
                heap,
                rk: &rk,
                values,
                isnull,
                self_tid: heap_tid,
                warm_buf: warm_buf.as_mut_ptr().cast(),
                c_out: &mut c,
                err: &mut eb,
            });
            sift_r3_uniq_reset_probe_cx(u);
            if find_rc != SiftStatus::Ok {
                sift_r3_uniq_unlock_page(index, lock);
                return Err(err_from_buf(find_rc, &eb));
            }
            let deferred = c.found != FOUND_NONE
                && check == UNIQUE_CHECK_PARTIAL
                && !(c.found == FOUND_RUNNING && c.in_stage);
            if write && !published && (c.found == FOUND_NONE || deferred) {
                let mut cur_xid = 0u32;
                let xrc = sift_r3_uniq_cur_xid_try(&mut cur_xid, &mut eb);
                if xrc != SiftStatus::Ok {
                    sift_r3_uniq_unlock_page(index, lock);
                    return Err(err_from_buf(xrc, &eb));
                }
                let reserved = match uniq_shm_reserve_impl(&rk, cur_xid, *heap_tid) {
                    Ok(v) => v,
                    Err(e) => {
                        sift_r3_uniq_unlock_page(index, lock);
                        return Err(e);
                    }
                };
                if !reserved && !spilled && sift_r3_uniq_stage_has_pending(index) {
                    sift_r3_uniq_unlock_page(index, lock);
                    spill(index)?;
                    spilled = true;
                    continue;
                }
                let src = sift_r3_uniq_stage_row_try(index, values, isnull, heap_tid, &mut eb);
                if src != SiftStatus::Ok {
                    sift_r3_uniq_unlock_page(index, lock);
                    return Err(err_from_buf(src, &eb));
                }
                if !reserved {
                    sift_r3_uniq_unlock_page(index, lock);
                    let frc = sift_r3_uniq_stage_flush_try(index, &mut eb);
                    sift_pg_base::pg::error::check_status(frc, &eb)?;
                    published = true;
                    continue;
                }
            }
            sift_r3_uniq_unlock_page(index, lock);
            if c.found == FOUND_NONE || deferred {
                *out = c.found == FOUND_NONE;
                return Ok(());
            }
            if c.found == FOUND_LIVE {
                let mut skip = false;
                let rc = sift_r3_uniq_check_live_self_try(heap, info, heap_tid, &mut skip, &mut eb);
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                if skip {
                    *out = true;
                    return Ok(());
                }
                let rc =
                    sift_r3_uniq_key_violation_try(index, heap, values, isnull, false, &mut eb);
                return Err(err_from_buf(rc, &eb));
            }
            let rc = sift_r3_uniq_wait_conflict_try(heap, &c, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            spilled = false;
        }
        Err(SiftError::new(sift_host::SiftErrorKind::Serialization {
            msg: "sift: retry budget exhausted".to_owned(),
        }))
    }
}
pub unsafe fn sift_r3_f2_unique_build_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
    npart: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_uniq_build_begin_try(heap, index, npart, sort, out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_f2_unique_build_add(
    u: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_uniq_build_add_try(u, values, isnull, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_f2_unique_build_end(u: *mut c_void, partial: bool) -> Result<(), SiftError> {
    unsafe { sift_r3_uniq_build_end_try(u, partial) }?;
    Ok(())
}
