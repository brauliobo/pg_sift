//! Thin C-ABI shim for derived string/extract expressions (`src/agg/expr/str.h`),
//! backed by safe `sift_agg_vexpr::{str_ops, ext_ops}`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::ext_ops::{
    check_affine_range, eval_derive_extract, fold_ascii_upper_in_place, fold_ascii_upper_into,
    prepare_strlen_valid, set_valid_bit,
};
use sift_agg_vexpr::{url_host, utf8_char_len};
use sift_vec::{STRVIEW_INLINE_MAX, VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};

use crate::guard::{opt_slice, opt_slice_mut};

use crate::agg::exec::abi::vec::{
    CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_I64, SVEC_STRVIEW, host_alloc_in,
};

use crate::agg::exec::consts::SIFT_AGG_ELSE_BYTES;
use crate::agg::exec::consts::SIFT_AGG_MAX_CASE;

use crate::agg::exec::consts::SVD_STRLEN;
use crate::agg::exec::consts::SVD_URL_HOST;
const SVD_EXTRACT: u32 = 3;
use crate::agg::exec::consts::SVD_CASE_STR;

/// C-ABI mirror of `SiftAggCol` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCol {
    pub attno: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub src: u32,
    pub dim: c_int,
    pub slot: c_int,
    pub derive: c_int,
    pub collid: u32,
}

/// C-ABI mirror of `SiftAggDerive` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDerive {
    pub kind: u32,
    pub src: CSiftAggCol,
    pub aux: i64,
    pub ncond: c_int,
    pub cond: [CSiftAggCol; SIFT_AGG_MAX_CASE],
    pub cval: [i64; SIFT_AGG_MAX_CASE],
    pub else_len: c_int,
    pub else_bytes: [u8; SIFT_AGG_ELSE_BYTES],
    pub utf8: bool,
}

/// C-ABI mirror of `SiftVxOut` in `src/agg/expr/str.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVxOut {
    pub vec: CSiftVec,
    pub data: *mut c_void,
    pub valid: [u64; VEC_WORDS],
    pub nan: [u64; VEC_WORDS],
}

/// No-op CPU dispatch init (Rust dispatches via `sift_simd::cpu_state()`).
#[cfg(feature = "host-pg")]
pub(crate) fn sift_vx_str_init() {}

/// Counts UTF-8 characters (non-continuation bytes) in `p[0..len]`.
///
/// # Safety
/// When `len > 0`, `p` must be valid for `len` readable bytes.
pub unsafe extern "C" fn sift_vx_utf8_len(p: *const u8, len: u32) -> u32 {
    // SAFETY: caller guarantees `p` covers `len` readable bytes when non-null.
    utf8_char_len(unsafe { opt_slice(p, len as usize) }) as u32
}

/// Folds ASCII `'a'..='z'` to `'A'..='Z'` from `src[0..len]` to `dst[0..len]`.
///
/// # Safety
/// `src` and `dst` must be valid for `len` bytes (aliasing allowed when `src == dst`).
pub unsafe extern "C" fn sift_vx_fold_ascii_upper(src: *const u8, dst: *mut u8, len: usize) {
    if len == 0 || src.is_null() || dst.is_null() {
        return;
    }
    if src == dst.cast_const() {
        // SAFETY: `dst` covers `len` writable bytes.
        fold_ascii_upper_in_place(unsafe { opt_slice_mut(dst, len) });
    } else {
        // SAFETY: `src` and `dst` are non-overlapping for `len` bytes.
        let (s, d) = unsafe { (opt_slice(src, len), opt_slice_mut(dst, len)) };
        fold_ascii_upper_into(s, d);
    }
}

/// Extracts URL host matching `regexp_replace(c, '^https?://(?:www\.)?([^/]+)/.*$', '\1')`.
///
/// # Safety
/// `p` must be valid for `len` readable bytes (when `len > 0`); `host` and `hlen` must be valid
/// writable pointers.
pub unsafe extern "C" fn sift_vx_url_host(
    p: *const u8,
    len: u32,
    host: *mut *const u8,
    hlen: *mut u32,
) -> bool {
    // SAFETY: caller guarantees `p` covers `len` readable bytes when non-null.
    let bytes = unsafe { opt_slice(p, len as usize) };
    let (res, matched) = url_host(bytes);
    // SAFETY: `host` and `hlen` are null-checked before writing.
    unsafe {
        if let Some(h) = host.as_mut() {
            *h = if matched { res.as_ptr() } else { p };
        }
        if let Some(hl) = hlen.as_mut() {
            *hl = res.len() as u32;
        }
    }
    matched
}

/// Builds a `SiftStrView` over `p[0..len]` (inline when `len <= 12`, pointer otherwise).
///
/// # Safety
/// When `len > 0`, `p` must point to at least `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_strview(p: *const u8, len: u32) -> CSiftStrView {
    let mut v = CSiftStrView::empty();
    v.len = len;
    if len == 0 || p.is_null() {
        return v;
    }
    let l = len as usize;
    // SAFETY: caller guarantees `p` is valid for `l` readable bytes.
    let bytes = unsafe { opt_slice(p, l) };
    let pfx_len = l.min(4);
    v.prefix[..pfx_len].copy_from_slice(&bytes[..pfx_len]);
    if l <= STRVIEW_INLINE_MAX {
        let mut tail = [0u8; 8];
        if l > 4 {
            tail[..(l - 4)].copy_from_slice(&bytes[4..l]);
        }
        v.u = CSiftStrViewTail { tail };
    } else {
        v.u = CSiftStrViewTail {
            ptr: p.cast::<c_char>(),
        };
    }
    v
}

/// Initializes a `SiftVxOut` buffer with elements of `elem_bytes` bytes in `cx`.
///
/// # Safety
/// `o` must be a valid writable pointer; `cx` must be null or a valid host `MemoryContext`.
pub(crate) unsafe fn sift_vx_out_init_sized(
    o: *mut CSiftVxOut,
    cx: *mut HostMemCtx,
    elem_bytes: usize,
) {
    if o.is_null() {
        return;
    }
    // SAFETY: zero-initializes `CSiftVxOut` and allocates its data buffer in `cx`.
    unsafe {
        ptr::write_bytes(o, 0, 1);
        let total = VEC_LEN.saturating_mul(elem_bytes).saturating_add(VEC_PAD);
        (*o).data = host_alloc_in(cx, total, VEC_ALIGN, false);
    }
}

/// Initializes a `SiftVxOut` buffer with 32-byte (`SiftI256`) elements in `cx`.
///
/// # Safety
/// `o` must be a valid writable pointer; `cx` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_out_init(o: *mut CSiftVxOut, cx: *mut HostMemCtx) {
    // SAFETY: forwards caller preconditions with `sizeof(SiftI256) == 32`.
    unsafe { sift_vx_out_init_sized(o, cx, 32) };
}

#[inline]
fn make_out_vec(o: &mut CSiftVxOut, n_raw: u16, all_valid: bool, vtype: u32) {
    let valid_ptr = o.valid.as_mut_ptr();
    o.vec = CSiftVec {
        data: o.data,
        valid: valid_ptr,
        sel: ptr::null_mut(),
        len: n_raw,
        all_valid,
        dense: true,
        r#type: vtype,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
}

/// Evaluates a derived expression (`SVD_STRLEN`, `SVD_URL_HOST`, `SVD_EXTRACT`, `SVD_CASE_STR`)
/// over active rows of `bs` into `out`.
///
/// # Safety
/// `d`, `src`, `bs`, and `out` must be valid pointers; `cond` must hold `d.ncond` valid `CSiftVec`
/// pointers when `d.kind == SVD_CASE_STR`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_derive(
    d: *const CSiftAggDerive,
    src: *const CSiftVec,
    cond: *const *mut CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) {
    // SAFETY: null-checked pointers supplied by caller.
    let (Some(d_ref), Some(src_ref), Some(bs_ref), Some(o)) = (
        unsafe { d.as_ref() },
        unsafe { src.as_ref() },
        unsafe { bs.as_ref() },
        unsafe { out.as_mut() },
    ) else {
        return;
    };

    let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
    let nw = n_raw.div_ceil(64);
    let all_valid = bs_ref.all_active && src_ref.all_valid;
    let src_valid = if src_ref.all_valid || src_ref.valid.is_null() {
        None
    } else {
        // SAFETY: `src_ref.valid` covers `nw` readable words.
        Some(unsafe { opt_slice(src_ref.valid, nw) })
    };
    o.valid.fill(0);

    match d_ref.kind {
        SVD_STRLEN => {
            // SAFETY: `src_ref.data` holds `n_raw` `CSiftStrView`s; `o.data` holds `n_raw` `i64`s.
            let (sv, oi) = unsafe {
                (
                    opt_slice(src_ref.data.cast::<CSiftStrView>(), n_raw),
                    opt_slice_mut(o.data.cast::<i64>(), n_raw),
                )
            };
            prepare_strlen_valid(&bs_ref.mask, src_valid, n_raw, &mut o.valid, oi);
            if !d_ref.utf8 && all_valid {
                for r in 0..n_raw {
                    oi[r] = i64::from(sv[r].len);
                }
            } else {
                for (w, &vw) in o.valid.iter().enumerate().take(nw) {
                    let mut v = vw;
                    while v != 0 {
                        let r = w * 64 + v.trailing_zeros() as usize;
                        v &= v - 1;
                        if r < n_raw {
                            oi[r] = if d_ref.utf8 {
                                // SAFETY: row `r` is valid so `sv[r]` holds readable bytes.
                                utf8_char_len(unsafe { sv[r].as_bytes() }) as i64
                            } else {
                                i64::from(sv[r].len)
                            };
                        }
                    }
                }
            }
            make_out_vec(o, bs_ref.n_raw, all_valid, SVEC_I64);
        }
        SVD_URL_HOST => {
            // SAFETY: `src_ref.data` and `o.data` hold `n_raw` `CSiftStrView` items.
            let (sv, ov) = unsafe {
                (
                    opt_slice(src_ref.data.cast::<CSiftStrView>(), n_raw),
                    opt_slice_mut(o.data.cast::<CSiftStrView>(), n_raw),
                )
            };
            for w in 0..nw {
                let mut bits = bs_ref.mask[w];
                while bits != 0 {
                    let r = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if r >= n_raw {
                        continue;
                    }
                    let ok = src_valid.is_none_or(|vs| ((vs[w] >> (r & 63)) & 1) != 0);
                    ov[r] = if ok {
                        // SAFETY: row `r` is valid; `host_slice` points into `sv[r]`.
                        let (host_slice, matched) = url_host(unsafe { sv[r].as_bytes() });
                        if matched {
                            // SAFETY: `host_slice` is a valid subslice of `sv[r]`.
                            unsafe { sift_vx_strview(host_slice.as_ptr(), host_slice.len() as u32) }
                        } else {
                            sv[r]
                        }
                    } else {
                        sv[r]
                    };
                    set_valid_bit(&mut o.valid, r, ok);
                }
            }
            make_out_vec(o, bs_ref.n_raw, all_valid, SVEC_STRVIEW);
        }
        SVD_EXTRACT => {
            // SAFETY: `o.data` holds `n_raw` writable `i64` items.
            let oi = unsafe { opt_slice_mut(o.data.cast::<i64>(), n_raw) };
            let all_ok = eval_derive_extract(
                &bs_ref.mask,
                src_valid,
                n_raw,
                d_ref.aux,
                // SAFETY: `r < n_raw` and row `r` is valid.
                |r| unsafe { src_ref.int_at(r) },
                oi,
                &mut o.valid,
            );
            make_out_vec(o, bs_ref.n_raw, all_ok && bs_ref.all_active, SVEC_I64);
        }
        SVD_CASE_STR => {
            let else_len = d_ref.else_len.clamp(0, SIFT_AGG_ELSE_BYTES as c_int) as u32;
            let ncond = d_ref.ncond.clamp(0, SIFT_AGG_MAX_CASE as c_int) as usize;
            // SAFETY: `src_ref.data`, `o.data`, `d_ref.else_bytes`, and `cond[..ncond]` are valid.
            let (sv, ov, else_view, conds) = unsafe {
                (
                    opt_slice(src_ref.data.cast::<CSiftStrView>(), n_raw),
                    opt_slice_mut(o.data.cast::<CSiftStrView>(), n_raw),
                    sift_vx_strview(d_ref.else_bytes.as_ptr(), else_len),
                    opt_slice(cond, ncond),
                )
            };
            for w in 0..nw {
                let mut bits = bs_ref.mask[w];
                while bits != 0 {
                    let r = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if r >= n_raw {
                        continue;
                    }
                    let mut hold = true;
                    for (i, &cptr) in conds.iter().enumerate() {
                        if !hold {
                            break;
                        }
                        // SAFETY: `cptr` is valid for `n_raw` rows.
                        let cv = unsafe { &*cptr };
                        // SAFETY: `r < n_raw` within `cv`.
                        hold = unsafe { cv.valid_at(r) && cv.int_at(r) == d_ref.cval[i] };
                    }
                    ov[r] = if hold { sv[r] } else { else_view };
                    let out_ok = !hold || src_valid.is_none_or(|vs| ((vs[w] >> (r & 63)) & 1) != 0);
                    set_valid_bit(&mut o.valid, r, out_ok);
                }
            }
            make_out_vec(o, bs_ref.n_raw, all_valid, SVEC_STRVIEW);
        }
        _ => {}
    }
}

/// Returns `true` if every valid active row in `key` lies in `[lo, hi]`, or `false` if any row
/// overflows the affine collapse bounds.
///
/// # Safety
/// `key` and `bs` must be valid readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_affine_check_range(
    key: *const CSiftVec,
    bs: *const CSiftBatchSel,
    lo: i64,
    hi: i64,
) -> bool {
    // SAFETY: null-checked pointers supplied by caller.
    let (Some(key_ref), Some(bs_ref)) = (unsafe { key.as_ref() }, unsafe { bs.as_ref() }) else {
        return true;
    };
    let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
    let nw = n_raw.div_ceil(64);
    let valid = if key_ref.all_valid || key_ref.valid.is_null() {
        None
    } else {
        // SAFETY: `key_ref.valid` covers `nw` readable words.
        Some(unsafe { opt_slice(key_ref.valid, nw) })
    };
    check_affine_range(&bs_ref.mask, valid, n_raw, lo, hi, |r| {
        // SAFETY: `r < n_raw` and row `r` is valid.
        unsafe { key_ref.int_at(r) }
    })
}
