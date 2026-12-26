//! Split submodule of `href`.

use super::*;

pub(super) unsafe extern "C" fn dir_refs_cb(ctx: *mut c_void, refs: *const CL0HeapRef, n: u32) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r = unsafe { &mut *ctx.cast::<DirReadCtx>() };
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let sl = unsafe { core::slice::from_raw_parts(refs, n as usize) };
    r.refs.extend_from_slice(sl);
}

pub(crate) fn href_chain_read_impl(
    io: *const CL0PageIO,
    tail: u32,
    n_out: *mut u32,
    pages_out: *mut *mut u32,
    npages_out: *mut u32,
    why_out: *mut *const c_char,
    bad_blk_out: *mut u32,
) -> Result<*mut CL0HeapRef, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut apg = ptr::null();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0h_io_rdlock_try(io, tail, SIFT_PT_L0_SLAB, &mut apg, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let is_dir = unsafe { sift_l0_page_is_dir(apg) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_io_rdunlock(io, tail) };

    if is_dir {
        let mut dr = DirReadCtx {
            why: ptr::null(),
            bad: INVALID_BLOCK_NUMBER,
            refs: Vec::with_capacity(SIFT_L0_HEAPREF_CAP),
            pages: Vec::with_capacity(24),
        };
        let v = CL0ScanVisitor {
            page: Some(dir_page_cb),
            refs: Some(dir_refs_cb),
            ctx: (&raw mut dr).cast(),
            ..CL0ScanVisitor::default()
        };
        l0_scan_impl(io, tail, &v, true)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *why_out = dr.why;
            *bad_blk_out = dr.bad;
            *n_out = dr.refs.len() as u32;
            if !npages_out.is_null() {
                *npages_out = dr.pages.len() as u32;
            }
            if !pages_out.is_null() {
                let pbuf = scope_alloc(dr.pages.len().max(1) * 4, false)?.cast::<u32>();
                if !dr.pages.is_empty() {
                    ptr::copy_nonoverlapping(dr.pages.as_ptr(), pbuf, dr.pages.len());
                }
                *pages_out = pbuf;
            }
        }
        if !dr.why.is_null() {
            return Ok(ptr::null_mut());
        }
        let rbuf = scope_alloc(
            dr.refs.len().max(1) * core::mem::size_of::<CL0HeapRef>(),
            false,
        )?
        .cast::<CL0HeapRef>();
        if !dr.refs.is_empty() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(dr.refs.as_ptr(), rbuf, dr.refs.len()) };
        }
        return Ok(rbuf);
    }

    let seg_max = (2 * SIFT_L0_SLAB_ADAPT_MAX_PAGES) as usize;
    let mut segs: Vec<(u32, Vec<CL0HeapRef>)> = Vec::with_capacity(16);
    let mut total = 0usize;
    let mut why: *const c_char = ptr::null();
    let mut blk = tail;
    while blk != INVALID_BLOCK_NUMBER && why.is_null() {
        let cur = blk;
        let mut pg = ptr::null();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_io_rdlock_try(io, cur, SIFT_PT_L0_SLAB, &mut pg, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if segs.len() == seg_max {
            why = c"the chain is longer than a chain can be".as_ptr();
        } else if let Some(w) = href_verify(pg) {
            why = w.as_ptr();
        }
        if why.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let prows = unsafe { *sl.add(16).cast::<u16>() } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let prev = unsafe { *sl.add(12).cast::<u32>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rptr = unsafe { sl.add(SIZEOF_L0_SLAB_HDR as usize).cast::<CL0HeapRef>() };
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            let slice = unsafe { core::slice::from_raw_parts(rptr, prows) };
            segs.push((cur, slice.to_vec()));
            total += prows;
            blk = prev;
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *bad_blk_out = cur };
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0h_io_rdunlock(io, cur) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *why_out = why;
        if !npages_out.is_null() {
            *npages_out = segs.len() as u32;
        }
        if !pages_out.is_null() {
            let pbuf = scope_alloc(segs.len().max(1) * 4, false)?.cast::<u32>();
            for (idx, (b, _)) in segs.iter().rev().enumerate() {
                *pbuf.add(idx) = *b;
            }
            *pages_out = pbuf;
        }
    }
    if !why.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *n_out = 0 };
        return Ok(ptr::null_mut());
    }
    let out =
        scope_alloc(total.max(1) * core::mem::size_of::<CL0HeapRef>(), false)?.cast::<CL0HeapRef>();
    let mut pos = 0usize;
    for (_, v) in segs.iter().rev() {
        if !v.is_empty() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out.add(pos), v.len()) };
            pos += v.len();
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *n_out = pos as u32 };
    Ok(out)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_href_chain_read(
    io: *const CL0PageIO,
    tail: u32,
    n: *mut u32,
    pages: *mut *mut u32,
    npages: *mut u32,
    why: *mut *const c_char,
    bad_blk: *mut u32,
    out: *mut *mut CL0HeapRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = href_chain_read_impl(io, tail, n, pages, npages, why, bad_blk)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_href_submit(
    gc: *mut c_void,
    ctx: *const c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    shard: u32,
    anchor: u32,
    refs: *const CL0HeapRef,
    n: u32,
    applied: *mut u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let max_refs = (SIFT_L0_GC_MAX_BYTES / core::mem::size_of::<CL0HeapRef>()) as u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *applied = 0 };
        let mut done = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        while done < n {
            let take = (n - done).min(max_refs);
            let mut result = 0u32;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0h_gc_submit_href_try(
                    gc,
                    ctx,
                    loc,
                    part_id,
                    (shard as u16) | SIFT_L0_GC_SHARD_HEAPREF,
                    anchor,
                    refs.add(done as usize),
                    take * 12,
                    &mut result,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if result != SIFT_L0_GC_APPLIED {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = result };
                return Ok(());
            }
            done += take;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *applied = done };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = SIFT_L0_GC_APPLIED };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_io_spare_fill(h: *mut c_void) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_href_io_spare_fill(h, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_io_spare_release(h: *mut c_void) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_href_io_spare_release(h, eb)
        });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_r3_href_io_spare_fill(
    h: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_spare_fill_try(h, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_r3_href_io_spare_release(
    h: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_spare_release_try(h, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_href_append(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    spec: *const c_void,
    bounds: *const CL0Bounds,
    flush_cold: bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if n > SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP as u32 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = SIFT_L0_NO_ROOM };
            return Ok(());
        }
        let hot_ok = n <= SIFT_L0_HOT_MAX_REFS;
        let mut entry = [0u64; 24];
        let mut tv = [0u64; 36];
        let mut head = INVALID_BLOCK_NUMBER;
        let mut eb = SiftErrBuf::zeroed();
        loop {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_host_check_interrupts(&mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let mut applied = 0u32;
            let mut hot = SIFT_L0_NOT_HOT;
            if hot_ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_hot_refs(
                        rel,
                        part_id,
                        key_lo,
                        key_hi,
                        refs,
                        n,
                        bounds,
                        &mut applied,
                        &mut hot,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            let mut res = 0;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            if unsafe { sift_r3_l0h_hot_result(hot, &mut res) } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = res };
                return Ok(());
            }
            let mut busy = false;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_lock_busy(rel, part_id, &mut busy, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !lock_range_impl(rel, part_id, key_lo, key_hi, entry.as_mut_ptr().cast())? {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = SIFT_L0_MOVED };
                return Ok(());
            }
            let mut cur_b = CL0Bounds::default();
            if let Err(e) = super::super::slab_flush::read_part_tail(
                rel,
                entry.as_ptr().cast(),
                &mut head,
                &mut cur_b,
                tv.as_mut_ptr().cast(),
            ) {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                return Err(e);
            }
            if hot_ok {
                let mut route = SIFT_L0_COLD;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_settle(
                        rel,
                        part_id,
                        key_lo,
                        entry.as_ptr().cast(),
                        true,
                        busy,
                        &mut route,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                    return Err(err_from_buf(rc, &eb));
                }
                if route == SIFT_L0_HOT {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                    continue;
                }
                if route == SIFT_L0_REFUSED {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out = SIFT_L0_NO_ROOM };
                    return Ok(());
                }
            }
            let mut takes = head == INVALID_BLOCK_NUMBER;
            if !takes {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0h_chain_takes_try(rel, part_id, head, n, &mut takes, &mut eb)
                };
                if rc != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                    return Err(err_from_buf(rc, &eb));
                }
            }
            if takes {
                break;
            }
            if flush_cold && n < SIFT_L0_MICRO_MIN {
                let mut is_dir = false;
                let mut is_href = false;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc1 = unsafe { sift_r3_l0_hot_is_dir_try(rel, head, &mut is_dir, &mut eb) };
                let rc2 = if rc1 == SiftStatus::Ok && !is_dir {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0h_slab_is_href_try(rel, head, &mut is_href, &mut eb) }
                } else {
                    rc1
                };
                if rc2 != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
                    return Err(err_from_buf(rc2, &eb));
                }
                if !is_dir && is_href {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_l0_part_lock_release(rel, part_id, 0);
                        sift_r3_l0h_note_cold_href_flush();
                    }
                    let mut fl = false;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, head, &mut fl, &mut eb)
                    };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                    continue;
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = SIFT_L0_NO_ROOM };
            return Ok(());
        }
        let first = head == INVALID_BLOCK_NUMBER;
        let mut tail = INVALID_BLOCK_NUMBER;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0h_append_chain_try(
                rel,
                entry.as_ptr().cast(),
                tv.as_mut_ptr().cast(),
                key_lo,
                head,
                refs,
                n,
                bounds,
                &mut tail,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
            return Err(err_from_buf(rc, &eb));
        }
        let mut watchdog = false;
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_seal_if_full_try(rel, part_id, tail, &mut watchdog, &mut eb) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_part_lock_release(rel, part_id, 0) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if first || watchdog {
            let rc =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, watchdog, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = SIFT_L0_APPENDED };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_href_append_deleting(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_l0h_append_deleting_try(
                    rel, part_id, key_lo, key_hi, refs, n, bounds, dels, ndel, out, eb,
                )
            }
        })
    })
}
