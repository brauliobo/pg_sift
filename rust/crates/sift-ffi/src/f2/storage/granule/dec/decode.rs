//! Submodule `decode` of `granule_dec_ffi`.

use super::*;

#[inline]
fn own_slot0(own: *mut CStrOwn) -> *mut *mut c_void {
    if !own.is_null() {
        // SAFETY: `own` is a valid mutable `CStrOwn`.
        unsafe { &mut (*own).a[0] as *mut *mut c_void }
    } else {
        ptr::null_mut()
    }
}

fn fill_str_range(
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    mut get: impl FnMut(u32) -> Result<(*const c_char, u32), SiftError>,
) -> Result<(), SiftError> {
    for k in k0..k1 {
        let (sp, sl) = get(k as u32)?;
        // SAFETY: `k - k0 < k1 - k0`.
        unsafe {
            *p.add((k - k0) as usize) = sp;
            *len.add((k - k0) as usize) = sl;
        }
    }
    Ok(())
}

pub(crate) fn chunk_strs_own_impl(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    own: *mut CStrOwn,
) -> Result<(), SiftError> {
    let nn = c.nnonnull;
    let _ = values_hold(c, k0 as i64, k1 as i64)?;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c.ref_` is valid.
    let rf = unsafe { &*c.ref_ };
    match c.enc {
        SIFT_CENC_ALL_NULL => Ok(()),
        SIFT_CENC_STR_PROMO => {
            // SAFETY: `sift_rs_promo_strs` is a pure Rust FFI function.
            let st = unsafe { sift_rs_promo_strs(c, k0, k1, p, len, &mut eb) };
            if st != SiftStatus::Ok {
                Err(err_from_buf(st, &eb))
            } else {
                Ok(())
            }
        }
        SIFT_CENC_STR_INLINE => {
            body_holds(c, inline_table(c))?;
            fill_str_range(k0, k1, p, len, |k| inline_str(c, k))
        }
        SIFT_CENC_STR_BLOCK => {
            if chunk_framed(c) {
                let b_out = own_slot0(own);
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_strs` is a pure Rust FFI function.
                    unsafe { sift_rs_frames_strs(c, k0, k1, p, len, b_out, eb) }
                })
            } else {
                let ddict = if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
                    part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?)
                } else {
                    ptr::null()
                };
                let (offs, bytes, _) = block_strs(c.body, c.body_len, nn as u32, ddict)?;
                if !own.is_null() {
                    // SAFETY: `own` is a valid mutable `CStrOwn`.
                    unsafe {
                        (*own).a[0] = offs.cast();
                        (*own).a[1] = bytes.cast();
                    }
                }
                for k in k0..k1 {
                    // SAFETY: `offs` has `nn + 1` elements and `k < nn`.
                    unsafe {
                        let o0 = *offs.add(k as usize);
                        let o1 = *offs.add(k as usize + 1);
                        *p.add((k - k0) as usize) = bytes.add(o0 as usize).cast_const();
                        *len.add((k - k0) as usize) = o1 - o0;
                    }
                }
                Ok(())
            }
        }
        SIFT_CENC_STR_FSST => {
            let b_out = own_slot0(own);
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_rs_fsst_chunk_range` is a pure Rust FFI function.
                unsafe { sift_rs_fsst_chunk_range(c, k0, k1, p, len, b_out, eb) }
            })
        }
        SIFT_CENC_DICT_CODE => {
            let mut d = granule_dict_zeroed();
            let mut codes = ptr::null();
            let mut codes_len = 0u32;
            chunk_dict_impl(c, &mut d, &mut codes, &mut codes_len)?;
            if !own.is_null() && !d.part {
                // SAFETY: `own` is valid; transfer ownership of granule dict allocations.
                unsafe {
                    (*own).a[0] = d.off.cast_mut().cast();
                    (*own).a[1] = d.bytes.cast_mut().cast();
                }
            }
            if k0 == 0 && k1 == nn {
                let code = scope_alloc_t::<u32>(cc_cap32(nn as u32), false)?;
                // SAFETY: `code` has `cc_cap32(nn)` slots.
                let st =
                    unsafe { sift_rs_cc_blob_u32(codes, codes_len, nn as u32, d.n, code, &mut eb) };
                if st != SiftStatus::Ok {
                    // SAFETY: `code` was allocated by `scope_alloc_t`.
                    unsafe { scope_free(code.cast()) };
                    return Err(err_from_buf(st, &eb));
                }
                for k in 0..nn as usize {
                    // SAFETY: `sift_rs_cc_blob_u32` verified each code `< d.n`.
                    unsafe {
                        let cd = *code.add(k) as usize;
                        let o0 = *d.off.add(cd);
                        let o1 = *d.off.add(cd + 1);
                        *p.add(k) = d.bytes.add(o0 as usize);
                        *len.add(k) = o1 - o0;
                    }
                }
                // SAFETY: `code` was allocated by `scope_alloc_t`.
                unsafe { scope_free(code.cast()) };
            } else {
                let m = (k1 - k0).max(1) as usize;
                let code = scope_alloc_t::<i64>(m, false)?;
                let res = cc_blob_ints_impl(codes, codes_len, nn as u32, k0, k1, code);
                if let Err(e) = res {
                    // SAFETY: `code` was allocated by `scope_alloc_t`.
                    unsafe { scope_free(code.cast()) };
                    return Err(e);
                }
                for k in k0..k1 {
                    // SAFETY: `k - k0 < m`.
                    let cd = unsafe { *code.add((k - k0) as usize) } as u64;
                    if cd >= d.n as u64 {
                        // SAFETY: `code` was allocated by `scope_alloc_t`.
                        unsafe { scope_free(code.cast()) };
                        return Err(corrupt_err(
                            "sift: a dictionary code is past its dictionary",
                        ));
                    }
                    // SAFETY: `cd < d.n`.
                    unsafe {
                        let o0 = *d.off.add(cd as usize);
                        let o1 = *d.off.add(cd as usize + 1);
                        *p.add((k - k0) as usize) = d.bytes.add(o0 as usize);
                        *len.add((k - k0) as usize) = o1 - o0;
                    }
                }
                // SAFETY: `code` was allocated by `scope_alloc_t`.
                unsafe { scope_free(code.cast()) };
            }
            Ok(())
        }
        SIFT_CENC_STR_VIEW => {
            body_holds(c, view_table(c))?;
            fill_str_range(k0, k1, p, len, |k| view_str(c, k))
        }
        SIFT_CENC_UUID16 | SIFT_CENC_NUM128 | SIFT_CENC_INTERVAL16 => {
            body_holds(c, (k1 as u64) * 16)?;
            for k in k0..k1 {
                // SAFETY: `k1 * 16 <= c.body_len`.
                unsafe {
                    *p.add((k - k0) as usize) = c.body.add((k as usize) * 16);
                    *len.add((k - k0) as usize) = 16;
                }
            }
            Ok(())
        }
        SIFT_CENC_FIXED16 => {
            let m = (k1 - k0).max(1) as usize;
            let vals = scope_alloc(m * 16, false)?.cast::<c_char>();
            if !own.is_null() {
                // SAFETY: `own` is a valid mutable `CStrOwn`.
                unsafe { (*own).a[0] = vals.cast() };
            }
            let tmp = scope_alloc_t::<i64>(m, false)?;
            let mut whole = 0u32;
            let mut lane = match cc_blob_open_impl(c.body, c.body_len, nn as u32, Some(&mut whole))
            {
                Ok(l) => l,
                Err(e) => {
                    // SAFETY: `tmp` was allocated by `scope_alloc_t`.
                    unsafe { scope_free(tmp.cast()) };
                    return Err(e);
                }
            };
            for h in 0..2usize {
                if h == 1 {
                    // SAFETY: `whole <= c.body_len`.
                    lane = match cc_blob_open_impl(
                        unsafe { c.body.add(whole as usize) },
                        c.body_len - whole,
                        nn as u32,
                        None,
                    ) {
                        Ok(l) => l,
                        Err(e) => {
                            // SAFETY: `tmp` was allocated by `scope_alloc_t`.
                            unsafe { scope_free(tmp.cast()) };
                            return Err(e);
                        }
                    };
                }
                // SAFETY: `lane` is valid and `tmp` has `m` slots.
                let rs = unsafe { sift_cc_rs_handle(lane) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let st = unsafe {
                    sift_rs_cc_decode_range(rs, k0 as u32, (k1 - k0) as u32, tmp, &mut eb)
                };
                // SAFETY: `lane` was opened by `cc_blob_open_impl`.
                unsafe { sift_cc_close(lane) };
                if st != SiftStatus::Ok {
                    // SAFETY: `tmp` was allocated by `scope_alloc_t`.
                    unsafe { scope_free(tmp.cast()) };
                    return Err(err_from_buf(st, &eb));
                }
                for k in k0..k1 {
                    let i = (k - k0) as usize;
                    // SAFETY: `vals` has `m * 16` bytes and `tmp` has `m` `i64`s.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            tmp.add(i).cast::<u8>(),
                            vals.add(i * 16 + 8 * h).cast::<u8>(),
                            8,
                        );
                    }
                }
            }
            for k in k0..k1 {
                let i = (k - k0) as usize;
                // SAFETY: `vals` has `m * 16` bytes.
                unsafe {
                    *p.add(i) = vals.add(i * 16).cast_const();
                    *len.add(i) = 16;
                }
            }
            // SAFETY: `tmp` was allocated by `scope_alloc_t`.
            unsafe { scope_free(tmp.cast()) };
            Ok(())
        }
        enc => Err(unsupported_enc(enc)),
    }
}

pub(crate) fn chunk_block_strs_own_impl(
    c: &CChunk,
    offs: &mut *mut u32,
    bytes: &mut *mut c_char,
) -> Result<(), SiftError> {
    if chunk_framed(c) {
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_rs_frames_block_strs` is a pure Rust FFI function.
            unsafe { sift_rs_frames_block_strs(c, offs, bytes, eb) }
        })?;
        return Ok(());
    }
    // SAFETY: `c.ref_` is valid.
    let rf = unsafe { &*c.ref_ };
    let ddict = if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
        part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?)
    } else {
        ptr::null()
    };
    let (o, b, _) = block_strs(c.body, c.body_len, c.nnonnull as u32, ddict)?;
    *offs = o;
    *bytes = b;
    Ok(())
}

pub(crate) fn chunk_fixed16_sel_impl(
    c: &CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), SiftError> {
    let cnt = n.max(0) as usize;
    let vals = scope_alloc(cnt.max(1) * 16, false)?.cast::<c_char>();
    let tmp = scope_alloc_t::<i64>(cnt.max(1), false)?;
    let decode_lane = |body: *const c_char,
                       body_len: u32,
                       whole_out: Option<&mut u32>,
                       lane_off: usize|
     -> Result<(), SiftError> {
        let lane = cc_blob_open_impl(body, body_len, c.nnonnull as u32, whole_out)?;
        let res = crate::guard::host_try(|eb| {
            // SAFETY: `lane` is valid.
            unsafe { sift_rs_cc_decode_sel(sift_cc_rs_handle(lane), idx, cnt as u32, tmp, eb) }
        });
        // SAFETY: `lane` was opened by `cc_blob_open_impl`.
        unsafe { sift_cc_close(lane) };
        res?;
        for k in 0..cnt {
            // SAFETY: `vals` has `cnt * 16` bytes, `tmp` has `cnt` `i64`s.
            unsafe {
                ptr::copy_nonoverlapping(
                    tmp.add(k).cast::<u8>(),
                    vals.add(k * 16 + lane_off).cast::<u8>(),
                    8,
                );
            }
        }
        Ok(())
    };
    let mut whole = 0u32;
    let res: Result<(), SiftError> = (|| {
        decode_lane(c.body, c.body_len, Some(&mut whole), 0)?;
        // SAFETY: `whole <= c.body_len`.
        let body1 = unsafe { c.body.add(whole as usize) };
        decode_lane(body1, c.body_len - whole, None, 8)?;
        for k in 0..cnt {
            // SAFETY: `vals` has `cnt * 16` bytes, `p`/`len` have `cnt` slots.
            unsafe {
                *p.add(k) = vals.add(k * 16).cast_const();
                *len.add(k) = 16;
            }
        }
        Ok(())
    })();
    // SAFETY: `tmp` was allocated by `scope_alloc_t`.
    unsafe { scope_free(tmp.cast()) };
    if res.is_err() {
        // SAFETY: `vals` was allocated by `scope_alloc`.
        unsafe { scope_free(vals.cast()) };
    }
    res
}

pub(crate) fn chunk_str_one_impl(
    c: &CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: `c.ref_` is valid.
    let rf = unsafe { &*c.ref_ };
    let uk = k as u32;
    if c.enc == SIFT_CENC_FIXED16 {
        return chunk_fixed16_sel_impl(c, &uk, 1, p, len);
    }
    if c.enc == SIFT_CENC_DICT_CODE && (rf.enc & SIFT_ENC_PART_DICT) != 0 {
        let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
        let cc = cc_blob_open_impl(c.body, c.body_len, c.nnonnull as u32, None)?;
        let mut code: i64 = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `cc` is valid.
        let st =
            unsafe { sift_rs_cc_decode_sel(sift_cc_rs_handle(cc), &uk, 1, &mut code, &mut eb) };
        // SAFETY: `cc` was opened by `cc_blob_open_impl`.
        unsafe { sift_cc_close(cc) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if (code as u64) >= pd.n as u64 {
            return Err(corrupt_err(
                "sift: a dictionary code is past its dictionary",
            ));
        }
        // SAFETY: `code < pd.n`.
        unsafe {
            let o0 = *pd.off.add(code as usize);
            let o1 = *pd.off.add(code as usize + 1);
            *p = pd.bytes.add(o0 as usize);
            *len = o1 - o0;
        }
        return Ok(());
    }
    chunk_strs_own_impl(c, k, k + 1, p, len, ptr::null_mut())
}
