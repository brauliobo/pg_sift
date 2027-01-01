use crate::abi::ws::{
    SIFT_COL_W128_TEXT, SIFT_NIMG_TEXT_MAX, SiftColVecC, SiftSrcWideC, sift_col_numimg_to_text, sift_host_current_mcxt,
    text_numeric_try,
};
use crate::common::pg_realloc;
use crate::common::{corrupt_data_err, pg_alloc_aligned as pg_alloc};
use crate::table::col::api::SiftColDef;
use core::ffi::c_int;
use sift_abi::align::align8;
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_NUMERIC};
use sift_f1_col::wide_num::{encode_image_numeric, encode_nan_numeric, encode_w128_numeric, wide_join, wide_key_hash};
use sift_host::SiftError;
use sift_pg_base::guard::free_opt;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mem::alloc_typed_in;
const INTERVAL_BYTES: usize = 16;
fn rows_room(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    unsafe {
        if w.cap >= n {
            return Ok(());
        }
        free_opt(w.codes);
        free_opt(w.isnull);
        w.codes = core::ptr::null_mut();
        w.isnull = core::ptr::null_mut();
        w.cap = 0;
        let new_cap = n.max(1024);
        let cap = new_cap as usize;
        w.codes = alloc_typed_in::<u32>(w.cxt, cap, false)?;
        w.isnull = pg_alloc(w.cxt.as_ref(), cap, 8, false)?.as_mut_ptr().cast();
        w.cap = new_cap;
        Ok(())
    }
}
fn wide_reset(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    unsafe {
        let target = 2u32.saturating_mul(n.max(1));
        let nslot = target.checked_next_power_of_two().unwrap_or(u32::MAX).max(64);
        if w.nslot < nslot {
            free_opt(w.slot);
            w.slot = core::ptr::null_mut();
            w.nslot = 0;
            w.slot = alloc_typed_in::<u32>(w.cxt, nslot as usize, false)?;
            w.nslot = nslot;
        }
        sift_pg_base::zero::zero_slice(w.slot, w.nslot as usize);
        w.nd = 0;
        w.blen = 0;
        if w.off.is_null() {
            w.dcap = 256;
            let dcap = w.dcap as usize;
            w.off = alloc_typed_in::<u32>(w.cxt, dcap + 1, false)?;
            w.key = alloc_typed_in::<u64>(w.cxt, dcap * 3, false)?;
            w.bcap = 4096;
            w.bytes = pg_alloc(w.cxt.as_ref(), w.bcap, 8, false)?.as_mut_ptr().cast();
        }
        *w.off = 0;
        Ok(())
    }
}
fn find_entry(w: &SiftSrcWideC, k: [u64; 3]) -> Result<u32, u32> {
    unsafe {
        let mask = w.nslot - 1;
        let slots = opt_slice(w.slot, w.nslot as usize);
        let keys = opt_slice(w.key, (w.dcap as usize) * 3);
        let mut h = wide_key_hash(k) & mask;
        loop {
            let e = slots[h as usize];
            if e == 0 {
                return Err(h);
            }
            let base = ((e - 1) as usize) * 3;
            if [keys[base], keys[base + 1], keys[base + 2]] == k {
                return Ok(e);
            }
            h = (h + 1) & mask;
        }
    }
}
unsafe fn add_entry(w: &mut SiftSrcWideC, k: [u64; 3], at: u32, bytes: &[u8]) -> Result<u32, SiftError> {
    unsafe {
        let len = bytes.len();
        if w.nd == w.dcap {
            let new_dcap =
                w.dcap.checked_mul(2).ok_or_else(|| SiftError::oom("wide store directory capacity overflow", ""))?;
            let dcap = new_dcap as usize;
            let off_bytes = dcap
                .checked_add(1)
                .and_then(|n| n.checked_mul(size_of::<u32>()))
                .ok_or_else(|| SiftError::oom("wide store offset buffer overflow", ""))?;
            let key_bytes = dcap
                .checked_mul(3 * size_of::<u64>())
                .ok_or_else(|| SiftError::oom("wide store key buffer overflow", ""))?;
            w.off = pg_realloc(
                sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                    w.off.cast::<core::mem::MaybeUninit<u32>>(),
                    w.dcap as usize + 1,
                ))
                .ok_or_else(|| SiftError::invariant("missing wide column allocation"))?,
                off_bytes,
            )?
            .into_raw()
            .cast::<u8>()
            .cast();
            w.key = pg_realloc(
                sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                    w.key.cast::<core::mem::MaybeUninit<u64>>(),
                    3 * w.dcap as usize,
                ))
                .ok_or_else(|| SiftError::invariant("missing wide column allocation"))?,
                key_bytes,
            )?
            .into_raw()
            .cast::<u8>()
            .cast();
            w.dcap = new_dcap;
        }
        let need_bytes = w
            .blen
            .checked_add(len)
            .and_then(|n| n.checked_add(8))
            .ok_or_else(|| SiftError::oom("wide store byte buffer overflow", ""))?;
        if need_bytes > w.bcap {
            let mut new_bcap = w.bcap.max(1);
            while need_bytes > new_bcap {
                new_bcap =
                    new_bcap.checked_mul(2).ok_or_else(|| SiftError::oom("wide store byte capacity overflow", ""))?;
            }
            w.bytes = pg_realloc(
                sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                    w.bytes.cast::<core::mem::MaybeUninit<u8>>(),
                    w.bcap,
                ))
                .ok_or_else(|| SiftError::invariant("missing wide column allocation"))?,
                new_bcap,
            )?
            .into_raw()
            .cast::<u8>()
            .cast();
            w.bcap = new_bcap;
        }
        let dst = (w.bytes as *mut u8).add(w.blen);
        sift_pg_base::guard::write_slice(dst, bytes);
        let pad = (0usize.wrapping_sub(len)) & 7;
        if pad > 0 {
            sift_pg_base::zero::zero_slice(dst.add(len), pad);
        }
        w.blen += align8(len);
        let idx = w.nd as usize;
        let keys = opt_slice_mut(w.key, (w.dcap as usize) * 3);
        keys[idx * 3..idx * 3 + 3].copy_from_slice(&k);
        opt_slice_mut(w.off, w.dcap as usize + 1)[idx + 1] = w.blen as u32;
        w.nd += 1;
        opt_slice_mut(w.slot, w.nslot as usize)[at as usize] = w.nd;
        Ok(w.nd)
    }
}
fn numeric_entry(
    w: &mut SiftSrcWideC,
    def: &SiftColDef,
    lanes: &[SiftColVecC],
    i: usize,
    nan: bool,
    out: &mut [u8],
) -> Result<u32, SiftError> {
    unsafe {
        if nan {
            return Ok(encode_nan_numeric(out));
        }
        if def.store == SIFT_COLS_STR {
            let (img_ptr, ilen, dscale) = {
                let d = &*lanes[0].dict;
                let code = opt_slice(lanes[0].codes, i + 1)[i] as usize;
                let offs = opt_slice(d.off, code + 2);
                let (o0, o1) = (offs[code] as usize, offs[code + 1] as usize);
                let ds = opt_slice(lanes[1].i, i + 1)[i] as i32;
                ((d.bytes as *const u8).add(o0), (o1 - o0) as u32, ds)
            };
            let len = encode_image_numeric(opt_slice(img_ptr, ilen as usize), dscale, out);
            if len != 0 {
                return Ok(len);
            }
            let tlen = sift_col_numimg_to_text(img_ptr, ilen, dscale, w.txt, SIFT_NIMG_TEXT_MAX as u32);
            if tlen == 0 {
                return Err(corrupt_data_err("sift_col: a numeric image is damaged"));
            }
            let txt = opt_slice(w.txt.cast::<u8>(), tlen as usize + 1);
            let txt =
                core::ffi::CStr::from_bytes_until_nul(txt).map_err(|_| corrupt_data_err("a decimal has no end"))?;
            return text_numeric_try(txt, out);
        }
        let (hi, lo) = (opt_slice(lanes[0].i, i + 1)[i], opt_slice(lanes[1].i, i + 1)[i]);
        let v128 = wide_join(hi, lo);
        let len = encode_w128_numeric(v128, c_int::from(def.scale), out);
        if len != 0 {
            return Ok(len);
        }
        let mut txt = [0u8; SIFT_COL_W128_TEXT + 1];
        let v = (i128::from(hi) << 64) | i128::from((lo as u64) ^ (1u64 << 63));
        sift_f1_col::wide_codec::w128_to_decimal(v, c_int::from(def.scale), &mut txt[..SIFT_COL_W128_TEXT]);
        let txt = core::ffi::CStr::from_bytes_until_nul(&txt).map_err(|_| corrupt_data_err("a decimal has no end"))?;
        text_numeric_try(txt, out)
    }
}
pub(crate) unsafe fn srcwide_build_impl(
    w: &mut SiftSrcWideC,
    def: &SiftColDef,
    lanes: &[SiftColVecC],
) -> Result<(), SiftError> {
    unsafe {
        let interval = def.col_type == SIFT_COLT_INTERVAL;
        let image = def.store == SIFT_COLS_STR && def.col_type == SIFT_COLT_NUMERIC;
        let opaque = def.store == SIFT_COLS_STR && !image;
        let n = lanes[0].n;
        if w.cxt.is_null() {
            w.cxt = sift_host_current_mcxt();
        }
        if image && w.txt.is_null() {
            w.txt = pg_alloc(w.cxt.as_ref(), SIFT_NIMG_TEXT_MAX, 8, false)?.as_mut_ptr().cast();
        }
        rows_room(w, n)?;
        wide_reset(w, n)?;
        w.n = n;
        w.has_null = false;
        let nu = n as usize;
        let nulls = opt_slice(lanes[0].nulls, sift_abi::bits::mask_words(nu));
        let overflow = opt_slice(lanes[0].ovf, sift_abi::bits::mask_words(nu));
        let lane0_codes = opt_slice(lanes[0].codes, nu);
        let lane0_i = opt_slice(lanes[0].i, nu);
        let lane1_i = if lanes.len() > 1 { opt_slice(lanes[1].i, nu) } else { &[] };
        let lane2_i = if lanes.len() > 2 { opt_slice(lanes[2].i, nu) } else { &[] };
        let mut scratch = vec![0u8; SIFT_NIMG_TEXT_MAX + 64];
        for i in 0..nu {
            let mut k = [0u64; 3];
            let isnull = crate::common::bit_test(nulls, i as u32);
            let nan = isnull && !opaque && crate::common::bit_test(overflow, i as u32);
            let row_null = isnull && !nan;
            opt_slice_mut(w.isnull, nu)[i] = u8::from(row_null);
            if row_null {
                opt_slice_mut(w.codes, nu)[i] = 0;
                w.has_null = true;
                continue;
            }
            if nan {
                k[2] = 1;
            } else if opaque {
                k[0] = u64::from(lane0_codes[i]);
            } else if image {
                k[0] = u64::from(lane0_codes[i]);
                k[1] = lane1_i[i] as u64;
            } else {
                k[0] = lane0_i[i] as u64;
                k[1] = lane1_i[i] as u64;
                if interval {
                    k[2] = lane2_i[i] as u64;
                }
            }
            let e = match find_entry(w, k) {
                Ok(found) => found,
                Err(at) => {
                    if opaque {
                        let d = &*lanes[0].dict;
                        let code = lane0_codes[i] as usize;
                        let offs = opt_slice(d.off, code + 2);
                        let (o0, o1) = (offs[code] as usize, offs[code + 1] as usize);
                        add_entry(w, k, at, opt_slice(d.bytes.cast::<u8>().add(o0), o1 - o0))?
                    } else if !nan && interval {
                        crate::leaf::pg::col_lanes_interval(
                            lane0_i[i],
                            lane1_i[i],
                            lane2_i[i],
                            scratch.as_mut_ptr().cast(),
                        )?;
                        add_entry(w, k, at, &scratch[..INTERVAL_BYTES])?
                    } else {
                        let len = numeric_entry(w, def, lanes, i, nan, &mut scratch)?;
                        add_entry(w, k, at, &scratch[..len as usize])?
                    }
                }
            };
            opt_slice_mut(w.codes, nu)[i] = e - 1;
        }
        Ok(())
    }
}
