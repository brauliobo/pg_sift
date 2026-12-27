//! Live C-ABI exports for `src/agg/gather.h`, replacing `src/agg/gather.c`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_vec::VEC_WORDS;

use crate::abi::vec::{
    SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_INTERVAL, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW,
    SVEC_UUID,
};
use crate::shared::exec_abi_vec::CSiftVec;

use sift_pg_base::abi::consts::SIFT_GATHER_NONE;

/// Byte width of one element of `SiftVecType` (`sift_gather_width`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_gather_width(t: u32) -> usize {
    match t {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_NUM128 | SVEC_UUID | SVEC_INTERVAL | SVEC_STRVIEW => 16,
        SVEC_NUM256 => 32,
        _ => 8,
    }
}

/// Gathers `n` rows from `src` by `idx` into `out_data` and `out_valid` (`sift_vec_gather`).
///
/// # Safety
/// `out`, `out_valid`, `out_data`, `src`, and `idx` (when `n > 0`) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vec_gather(
    out: *mut CSiftVec,
    out_valid: *mut u64,
    out_data: *mut c_void,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    if out.is_null() || out_valid.is_null() || src.is_null() {
        return;
    }
    // SAFETY: `src` is a valid `CSiftVec` pointer.
    let s = unsafe { &*src };
    let w = sift_gather_width(s.r#type);
    let n_usize = n as usize;
    // SAFETY: `out_valid` has at least `VEC_WORDS` writable `u64`s.
    let valid_out = unsafe { slice::from_raw_parts_mut(out_valid, VEC_WORDS) };
    valid_out[n_usize.div_ceil(64)..].fill(0);

    if n_usize > 0 && !idx.is_null() && !out_data.is_null() {
        // SAFETY: the input indices and output buffers cover n rows of the vector's width.
        unsafe {
            let indices = slice::from_raw_parts(idx, n_usize);
            match w {
                1 => gather::<1>(s, indices, out_data, valid_out),
                4 => gather::<4>(s, indices, out_data, valid_out),
                8 => gather::<8>(s, indices, out_data, valid_out),
                16 => gather::<16>(s, indices, out_data, valid_out),
                _ => gather::<32>(s, indices, out_data, valid_out),
            }
        }
    } else {
        valid_out[..n_usize.div_ceil(64)].fill(0);
    }

    // SAFETY: `out` is a valid writable `CSiftVec`.
    unsafe {
        *out = CSiftVec {
            data: out_data,
            valid: out_valid,
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid: false,
            dense: true,
            r#type: s.r#type,
            scale: s.scale,
            dict: s.dict,
            nan: ptr::null(),
            typid: s.typid,
            typlen: s.typlen,
            typbyval: s.typbyval,
        };
    }
}

unsafe fn gather<const W: usize>(
    s: &CSiftVec,
    indices: &[u32],
    dst: *mut c_void,
    valid: &mut [u64],
) {
    let from = s.data.cast::<[u8; W]>();
    let mut dst = dst.cast::<[u8; W]>();
    for (word, rows) in valid.iter_mut().zip(indices.chunks(64)) {
        let mut bits = 0;
        for (i, &r) in rows.iter().enumerate() {
            // SAFETY: non-sentinel indices address source rows. The output has one lane per index.
            unsafe {
                let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
                let lane = dst.add(i);
                if ok && !from.is_null() {
                    ptr::copy_nonoverlapping(from.add(r as usize), lane, 1);
                } else {
                    lane.write([0; W]);
                }
                bits |= u64::from(ok) << i;
            }
        }
        *word = bits;
        // SAFETY: advance by the number of rows written, at most to the end of the buffer.
        dst = unsafe { dst.add(rows.len()) };
    }
}

/// Gathers NaN bitmap for `n` rows from `src` by `idx` into `out_nan` (`sift_vec_gather_nan`).
///
/// # Safety
/// `out`, `out_nan`, `src`, and `idx` (when `n > 0`) must be valid pointers.
pub unsafe fn sift_vec_gather_nan(
    out: *mut CSiftVec,
    out_nan: *mut u64,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    if out.is_null() || src.is_null() {
        return;
    }
    // SAFETY: `out` and `src` are valid `CSiftVec` pointers.
    let s = unsafe { &*src };
    // SAFETY: `out` is valid and writable.
    let o = unsafe { &mut *out };
    o.nan = ptr::null();
    if s.nan.is_null() || out_nan.is_null() {
        return;
    }
    let n_usize = n as usize;
    // SAFETY: `out_nan` has at least `VEC_WORDS` writable `u64`s.
    let nan_out = unsafe { slice::from_raw_parts_mut(out_nan, VEC_WORDS) };
    nan_out.fill(0);
    if n_usize > 0 && !idx.is_null() {
        // SAFETY: `idx` has at least `n_usize` readable elements.
        let indices = unsafe { slice::from_raw_parts(idx, n_usize) };
        for (i, &src_r) in indices.iter().enumerate() {
            if src_r != SIFT_GATHER_NONE {
                let r = src_r as usize;
                // SAFETY: `s.nan` covers word `r >> 6` for every valid row `r`.
                let bit = (unsafe { *s.nan.add(r >> 6) } >> (r & 63)) & 1;
                nan_out[i >> 6] |= bit << (i & 63);
            }
        }
    }
    o.nan = out_nan;
}
