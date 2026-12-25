use super::*;

/// # Safety
/// Called via granule trampoline for `sift_chunk_put_promo`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunk_put_promo(
    s: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    mut nn: c_int,
    ref_: *mut CChunkRef,
    opt: *const CChunkOpts,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ok_out` is writable and `col` is valid.
        unsafe { *ok_out = false };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let cr = unsafe { &*col };
        // SAFETY: `col.promo` is at offset 112 in `CColIn` (`_tail` bytes 7..15).
        let pm_ptr =
            unsafe { ptr::read_unaligned(col.cast::<u8>().add(112).cast::<*const CPromoSpec>()) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let pm = unsafe { *pm_ptr };
        let prefixed = pm.kind == SIFT_PROMO_PREFIX_INT;
        let mut px = CPromoPrefix {
            plen: 0,
            min_digits: 0,
            prefix: [0; 32],
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if prefixed && !unsafe { sift_prefix_derive(col, n, &mut px) } {
            nn = 0;
        }
        let nnu = nn.max(0) as usize;
        let mut typed: Vec<i64> = Vec::with_capacity(nnu.max(1));
        let mut xrank: Vec<u16> = Vec::new();
        let mut xoff: Vec<u32> = Vec::new();
        let mut xbytes: Vec<u8> = Vec::new();
        let mut rank = 0u16;
        for i in 0..(n.max(0) as usize) {
            // SAFETY: `cr.isnull` is null or holds `n` bools.
            if !cr.isnull.is_null() && unsafe { *cr.isnull.add(i) } {
                continue;
            }
            // SAFETY: reads string and optional tag for row `i`.
            let sb = unsafe { col_str_bytes(cr, i) };
            let tag = if cr.tag.is_null() {
                0
            } else {
                // SAFETY: `cr.tag` holds `n` bytes.
                unsafe { *cr.tag.add(i) }
            };
            let mut tv = 0i64;
            let ok = if nn > 0 {
                if prefixed {
                    // SAFETY: tests prefix-int conformance.
                    unsafe {
                        sift_prefix_typed(
                            &px,
                            sb.as_ptr().cast::<c_char>(),
                            sb.len() as u32,
                            tag,
                            &mut tv,
                        )
                    }
                } else if let Some(v) = row_is_typed(pm, sb, tag) {
                    tv = v;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if ok {
                typed.push(tv);
            } else {
                xrank.push(rank);
                xoff.push(xbytes.len() as u32);
                xbytes.extend_from_slice(sb);
            }
            rank = rank.wrapping_add(1);
        }
        let nt = typed.len();
        if nt == 0 || (nt as i64) * 100 < (nn as i64) * SIFT_PROMO_GRANULE_PERCENT {
            return Ok(());
        }
        xoff.push(xbytes.len() as u32);
        let mut inner = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: initializes `inner` buffer.
        let ist = unsafe { sift_f2d_gran_sb_init(&mut inner, &mut eb) };
        if ist != SiftStatus::Ok {
            return Err(err_from_buf(ist, &eb));
        }
        let mut iref = CChunkRef::default();
        let t_col = CColIn {
            kind: (SIFT_CELL_INT as i32),
            _pad0: 0,
            i: typed.as_ptr(),
            f: ptr::null(),
            s: ptr::null(),
            slen: ptr::null(),
            isnull: ptr::null(),
            tag: ptr::null(),
            hint: if pm.kind == SIFT_PROMO_BOOL {
                SIFT_CHINT_BOOL
            } else if pm.kind == SIFT_PROMO_NUM64 {
                SIFT_CHINT_NUM64
            } else {
                SIFT_CHINT_AUTO
            },
            _pad1: 0,
            scale: pm.param as i8,
            _pad2: 0,
            group1: 0,
            _pad3: 0,
            eoff: ptr::null(),
            _res0: ptr::null(),
            _res1: ptr::null(),
            dcode: ptr::null(),
            pdict: ptr::null(),
            astext: false,
            _tail: [0; 15],
        };
        let res = (|| -> Result<(), sift_host::SiftError> {
            let mut peb = SiftErrBuf::zeroed();
            // SAFETY: encodes promoted integers into `inner`.
            let pst = unsafe {
                sift_f2d_gran_chunk_put_int_try(
                    &mut inner,
                    &t_col,
                    nt as c_int,
                    nt as c_int,
                    &mut iref,
                    opt,
                    &mut peb,
                )
            };
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
            let hdr = [xrank.len() as u32, u32::from(iref.enc)];
            let mut aeb = SiftErrBuf::zeroed();
            // SAFETY: appends promoted chunk header and payloads to `s`.
            let st1 =
                unsafe { sift_f2d_gran_sb_append(s, (&raw const pm).cast::<u8>(), 8, &mut aeb) };
            if st1 != SiftStatus::Ok {
                return Err(err_from_buf(st1, &aeb));
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let st2 = unsafe { sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 8, &mut aeb) };
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &aeb));
            }
            if prefixed {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let stp = unsafe { sift_f2d_gran_prefix_put_head_try(s, &px, &mut aeb) };
                if stp != SiftStatus::Ok {
                    return Err(err_from_buf(stp, &aeb));
                }
            }
            if !xrank.is_empty() {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let st3 = unsafe {
                    sift_f2d_gran_sb_append(
                        s,
                        xrank.as_ptr().cast::<u8>(),
                        xrank.len() * 2,
                        &mut aeb,
                    )
                };
                if st3 != SiftStatus::Ok {
                    return Err(err_from_buf(st3, &aeb));
                }
            }
            let pad_and_append =
                |ptr_b: *const u8, len_b: usize| -> Result<(), sift_host::SiftError> {
                    crate::guard::host_try(|eb| {
                        // SAFETY: pads and appends chunk bytes in section buffer.
                        unsafe { sift_f2d_gran_sb_pad8(s, eb) }
                    })?;
                    if len_b > 0 {
                        crate::guard::host_try(|eb| {
                            // SAFETY: appends `len_b` bytes from `ptr_b` to `s`.
                            unsafe { sift_f2d_gran_sb_append(s, ptr_b, len_b, eb) }
                        })?;
                    }
                    Ok(())
                };
            pad_and_append(xoff.as_ptr().cast::<u8>(), xoff.len() * 4)?;
            pad_and_append(xbytes.as_ptr(), xbytes.len())?;
            pad_and_append(inner.data.cast::<u8>(), inner.len as usize)?;
            // SAFETY: updates chunk encoding and returns true.
            unsafe {
                (*ref_).enc |= SIFT_CENC_STR_PROMO;
                *ok_out = true;
            }
            Ok(())
        })();
        // SAFETY: frees temporary `inner` buffer.
        unsafe { sift_f2d_scope_free(inner.data.cast::<c_void>()) };
        res
    })
}

/// # Safety
/// Called via granule trampoline for `sift_promo_strs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_promo_strs(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let cr = unsafe { &*c };
        if (cr.body_len as usize) < 16 {
            return Err(corrupt_err(
                "sift: a promoted chunk is shorter than its header",
            ));
        }
        let body = cr.body.cast::<u8>();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let end = unsafe { body.add(cr.body_len as usize) };
        // SAFETY: `body_len >= 16`.
        let pm = unsafe { ptr::read_unaligned(body.cast::<CPromoSpec>()) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let nx = unsafe { ptr::read_unaligned(body.add(8).cast::<u32>()) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let enc_u32 = unsafe { ptr::read_unaligned(body.add(12).cast::<u32>()) };
        if !promo_valid(pm) {
            return Err(corrupt_err(format!(
                "sift: a promoted chunk has type {} ({})",
                pm.kind, pm.param
            )));
        }
        if nx > cr.nnonnull as u32 {
            return Err(corrupt_err(format!(
                "sift: a promoted chunk holds {nx} texts for {} rows",
                cr.nnonnull
            )));
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let mut b = unsafe { body.add(16) };
        let mut px = CPromoPrefix {
            plen: 0,
            min_digits: 0,
            prefix: [0; 32],
        };
        if pm.kind == SIFT_PROMO_PREFIX_INT {
            let mut consumed = 0usize;
            let mut heb = SiftErrBuf::zeroed();
            // SAFETY: parses prefix header within `[b..end)`.
            let hst = unsafe {
                sift_f2d_gran_prefix_get_head_try(
                    b.cast::<c_char>(),
                    end.cast::<c_char>(),
                    &mut px,
                    &mut consumed,
                    &mut heb,
                )
            };
            if hst != SiftStatus::Ok {
                return Err(err_from_buf(hst, &heb));
            }
            // SAFETY: `consumed <= end - b`.
            b = unsafe { b.add(consumed) };
        }
        let nxu = nx as usize;
        let xrank_off = maxalign64((nxu as u64) * 2) as usize;
        let xoff_off = maxalign64(((nxu + 1) as u64) * 4) as usize;
        let rem_before = (end as usize).saturating_sub(b as usize);
        if xrank_off + xoff_off > rem_before {
            return Err(corrupt_err(
                "sift: the texts of a promoted chunk do not fit it",
            ));
        }
        let xrank_ptr = b.cast::<u16>();
        // SAFETY: bounds checked above.
        b = unsafe { b.add(xrank_off) };
        let xoff_ptr = b.cast::<u32>();
        // SAFETY: bounds checked above.
        b = unsafe { b.add(xoff_off) };
        let rem_bytes = (end as usize) - (b as usize);
        // SAFETY: `xrank` and `xoff` are within `[body..end)`.
        let xrank = unsafe { slice::from_raw_parts(xrank_ptr, nxu) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let xoff = unsafe { slice::from_raw_parts(xoff_ptr, nxu + 1) };
        for i in 0..nxu {
            if c_int::from(xrank[i]) >= cr.nnonnull
                || (i > 0 && xrank[i] <= xrank[i - 1])
                || xoff[i] > xoff[i + 1]
            {
                return Err(corrupt_err(
                    "sift: the texts of a promoted chunk are out of order",
                ));
            }
        }
        if (xoff[nxu] as usize) > rem_bytes {
            return Err(corrupt_err(
                "sift: the texts of a promoted chunk do not fit it",
            ));
        }
        let xbytes = b;
        let xbytes_aligned = maxalign64(u64::from(xoff[nxu])) as usize;
        if xbytes_aligned > rem_bytes {
            return Err(corrupt_err(
                "sift: the texts of a promoted chunk do not fit it",
            ));
        }
        // SAFETY: `xbytes_aligned <= rem_bytes`.
        b = unsafe { b.add(xbytes_aligned) };
        let nt = cr.nnonnull - (nx as c_int);
        let iref = CChunkRef {
            off: 0,
            len: 0,
            enc: enc_u32 as u16,
            flags: SIFT_CHUNK_ALL_VALID,
            nnonnull: nt as u32,
        };
        let ic = CChunk {
            ref_: &iref,
            view: cr.view,
            idx: 0,
            enc: iref.enc & SIFT_ENC_MASK,
            owned: 0,
            _pad0: 0,
            _raw: ptr::null_mut(),
            validity: ptr::null(),
            exc: ptr::null(),
            _f48: ptr::null_mut(),
            _f56: ptr::null_mut(),
            body: b.cast::<c_char>(),
            body_len: ((end as usize) - (b as usize)) as u32,
            nrows: nt,
            nnonnull: nt,
            _pad1: 0,
        };
        let x0 = xrank.partition_point(|&r| c_int::from(r) < k0);
        let x1 = x0 + xrank[x0..].partition_point(|&r| c_int::from(r) < k1);
        let span = (k1 - k0).max(0) as usize;
        let mut tv = vec![0i64; span.max(1)];
        let mut aeb = SiftErrBuf::zeroed();
        // SAFETY: allocates output string arena in caller's scope.
        let arena =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_scope_alloc(span.max(1) * SIFT_PROMO_ARENA_ROW, false, &mut aeb) }
                .cast::<u8>();
        if arena.is_null() {
            return Err(oom_err());
        }
        let mut ieb = SiftErrBuf::zeroed();
        // SAFETY: decodes inner promoted integers for `[k0 - x0 .. k1 - x1)`.
        let ist = unsafe {
            sift_f2d_gran_chunk_ints_try(
                &ic,
                k0 - (x0 as c_int),
                k1 - (x1 as c_int),
                tv.as_mut_ptr(),
                &mut ieb,
            )
        };
        if ist != SiftStatus::Ok {
            return Err(err_from_buf(ist, &ieb));
        }
        let mut xi = x0;
        let mut ti = 0usize;
        for r in k0..k1 {
            let dst = (r - k0) as usize;
            if xi < x1 && c_int::from(xrank[xi]) == r {
                // SAFETY: `xbytes + xoff[xi]` points inside the granule record.
                unsafe {
                    *p.add(dst) = xbytes.add(xoff[xi] as usize).cast::<c_char>();
                    *len.add(dst) = xoff[xi + 1] - xoff[xi];
                }
                xi += 1;
            } else {
                let v = tv[ti];
                ti += 1;
                // SAFETY: `arena + dst * SIFT_PROMO_ARENA_ROW` has `SIFT_PROMO_ARENA_ROW` writable bytes.
                let slot_ptr = unsafe { arena.add(dst * SIFT_PROMO_ARENA_ROW) };
                let flen = if pm.kind == SIFT_PROMO_PREFIX_INT {
                    // SAFETY: formats prefixed integer into `slot_ptr`.
                    unsafe { sift_prefix_format(&px, v, slot_ptr.cast::<c_char>()) }
                } else {
                    // SAFETY: `slot_ptr` holds `SIFT_PROMO_ARENA_ROW >= SIFT_PROMO_FMT_MAX` bytes.
                    let slot = unsafe { slice::from_raw_parts_mut(slot_ptr, SIFT_PROMO_ARENA_ROW) };
                    format_value(pm, v, slot)? as u32
                };
                // SAFETY: writes output pointer and length.
                unsafe {
                    *p.add(dst) = slot_ptr.cast::<c_char>();
                    *len.add(dst) = flen;
                }
            }
        }
        Ok(())
    })
}
