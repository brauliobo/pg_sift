use super::*;

unsafe fn topk_ensure_loaded(b: &mut TopKBlocks, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    if b.loaded {
        return Ok(true);
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates child MemoryContext via `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2a_allocset_create(
            b.parent_cx,
            c"sift scope ring blocks".as_ptr(),
            &mut cx,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    b.cx = cx;
    // SAFETY: loads and validates fence directory.
    let ok = match unsafe { topk_load_fences(b, err) } {
        Ok(v) => v,
        Err(st) => {
            b.cx = ptr::null_mut();
            // SAFETY: deletes failed child context.
            unsafe { sift_f2a_mcxt_delete(cx) };
            return Err(st);
        }
    };
    if !ok {
        b.cx = ptr::null_mut();
        // SAFETY: deletes failed child context.
        unsafe { sift_f2a_mcxt_delete(cx) };
        return Ok(false);
    }
    if !b.meta.is_null() {
        // SAFETY: checks if `b.meta->topk` points to `b`.
        let MetaTopkGet { mut topk, .. } = unsafe { meta_topk_get(b.meta) };
        // SAFETY: gets C callback pointer for `sift_scope_topk_read_blocks`.
        let read_fn = unsafe { sift_f2a_topk_read_blocks_fn() };
        if topk.read == read_fn && topk.arg == ptr::from_mut(b).cast::<c_void>() {
            // SAFETY: `b.count` is valid.
            let raw_total = unsafe { (*b.fences.add(b.count as usize)).raw_off };
            topk.len = raw_total;
            // SAFETY: updates `meta->topk_cx`, `topk.len`, `topk_packed`.
            unsafe { sift_f2a_meta_topk_set(b.meta, &topk, cx, b.disk.len, false) };
        }
    }
    Ok(true)
}

/// FFI entrypoint for `sift_scope_topk_read_blocks`.
///
/// # Safety
/// `arg` must be a valid `TopKBlocks`; `dst` must be writable for `len` bytes.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_read_blocks(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is a valid `TopKBlocks`.
    let b = unsafe { &mut *(arg.cast::<TopKBlocks>()) };
    if !b.loaded {
        // SAFETY: loads fences lazily.
        match unsafe { topk_ensure_loaded(b, err) } {
            Ok(true) => {}
            Ok(false) => {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "invalid scope ring block fences",
                );
            }
            Err(st) => return st,
        }
    }
    let mut lo = 0u32;
    let mut hi = b.count;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < b.count`.
        if unsafe { (*b.fences.add(mid as usize)).raw_off } <= off {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // SAFETY: `lo + 1 <= b.count`.
    let (a, z) = unsafe { (*b.fences.add(lo as usize), *b.fences.add(lo as usize + 1)) };
    let stored = (z.stored_off - a.stored_off) as u32;
    let raw = (z.raw_off - a.raw_off) as u32;
    if off + len > z.raw_off {
        return set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "scope ring crosses its key block",
        );
    }
    if stored == raw {
        // SAFETY: reads uncompressed bytes directly from `b.disk`.
        return unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&b.disk).cast::<c_void>(),
                a.stored_off + off - a.raw_off,
                len,
                dst,
                err,
            )
        };
    }
    // SAFETY: unpacks block `lo` into cache.
    let ptr_raw = match unsafe { unpack_block(b, lo, stored, raw, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    if len > 0 {
        // SAFETY: `off - a.raw_off + len <= raw`.
        unsafe {
            ptr::copy_nonoverlapping(
                ptr_raw.add((off - a.raw_off) as usize),
                dst.cast::<u8>(),
                len as usize,
            );
        }
    }
    SiftStatus::Ok
}

pub(super) struct MetaTopkGet {
    pub(super) topk: SiftScopeSectionC,
    pub(super) raw: *mut c_char,
    pub(super) packed: bool,
    pub(super) nkeys: u32,
    pub(super) ntr: u32,
}

pub(super) unsafe fn meta_topk_get(m: *const c_void) -> MetaTopkGet {
    let mut info = MetaTopkGet {
        topk: crate::f2a_cube_ffi::empty_section(),
        raw: ptr::null_mut(),
        packed: false,
        nkeys: 0,
        ntr: 0,
    };
    // SAFETY: queries `m->topk` fields.
    unsafe {
        sift_f2a_meta_topk_get(
            m,
            &mut info.topk,
            &mut info.raw,
            &mut info.packed,
            &mut info.nkeys,
            &mut info.ntr,
        );
    }
    info
}

/// FFI entrypoint for `sift_scope_topk_open_blocks`.
///
/// # Safety
/// `m` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_open_blocks(
    m: *mut c_void,
    wide: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `m->topk` fields.
    let MetaTopkGet {
        mut topk,
        packed: topk_packed,
        nkeys,
        ntr,
        ..
    } = unsafe { meta_topk_get(m) };
    // SAFETY: gets C callback pointer.
    let read_fn = unsafe { sift_f2a_topk_read_blocks_fn() };
    if topk.read == read_fn {
        // SAFETY: `topk.arg` is an existing `TopKBlocks`.
        let b = unsafe { &mut *(topk.arg.cast::<TopKBlocks>()) };
        b.meta = m;
        // SAFETY: ensures fences loaded.
        let ok = match unsafe { topk_ensure_loaded(b, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
        // SAFETY: `b.count` is valid.
        topk.len = unsafe { (*b.fences.add(b.count as usize)).raw_off };
        // SAFETY: updates `m`.
        unsafe {
            sift_f2a_meta_topk_set(m, &topk, b.cx, b.disk.len, false);
            *ok_out = true;
        }
        return SiftStatus::Ok;
    }
    let n = nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK);
    let cap = SIFT_SCOPE_KEY_BLOCK
        * ntr
        * SIFT_SCOPE_TOPK_CAP
        * (size_of::<SiftScopeTopKEntryWideC>() as u32);
    let bytes = ((n as usize) + 1)
        * if wide {
            size_of::<SiftScopeTopKBlock64C>()
        } else {
            size_of::<SiftScopeTopKBlockC>()
        };
    if n < 2 || topk.len < bytes as u64 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: allocates zeroed `TopKBlocks` in `CurrentMemoryContext`.
    let b_ptr = unsafe { palloc(size_of::<TopKBlocks>(), true) }.cast::<TopKBlocks>();
    // SAFETY: queries `CurrentMemoryContext`.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `b_ptr`.
    let b = unsafe { &mut *b_ptr };
    b.disk = topk;
    b.parent_cx = cur_cx;
    b.meta = m;
    b.count = n;
    b.cap = cap;
    b.wide = wide;
    let stored = topk.len;
    let new_sec = SiftScopeSectionC {
        p: ptr::null(),
        len: stored,
        off: 0,
        read: read_fn,
        arg: b_ptr.cast::<c_void>(),
    };
    // SAFETY: installs block reader on `m`.
    unsafe { sift_f2a_meta_topk_set(m, &new_sec, ptr::null_mut(), stored, topk_packed) };
    if topk_packed {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: loads fences eagerly.
    let ok = match unsafe { topk_ensure_loaded(b, err) } {
        Ok(v) => v,
        Err(st) => {
            // SAFETY: frees `b_ptr` and clears reader on error.
            unsafe {
                pfree(b_ptr.cast::<c_void>());
                let mut cleared = new_sec;
                cleared.read = ptr::null();
                cleared.arg = ptr::null_mut();
                sift_f2a_meta_topk_set(m, &cleared, ptr::null_mut(), stored, false);
            }
            return st;
        }
    };
    if !ok {
        // SAFETY: frees `b_ptr` and clears reader.
        unsafe {
            pfree(b_ptr.cast::<c_void>());
            let mut cleared = new_sec;
            cleared.read = ptr::null();
            cleared.arg = ptr::null_mut();
            sift_f2a_meta_topk_set(m, &cleared, ptr::null_mut(), stored, false);
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_topk_can_append`.
///
/// # Safety
/// `old` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_can_append(
    old: *const c_void,
    add_len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `old->topk`.
    let MetaTopkGet {
        topk,
        raw: topk_raw,
        packed: topk_packed,
        ..
    } = unsafe { meta_topk_get(old) };
    if !topk_raw.is_null() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: gets C callback pointer.
    let read_fn = unsafe { sift_f2a_topk_read_blocks_fn() };
    if topk.read != read_fn {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = !topk_packed };
        return SiftStatus::Ok;
    }
    // SAFETY: `topk.arg` is `TopKBlocks`.
    let b = unsafe { &mut *(topk.arg.cast::<TopKBlocks>()) };
    if !b.loaded {
        // SAFETY: loads fences.
        let ok = match unsafe { topk_ensure_loaded(b, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
    }
    if b.count == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `b.count >= 1`.
    let (prev, last) = unsafe {
        (
            (*b.fences.add((b.count - 1) as usize)).raw_off,
            (*b.fences.add(b.count as usize)).raw_off,
        )
    };
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = (last - prev) + add_len <= u64::from(b.cap) };
    SiftStatus::Ok
}

unsafe fn topk_copy_all(
    sec: *const SiftScopeSectionC,
    out: *mut c_void,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sec` is valid.
    let sr = unsafe { &*sec };
    if sr.len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: gets C callback pointer.
    let read_fn = unsafe { sift_f2a_topk_read_blocks_fn() };
    if sr.read != read_fn {
        if !out.is_null() {
            // SAFETY: streams range verbatim.
            return unsafe {
                sift_f2a_scope_stream_range(out, sec.cast::<c_void>(), 0, sr.len, err)
            };
        }
        // SAFETY: reads bytes into `dst`.
        return unsafe {
            sift_f2a_bytes_read(sec.cast::<c_void>(), 0, sr.len, dst.cast::<c_void>(), err)
        };
    }
    // SAFETY: `sr.arg` is `TopKBlocks`.
    let b = unsafe { &mut *(sr.arg.cast::<TopKBlocks>()) };
    if !b.loaded {
        // SAFETY: loads fences.
        match unsafe { topk_ensure_loaded(b, err) } {
            Ok(true) => {}
            Ok(false) => {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "invalid scope ring block fences",
                );
            }
            Err(st) => return st,
        }
    }
    for i in 0..b.count {
        // SAFETY: `i + 1 <= b.count`.
        let off = unsafe { (*b.fences.add(i as usize)).raw_off };
        // SAFETY: `i + 1 <= b.count`.
        let next = unsafe { (*b.fences.add(i as usize + 1)).raw_off };
        let len = next - off;
        if len == 0 {
            continue;
        }
        crate::try_status!(if !out.is_null() {
            // SAFETY: streams block range.
            unsafe { sift_f2a_scope_stream_range(out, sec.cast::<c_void>(), off, len, err) }
        } else {
            // SAFETY: reads block into `dst + off`.
            unsafe {
                sift_rs_f2a_scope_topk_read_blocks(
                    sr.arg,
                    off,
                    len,
                    dst.add(off as usize).cast::<c_void>(),
                    err,
                )
            }
        });
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_topk_append_blocks`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_append_blocks(
    old: *const c_void,
    pat_topk: *const SiftScopeSectionC,
    out: *mut c_void,
    flags_out: *mut u16,
    delta_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `old->topk`.
    let MetaTopkGet { topk: old_topk, .. } = unsafe { meta_topk_get(old) };
    // SAFETY: gets C callback pointer.
    let read_fn = unsafe { sift_f2a_topk_read_blocks_fn() };
    if old_topk.read != read_fn {
        // SAFETY: writes outputs.
        unsafe {
            *delta_out = old_topk.len;
            *flags_out = 0;
        }
        if old_topk.len > 0 {
            // SAFETY: streams `old->topk`.
            crate::try_status!(unsafe {
                sift_f2a_scope_stream_range(
                    out,
                    ptr::from_ref(&old_topk).cast::<c_void>(),
                    0,
                    old_topk.len,
                    err,
                )
            });
        }
        // SAFETY: appends `pat_topk`.
        return unsafe { topk_copy_all(pat_topk, out, ptr::null_mut(), err) };
    }
    // SAFETY: `old_topk.arg` is `TopKBlocks` and `pat_topk` is valid.
    let (b, pat) = unsafe { (&mut *(old_topk.arg.cast::<TopKBlocks>()), &*pat_topk) };
    let n = b.count;
    // SAFETY: `n >= 1`.
    let (la, lz) = unsafe { (*b.fences.add((n - 1) as usize), *b.fences.add(n as usize)) };
    let last_raw = lz.raw_off - la.raw_off;
    let last_stored = lz.stored_off - la.stored_off;
    let new_raw = last_raw + pat.len;
    // SAFETY: `delta_out` is valid.
    unsafe { *delta_out = lz.raw_off };
    if pat.len == 0 {
        // SAFETY: streams entire disk section verbatim.
        let st = unsafe {
            sift_f2a_scope_stream_range(
                out,
                ptr::from_ref(&b.disk).cast::<c_void>(),
                0,
                b.disk.len,
                err,
            )
        };
        if st.is_ok() {
            // SAFETY: `flags_out` is valid.
            unsafe {
                *flags_out = if b.wide {
                    SIFT_SEC_TOPK_BLOCKS64 as u16
                } else {
                    SIFT_SEC_TOPK_BLOCKS as u16
                };
            }
        }
        return st;
    }
    if la.stored_off > 0 {
        // SAFETY: streams prefix blocks verbatim.
        crate::try_status!(unsafe {
            sift_f2a_scope_stream_range(
                out,
                ptr::from_ref(&b.disk).cast::<c_void>(),
                0,
                la.stored_off,
                err,
            )
        });
    }
    let mut raw = vec![0u8; new_raw as usize];
    if last_raw > 0 {
        if last_stored == last_raw {
            // SAFETY: reads uncompressed last block.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&b.disk).cast::<c_void>(),
                    la.stored_off,
                    last_raw,
                    raw.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
        } else {
            // SAFETY: unpacks last block.
            let p =
                match unsafe { unpack_block(b, n - 1, last_stored as u32, last_raw as u32, err) } {
                    Ok(ptr_b) => ptr_b,
                    Err(st) => return st,
                };
            // SAFETY: copies `last_raw` bytes.
            unsafe { ptr::copy_nonoverlapping(p, raw.as_mut_ptr(), last_raw as usize) };
        }
    }
    // SAFETY: copies `pat_topk` into tail of `raw`.
    crate::try_status!(unsafe {
        topk_copy_all(
            pat_topk,
            ptr::null_mut(),
            raw.as_mut_ptr().add(last_raw as usize),
            err,
        )
    });
    // SAFETY: capability check for LZ4.
    let have_lz4 = unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) };
    let comp = if last_stored < last_raw && new_raw > 0 && have_lz4 {
        lz4_try_compress(&raw).filter(|c| new_raw <= (c.len() as u64).saturating_mul(255))
    } else {
        None
    };
    let (write_bytes, new_stored) = match &comp {
        Some(c) => (c.as_slice(), c.len() as u64),
        None => (raw.as_slice(), new_raw),
    };
    // SAFETY: writes updated last block.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_bytes_st(out, write_bytes, err) });
    let mut fences = vec![SiftScopeTopKBlock64C::default(); n as usize + 1];
    // SAFETY: copies existing `n` fences.
    unsafe { ptr::copy_nonoverlapping(b.fences, fences.as_mut_ptr(), n as usize) };
    fences[n as usize] = SiftScopeTopKBlock64C {
        raw_off: lz.raw_off + pat.len,
        stored_off: la.stored_off + new_stored,
    };
    let mut flags_u32 = 0u32;
    // SAFETY: writes 32-bit or 64-bit fence directory.
    let st = unsafe { write_topk_fences_dir(out, &fences, &mut flags_u32, err) };
    if st.is_ok() {
        // SAFETY: `flags_out` is valid.
        unsafe { *flags_out = flags_u32 as u16 };
    }
    st
}

pub(super) unsafe fn write_topk_fences_dir(
    out: *mut c_void,
    fences: &[SiftScopeTopKBlock64C],
    flags_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let end_f = fences.last().copied().unwrap_or_default();
    let (st, flag) =
        if end_f.raw_off <= u64::from(u32::MAX) && end_f.stored_off <= u64::from(u32::MAX) {
            let small: Vec<SiftScopeTopKBlockC> = fences
                .iter()
                .map(|f| SiftScopeTopKBlockC {
                    raw_off: f.raw_off as u32,
                    stored_off: f.stored_off as u32,
                })
                .collect();
            // SAFETY: writes 32-bit fences.
            let st = unsafe {
                sift_f2a_scope_write(
                    out,
                    small.as_ptr().cast::<c_void>(),
                    (small.len() * size_of::<SiftScopeTopKBlockC>()) as u64,
                    err,
                )
            };
            (st, SIFT_SEC_TOPK_BLOCKS)
        } else {
            // SAFETY: writes 64-bit fences.
            let st = unsafe {
                sift_f2a_scope_write(
                    out,
                    fences.as_ptr().cast::<c_void>(),
                    core::mem::size_of_val(fences) as u64,
                    err,
                )
            };
            (st, SIFT_SEC_TOPK_BLOCKS64)
        };
    if st.is_ok() {
        *flags_out = flag;
    }
    st
}
