use super::*;
use crate::storage::granule::frame::Frames;
use core::mem::MaybeUninit;
fn fill_str_range(
    k0: c_int,
    k1: c_int,
    ptrs: &mut [MaybeUninit<*const c_char>],
    lens: &mut [MaybeUninit<u32>],
    mut get: impl FnMut(u32) -> Result<(*const c_char, u32), SiftError>,
) -> Result<(), SiftError> {
    for (i, k) in (k0..k1).enumerate() {
        let (sp, sl) = get(k as u32)?;
        ptrs[i].write(sp);
        lens[i].write(sl);
    }
    Ok(())
}
#[inline]
unsafe fn chunk_body(c: &CChunk) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(c.body.cast::<u8>(), c.body_len as usize) }
}
pub(crate) fn chunk_strs_own_impl(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    ptrs: &mut [MaybeUninit<*const c_char>],
    lens: &mut [MaybeUninit<u32>],
    own: Option<&mut CStrOwn>,
) -> Result<(), SiftError> {
    let p = ptrs.as_mut_ptr().cast::<*const c_char>();
    let len = lens.as_mut_ptr().cast::<u32>();
    unsafe {
        let nn = c.nnonnull;
        let _ = values_hold(c, k0 as i64, k1 as i64)?;
        let rf = &*c.ref_;
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_STR_PROMO => decode_promoted_strings(c, k0, k1, p, len),
            SIFT_CENC_STR_INLINE => {
                body_holds(c, inline_table(c))?;
                fill_str_range(k0, k1, ptrs, lens, |k| {
                    let s = inline_str(c, k)?;
                    Ok((s.as_ptr().cast(), s.len() as u32))
                })
            }
            SIFT_CENC_STR_BLOCK => {
                if chunk_framed(c) {
                    let b_out = own.map_or(ptr::null_mut(), |o| o.a.as_mut_ptr());
                    sift_rs_frames_strs(Frames::open(c), k0, k1, p, len, b_out)
                } else {
                    let ddict = if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
                        part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?).as_ref()
                    } else {
                        None
                    };
                    let body = chunk_body(c);
                    let (offs, bytes, _) = block_strs(body, nn as u32, ddict)?;
                    if let Some(own) = own {
                        own.a[0] = offs.cast();
                        own.a[1] = bytes.cast();
                    }
                    let offsets = sift_pg_base::guard::opt_slice(offs, nn as usize + 1);
                    fill_str_range(k0, k1, ptrs, lens, |k| {
                        let i = k as usize;
                        Ok((bytes.add(offsets[i] as usize).cast_const(), offsets[i + 1] - offsets[i]))
                    })
                }
            }
            SIFT_CENC_STR_FSST => {
                let b_out = own.map_or(ptr::null_mut(), |o| o.a.as_mut_ptr());
                sift_rs_fsst_chunk_range(c, k0, k1, p, len, b_out)
            }
            SIFT_CENC_DICT_CODE => {
                let mut d = granule_dict_zeroed();
                let (mut codes, mut codes_len) = (ptr::null(), 0u32);
                chunk_dict_impl(c, &mut d, &mut codes, &mut codes_len)?;
                if let Some(own) = own.filter(|_| !d.part) {
                    own.a[0] = d.off.cast::<c_void>().cast_mut();
                    own.a[1] = d.bytes.cast::<c_void>().cast_mut();
                }
                let offsets = sift_pg_base::guard::opt_slice(d.off, d.n as usize + 1);
                let lookup = |code: u64| {
                    if code >= u64::from(d.n) {
                        return Err(corrupt_err("sift: a dictionary code is past its dictionary"));
                    }
                    let i = code as usize;
                    Ok((d.bytes.add(offsets[i] as usize), offsets[i + 1] - offsets[i]))
                };
                if k0 == 0 && k1 == nn {
                    let cap = cc_cap32(nn as u32);
                    let mut stack_buf = [0u32; 256];
                    let mut heap_buf = Vec::new();
                    let code: &mut [u32] = if cap <= stack_buf.len() {
                        &mut stack_buf[..cap]
                    } else {
                        heap_buf.resize(cap, 0);
                        &mut heap_buf
                    };
                    sift_rs_cc_blob_u32(
                        sift_pg_base::guard::opt_slice(codes.cast::<u8>(), codes_len as usize),
                        nn as u32,
                        d.n,
                        code,
                    )?;
                    fill_str_range(k0, k1, ptrs, lens, |k| lookup(u64::from(code[k as usize])))
                } else {
                    let mut code = vec![0i64; (k1 - k0) as usize];
                    let raw = sift_pg_base::guard::opt_slice(codes.cast::<u8>(), codes_len as usize);
                    cc_blob_ints_impl(raw, nn as u32, k0, k1, &mut code)?;
                    fill_str_range(k0, k1, ptrs, lens, |k| lookup(code[k as usize - k0 as usize] as u64))
                }
            }
            SIFT_CENC_STR_VIEW => {
                body_holds(c, view_table(c))?;
                fill_str_range(k0, k1, ptrs, lens, |k| {
                    let s = view_str(c, k)?;
                    Ok((s.as_ptr().cast(), s.len() as u32))
                })
            }
            SIFT_CENC_UUID16 | SIFT_CENC_NUM128 | SIFT_CENC_INTERVAL16 => {
                body_holds(c, (k1 as u64) * 16)?;
                fill_str_range(k0, k1, ptrs, lens, |k| Ok((c.body.add(k as usize * 16), 16)))
            }
            SIFT_CENC_FIXED16 => {
                let m = (k1 - k0).max(1) as usize;
                let vals = scope_alloc(m * 16, false)?.cast::<c_char>();
                if let Some(own) = own {
                    own.a[0] = vals.cast();
                }
                let mut tmp = vec![0i64; m];
                let body = chunk_body(c);
                let mut whole = 0u32;
                let mut lane = cc_blob_open_impl(body, nn as u32, Some(&mut whole))?;
                for h in 0..2usize {
                    if h == 1 {
                        lane = cc_blob_open_impl(&body[whole as usize..], nn as u32, None)?;
                    }
                    let rs = (crate::host::bindings().runtime.sift_cc_rs_handle)(lane.cast());
                    let res = sift_rs_cc_decode_range(rs, k0 as u32, (k1 - k0) as u32, tmp.as_mut_ptr());
                    (crate::host::bindings().runtime.sift_cc_close)(lane);
                    res?;
                    for (i, &val) in tmp.iter().enumerate().take((k1 - k0) as usize) {
                        sift_pg_base::guard::opt_slice_mut(vals.add(i * 16 + 8 * h).cast::<u8>(), 8)
                            .copy_from_slice(&val.to_ne_bytes());
                    }
                }
                fill_str_range(0, k1 - k0, ptrs, lens, |i| Ok((vals.add(i as usize * 16).cast_const(), 16)))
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
            sift_rs_frames_block_strs(Frames::open(c), offs, bytes)?;
            return Ok(());
        }
        let rf = &*c.ref_;
        let ddict = if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
            part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?).as_ref()
        } else {
            None
        };
        let body = chunk_body(c);
        let (o, b, _) = block_strs(body, c.nnonnull as u32, ddict)?;
        *offs = o;
        *bytes = b;
        Ok(())
    }
}
pub(crate) fn chunk_fixed16_sel_impl(
    c: &CChunk,
    idx: &[u32],
    ptrs: &mut [MaybeUninit<*const c_char>],
    lens: &mut [MaybeUninit<u32>],
) -> Result<(), SiftError> {
    unsafe {
        let cnt = idx.len();
        let vals = scope_alloc(cnt.max(1) * 16, false)?.cast::<c_char>();
        let mut tmp = vec![0i64; cnt.max(1)];
        let mut decode_lane = |body: &[u8], whole_out: Option<&mut u32>, lane_off: usize| -> Result<(), SiftError> {
            let lane = cc_blob_open_impl(body, c.nnonnull as u32, whole_out)?;
            let res = sift_rs_cc_decode_sel(
                (crate::host::bindings().runtime.sift_cc_rs_handle)(lane.cast()),
                idx.as_ptr(),
                cnt as u32,
                tmp.as_mut_ptr(),
            );
            (crate::host::bindings().runtime.sift_cc_close)(lane);
            res?;
            for (k, &val) in tmp.iter().enumerate().take(cnt) {
                sift_pg_base::guard::opt_slice_mut(vals.add(k * 16 + lane_off).cast::<u8>(), 8)
                    .copy_from_slice(&val.to_ne_bytes());
            }
            Ok(())
        };
        let body = chunk_body(c);
        let mut whole = 0u32;
        let res: Result<(), SiftError> = (|| {
            decode_lane(body, Some(&mut whole), 0)?;
            decode_lane(&body[whole as usize..], None, 8)?;
            fill_str_range(0, cnt as i32, ptrs, lens, |i| Ok((vals.add(i as usize * 16).cast_const(), 16)))
        })();
        if res.is_err() {
            scope_free(vals);
        }
        res
    }
}
pub(crate) fn chunk_str_one_impl(
    c: &CChunk,
    k: c_int,
    p: &mut MaybeUninit<*const c_char>,
    len: &mut MaybeUninit<u32>,
) -> Result<(), SiftError> {
    unsafe {
        let (rf, uk) = (&*c.ref_, k as u32);
        if c.enc == SIFT_CENC_FIXED16 {
            return chunk_fixed16_sel_impl(c, &[uk], core::slice::from_mut(p), core::slice::from_mut(len));
        }
        if c.enc == SIFT_CENC_DICT_CODE && (rf.enc & SIFT_ENC_PART_DICT) != 0 {
            let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
            let body = chunk_body(c);
            let cc = cc_blob_open_impl(body, c.nnonnull as u32, None)?;
            let mut code = 0i64;
            let __r = (|| {
                sift_rs_cc_decode_sel((crate::host::bindings().runtime.sift_cc_rs_handle)(cc.cast()), &uk, 1, &mut code)
            })();
            (crate::host::bindings().runtime.sift_cc_close)(cc);
            __r?;
            if (code as u64) >= pd.n as u64 {
                return Err(corrupt_err("sift: a dictionary code is past its dictionary"));
            }
            let o0 = *pd.off.add(code as usize);
            let o1 = *pd.off.add(code as usize + 1);
            p.write(pd.bytes.add(o0 as usize));
            len.write(o1 - o0);
            return Ok(());
        }
        chunk_strs_own_impl(c, k, k + 1, core::slice::from_mut(p), core::slice::from_mut(len), None)
    }
}
