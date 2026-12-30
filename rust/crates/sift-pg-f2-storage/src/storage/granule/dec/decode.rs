use super::*;
fn fill_str_range(
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    mut get: impl FnMut(u32) -> Result<(*const c_char, u32), SiftError>,
) -> Result<(), SiftError> {
    let n = (k1 - k0).max(0) as usize;
    let ptrs = p.cast::<core::mem::MaybeUninit<*const c_char>>();
    let lens = len.cast::<core::mem::MaybeUninit<u32>>();
    let (ptrs, lens) = unsafe {
        (
            sift_pg_base::guard::opt_slice_mut(ptrs, n),
            sift_pg_base::guard::opt_slice_mut(lens, n),
        )
    };
    for (i, k) in (k0..k1).enumerate() {
        let (sp, sl) = get(k as u32)?;
        ptrs[i].write(sp);
        lens[i].write(sl);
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
    unsafe {
        let nn = c.nnonnull;
        let _ = values_hold(c, k0 as i64, k1 as i64)?;
        let rf = &*c.ref_;
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_STR_PROMO => decode_promoted_strings(c, k0, k1, p, len),
            SIFT_CENC_STR_INLINE => {
                body_holds(c, inline_table(c))?;
                fill_str_range(k0, k1, p, len, |k| inline_str(c, k))
            }
            SIFT_CENC_STR_BLOCK => {
                if chunk_framed(c) {
                    let b_out = own.as_mut().map_or(ptr::null_mut(), |o| o.a.as_mut_ptr());
                    sift_rs_frames_strs(c, k0, k1, p, len, b_out)
                } else {
                    {
                        let ddict = if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
                            part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?)
                        } else {
                            ptr::null()
                        };
                        let (offs, bytes, _) = block_strs(c.body, c.body_len, nn as u32, ddict)?;
                        if let Some(own) = own.as_mut() {
                            own.a[0] = offs.cast();
                            own.a[1] = bytes.cast();
                        }
                        let offsets = sift_pg_base::guard::opt_slice(offs, nn as usize + 1);
                        fill_str_range(k0, k1, p, len, |k| {
                            let i = k as usize;
                            Ok((
                                bytes.add(offsets[i] as usize).cast_const(),
                                offsets[i + 1] - offsets[i],
                            ))
                        })
                    }
                }
            }
            SIFT_CENC_STR_FSST => {
                let b_out = own.as_mut().map_or(ptr::null_mut(), |o| o.a.as_mut_ptr());
                sift_rs_fsst_chunk_range(c, k0, k1, p, len, b_out)
            }
            SIFT_CENC_DICT_CODE => {
                let mut d = granule_dict_zeroed();
                let (mut codes, mut codes_len) = (ptr::null(), 0u32);
                chunk_dict_impl(c, &mut d, &mut codes, &mut codes_len)?;
                if let Some(own) = own.as_mut().filter(|_| !d.part) {
                    own.a[0] = d.off.cast::<c_void>().cast_mut();
                    own.a[1] = d.bytes.cast::<c_void>().cast_mut();
                }
                let offsets = sift_pg_base::guard::opt_slice(d.off, d.n as usize + 1);
                let lookup = |code: u64| {
                    if code >= u64::from(d.n) {
                        return Err(corrupt_err(
                            "sift: a dictionary code is past its dictionary",
                        ));
                    }
                    let i = code as usize;
                    Ok((
                        d.bytes.add(offsets[i] as usize),
                        offsets[i + 1] - offsets[i],
                    ))
                };
                if k0 == 0 && k1 == nn {
                    let cap = cc_cap32(nn as u32);
                    let mut stack_buf = [0u32; 256];
                    let (code, heap_code) = if cap <= stack_buf.len() {
                        (stack_buf.as_mut_ptr(), false)
                    } else {
                        (scope_alloc_t::<u32>(cap, false)?, true)
                    };
                    let result = sift_rs_cc_blob_u32(codes, codes_len, nn as u32, d.n, code)
                        .and_then(|_| {
                            let values = sift_pg_base::guard::opt_slice(code, nn as usize);
                            fill_str_range(k0, k1, p, len, |k| {
                                lookup(u64::from(values[k as usize]))
                            })
                        });
                    if heap_code {
                        scope_free(code);
                    }
                    result
                } else {
                    let n = (k1 - k0) as usize;
                    let code = scope_alloc_t::<i64>(n.max(1), false)?;
                    let result = cc_blob_ints_impl(codes, codes_len, nn as u32, k0, k1, code)
                        .and_then(|_| {
                            let values = sift_pg_base::guard::opt_slice(code, n);
                            fill_str_range(k0, k1, p, len, |k| {
                                lookup(values[k as usize - k0 as usize] as u64)
                            })
                        });
                    scope_free(code);
                    result
                }
            }
            SIFT_CENC_STR_VIEW => {
                body_holds(c, view_table(c))?;
                fill_str_range(k0, k1, p, len, |k| view_str(c, k))
            }
            SIFT_CENC_UUID16 | SIFT_CENC_NUM128 | SIFT_CENC_INTERVAL16 => {
                body_holds(c, (k1 as u64) * 16)?;
                fill_str_range(k0, k1, p, len, |k| Ok((c.body.add(k as usize * 16), 16)))
            }
            SIFT_CENC_FIXED16 => {
                let m = (k1 - k0).max(1) as usize;
                let vals = scope_alloc(m * 16, false)?.cast::<c_char>();
                if let Some(own) = own.as_mut() {
                    own.a[0] = vals.cast();
                }
                let tmp = scope_alloc_t::<i64>(m, false)?;
                let mut whole = 0u32;
                let mut lane =
                    match cc_blob_open_impl(c.body, c.body_len, nn as u32, Some(&mut whole)) {
                        Ok(l) => l,
                        Err(e) => {
                            scope_free(tmp);
                            return Err(e);
                        }
                    };
                for h in 0..2usize {
                    {
                        if h == 1 {
                            lane = match cc_blob_open_impl(
                                c.body.add(whole as usize),
                                c.body_len - whole,
                                nn as u32,
                                None,
                            ) {
                                Ok(l) => l,
                                Err(e) => {
                                    scope_free(tmp);
                                    return Err(e);
                                }
                            };
                        }
                        let rs = sift_cc_rs_handle(lane.cast());
                        let res = sift_rs_cc_decode_range(rs, k0 as u32, (k1 - k0) as u32, tmp);
                        sift_cc_close(lane);
                        if let Err(e) = res {
                            scope_free(tmp);
                            return Err(e);
                        }
                        for k in k0..k1 {
                            let i = (k - k0) as usize;
                            sift_pg_base::guard::copy_opt(
                                tmp.add(i).cast::<u8>(),
                                vals.add(i * 16 + 8 * h).cast::<u8>(),
                                8,
                            );
                        }
                    }
                }
                scope_free(tmp);
                fill_str_range(0, k1 - k0, p, len, |i| {
                    Ok((vals.add(i as usize * 16).cast_const(), 16))
                })
            }
            enc => Err(unsupported_enc(enc)),
        }
    }
}
pub(crate) fn chunk_block_strs_own_impl(
    c: &CChunk,
    offs: &mut *mut u32,
    bytes: &mut *mut c_char,
) -> Result<(), SiftError> {
    unsafe {
        if chunk_framed(c) {
            sift_rs_frames_block_strs(c, offs, bytes)?;
            return Ok(());
        }
        let rf = &*c.ref_;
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
}
pub(crate) fn chunk_fixed16_sel_impl(
    c: &CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let cnt = n.max(0) as usize;
        let vals = scope_alloc(cnt.max(1) * 16, false)?.cast::<c_char>();
        let tmp = scope_alloc_t::<i64>(cnt.max(1), false)?;
        let decode_lane = |body: *const c_char,
                           body_len: u32,
                           whole_out: Option<&mut u32>,
                           lane_off: usize|
         -> Result<(), SiftError> {
            let lane = cc_blob_open_impl(body, body_len, c.nnonnull as u32, whole_out)?;
            let res = sift_rs_cc_decode_sel(sift_cc_rs_handle(lane.cast()), idx, cnt as u32, tmp);
            sift_cc_close(lane);
            res?;
            for k in 0..cnt {
                sift_pg_base::guard::copy_opt(
                    tmp.add(k).cast::<u8>(),
                    vals.add(k * 16 + lane_off).cast::<u8>(),
                    8,
                );
            }
            Ok(())
        };
        let mut whole = 0u32;
        let res: Result<(), SiftError> = (|| {
            decode_lane(c.body, c.body_len, Some(&mut whole), 0)?;
            let body1 = c.body.add(whole as usize);
            decode_lane(body1, c.body_len - whole, None, 8)?;
            fill_str_range(0, cnt as i32, p, len, |i| {
                Ok((vals.add(i as usize * 16).cast_const(), 16))
            })
        })();
        scope_free(tmp);
        if res.is_err() {
            scope_free(vals);
        }
        res
    }
}
pub(crate) fn chunk_str_one_impl(
    c: &CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let (rf, uk) = (&*c.ref_, k as u32);
        if c.enc == SIFT_CENC_FIXED16 {
            return chunk_fixed16_sel_impl(c, &uk, 1, p, len);
        }
        if c.enc == SIFT_CENC_DICT_CODE && (rf.enc & SIFT_ENC_PART_DICT) != 0 {
            {
                let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
                let cc = cc_blob_open_impl(c.body, c.body_len, c.nnonnull as u32, None)?;
                let mut code = 0i64;
                let __r =
                    (|| sift_rs_cc_decode_sel(sift_cc_rs_handle(cc.cast()), &uk, 1, &mut code))();
                sift_cc_close(cc);
                __r?;
                if (code as u64) >= pd.n as u64 {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
                let o0 = *pd.off.add(code as usize);
                let o1 = *pd.off.add(code as usize + 1);
                *p = pd.bytes.add(o0 as usize);
                *len = o1 - o0;
                return Ok(());
            }
        }
        chunk_strs_own_impl(c, k, k + 1, p, len, ptr::null_mut())
    }
}
