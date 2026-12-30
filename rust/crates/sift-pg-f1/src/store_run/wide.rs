use crate::abi::ws::{
    SIFT_COL_W128_TEXT, SIFT_NIMG_TEXT_MAX, SiftColVecC, SiftSrcWideC, sift_col_numimg_digits,
    sift_col_numimg_to_text, sift_host_current_mcxt, text_numeric_try, w128_to_decimal,
};
use crate::common::{corrupt_data_err, pg_alloc_aligned as pg_alloc};
use crate::common::{pg_free, pg_realloc};
use crate::table::col::api::SiftColDef;
use core::ffi::{c_char, c_int};
use sift_abi::align::align8;
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_NUMERIC};
use sift_f1_col::wide_num::{
    IMG_DIGITS_MAX, encode_image_numeric_digits, encode_nan_numeric, encode_w128_numeric,
    wide_join, wide_key_hash,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const INTERVAL_BYTES: usize = 16;
fn rows_room(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    unsafe {
        if w.cap >= n {
            return Ok(());
        }
        pg_free(w.codes);
        pg_free(w.isnull);
        w.codes = core::ptr::null_mut();
        w.isnull = core::ptr::null_mut();
        w.cap = 0;
        let new_cap = n.max(1024);
        let cap = new_cap as usize;
        w.codes = pg_alloc(w.cxt, cap * size_of::<u32>(), 8, false)?.cast();
        w.isnull = pg_alloc(w.cxt, cap, 8, false)?.cast();
        w.cap = new_cap;
        Ok(())
    }
}
fn wide_reset(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    unsafe {
        let target = 2u32.saturating_mul(n.max(1));
        let nslot = target
            .checked_next_power_of_two()
            .unwrap_or(u32::MAX)
            .max(64);
        if w.nslot < nslot {
            pg_free(w.slot);
            w.slot = core::ptr::null_mut();
            w.nslot = 0;
            w.slot = pg_alloc(w.cxt, (nslot as usize) * size_of::<u32>(), 8, false)?.cast();
            w.nslot = nslot;
        }
        sift_pg_base::zero::zero_slice(w.slot, w.nslot as usize);
        w.nd = 0;
        w.blen = 0;
        if w.off.is_null() {
            w.dcap = 256;
            let dcap = w.dcap as usize;
            w.off = pg_alloc(w.cxt, (dcap + 1) * size_of::<u32>(), 8, false)?.cast();
            w.key = pg_alloc(w.cxt, dcap * 3 * size_of::<u64>(), 8, false)?.cast();
            w.bcap = 4096;
            w.bytes = pg_alloc(w.cxt, w.bcap, 8, false)?.cast();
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
unsafe fn add_entry(
    w: &mut SiftSrcWideC,
    k: [u64; 3],
    at: u32,
    bytes: *const u8,
    len: usize,
) -> Result<u32, SiftError> {
    unsafe {
        if w.nd == w.dcap {
            let new_dcap = w
                .dcap
                .checked_mul(2)
                .ok_or_else(|| SiftError::oom("wide store directory capacity overflow", ""))?;
            let dcap = new_dcap as usize;
            let off_bytes = dcap
                .checked_add(1)
                .and_then(|n| n.checked_mul(size_of::<u32>()))
                .ok_or_else(|| SiftError::oom("wide store offset buffer overflow", ""))?;
            let key_bytes = dcap
                .checked_mul(3 * size_of::<u64>())
                .ok_or_else(|| SiftError::oom("wide store key buffer overflow", ""))?;
            w.off = pg_realloc(w.off.cast(), off_bytes)?.cast();
            w.key = pg_realloc(w.key.cast(), key_bytes)?.cast();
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
                new_bcap = new_bcap
                    .checked_mul(2)
                    .ok_or_else(|| SiftError::oom("wide store byte capacity overflow", ""))?;
            }
            w.bytes = pg_realloc(w.bytes.cast(), new_bcap)?.cast();
            w.bcap = new_bcap;
        }
        let dst = (w.bytes as *mut u8).add(w.blen);
        if len > 0 {
            sift_pg_base::guard::copy_opt(bytes, dst, len);
        }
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
unsafe fn text_numeric(txt: *const c_char, out: &mut [u8]) -> Result<u32, SiftError> {
    unsafe { text_numeric_try(txt, out.as_mut_ptr()) }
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
            let (mut neg, mut exp10, mut nd) = (false, 0i32, 0u32);
            let mut dig = [0u8; IMG_DIGITS_MAX];
            let kind = sift_col_numimg_digits(
                opt_slice(img_ptr, ilen as usize),
                ilen,
                &mut neg,
                &mut exp10,
                dig.as_mut_ptr(),
                IMG_DIGITS_MAX as u32,
                &mut nd,
            );
            let len =
                encode_image_numeric_digits(kind, neg, exp10, &dig[..nd as usize], dscale, out);
            if len != 0 {
                return Ok(len);
            }
            let tlen =
                sift_col_numimg_to_text(img_ptr, ilen, dscale, w.txt, SIFT_NIMG_TEXT_MAX as u32);
            if tlen == 0 {
                return Err(corrupt_data_err("sift_col: a numeric image is damaged"));
            }
            return text_numeric(w.txt, out);
        }
        let (hi, lo) = (
            opt_slice(lanes[0].i, i + 1)[i],
            opt_slice(lanes[1].i, i + 1)[i],
        );
        let v128 = wide_join(hi, lo);
        let len = encode_w128_numeric(v128, c_int::from(def.scale), out);
        if len != 0 {
            return Ok(len);
        }
        let mut txt: [c_char; SIFT_COL_W128_TEXT] = [0; SIFT_COL_W128_TEXT];
        w128_to_decimal(hi, lo, c_int::from(def.scale), txt.as_mut_ptr());
        text_numeric(txt.as_ptr(), out)
    }
}
pub(crate) unsafe fn srcwide_build_impl(
    w: &mut SiftSrcWideC,
    def: &SiftColDef,
    lanes_ptr: *const SiftColVecC,
    n: u32,
) -> Result<(), SiftError> {
    unsafe {
        let interval = def.col_type == SIFT_COLT_INTERVAL;
        let image = def.store == SIFT_COLS_STR && def.col_type == SIFT_COLT_NUMERIC;
        let opaque = def.store == SIFT_COLS_STR && !image;
        let nlanes = if interval {
            3
        } else if opaque {
            1
        } else {
            2
        };
        let lanes = opt_slice(lanes_ptr, nlanes);
        if w.cxt.is_null() {
            w.cxt = sift_host_current_mcxt();
        }
        if image && w.txt.is_null() {
            w.txt = pg_alloc(w.cxt, SIFT_NIMG_TEXT_MAX, 8, false)?.cast();
        }
        rows_room(w, n)?;
        wide_reset(w, n)?;
        w.n = n;
        w.has_null = false;
        let nu = n as usize;
        let lane0_codes = opt_slice(lanes[0].codes, nu);
        let lane0_i = opt_slice(lanes[0].i, nu);
        let lane1_i = if nlanes > 1 {
            opt_slice(lanes[1].i, nu)
        } else {
            &[]
        };
        let lane2_i = if nlanes > 2 {
            opt_slice(lanes[2].i, nu)
        } else {
            &[]
        };
        let mut scratch = vec![0u8; SIFT_NIMG_TEXT_MAX + 64];
        for i in 0..nu {
            let mut k = [0u64; 3];
            let isnull = crate::common::bit_test(lanes[0].nulls, i as u32);
            let nan = isnull && !opaque && crate::common::bit_test(lanes[0].ovf, i as u32);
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
                        add_entry(w, k, at, (d.bytes as *const u8).add(o0), o1 - o0)?
                    } else if !nan && interval {
                        crate::leaf::pg::col_lanes_interval(
                            lane0_i[i],
                            lane1_i[i],
                            lane2_i[i],
                            scratch.as_mut_ptr().cast(),
                        )?;
                        add_entry(w, k, at, scratch.as_ptr(), INTERVAL_BYTES)?
                    } else {
                        let len = numeric_entry(w, def, lanes, i, nan, &mut scratch)?;
                        add_entry(w, k, at, scratch.as_ptr(), len as usize)?
                    }
                }
            };
            opt_slice_mut(w.codes, nu)[i] = e - 1;
        }
        Ok(())
    }
}
