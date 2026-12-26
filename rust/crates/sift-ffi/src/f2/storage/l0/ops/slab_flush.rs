//! Live C-ABI cutover replacing `src/col/f2/l0/slab_flush.c`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::err_from_buf;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::SIFT_CELL_INT;
use crate::r3_f2_gp_ffi::l0_ffi::hot::{hot_flush_impl, lock_range_impl};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SIFT_BOUND_TID_MAX, SIFT_L0B_HAS_KEYS,
    SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1, SIFT_L0B_NONEMPTY, SIZEOF_SIFT_CELL, cell_i,
    cell_isnull, cell_tag, sift_f2_spec_key_sig, sift_l0_bounds_contains, sift_r3_l0_bound_set_tid,
    sift_r3_l0_hot_is_dir_try, sift_r3_l0_manifest_find_key_try, sift_r3_l0_manifest_lock_part_try,
    sift_r3_l0_manifest_route_check_try, sift_r3_l0_note_slab_flush, sift_r3_l0_pace_pay_try,
    sift_r3_l0_part_lock_acquire_try, sift_r3_l0_part_lock_held, sift_r3_l0_part_lock_release,
    sift_r3_l0_part_tail_read_try, sift_r3_l0_part_tail_widen_bounds_try,
    sift_r3_l0_post_flush_try, sift_r3_l0_slab_flush_at_prep_try, sift_r3_l0_slab_flush_cold_try,
    sift_r3_l0_slab_is_href_try, spec_kinds, spec_ncols, spec_nsort, spec_time_cols,
};
use crate::r3_f2_gp_ffi::uniq_ffi::pe_part_id;

#[allow(unused_imports)]
use crate::f2::consts::PART_LOCK_CHANGE;
#[allow(unused_imports)]
use crate::f2::consts::PART_LOCK_FLUSH;

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_bounds_set_keys(
    b_ptr: *mut CL0Bounds,
    key_sig: u32,
    lo: *const u8,
    hi: *const u8,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let b = unsafe { &mut *b_ptr };
    b.flags |= SIFT_L0B_HAS_KEYS;
    b.key_sig = key_sig;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(lo, b.key_lo.as_mut_ptr(), SIFT_BOUND_BYTES);
        ptr::copy_nonoverlapping(hi, b.key_hi.as_mut_ptr(), SIFT_BOUND_BYTES);
        sift_r3_l0_bound_set_tid(b.key_lo.as_mut_ptr(), 0);
        sift_r3_l0_bound_set_tid(b.key_hi.as_mut_ptr(), SIFT_BOUND_TID_MAX);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_bounds_empty_known(spec: *const c_void) -> CL0Bounds {
    let mut b = CL0Bounds::default();
    if spec.is_null() {
        return b;
    }
    if spec_nsort(spec) > 0 {
        b.flags |= SIFT_L0B_HAS_KEYS;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        b.key_sig = unsafe { sift_f2_spec_key_sig(spec) };
    }
    let tc = spec_time_cols(spec);
    for (s, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        if tc[s] > 0 {
            b.flags |= bit;
            b.time_min[s] = i64::MAX;
            b.time_max[s] = i64::MIN;
        }
    }
    b
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_bounds_from_cells(
    spec: *const c_void,
    key: *const u8,
    cells: *const u8,
) -> CL0Bounds {
    let mut b = CL0Bounds::default();
    if spec.is_null() || cells.is_null() {
        return b;
    }
    b.flags = SIFT_L0B_NONEMPTY;
    if spec_nsort(spec) > 0 && !key.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_l0_bounds_set_keys(&mut b, sift_f2_spec_key_sig(spec), key, key) };
    }
    let nc = spec_ncols(spec);
    let kinds = spec_kinds(spec);
    let tc = spec_time_cols(spec);
    for (s, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        let c = tc[s] - 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if c < 0 || c >= nc || unsafe { *kinds.add(c as usize) } != (SIFT_CELL_INT as i32) {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cell = unsafe { cells.add((c as usize) * SIZEOF_SIFT_CELL) };
        if cell_tag(cell) != 0 {
            continue;
        }
        b.flags |= bit;
        if cell_isnull(cell) {
            b.time_min[s] = i64::MAX;
            b.time_max[s] = i64::MIN;
        } else {
            let v = cell_i(cell);
            b.time_min[s] = v;
            b.time_max[s] = v;
        }
    }
    b
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_flush_available(
    rel: *mut c_void,
    entry: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut l0_head = INVALID_BLOCK_NUMBER;
        let mut bounds = CL0Bounds::default();
        let mut tv = [0u64; 36];
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_part_tail_read_try(
                rel,
                entry,
                &mut l0_head,
                &mut bounds,
                tv.as_mut_ptr().cast(),
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if l0_head == INVALID_BLOCK_NUMBER {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = true };
            return Ok(());
        }
        let pid = pe_part_id(entry.cast());
        let mut got = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_part_lock_acquire_try(rel, pid, PART_LOCK_FLUSH, true, &mut got, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if got {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, pid, PART_LOCK_FLUSH) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = got };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_flush_cold(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    head: u32,
    started: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_l0_slab_flush_cold_try(rel, part_id, key_lo, spec, head, started, out, eb)
            }
        })
    })
}

pub(super) fn read_part_tail(
    rel: *mut c_void,
    entry: *const c_void,
    head: &mut u32,
    bounds: &mut CL0Bounds,
    tv: *mut c_void,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: reads partition tail into `head`/`bounds`/`tv` under `SIFT_HOST_TRY`.
        unsafe { sift_r3_l0_part_tail_read_try(rel, entry, head, bounds, tv, eb) }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_flush_at(
    rel: *mut c_void,
    mut part_id: u64,
    mut key_lo: *const u8,
    spec: *const c_void,
    expect_head: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut skip = false;
        let mut started = 0u64;
        let mut active = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_slab_flush_at_prep_try(
                rel,
                part_id,
                &mut skip,
                &mut started,
                &mut active,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if skip {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        let admission: *const u64 = if active { &started } else { ptr::null() };
        let start_lo = key_lo;
        let requested = part_id;
        let mut first_seen = expect_head;
        let mut entry = [0u64; 24];
        let head: u32;
        loop {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0_manifest_lock_part_try(
                    rel,
                    &mut part_id,
                    &mut key_lo,
                    entry.as_mut_ptr().cast(),
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let mut l0_head = INVALID_BLOCK_NUMBER;
            let mut bounds = CL0Bounds::default();
            let mut tv = [0u64; 36];
            if let Err(e) = read_part_tail(
                rel,
                entry.as_ptr().cast(),
                &mut l0_head,
                &mut bounds,
                tv.as_mut_ptr().cast(),
            ) {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                return Err(e);
            }
            let mut got_flush = false;
            if l0_head != INVALID_BLOCK_NUMBER
                && (first_seen == INVALID_BLOCK_NUMBER || l0_head == first_seen)
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_part_lock_acquire_try(
                        rel,
                        part_id,
                        PART_LOCK_FLUSH,
                        true,
                        &mut got_flush,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                    return Err(err_from_buf(rc, &eb));
                }
                if got_flush {
                    head = l0_head;
                    break;
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
            if l0_head == INVALID_BLOCK_NUMBER
                || (first_seen != INVALID_BLOCK_NUMBER && l0_head != first_seen)
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = false };
                return Ok(());
            }
            first_seen = l0_head;
            let mut dummy = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0_part_lock_acquire_try(
                    rel,
                    part_id,
                    PART_LOCK_FLUSH,
                    false,
                    &mut dummy,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_FLUSH) };
            key_lo = start_lo;
            part_id = requested;
        }

        let body_res = (|| -> Result<bool, SiftError> {
            let mut href = false;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_slab_is_href_try(rel, part_id, head, &mut href, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let mut is_dir = false;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_hot_is_dir_try(rel, head, &mut is_dir, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let flushed = if is_dir {
                hot_flush_impl(rel, part_id, key_lo, spec, head, admission)?
            } else {
                let mut f = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_slab_flush_cold_try(
                        rel, part_id, key_lo, spec, head, admission, &mut f, &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                f
            };
            if flushed {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0_note_slab_flush(href) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_manifest_find_key_try(
                        rel,
                        key_lo,
                        entry.as_mut_ptr().cast(),
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            Ok(flushed)
        })();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if sift_r3_l0_part_lock_held(rel, part_id, PART_LOCK_CHANGE) {
                sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
            }
            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_FLUSH);
        }
        let flushed = body_res?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_pace_pay_try(&mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !flushed {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_post_flush_try(rel, entry.as_ptr().cast(), &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = true };
        Ok(())
    })
}

pub(crate) fn hot_widen_bounds_impl(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    dir: u32,
    bounds: *const CL0Bounds,
) -> Result<bool, SiftError> {
    if bounds.is_null() {
        return Ok(true);
    }
    let mut entry = [0u64; 24];
    let mut tv = [0u64; 36];
    let mut l0_head = INVALID_BLOCK_NUMBER;
    let mut cur_b = CL0Bounds::default();
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks manifest route under `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_l0_manifest_route_check_try(
                rel,
                part_id,
                key_lo,
                key_hi,
                entry.as_mut_ptr().cast(),
                &mut ok,
                eb,
            )
        }
    })?;
    if ok {
        read_part_tail(
            rel,
            entry.as_ptr().cast(),
            &mut l0_head,
            &mut cur_b,
            tv.as_mut_ptr().cast(),
        )?;
        if l0_head == dir
            // SAFETY: `cur_b` and `bounds` point to valid `SiftL0Bounds` values.
            && unsafe { sift_l0_bounds_contains((&raw const cur_b).cast(), bounds.cast()) }
        {
            return Ok(true);
        }
    }
    if !lock_range_impl(rel, part_id, key_lo, key_hi, entry.as_mut_ptr().cast())? {
        return Ok(false);
    }
    let res = (|| -> Result<bool, SiftError> {
        read_part_tail(
            rel,
            entry.as_ptr().cast(),
            &mut l0_head,
            &mut cur_b,
            tv.as_mut_ptr().cast(),
        )?;
        if l0_head == dir {
            crate::guard::host_try(|eb| {
                // SAFETY: widens part tail bounds under `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_l0_part_tail_widen_bounds_try(
                        rel,
                        entry.as_ptr().cast(),
                        tv.as_ptr().cast(),
                        bounds,
                        eb,
                    )
                }
            })?;
        }
        Ok(l0_head == dir)
    })();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
    res
}
