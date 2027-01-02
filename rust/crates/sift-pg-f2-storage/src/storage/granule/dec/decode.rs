use super::*;
use crate::f2::storage::granule::ScopeSlice;
use crate::guard::opt_slice;
use crate::storage::granule::StringSlots;
use crate::storage::granule::frame::Frames;

fn fill_str_range<'a>(
    k0: c_int,
    k1: c_int,
    mut out: StringSlots<'_>,
    mut get: impl FnMut(u32) -> Result<&'a [u8], SiftError>,
) -> Result<(), SiftError> {
    for (i, k) in (k0..k1).enumerate() {
        out.put(i, get(k as u32)?);
    }
    Ok(())
}
#[inline]
fn chunk_body(c: &CChunk) -> &[u8] {
    crate::f2::storage::granule::chunk_body_bytes(c)
}
pub fn chunk_strs_own_impl(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    out: StringSlots<'_>,
    own: Option<&mut CStrOwn>,
) -> Result<(), SiftError> {
    unsafe {
        let nn = c.nnonnull;
        let _ = values_hold(c, k0 as i64, k1 as i64)?;
        let rf_enc = chunk_ref_enc(c);
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_STR_PROMO => decode_promoted_strings(c, k0, k1, out),
            SIFT_CENC_STR_INLINE => {
                body_holds(c, inline_table(c))?;
                fill_str_range(k0, k1, out, |k| {
                    let s = inline_str(c, k)?;
                    Ok(s)
                })
            }
            SIFT_CENC_STR_BLOCK => {
                if chunk_framed(c) {
                    let bytes = sift_rs_frames_strs(Frames::open(c), k0, k1, out)?.map(|data| data.leak().as_mut_ptr());
                    if let (Some(own), Some(bytes)) = (own, bytes) {
                        own.a[0] = bytes.cast();
                    }
                    Ok(())
                } else {
                    let ddict = if (rf_enc & SIFT_ENC_PART_DICT) != 0 {
                        part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?)
                    } else {
                        None
                    };
                    let body = chunk_body(c);
                    let (strings, _) = block_strs(body, nn as u32, ddict)?;
                    let offsets = strings.offsets.leak();
                    let bytes = strings.bytes.leak();
                    if let Some(own) = own {
                        own.a[0] = offsets.as_mut_ptr().cast();
                        own.a[1] = bytes.as_mut_ptr().cast();
                    }
                    fill_str_range(k0, k1, out, |k| {
                        let i = k as usize;
                        Ok(&bytes[offsets[i] as usize..offsets[i + 1] as usize])
                    })
                }
            }
            SIFT_CENC_STR_FSST => {
                let bytes = sift_rs_fsst_chunk_range(c, k0, k1, out)?;
                if let (Some(own), Some(bytes)) = (own, bytes) {
                    own.a[0] = bytes.as_mut_ptr().cast();
                }
                Ok(())
            }
            SIFT_CENC_DICT_CODE => {
                let mut d = granule_dict_zeroed();
                let codes = chunk_dict_impl(c, &mut d)?;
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
                    Ok(opt_slice(d.bytes.add(offsets[i] as usize).cast(), (offsets[i + 1] - offsets[i]) as usize))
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
                    sift_rs_cc_blob_u32(codes, nn as u32, d.n, code)?;
                    fill_str_range(k0, k1, out, |k| lookup(u64::from(code[k as usize])))
                } else {
                    let mut code = vec![0i64; (k1 - k0) as usize];
                    cc_blob_ints_impl(codes, nn as u32, k0, k1, &mut code)?;
                    fill_str_range(k0, k1, out, |k| lookup(code[k as usize - k0 as usize] as u64))
                }
            }
            SIFT_CENC_STR_VIEW => {
                body_holds(c, view_table(c))?;
                fill_str_range(k0, k1, out, |k| {
                    let s = view_str(c, k)?;
                    Ok(s)
                })
            }
            SIFT_CENC_UUID16 | SIFT_CENC_NUM128 | SIFT_CENC_INTERVAL16 => {
                body_holds(c, (k1 as u64) * 16)?;
                let body = crate::f2::storage::granule::chunk_body_bytes(c);
                fill_str_range(k0, k1, out, |k| Ok(&body[k as usize * 16..][..16]))
            }
            SIFT_CENC_FIXED16 => {
                let m = (k1 - k0).max(1) as usize;
                let vals = scope_alloc(m * 16, false)?.leak().as_mut_ptr().cast::<c_char>();
                if let Some(own) = own {
                    own.a[0] = vals.cast();
                }
                let mut tmp = vec![0i64; m];
                let body = chunk_body(c);
                for (h, lane) in fixed_lanes(body, nn as u32)?.iter().enumerate() {
                    lane.decode_range(k0 as u32, &mut tmp[..(k1 - k0) as usize])?;
                    for (i, &val) in tmp.iter().enumerate().take((k1 - k0) as usize) {
                        sift_pg_base::guard::opt_slice_mut(vals.add(i * 16 + 8 * h).cast::<u8>(), 8)
                            .copy_from_slice(&val.to_ne_bytes());
                    }
                }
                fill_str_range(0, k1 - k0, out, |i| Ok(opt_slice(vals.add(i as usize * 16).cast(), 16)))
            }
            enc => Err(unsupported_enc(enc)),
        }
    }
}
pub(crate) fn chunk_block_strs_own_impl(c: &CChunk) -> Result<(ScopeSlice<u32>, ScopeSlice<u8>), SiftError> {
    {
        if chunk_framed(c) {
            return sift_rs_frames_block_strs(Frames::open(c));
        }
        let ddict = if (chunk_ref_enc(c) & SIFT_ENC_PART_DICT) != 0 {
            part_dict_zstd(part_dict(c, SIFT_DICT_KIND_ZSTD as i32)?)
        } else {
            None
        };
        let (strings, _) = block_strs(chunk_body(c), c.nnonnull as u32, ddict)?;
        Ok((strings.offsets, strings.bytes))
    }
}
pub(crate) fn chunk_fixed16_sel_impl(c: &CChunk, idx: &[u32], out: StringSlots<'_>) -> Result<(), SiftError> {
    unsafe {
        let cnt = idx.len();
        let vals = scope_alloc(cnt.max(1) * 16, false)?.leak().as_mut_ptr().cast::<c_char>();
        let mut tmp = vec![0i64; cnt.max(1)];
        let body = chunk_body(c);
        let res: Result<(), SiftError> = (|| {
            for (h, lane) in fixed_lanes(body, c.nnonnull as u32)?.iter().enumerate() {
                lane.decode_sel(idx, &mut tmp[..cnt])?;
                for (k, &val) in tmp.iter().enumerate().take(cnt) {
                    sift_pg_base::guard::opt_slice_mut(vals.add(k * 16 + h * 8).cast::<u8>(), 8)
                        .copy_from_slice(&val.to_ne_bytes());
                }
            }
            fill_str_range(0, cnt as i32, out, |i| Ok(opt_slice(vals.add(i as usize * 16).cast(), 16)))
        })();
        if res.is_err() {
            scope_free(vals.cast());
        }
        res
    }
}
pub(crate) fn chunk_str_one_impl(c: &CChunk, k: c_int, mut out: StringSlots<'_>) -> Result<(), SiftError> {
    unsafe {
        let uk = k as u32;
        if c.enc == SIFT_CENC_FIXED16 {
            return chunk_fixed16_sel_impl(c, &[uk], out);
        }
        if c.enc == SIFT_CENC_DICT_CODE && (chunk_ref_enc(c) & SIFT_ENC_PART_DICT) != 0 {
            let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
            let body = chunk_body(c);
            let code = cc_blob_open_stack(body, c.nnonnull as u32)?.get(uk)?;
            if (code as u64) >= pd.n as u64 {
                return Err(corrupt_err("sift: a dictionary code is past its dictionary"));
            }
            let o0 = *pd.off.add(code as usize);
            let o1 = *pd.off.add(code as usize + 1);
            out.put(0, opt_slice(pd.bytes.add(o0 as usize).cast(), (o1 - o0) as usize));
            return Ok(());
        }
        chunk_strs_own_impl(c, k, k + 1, out, None)
    }
}
