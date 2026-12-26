//! Live C-ABI cutover for `src/col/f1/src_wide.c`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;
use sift_abi::align::align8;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_INTERVAL;
use sift_abi::col::SIFT_COLT_NUMERIC;

use sift_f1_col::wide_num::{
    IMG_DIGITS_MAX, encode_image_numeric_digits, encode_nan_numeric, encode_w128_numeric,
    wide_join, wide_key_hash,
};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::f1::abi::ws::{
    SIFT_COL_W128_TEXT, SIFT_NIMG_TEXT_MAX, SiftColVecC, SiftSrcWideC, r3_a_lanes_interval_try,
    r3_a_numimg_digits, r3_a_numimg_to_text, r3_a_text_numeric_try, r3_a_w128_to_decimal,
    sift_host_current_mcxt,
};
use crate::f1::common::corrupt_data_err;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::common::pg_realloc;

const INTERVAL_BYTES: usize = 16;

unsafe fn rows_room(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    if w.cap >= n {
        return Ok(());
    }
    // SAFETY: `w.codes` and `w.isnull` are either null or valid PG allocations.
    unsafe {
        pg_free(w.codes.cast());
        pg_free(w.isnull.cast());
    }
    w.cap = n.max(1024);
    let cap = w.cap as usize;
    // SAFETY: `w.cxt` is a valid PG MemoryContext.
    w.codes = unsafe { pg_alloc(w.cxt, cap * size_of::<u32>(), 8, false)? }.cast();
    // SAFETY: `w.cxt` is a valid PG MemoryContext.
    w.isnull = unsafe { pg_alloc(w.cxt, cap, 8, false)? }.cast();
    Ok(())
}

unsafe fn wide_reset(w: &mut SiftSrcWideC, n: u32) -> Result<(), SiftError> {
    let mut nslot: u32 = 64;
    let target = 2u32.saturating_mul(n.max(1));
    while nslot < target {
        nslot = nslot.saturating_mul(2);
    }
    if w.nslot < nslot {
        // SAFETY: `w.slot` is null or a valid PG allocation.
        unsafe { pg_free(w.slot.cast()) };
        w.nslot = nslot;
        // SAFETY: `w.cxt` is a valid PG MemoryContext.
        w.slot =
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { pg_alloc(w.cxt, (nslot as usize) * size_of::<u32>(), 8, false)? }.cast();
    }
    // SAFETY: `w.slot` holds `w.nslot` `u32` entries.
    unsafe { ptr::write_bytes(w.slot, 0, w.nslot as usize) };
    w.nd = 0;
    w.blen = 0;
    if w.off.is_null() {
        w.dcap = 256;
        let dcap = w.dcap as usize;
        // SAFETY: `w.cxt` is a valid PG MemoryContext.
        w.off = unsafe { pg_alloc(w.cxt, (dcap + 1) * size_of::<u32>(), 8, false)? }.cast();
        // SAFETY: `w.cxt` is a valid PG MemoryContext.
        w.key = unsafe { pg_alloc(w.cxt, dcap * 3 * size_of::<u64>(), 8, false)? }.cast();
        w.bcap = 4096;
        // SAFETY: `w.cxt` is a valid PG MemoryContext.
        w.bytes = unsafe { pg_alloc(w.cxt, w.bcap, 8, false)? }.cast();
    }
    // SAFETY: `w.off` is non-null with capacity `dcap + 1 >= 1`.
    unsafe { *w.off = 0 };
    Ok(())
}

unsafe fn find_entry(w: &SiftSrcWideC, k: [u64; 3]) -> Result<u32, u32> {
    let mask = w.nslot - 1;
    let mut h = wide_key_hash(k) & mask;
    loop {
        // SAFETY: `h < w.nslot` and `w.slot` has `w.nslot` entries.
        let e = unsafe { *w.slot.add(h as usize) };
        if e == 0 {
            return Err(h);
        }
        // SAFETY: `e - 1 < w.nd <= w.dcap` and `w.key` holds `3 * dcap` u64 words.
        let kp = unsafe { w.key.add(((e - 1) as usize) * 3) };
        // SAFETY: `kp` points to 3 valid `u64` words.
        let cur = unsafe { [*kp, *kp.add(1), *kp.add(2)] };
        if cur == k {
            return Ok(e);
        }
        h = (h + 1) & mask;
    }
}

unsafe fn add_entry(
    w: &mut SiftSrcWideC,
    k: [u64; 3],
    at: u32,
    bytes: *const u8,
    len: usize,
) -> Result<u32, SiftError> {
    if w.nd == w.dcap {
        w.dcap *= 2;
        let dcap = w.dcap as usize;
        // SAFETY: `w.off` and `w.key` are valid PG allocations.
        w.off = unsafe { pg_realloc(w.off.cast(), (dcap + 1) * size_of::<u32>())? }.cast();
        // SAFETY: `w.key` is a valid PG allocation.
        w.key = unsafe { pg_realloc(w.key.cast(), dcap * 3 * size_of::<u64>())? }.cast();
    }
    if w.blen + len + 8 > w.bcap {
        while w.blen + len + 8 > w.bcap {
            w.bcap *= 2;
        }
        // SAFETY: `w.bytes` is a valid PG allocation.
        w.bytes = unsafe { pg_realloc(w.bytes.cast(), w.bcap)? }.cast();
    }
    // SAFETY: `w.blen + typealign8(len) <= w.bcap`.
    unsafe {
        let dst = (w.bytes as *mut u8).add(w.blen);
        if len > 0 {
            ptr::copy_nonoverlapping(bytes, dst, len);
        }
        let pad = (0usize.wrapping_sub(len)) & 7;
        if pad > 0 {
            ptr::write_bytes(dst.add(len), 0, pad);
        }
    }
    w.blen += align8(len);
    let idx = w.nd as usize;
    // SAFETY: `idx < w.dcap` so `w.key[idx*3..idx*3+3]` and `w.off[idx+1]` are valid.
    unsafe {
        let kp = w.key.add(idx * 3);
        *kp = k[0];
        *kp.add(1) = k[1];
        *kp.add(2) = k[2];
        *w.off.add(idx + 1) = w.blen as u32;
        w.nd += 1;
        *w.slot.add(at as usize) = w.nd;
    }
    Ok(w.nd)
}

unsafe fn text_numeric(txt: *const c_char, out: &mut [u8]) -> Result<u32, SiftError> {
    let mut len: u32 = 0;
    // SAFETY: `txt` is NUL-terminated; `out` has capacity `SIFT_NIMG_TEXT_MAX + 64`.
    host_try(|eb| unsafe { r3_a_text_numeric_try(txt, out.as_mut_ptr(), &mut len, eb) })?;
    Ok(len)
}

unsafe fn numeric_entry(
    w: &mut SiftSrcWideC,
    def: &SiftColDef,
    lanes: &[SiftColVecC],
    i: usize,
    nan: bool,
    out: &mut [u8],
) -> Result<u32, SiftError> {
    if nan {
        return Ok(encode_nan_numeric(out));
    }
    if def.store == SIFT_COLS_STR {
        // SAFETY: `lanes[0].dict` and `lanes[0].codes` are valid for row `i`.
        let (img_ptr, ilen, dscale) = unsafe {
            let d = &*lanes[0].dict;
            let code = *lanes[0].codes.add(i) as usize;
            let o0 = *d.off.add(code) as usize;
            let o1 = *d.off.add(code + 1) as usize;
            let ds = *lanes[1].i.add(i) as i32;
            ((d.bytes as *const u8).add(o0), (o1 - o0) as u32, ds)
        };
        let mut neg = false;
        let mut exp10: i32 = 0;
        let mut nd: u32 = 0;
        let mut dig = [0u8; IMG_DIGITS_MAX];
        // SAFETY: `img_ptr` has `ilen` bytes; `dig` has `IMG_DIGITS_MAX` capacity.
        let kind = unsafe {
            r3_a_numimg_digits(
                img_ptr,
                ilen,
                &mut neg,
                &mut exp10,
                dig.as_mut_ptr(),
                IMG_DIGITS_MAX as u32,
                &mut nd,
            )
        };
        let len = encode_image_numeric_digits(kind, neg, exp10, &dig[..nd as usize], dscale, out);
        if len != 0 {
            return Ok(len);
        }
        // SAFETY: `w.txt` was allocated with `SIFT_NIMG_TEXT_MAX` bytes.
        let tlen = unsafe { r3_a_numimg_to_text(img_ptr, ilen, dscale, w.txt, SIFT_NIMG_TEXT_MAX) };
        if tlen == 0 {
            return Err(corrupt_data_err("sift_col: a numeric image is damaged"));
        }
        // SAFETY: `w.txt` is NUL-terminated by `sift_col_numimg_to_text`.
        return unsafe { text_numeric(w.txt, out) };
    }
    // SAFETY: `lanes[0].i` and `lanes[1].i` are valid for row `i`.
    let (hi, lo) = unsafe { (*lanes[0].i.add(i), *lanes[1].i.add(i)) };
    let v128 = wide_join(hi, lo);
    let len = encode_w128_numeric(v128, c_int::from(def.scale), out);
    if len != 0 {
        return Ok(len);
    }
    let mut txt: [c_char; SIFT_COL_W128_TEXT] = [0; SIFT_COL_W128_TEXT];
    // SAFETY: `txt` holds `SIFT_COL_W128_TEXT` bytes.
    unsafe { r3_a_w128_to_decimal(hi, lo, c_int::from(def.scale), txt.as_mut_ptr()) };
    // SAFETY: `txt` is NUL-terminated.
    unsafe { text_numeric(txt.as_ptr(), out) }
}

pub(crate) unsafe fn srcwide_build_impl(
    w: &mut SiftSrcWideC,
    def: &SiftColDef,
    lanes_ptr: *const SiftColVecC,
    n: u32,
) -> Result<(), SiftError> {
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
    // SAFETY: caller supplies at least `nlanes` `SiftColVecC` entries.
    let lanes = unsafe { slice::from_raw_parts(lanes_ptr, nlanes) };

    if w.cxt.is_null() {
        // SAFETY: infallible query of `CurrentMemoryContext`.
        w.cxt = unsafe { sift_host_current_mcxt() };
    }
    if image && w.txt.is_null() {
        // SAFETY: `w.cxt` is valid.
        w.txt = unsafe { pg_alloc(w.cxt, SIFT_NIMG_TEXT_MAX, 8, false)? }.cast();
    }
    // SAFETY: `w.cxt` is valid.
    unsafe {
        rows_room(w, n)?;
        wide_reset(w, n)?;
    }
    w.n = n;
    w.has_null = false;

    let mut scratch = vec![0u8; SIFT_NIMG_TEXT_MAX + 64];

    for i in 0..(n as usize) {
        let mut k = [0u64; 3];
        // SAFETY: `lanes[0].nulls` and `lanes[0].ovf` are null or valid bitmaps for `n` rows.
        let isnull = unsafe {
            !lanes[0].nulls.is_null() && (((*lanes[0].nulls.add(i >> 6)) >> (i & 63)) & 1) != 0
        };
        // SAFETY: `lanes[0].ovf` is null or valid bitmap for `n` rows.
        let nan = isnull
            && !opaque
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            && unsafe {
                !lanes[0].ovf.is_null() && (((*lanes[0].ovf.add(i >> 6)) >> (i & 63)) & 1) != 0
            };
        let row_null = isnull && !nan;
        // SAFETY: `w.isnull` and `w.codes` have capacity >= `n`.
        unsafe { *w.isnull.add(i) = u8::from(row_null) };
        if row_null {
            // SAFETY: `i < n <= w.cap`.
            unsafe { *w.codes.add(i) = 0 };
            w.has_null = true;
            continue;
        }
        if nan {
            k[2] = 1;
        } else if opaque {
            // SAFETY: `lanes[0].codes` has `n` entries.
            k[0] = u64::from(unsafe { *lanes[0].codes.add(i) });
        } else if image {
            // SAFETY: `lanes[0].codes` and `lanes[1].i` have `n` entries.
            unsafe {
                k[0] = u64::from(*lanes[0].codes.add(i));
                k[1] = *lanes[1].i.add(i) as u64;
            }
        } else {
            // SAFETY: `lanes[0..nlanes].i` have `n` entries.
            unsafe {
                k[0] = *lanes[0].i.add(i) as u64;
                k[1] = *lanes[1].i.add(i) as u64;
                if interval {
                    k[2] = *lanes[2].i.add(i) as u64;
                }
            }
        }
        // SAFETY: hash table is initialized with power-of-two `nslot`.
        let e = match unsafe { find_entry(w, k) } {
            Ok(found) => found,
            Err(at) => {
                if opaque {
                    // SAFETY: `lanes[0].dict` and `lanes[0].codes[i]` are valid.
                    let (sptr, slen) = unsafe {
                        let d = &*lanes[0].dict;
                        let code = *lanes[0].codes.add(i) as usize;
                        let o0 = *d.off.add(code) as usize;
                        let o1 = *d.off.add(code + 1) as usize;
                        ((d.bytes as *const u8).add(o0), o1 - o0)
                    };
                    // SAFETY: `sptr` is valid for `slen` bytes.
                    unsafe { add_entry(w, k, at, sptr, slen)? }
                } else if !nan && interval {
                    // SAFETY: `lanes[0..3].i` have `n` entries; `scratch` >= 16 bytes.
                    host_try(|eb| unsafe {
                        r3_a_lanes_interval_try(
                            *lanes[0].i.add(i),
                            *lanes[1].i.add(i),
                            *lanes[2].i.add(i),
                            scratch.as_mut_ptr(),
                            eb,
                        )
                    })?;
                    // SAFETY: `scratch` holds 16-byte `Interval`.
                    unsafe { add_entry(w, k, at, scratch.as_ptr(), INTERVAL_BYTES)? }
                } else {
                    // SAFETY: `lanes` and `scratch` are valid.
                    let len = unsafe { numeric_entry(w, def, lanes, i, nan, &mut scratch)? };
                    // SAFETY: `scratch` holds `len` bytes.
                    unsafe { add_entry(w, k, at, scratch.as_ptr(), len as usize)? }
                }
            }
        };
        // SAFETY: `i < n <= w.cap`.
        unsafe { *w.codes.add(i) = e - 1 };
    }
    Ok(())
}
