use super::*;

/// FFI entrypoint for `sift_mmap_write`.
///
/// # Safety
/// `a` and `out` must be valid; `remap` may be null.
pub unsafe extern "C" fn sift_rs_f2a_mmap_write(
    a: *mut SiftMonthMapAccC,
    ngranules: u32,
    remap: *const SiftScopeSectionC,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    if ar.n > u32::from(u16::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope monthmap month count exceeds limit",
            "Narrow the timestamp range per scope key.",
        );
    }
    if ar.unsorted && ar.n > 1 {
        // SAFETY: `ar.e` has `ar.n` entries.
        let sl = unsafe { slice::from_raw_parts_mut(ar.e, ar.n as usize) };
        sl.sort_unstable_by_key(|e| e.month_id);
        ar.unsorted = false;
    }
    let h = SiftScopeMonthMapHeaderC {
        ngranules,
        nmonths: ar.n as u16,
        pad: 0,
    };
    let n = ar.n as usize;
    let bitset_bytes = ngranules.div_ceil(8) as usize;
    let mut buckets = vec![SiftScopeMonthBucketC::default(); n];
    let mut payload = Vec::new();
    let mut data =
        (size_of::<SiftScopeMonthMapHeaderC>() + n * size_of::<SiftScopeMonthBucketC>()) as u64;
    #[allow(clippy::needless_range_loop)]
    for i in 0..n {
        // SAFETY: `n - 1 - i < ar.n`.
        let e = unsafe { &mut *ar.e.add(n - 1 - i) };
        if !remap.is_null() && e.n > 0 {
            // SAFETY: `e.ord` has `e.n` entries.
            let ords = unsafe { slice::from_raw_parts_mut(e.ord, e.n as usize) };
            for o in ords.iter_mut() {
                // SAFETY: remaps arrival ordinal.
                *o = match unsafe { remap_arrival(remap, *o, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            }
            ords.sort_unstable();
        }
        if data > u64::from(u32::MAX) {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope monthmap exceeds 4 GiB offset limit",
                "Use fewer granules or months per key.",
            );
        }
        let en = e.n as usize;
        buckets[i].month_id = e.month_id;
        buckets[i].count = e.n.min(65535) as u16;
        buckets[i].data_off = data as u32;
        let ords = if en == 0 {
            &[][..]
        } else {
            // SAFETY: `e.ord` has `en` entries.
            unsafe { slice::from_raw_parts(e.ord, en) }
        };
        if ngranules <= 65535 && en * 2 < bitset_bytes {
            buckets[i].flags = SIFT_MMAP_LIST16;
            for &o in ords {
                payload.extend_from_slice(&(o as u16).to_ne_bytes());
            }
            data += (en * 2) as u64;
        } else if ngranules > 65535 && en <= 65535 && en * 4 < bitset_bytes {
            buckets[i].flags = SIFT_MMAP_LIST32;
            for &o in ords {
                payload.extend_from_slice(&o.to_ne_bytes());
            }
            data += (en * 4) as u64;
        } else {
            buckets[i].flags = SIFT_MMAP_BITSET;
            let mut bits = vec![0u8; bitset_bytes];
            for &o in ords {
                bits[(o / 8) as usize] |= 1u8 << (o % 8);
            }
            payload.extend_from_slice(&bits);
            data += bitset_bytes as u64;
        }
    }
    let mut full = Vec::with_capacity(
        size_of::<SiftScopeMonthMapHeaderC>()
            + n * size_of::<SiftScopeMonthBucketC>()
            + payload.len()
            + 8,
    );
    put_pod(&mut full, &h);
    for b in &buckets {
        put_pod(&mut full, b);
    }
    full.extend_from_slice(&payload);
    // Align to 8 bytes matching `sift_sb_pad8(out)` (check existing `out->len` too!).
    // SAFETY: appends `full` and pads `StringInfo` to 8-byte alignment.
    crate::try_status!(unsafe { si_append(out, &full, err) });
    // SAFETY: reads `StringInfo` length to compute 8-byte pad.
    let cur_len = unsafe { crate::c_host::sift_host_stringinfo_len(out) } as usize;
    let pad = (8 - (cur_len & 7)) & 7;
    if pad > 0 {
        let zeros = [0u8; 8];
        // SAFETY: appends zero padding bytes.
        return unsafe { si_append(out, &zeros[..pad], err) };
    }
    SiftStatus::Ok
}

unsafe fn monthmap_implicit(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 || r.l1_count != 1 {
        return Ok(false);
    }
    let mut nd = SiftScopeL1NodeC::default();
    // SAFETY: reads single L1 node.
    let st = unsafe { sift_f2a_scope_node_at(m, r.l1_first, &mut nd, err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(nd.nrefs == 1)
}

unsafe fn monthmap_header(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<(*const SiftScopeSectionC, u64, SiftScopeMonthMapHeaderC), SiftStatus> {
    // SAFETY: queries `monthmap_sec`.
    let sec = unsafe { meta_topk_info(m) }.monthmap_sec;
    // SAFETY: computes monthmap base offset.
    let base = unsafe { sift_f2a_monthmap_offset(m, r) };
    // SAFETY: reads monthmap header.
    let h: SiftScopeMonthMapHeaderC =
        unsafe { crate::f2a_cube_ffi::read_pod(sec.cast::<c_void>(), base, err)? };
    Ok((sec, base, h))
}

unsafe fn monthmap_implicit_months(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    // SAFETY: queries `l2_sec`.
    let l2_sec = unsafe { meta_topk_info(m) }.l2_sec;
    // SAFETY: computes month dir offset and checks L2 length.
    let mdir_off = unsafe { sift_f2a_l2_month_dir_off(r) };
    let csz = size_of::<SiftScopeMonthCellC>() as u64;
    // SAFETY: `l2_sec` is valid.
    let l2_len = unsafe { (*l2_sec).len };
    let cells =
        (r.flags & SIFT_L2_HAS_MONTHS) != 0 && mdir_off + u64::from(r.nmonths) * csz <= l2_len;
    let nc = if cells { u32::from(r.nmonths) } else { 0 };
    let mut ord = u32::MAX;
    // SAFETY: queries root ordinal.
    let st =
        unsafe { sift_f2a_scope_root_ordinal(m, ptr::from_ref(r).cast::<c_void>(), &mut ord, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut excl: *mut i32 = ptr::null_mut();
    let mut ne = 0u32;
    if ord != u32::MAX {
        // SAFETY: reads excluded months.
        let st = unsafe { sift_rs_f2a_scope_excl_months(m, ord, &mut excl, &mut ne, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    let mut mo = Vec::with_capacity((nc + ne) as usize);
    let mut i = nc;
    let mut j = ne;
    while i > 0 || j > 0 {
        let mut c_mid = i32::MIN;
        if i > 0 {
            // SAFETY: reads month cell `i - 1`.
            let c: SiftScopeMonthCellC = match unsafe {
                crate::f2a_cube_ffi::read_pod(
                    l2_sec.cast::<c_void>(),
                    mdir_off + u64::from(i - 1) * csz,
                    err,
                )
            } {
                Ok(v) => v,
                Err(st) => {
                    // SAFETY: frees `excl`.
                    unsafe { pfree(excl.cast::<c_void>()) };
                    return Err(st);
                }
            };
            c_mid = c.month_id;
        }
        let ex_mid = if j > 0 {
            // SAFETY: `j - 1 < ne`.
            unsafe { *excl.add((j - 1) as usize) }
        } else {
            i32::MIN
        };
        let next = if j > 0 && (i == 0 || ex_mid > c_mid) {
            ex_mid
        } else {
            c_mid
        };
        if i > 0 && c_mid == next {
            i -= 1;
        }
        if j > 0 && ex_mid == next {
            j -= 1;
        }
        mo.push(next);
    }
    // SAFETY: frees `excl`.
    unsafe { pfree(excl.cast::<c_void>()) };
    Ok(mo)
}

pub(super) unsafe fn monthmap_nmonths_inner(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
        // SAFETY: reads monthmap header.
        let (_, _, h) = unsafe { monthmap_header(m, r, err)? };
        return Ok(u32::from(h.nmonths));
    }
    // SAFETY: checks implicit monthmap.
    if !unsafe { monthmap_implicit(m, r, err)? } {
        return Ok(0);
    }
    // SAFETY: counts implicit months.
    Ok(unsafe { monthmap_implicit_months(m, r, err)? }.len() as u32)
}

/// FFI entrypoint for `sift_scope_monthmap_nmonths`.
///
/// # Safety
/// `m`, `r`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_monthmap_nmonths(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    match unsafe { monthmap_nmonths_inner(m, &*r, err) } {
        Ok(v) => {
            // SAFETY: `out` is valid.
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(super) unsafe fn monthmap_ngranules_inner(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
        // SAFETY: reads monthmap header.
        let (_, _, h) = unsafe { monthmap_header(m, r, err)? };
        return Ok(h.ngranules);
    }
    // SAFETY: checks implicit monthmap count.
    let cnt = unsafe { monthmap_nmonths_inner(m, r, err)? };
    Ok(u32::from(cnt > 0))
}

/// FFI entrypoint for `sift_scope_monthmap_ngranules`.
///
/// # Safety
/// `m`, `r`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_monthmap_ngranules(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    match unsafe { monthmap_ngranules_inner(m, &*r, err) } {
        Ok(v) => {
            // SAFETY: `out` is valid.
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(super) unsafe fn monthmap_buckets_inner(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: checks implicit monthmap.
    if !unsafe { monthmap_implicit(m, r, err)? } {
        // SAFETY: reads month count.
        let n = unsafe { monthmap_nmonths_inner(m, r, err)? }.min(max);
        if n > 0 {
            // SAFETY: queries `monthmap_sec` and offset.
            let monthmap_sec = unsafe { meta_topk_info(m) }.monthmap_sec;
            // SAFETY: computes monthmap offset.
            let off = unsafe { sift_f2a_monthmap_offset(m, r) }
                + size_of::<SiftScopeMonthMapHeaderC>() as u64;
            // SAFETY: reads buckets.
            unsafe {
                crate::f2a_cube_ffi::read_bytes(
                    monthmap_sec.cast::<c_void>(),
                    off,
                    u64::from(n) * (size_of::<SiftScopeMonthBucketC>() as u64),
                    out.cast::<c_void>(),
                    err,
                )?;
            }
        }
        return Ok(n);
    }
    // SAFETY: builds implicit buckets.
    let mo = unsafe { monthmap_implicit_months(m, r, err)? };
    let n = (mo.len() as u32).min(max);
    for (i, &mid) in mo[..n as usize].iter().enumerate() {
        // SAFETY: `i < max`.
        unsafe {
            *out.add(i) = SiftScopeMonthBucketC {
                month_id: mid,
                flags: SIFT_MMAP_LIST16,
                count: 1,
                data_off: 0,
            };
        }
    }
    Ok(n)
}

/// FFI entrypoint for `sift_scope_monthmap_buckets`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_monthmap_buckets(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    match unsafe { monthmap_buckets_inner(m, &*r, out, max, err) } {
        Ok(n) => {
            // SAFETY: `n_out` is valid.
            unsafe { *n_out = n };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe fn bucket_granules(
    s: *const SiftScopeSectionC,
    base: u64,
    h: &SiftScopeMonthMapHeaderC,
    b: &SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let off = base + u64::from(b.data_off);
    if (b.flags & SIFT_MMAP_BITSET) != 0 {
        let nbytes = h.ngranules.div_ceil(8) as usize;
        // SAFETY: views bitset bytes.
        let (owned, data) = unsafe {
            crate::f2a_cube_ffi::bytes_view(s.cast::<c_void>(), off, nbytes as u64, err)?
        };
        let dsl = if nbytes == 0 {
            &[][..]
        } else {
            // SAFETY: `data` spans `nbytes` bytes.
            unsafe { slice::from_raw_parts(data.cast::<u8>(), nbytes) }
        };
        let mut n = 0u32;
        let mut pos = 0usize;
        while pos < nbytes && n < max {
            let take = (nbytes - pos).min(8);
            let mut wb = [0u8; 8];
            wb[..take].copy_from_slice(&dsl[pos..pos + take]);
            let mut word = u64::from_le_bytes(wb);
            while word != 0 && n < max {
                // SAFETY: `n < max`.
                unsafe { *out.add(n as usize) = (pos as u32) * 8 + word.trailing_zeros() };
                n += 1;
                word &= word - 1;
            }
            pos += 8;
        }
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
        return Ok(n);
    }
    let n = u32::from(b.count).min(max);
    if (b.flags & SIFT_MMAP_LIST16) != 0 {
        // SAFETY: views list16 bytes.
        let (owned, data) = unsafe {
            crate::f2a_cube_ffi::bytes_view(s.cast::<c_void>(), off, u64::from(n) * 2, err)?
        };
        let dsl = if n == 0 {
            &[][..]
        } else {
            // SAFETY: `data` spans `n * 2` bytes.
            unsafe { slice::from_raw_parts(data.cast::<u8>(), (n as usize) * 2) }
        };
        for j in 0..(n as usize) {
            let v = u16::from_ne_bytes([dsl[j * 2], dsl[j * 2 + 1]]);
            // SAFETY: `j < max`.
            unsafe { *out.add(j) = u32::from(v) };
        }
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
        return Ok(n);
    }
    if n > 0 {
        // SAFETY: reads list32 directly into `out`.
        unsafe {
            crate::f2a_cube_ffi::read_bytes(
                s.cast::<c_void>(),
                off,
                u64::from(n) * 4,
                out.cast::<c_void>(),
                err,
            )?;
        }
    }
    Ok(n)
}

pub(super) unsafe fn monthmap_bucket_granules_inner(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    b: &SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if max == 0 {
        return Ok(0);
    }
    // SAFETY: checks implicit monthmap.
    if unsafe { monthmap_implicit(m, r, err)? } {
        // SAFETY: `max >= 1`.
        unsafe { *out = 0 };
        return Ok(1);
    }
    if (r.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
        return Ok(0);
    }
    // SAFETY: reads monthmap header.
    let (monthmap_sec, base, h) = unsafe { monthmap_header(m, r, err)? };
    // SAFETY: decodes bucket granules.
    unsafe { bucket_granules(monthmap_sec, base, &h, b, out, max, err) }
}

/// FFI entrypoint for `sift_scope_monthmap_bucket_granules`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_monthmap_bucket_granules(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    b: *const SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    match unsafe { monthmap_bucket_granules_inner(m, &*r, &*b, out, max, err) } {
        Ok(n) => {
            // SAFETY: `n_out` is valid.
            unsafe { *n_out = n };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(super) unsafe fn monthmap_granules_inner(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: checks implicit monthmap.
    if unsafe { monthmap_implicit(m, r, err)? } {
        // SAFETY: reads implicit months.
        let mo = unsafe { monthmap_implicit_months(m, r, err)? };
        if max > 0 && mo.contains(&month) {
            // SAFETY: `max > 0`.
            unsafe { *out = 0 };
            return Ok(1);
        }
        return Ok(0);
    }
    if (r.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
        return Ok(0);
    }
    // SAFETY: reads monthmap header.
    let (monthmap_sec, base, h) = unsafe { monthmap_header(m, r, err)? };
    let hsz = size_of::<SiftScopeMonthMapHeaderC>() as u64;
    let bsz = size_of::<SiftScopeMonthBucketC>() as u64;
    let mut lo = 0u32;
    let mut hi = u32::from(h.nmonths);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads bucket `mid`.
        let b: SiftScopeMonthBucketC = unsafe {
            crate::f2a_cube_ffi::read_pod(
                monthmap_sec.cast::<c_void>(),
                base + hsz + u64::from(mid) * bsz,
                err,
            )?
        };
        match b.month_id.cmp(&month) {
            Ordering::Equal => {
                // SAFETY: decodes matching bucket.
                return unsafe { bucket_granules(monthmap_sec, base, &h, &b, out, max, err) };
            }
            Ordering::Greater => lo = mid + 1,
            Ordering::Less => hi = mid,
        }
    }
    Ok(0)
}
