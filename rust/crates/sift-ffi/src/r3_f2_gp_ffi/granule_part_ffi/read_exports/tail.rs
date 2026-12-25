//! Split submodule of `read_exports`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_nonnull_rows(
    rel: *mut c_void,
    part: *const c_void,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out_rows: *mut u16,
    cap: u16,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        if col < 0
            || (col as u16) >= part_ncols(part)
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            || !unsafe { sift_part_granule_fits(part, gs, gdesc) }
        {
            return Err(corrupt_err(format!(
                "Column {col} of a granule is outside the part."
            )));
        }
        let hdrlen = part_granule_hdrlen(part);
        let mut hdr = vec![0u8; hdrlen as usize];
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gp_part_read_bytes_try(
                    rel,
                    part,
                    sec_off(gs) + gd_data_off(gdesc),
                    hdrlen as u64,
                    hdr.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_part_granule_head_ok(part, hdr.as_ptr().cast(), gdesc) } {
            return Err(corrupt_err(
                "A granule of the part does not start with its header.".to_string(),
            ));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe {
            *hdr.as_ptr()
                .add(16)
                .cast::<CChunkRef>()
                .add(col as usize + 1)
        };
        let nrows = gd_nrows(gdesc);
        let mut vlen = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_chunk_validity_len(&r, nrows as c_int, &mut vlen, eb) }
        })?;
        if (r.off as u64) + (r.len as u64) > gd_data_len(gdesc) as u64
            || r.off < hdrlen
            || (r.flags & SIFT_CHUNK_ELEMS) != 0
            || ((r.flags & SIFT_CHUNK_COMPRESSED) == 0 && r.len < vlen)
        {
            return Err(corrupt_err(format!(
                "Chunk {} of a granule lies outside it.",
                col + 1
            )));
        }
        if (r.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) == 0 && r.nnonnull > cap as u32
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = cap + 1 };
            return Ok(());
        }
        if (r.flags & SIFT_CHUNK_COMPRESSED) != 0 {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let cx = unsafe { sift_r3_mcxt_current() };
            let data_len = gd_data_len(gdesc);
            let rec = alloc_in(cx, data_len as usize, false, true)?.cast::<c_char>();
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(hdr.as_ptr(), rec.cast::<u8>(), hdrlen as usize) };
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_gp_part_read_bytes_try(
                        rel,
                        part,
                        sec_off(gs) + gd_data_off(gdesc) + r.off as u64,
                        r.len as u64,
                        rec.add(r.off as usize).cast(),
                        eb,
                    )
                }
            })?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut v = unsafe { core::mem::zeroed::<CGranuleView>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let vp = (&mut v as *mut CGranuleView).cast::<u8>();
                *vp.cast::<*const c_char>() = rec;
                *vp.add(8).cast::<u32>() = data_len;
                *vp.add(16).cast::<*const c_void>() = rec.cast();
            }
            let mut cnt = 0u16;
            let st3 =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_granule_nonnull_rows(&v, col, out_rows, cap, &mut cnt, &mut eb) };
            if st3 != SiftStatus::Ok {
                return Err(err_from_buf(st3, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = cnt };
            return Ok(());
        }
        let mut bytes = vec![0u8; (vlen as usize).max(1)];
        if vlen > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_gp_part_read_bytes_try(
                        rel,
                        part,
                        sec_off(gs) + gd_data_off(gdesc) + r.off as u64,
                        vlen as u64,
                        bytes.as_mut_ptr().cast(),
                        eb,
                    )
                }
            })?;
        }
        let mut cnt = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_chunk_nonnull_rows(
                    &r,
                    bytes.as_ptr().cast(),
                    vlen,
                    nrows as c_int,
                    out_rows,
                    cap,
                    &mut cnt,
                    eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = cnt };
        Ok(())
    })
}

pub(super) fn vers_before(
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
) -> Result<u64, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let a = unsafe { &mut *part_aux(part)? };
    if a.vers_base.is_null() {
        let ng = part_ngranules(part) as usize;
        let vb = alloc_in(a.cx, (ng + 1) * 8, false, false)?.cast::<u64>();
        let mut acc = 0u64;
        for i in 0..ng {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *vb.add(i) = acc };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let di = unsafe { dir.add(i) };
            if (gd_flags(di) & (SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT)) == 0 {
                acc += gd_nrows(di) as u64;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *vb.add(ng) = acc };
        a.vers_base = vb;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(unsafe { *a.vers_base.add(g as usize) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_vers(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut CRowVer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dg = unsafe { dir.add(g as usize) };
        let fl = gd_flags(dg);
        if (fl & SIFT_GDESC_ALL_FROZEN) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        let nr = gd_nrows(dg);
        if (fl & SIFT_GDESC_SINGLE_XACT) != 0 {
            let res = scope_alloc((nr as usize).max(1) * 8, false)?.cast::<CRowVer>();
            let rv = CRowVer {
                xmin: (gd_min_xid(dg) & 0xFFFF_FFFF) as u32,
                cmin: gd_single_cmin(dg),
            };
            for r in 0..nr as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *res.add(r) = rv };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = res };
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let vs = unsafe { sift_r3_del_part_section(part, SEC_VERS) };
        if vs.is_null() {
            return Err(corrupt_err(format!(
                "Granule {g} is not frozen and the part has no version section."
            )));
        }
        if (nr as u32) > (SIFT_GRANULE_ROWS as u32) {
            return Err(corrupt_err(format!(
                "The versions of granule {g} lie outside the version section of the part."
            )));
        }
        let before = vers_before(part, dir, g)?;
        if (part_fmt21_flags(part) & SIFT_PART_F24_COMPACT_VERS) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let a = unsafe { &mut *part_aux(part)? };
            if !a.vers_v2_loaded {
                let _ = vers_before(part, dir, 0)?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let total_rows = unsafe { *a.vers_base.add(part_ngranules(part) as usize) };
                if sec_len(vs) < 16 {
                    return Err(corrupt_err(
                        "The compact version section header is truncated.".to_string(),
                    ));
                }
                let mut hbuf = [0; 16];
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_del_part_read_sec_bytes_try(
                            rel,
                            part,
                            vs,
                            0,
                            16,
                            hbuf.as_mut_ptr().cast(),
                            eb,
                        )
                    }
                })?;
                let mut h = CVersV2Hdr::default();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let verr = unsafe {
                    sift_r3_gp_vers_v2_validate_hdr(hbuf.as_ptr(), sec_len(vs), total_rows, &mut h)
                };
                if !verr.is_null() {
                    // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
                    let msg = unsafe { CStr::from_ptr(verr) }.to_string_lossy();
                    return Err(corrupt_err(format!("{msg}.")));
                }
                let pal_bytes = (h.palette_n as u64) * 8;
                let pal = alloc_in(a.cx, pal_bytes as usize, false, false)?.cast::<CRowVer>();
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_del_part_read_sec_bytes_try(
                            rel,
                            part,
                            vs,
                            16,
                            pal_bytes,
                            pal.cast(),
                            eb,
                        )
                    }
                })?;
                a.vers_palette = pal;
                a.vers_palette_n = h.palette_n;
                a.vers_bit_width = h.bit_width;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                a.vers_indices_off = unsafe { sift_r3_gp_vers_v2_indices_off(h.palette_n) };
                a.vers_v2_loaded = true;
            }
            let res = scope_alloc((nr as usize).max(1) * 8, false)?.cast::<CRowVer>();
            let bw = a.vers_bit_width;
            let mut packed = Vec::new();
            let mut bit_off = 0u32;
            if bw > 0 {
                let start_bit = before * (bw as u64);
                let byte_off = start_bit >> 3;
                bit_off = (start_bit & 7) as u32;
                let nbytes = ((bit_off as u64) + (nr as u64) * (bw as u64)).div_ceil(8);
                if !range_within(a.vers_indices_off + byte_off, nbytes, sec_len(vs)) {
                    return Err(corrupt_err(format!(
                        "The compact versions of granule {g} lie outside the version section of the part."
                    )));
                }
                packed.resize((nbytes as usize).max(1), 0u8);
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_del_part_read_sec_bytes_try(
                            rel,
                            part,
                            vs,
                            a.vers_indices_off + byte_off,
                            nbytes,
                            packed.as_mut_ptr().cast(),
                            eb,
                        )
                    }
                })?;
            }
            let pp = if packed.is_empty() {
                ptr::null()
            } else {
                packed.as_ptr()
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe {
                sift_r3_gp_vers_v2_decode_slice(
                    a.vers_palette,
                    a.vers_palette_n,
                    bw,
                    pp,
                    bit_off,
                    nr,
                    res,
                )
            } {
                return Err(corrupt_err(format!(
                    "Granule {g} has a compact version index past the palette."
                )));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = res };
            return Ok(());
        }
        if !range_within(before * 8, (nr as u64) * 8, sec_len(vs)) {
            return Err(corrupt_err(format!(
                "The versions of granule {g} lie outside the version section of the part."
            )));
        }
        let res = scope_alloc((nr as usize).max(1) * 8, false)?.cast::<CRowVer>();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_part_read_sec_bytes_try(
                    rel,
                    part,
                    vs,
                    before * 8,
                    (nr as u64) * 8,
                    res.cast(),
                    eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_tid_ends(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_tid_ends_impl(rel, part)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_tstride(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    n_out: *mut c_int,
    out: *mut *mut CTimeStride,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sec = unsafe { sift_r3_del_part_section(part, SEC_GRANULE_TSTRIDE) };
        if sec.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let a = unsafe { &mut *part_aux(part)? };
        if a.tstride_off.is_null() {
            let mut h = CTStrideHeader::default();
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_part_read_sec_bytes_try(
                        rel,
                        part,
                        sec,
                        0,
                        8,
                        (&mut h as *mut CTStrideHeader).cast(),
                        eb,
                    )
                }
            })?;
            let off_len = (h.ngranules as usize + 1) * 4;
            let data = maxalign_u64(8 + off_len as u64);
            if h.ngranules != part_ngranules(part)
                || sec_len(sec) != data + (h.total_strides as u64) * 16
            {
                return Err(corrupt_err(
                    "The time stride index of the part does not hold its granules.".to_string(),
                ));
            }
            let mut off = vec![0u32; h.ngranules as usize + 1];
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_part_read_sec_bytes_try(
                        rel,
                        part,
                        sec,
                        8,
                        off_len as u64,
                        off.as_mut_ptr().cast(),
                        eb,
                    )
                }
            })?;
            for i in 0..h.ngranules as usize {
                if off[i + 1] < off[i] || off[i + 1] > h.total_strides {
                    return Err(corrupt_err(format!(
                        "The time stride index of the part does not hold granule {i}."
                    )));
                }
            }
            let kept_off = alloc_in(a.cx, off_len, false, false)?.cast::<u32>();
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(off.as_ptr(), kept_off, h.ngranules as usize + 1) };
            a.tstride_data = data;
            a.tstride_ng = h.ngranules;
            a.tstride_off = kept_off;
            if h.total_strides > 0 && h.total_strides <= 4096 {
                let mut vals = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_gp_part_read_sec_kept_try(
                            rel,
                            part,
                            sec,
                            data,
                            (h.total_strides as u64) * 16,
                            a.cx,
                            &mut vals,
                            eb,
                        )
                    }
                })?;
                a.tstride_vals = vals.cast();
            }
        }
        if g >= a.tstride_ng {
            return Err(corrupt_err(format!(
                "The time stride index of the part does not hold granule {g}."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let o0 = unsafe { *a.tstride_off.add(g as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let o1 = unsafe { *a.tstride_off.add(g as usize + 1) };
        let cnt = (o1 - o0) as usize;
        let res = scope_alloc(cnt.max(1) * 16, false)?.cast::<CTimeStride>();
        if !a.tstride_vals.is_null() {
            if cnt > 0 {
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::copy_nonoverlapping(a.tstride_vals.add(o0 as usize), res, cnt) };
            }
        } else if cnt > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_part_read_sec_bytes_try(
                        rel,
                        part,
                        sec,
                        a.tstride_data + (o0 as u64) * 16,
                        (cnt as u64) * 16,
                        res.cast(),
                        eb,
                    )
                }
            })?;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *n_out = cnt as c_int;
            *out = res;
        }
        Ok(())
    })
}
