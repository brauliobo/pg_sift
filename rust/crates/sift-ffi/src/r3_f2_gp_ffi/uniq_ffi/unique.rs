//! Live C-ABI cutover replacing `src/col/f2/uniq/unique.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::SIFT_CELL_INT;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::{sift_uniq_shm_release, uniq_shm_reserve_impl};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CItemPointerData, CUniqConflict, CUniqKey, CUniqLookup, SIFT_UNIQUE_LOCK_BASE,
    SIFT_UNIQUE_LOCK_SLOTS, UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_PARTIAL,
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
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

const FOUND_NONE: c_int = 0;
const FOUND_LIVE: c_int = 1;
const FOUND_RUNNING: c_int = 2;

/// Rust-managed state for ordered unique check during build (`SiftF2UniqueOrdered`).
#[repr(C)]
#[derive(Debug)]
pub struct CUniqueOrdered {
    heap: *mut c_void,
    index: *mut c_void,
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
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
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
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), ptr_p.add(*len), data.len()) };
    *len += data.len();
    Ok(())
}

fn spill(index: *mut c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_uniq_stage_flush_try(index, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(index) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_uniq_shm_release(&loc) };
    Ok(())
}

// ---- Exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_key_exact(typid: u32, collation: u32) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_key_exact(typid, collation) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_order_matches(
    index: *mut c_void,
    f: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_order_matches_try(index, f, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_order_begin(
    heap: *mut c_void,
    index: *mut c_void,
    f: *const c_void,
    out: *mut *mut CUniqueOrdered,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let u = scope_alloc(core::mem::size_of::<CUniqueOrdered>(), true)?.cast::<CUniqueOrdered>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*u).heap = heap;
            (*u).index = index;
            (*u).f = f;
            (*u).n = sift_r3_uniq_index_nkeyatts(index);
            (*u).nulls_not_distinct = sift_r3_uniq_index_nulls_not_distinct(index);
            *out = u;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_order_visit(
    u_ptr: *mut CUniqueOrdered,
    cur: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let u = unsafe { &mut *u_ptr };
        // Verified StageSliceCursor offsets: row@196 (u32), ndels@240 (u32), del_at@244 (u32),
        // dels@248 (*const {row_idx: u32, ...}, sz=12), cols@232 (*const StageColView, sz=80),
        // spec@8 (*const SiftPartSpec, kinds@8 (*const i32)).
        let cp = cur.cast::<u8>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let row = unsafe { *cp.add(196).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ndels = unsafe { *cp.add(240).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let del_at_ptr = unsafe { cp.add(244).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let del_at = unsafe { *del_at_ptr };
        if del_at < ndels {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dels = unsafe { *cp.add(248).cast::<*const u8>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let del_row = unsafe { *dels.add((del_at as usize) * 12).cast::<u32>() };
            if del_row == row {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *del_at_ptr = del_at + 1 };
                return Ok(());
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cols = unsafe { *cp.add(232).cast::<*const u8>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let spec = unsafe { *cp.add(8).cast::<*const u8>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let kinds = unsafe { *spec.add(8).cast::<*const c_int>() };

        u.cur_len = 0;
        for k in 0..u.n as usize {
            // StageColView (80B): all_null@0 (bool), isnull@8 (*const bool), i@24 (*const i64), s@40 (*const *const u8), slen@48 (*const u32)
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let v = unsafe { cols.add(k * 80) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let all_null = unsafe { *v != 0 };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let isnull_p = unsafe { *v.add(8).cast::<*const bool>() };
            let isnull =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                all_null || (!isnull_p.is_null() && unsafe { *isnull_p.add(row as usize) });
            if isnull && !u.nulls_not_distinct {
                return Ok(());
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let integer = unsafe { *kinds.add(k) } == (SIFT_CELL_INT as i32);
            let len: u32 = if isnull {
                u32::MAX
            } else if integer {
                8
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let slen_p = unsafe { *v.add(48).cast::<*const u32>() };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *slen_p.add(row as usize) }
            };
            buf_push(
                &mut u.cur_ptr,
                &mut u.cur_len,
                &mut u.cur_cap,
                &len.to_ne_bytes(),
            )?;
            if !isnull && len > 0 {
                if integer {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let ip = unsafe { *v.add(24).cast::<*const i64>() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let iv = unsafe { *ip.add(row as usize) };
                    buf_push(
                        &mut u.cur_ptr,
                        &mut u.cur_len,
                        &mut u.cur_cap,
                        &iv.to_ne_bytes(),
                    )?;
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sp = unsafe { *v.add(40).cast::<*const *const u8>() };
                    let sbytes =
                        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                        unsafe { core::slice::from_raw_parts(*sp.add(row as usize), len as usize) };
                    buf_push(&mut u.cur_ptr, &mut u.cur_len, &mut u.cur_cap, sbytes)?;
                }
            }
        }
        if !u.prev_ptr.is_null()
            && u.cur_len == u.prev_len
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && unsafe {
                core::slice::from_raw_parts(u.cur_ptr, u.cur_len)
                    == core::slice::from_raw_parts(u.prev_ptr, u.prev_len)
            }
        {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_uniq_order_violation_try(u.heap, u.index, u.f, u.cur_ptr, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        core::mem::swap(&mut u.prev_ptr, &mut u.cur_ptr);
        core::mem::swap(&mut u.prev_len, &mut u.cur_len);
        core::mem::swap(&mut u.prev_cap, &mut u.cur_cap);
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_r3_f2_unique_lookup(
    scan: *mut c_void,
    cx: *mut c_void,
    out: *mut CUniqLookup,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_lookup_try(scan, cx, out, ok_out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_f2_unique_insert(
    index: *mut c_void,
    heap: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    heap_tid: *const CItemPointerData,
    check: c_int,
    info: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut u = ptr::null_mut();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_insert_state_try(index, info, &mut u, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let mut skip_null = false;
        let mut hash = 0u32;
        let mut rk = CUniqKey::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_uniq_insert_prep_try(
                u,
                index,
                values,
                isnull,
                &mut skip_null,
                &mut hash,
                &mut rk,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let write = check != UNIQUE_CHECK_EXISTING;
        if skip_null {
            if write {
                let rc =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_stage_row_try(index, values, isnull, heap_tid, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = true };
            return Ok(());
        }
        let lock = SIFT_UNIQUE_LOCK_BASE.wrapping_add(hash % SIFT_UNIQUE_LOCK_SLOTS);
        let mut spilled = false;
        let mut published = false;
        let mut warm_buf = [0u64; 24];

        use crate::f2d_storage_ffi::stor_pg::sift_r3_retry_tries;
        // SAFETY: reads `SIFT_RETRY_TRIES` (`sift_limit(retry_tries, 64)`).
        let tries = (unsafe { sift_r3_retry_tries() }).max(0) as usize;
        for _ in 0..tries {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_uniq_warm_probe_try(
                    u,
                    heap,
                    &rk,
                    values,
                    isnull,
                    true,
                    warm_buf.as_mut_ptr().cast(),
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_uniq_lock_page_try(index, lock, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }

            let mut c = CUniqConflict::default();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let find_rc = unsafe {
                sift_r3_uniq_find_conflict_try(
                    u,
                    heap,
                    &rk,
                    values,
                    isnull,
                    heap_tid,
                    warm_buf.as_mut_ptr().cast(),
                    &mut c,
                    &mut eb,
                )
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_uniq_reset_probe_cx(u) };
            if find_rc != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_uniq_unlock_page(index, lock) };
                return Err(err_from_buf(find_rc, &eb));
            }
            let deferred = c.found != FOUND_NONE
                && check == UNIQUE_CHECK_PARTIAL
                && !(c.found == FOUND_RUNNING && c.in_stage);
            if write && !published && (c.found == FOUND_NONE || deferred) {
                let mut cur_xid = 0u32;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let xrc = unsafe { sift_r3_uniq_cur_xid_try(&mut cur_xid, &mut eb) };
                if xrc != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_unlock_page(index, lock) };
                    return Err(err_from_buf(xrc, &eb));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let reserved = match uniq_shm_reserve_impl(&rk, cur_xid, unsafe { *heap_tid }) {
                    Ok(v) => v,
                    Err(e) => {
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        unsafe { sift_r3_uniq_unlock_page(index, lock) };
                        return Err(e);
                    }
                };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if !reserved && !spilled && unsafe { sift_r3_uniq_stage_has_pending(index) } {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_unlock_page(index, lock) };
                    spill(index)?;
                    spilled = true;
                    continue;
                }
                let src =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_stage_row_try(index, values, isnull, heap_tid, &mut eb) };
                if src != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_unlock_page(index, lock) };
                    return Err(err_from_buf(src, &eb));
                }
                if !reserved {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_uniq_unlock_page(index, lock) };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let frc = unsafe { sift_r3_uniq_stage_flush_try(index, &mut eb) };
                    if frc != SiftStatus::Ok {
                        return Err(err_from_buf(frc, &eb));
                    }
                    published = true;
                    continue;
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_uniq_unlock_page(index, lock) };
            if c.found == FOUND_NONE || deferred {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = c.found == FOUND_NONE };
                return Ok(());
            }
            if c.found == FOUND_LIVE {
                let mut skip = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_uniq_check_live_self_try(heap, info, heap_tid, &mut skip, &mut eb)
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if skip {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out = true };
                    return Ok(());
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_uniq_key_violation_try(index, heap, values, isnull, false, &mut eb)
                };
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_uniq_wait_conflict_try(heap, &c, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            spilled = false;
        }
        Err(SiftError::Serialization {
            msg: "sift: retry budget exhausted".to_owned(),
        })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_build_begin(
    heap: *mut c_void,
    index: *mut c_void,
    npart: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_build_begin_try(heap, index, npart, sort, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_build_add(
    u: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_build_add_try(u, values, isnull, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_unique_build_end(
    u: *mut c_void,
    partial: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_uniq_build_end_try(u, partial, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}
