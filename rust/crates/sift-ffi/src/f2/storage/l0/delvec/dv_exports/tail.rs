//! Split submodule of `dv_exports`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_extents(
    rel: *mut c_void,
    d: *const CPartDesc,
    out: *mut *mut CExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let n = dv_extents_impl(rel, d, out)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_n = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_release`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_release(p_0: *mut c_void, p_1: *const CPartDesc) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { crate::f2::storage::common::pg_rs_call(p_0, |eb| sift_r3_dv_release(p_0, p_1, eb)) };
}

pub unsafe extern "C" fn sift_r3_dv_release(
    rel: *mut c_void,
    d: *const CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut exts = ptr::null_mut();
        let n = dv_extents_impl(rel, d, &mut exts)?;
        if n > 0 {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_dv_fsm_release_try(rel, exts, n, &mut eb) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(exts.cast()) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_extents_push(
    rel: *mut c_void,
    d: *const CPartDesc,
    v: *mut *mut CExtent,
    n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut exts = ptr::null_mut();
        let ne = dv_extents_impl(rel, d, &mut exts)?;
        if ne <= 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_ext_append_try(v, n, exts, ne, &mut eb) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(exts.cast()) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_settle_part(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: settles part DV via Rust `consolidate::dv_settle_part_impl`.
        unsafe {
            crate::f2::storage::l0::delvec::consolidate::dv_settle_part_impl(
                rel, part_id, d, horizon, release, nrelease,
            )
        }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_read_stream(
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    stream_len: *mut u32,
    out: *mut *mut CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let dv = dv_read_stream_impl(rel, desc, granule_rows, stream_len)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = dv };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_gran_bits(
    g: *const CDvGran,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &*g };
        let words = (g.granule_rows as usize).div_ceil(64);
        let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
        for i in 0..g.ndead as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let r = unsafe { *g.rows.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *bits.add((r >> 6) as usize) |= 1u64 << (r & 63) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = bits };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_walk_begin(
    w: *mut CDvWalk,
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dv_walk_begin_impl(unsafe { &mut *w }, rel, desc, granule_rows)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_walk_next(
    w: *mut CDvWalk,
    g: *mut CDvGran,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let more = dv_walk_next_impl(unsafe { &mut *w }, unsafe { &mut *g })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_more = more };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_read_masks(
    rel: *mut c_void,
    desc: *const CPartDesc,
    dir: *const CGranuleDesc,
    ngranules: u32,
    out: *mut *mut CDvMask,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let caller = unsafe { sift_r3_mcxt_current() };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let scratch = unsafe {
            sift_r3_dv_alloc_scratch_cx(caller, c"sift vacuum dv walk".as_ptr(), &mut eb)
        };
        if scratch.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        let masks = scope_alloc(
            (ngranules.max(1) as usize) * core::mem::size_of::<CDvMask>(),
            true,
        )?
        .cast::<CDvMask>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let _ = sift_r3_mcxt_switch(scratch);
        }
        let res = (|| -> Result<(), SiftError> {
            let rows = scope_alloc((ngranules.max(1) as usize) * 2, false)?.cast::<u16>();
            for i in 0..ngranules as usize {
                // `nrows` is at offset 12 in `SiftGranuleDesc` (64 bytes).
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let nr = unsafe { *dir.cast::<u8>().add(i * 64 + 12).cast::<u16>() };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *rows.add(i) = nr };
            }
            let mut hc = CXidHorizonCacheBuf([0; 528]);
            let mut eb2 = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_dv_horizon_init_try(&mut hc, 0, &mut eb2) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb2));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut walk = unsafe { core::mem::zeroed::<CDvWalk>() };
            dv_walk_begin_impl(&mut walk, rel, desc, rows)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut g = unsafe { core::mem::zeroed::<CDvGran>() };
            while dv_walk_next_impl(&mut walk, &mut g)? {
                let _ = gran_unabort(&mut g, &mut hc)?;
                if g.ndead > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        let _ = sift_r3_mcxt_switch(caller);
                    }
                    let words = (g.granule_rows as usize).div_ceil(64);
                    let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
                    for i in 0..g.ndead as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let r = unsafe { *g.rows.add(i) };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *bits.add((r >> 6) as usize) |= 1u64 << (r & 63) };
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *masks.add(g.granule_id as usize) = CDvMask {
                            bits,
                            ndead: g.ndead,
                            _pad: 0,
                        };
                        let _ = sift_r3_mcxt_switch(scratch);
                    }
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_dv_gran_free(&mut g) };
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_dv_walk_end(&mut walk) };
            Ok(())
        })();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let _ = sift_r3_mcxt_switch(caller);
            sift_r3_dv_delete_release_cx(scratch);
        }
        res?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = masks };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_image_read(
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    unaborted: *mut bool,
    out: *mut *mut CDvImage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_dv_count_image_walk() };
        let img = scope_alloc(core::mem::size_of::<CDvImage>(), true)?.cast::<CDvImage>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut w = unsafe { core::mem::zeroed::<CDvWalk>() };
        dv_walk_begin_impl(&mut w, rel, desc, granule_rows)?;
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_horizon_init_try(&mut hc, 0, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &*w.bytes.cast::<CDvHeaderData>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cap = (h.ndirty_granules as usize) + (unsafe { (*w.tail).ndirty } as usize) + 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*img).bytes = w.bytes;
            (*img).base_len = w.base_len;
            (*img).g = alloc_huge(cap * core::mem::size_of::<ImageGran>(), false)?.cast();
            *unaborted = false;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut g = unsafe { core::mem::zeroed::<CDvGran>() };
        while dv_walk_next_impl(&mut w, &mut g)? {
            let dropped = gran_unabort(&mut g, &mut hc)?;
            let whole = !w.patched && !dropped;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *unaborted |= dropped };
            if g.ndead > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let idx = unsafe { (*img).n as usize };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    (*img).n += 1;
                    *(*img).g.add(idx) = if whole {
                        ImageGran {
                            granule_id: g.granule_id,
                            _pad: 0,
                            ent: w.ent,
                            patch: core::mem::zeroed(),
                        }
                    } else {
                        ImageGran {
                            granule_id: g.granule_id,
                            _pad: 0,
                            ent: ptr::null(),
                            patch: g,
                        }
                    };
                }
            }
            if g.ndead == 0 || whole {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_dv_gran_free(&mut g) };
            }
        }
        w.bytes = ptr::null();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_dv_walk_end(&mut w) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = img };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_image_merge(
    img: *const CDvImage,
    marks: *const CDvMark,
    n: c_int,
    part_gen: u64,
    dv_gen: u64,
    ngranules: u32,
    granule_rows: *const u16,
    len: *mut u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nimg = if !img.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*img).n }
        } else {
            0
        };
        let mut t = marks_sorted(marks, n, ngranules, granule_rows)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut hz = unsafe { core::mem::zeroed::<CDvHorizon>() };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_horizon_open_try(&mut hz, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let b = sift_dvb_new(&hz.ops, ngranules, part_gen, dv_gen);
        let mut a = 0u32;
        let mut i = 0usize;
        while a < nimg || i < t.len() {
            let gid = if a == nimg {
                t[i].granule
            } else if i == t.len() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { (*(*img).g.add(a as usize)).granule_id }
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { (*(*img).g.add(a as usize)).granule_id }.min(t[i].granule)
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let s = if a < nimg && unsafe { (*(*img).g.add(a as usize)).granule_id } == gid {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let p = unsafe { (*img).g.add(a as usize) };
                a += 1;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                Some(unsafe { &*p })
            } else {
                None
            };
            let (run_start, m) = marks_run(&mut t, &mut i, gid);
            if m > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let mut base = unsafe { core::mem::zeroed::<CDvGran>() };
                let mut g = CDvGran {
                    granule_id: gid,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    granule_rows: unsafe { *granule_rows.add(gid as usize) },
                    _pad0: 0,
                    ndead: 0,
                    _pad1: 0,
                    rows: ptr::null_mut(),
                    xmax: ptr::null_mut(),
                    xid_max: 0,
                };
                let bg = if let Some(ig) = s {
                    if !ig.ent.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let im = unsafe { &*img };
                        let why = dvd_read_granule_impl(
                            &mut base,
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { &*ig.ent },
                            ptr::null(),
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { &*im.bytes.cast::<CDvHeaderData>() },
                            im.bytes,
                            im.base_len,
                            granule_rows,
                        )?;
                        if !why.is_null() {
                            // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
                            let msg = unsafe { CStr::from_ptr(why) }.to_string_lossy();
                            return Err(corrupt_err(format!(
                                "the granule of a deletion vector read before does not read: {msg}"
                            )));
                        }
                        Some(&base)
                    } else {
                        Some(&ig.patch)
                    }
                } else {
                    None
                };
                merge_rows(&mut g, bg, &t[run_start..run_start + m])?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                dvb_gran_impl(unsafe { &mut *b }, &g)?;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_dv_gran_free(&mut g) };
                if !base.rows.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_dv_gran_free(&mut base) };
                }
            } else if let Some(ig) = s {
                if !ig.ent.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    dvb_raw_impl(unsafe { &mut *b }, unsafe { &*ig.ent }, unsafe {
                        (*img).bytes
                    })?;
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    dvb_gran_impl(unsafe { &mut *b }, &ig.patch)?;
                }
            }
        }
        // SAFETY: pointer was previously allocated via Box::into_raw and is uniquely owned.
        let mut bx = unsafe { Box::from_raw(b) };
        let (ptr, out_len) = dvb_finish_impl(&mut bx, ptr::null())?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *len = out_len;
            *out = ptr;
        }
        Ok(())
    })
}
