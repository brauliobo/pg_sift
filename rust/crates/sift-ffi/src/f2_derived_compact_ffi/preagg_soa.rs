//! C-ABI FFI exports backed by `sift-f2-preagg`, replacing:
//! - `src/col/f2/preagg/cube_dims.c`
//! - `src/col/f2/preagg/v2_soa_prune.c`
//! - `src/col/f2/preagg/v2_soa_codec.c`
//! - `src/col/f2/preagg/v2_soa_float.c`

use core::ffi::c_int;
use core::slice;

use sift_f2_preagg::soa_codec::{decode_u64, encode_u64, get_meas_head, put_bitmap, put_meas_head};
use sift_f2_preagg::soa_prune::soa_try_skip;
use sift_f2_preagg::spec::cube_dims_subset;
use sift_f2_preagg::wire::PreaggMeasure;

use super::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggMeasure, SiftPreaggReadSpec, read_spec_to_rust,
};
use super::{SiftPartBuf, SiftSpan, part_buf_append, with_c_span};

unsafe fn req_bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        Some(&[])
    } else if ptr.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `ptr` holds `len` readable bytes.
        Some(unsafe { slice::from_raw_parts(ptr, len) })
    }
}

unsafe fn optional_u64_slice<'a>(ptr: *const u64, n: usize) -> Option<&'a [u64]> {
    if ptr.is_null() {
        None
    } else if n == 0 {
        Some(&[])
    } else {
        // SAFETY: caller guarantees `ptr` holds `n` readable `u64`s.
        Some(unsafe { slice::from_raw_parts(ptr, n) })
    }
}

// ============================================================================
// 1. cube_dims.c (`sift_preagg_cube_find_dim`, `sift_preagg_cube_dims_subset`)
// ============================================================================

/// # Safety
/// `cd` must point to a valid `SiftPreaggCubeDesc`.
pub unsafe extern "C" fn sift_preagg_cube_find_dim(
    cd: *const SiftPreaggCubeDesc,
    leaf: u16,
    kind: u8,
) -> c_int {
    // SAFETY: caller passes a valid `SiftPreaggCubeDesc` pointer (or null).
    let Some(cd_ref) = (unsafe { cd.as_ref() }) else {
        return -1;
    };
    let nd = usize::from(cd_ref.ndims).min(cd_ref.dim_leaf.len());
    for i in 0..nd {
        if cd_ref.dim_leaf[i] == leaf && cd_ref.dim_kind[i] == kind {
            return i as c_int;
        }
    }
    -1
}

/// # Safety
/// `sub` and `sup` must point to valid `SiftPreaggCubeDesc` structs.
pub unsafe extern "C" fn sift_preagg_cube_dims_subset(
    sub: *const SiftPreaggCubeDesc,
    sup: *const SiftPreaggCubeDesc,
) -> bool {
    // SAFETY: caller passes valid `SiftPreaggCubeDesc` pointers (or null).
    let (Some(sub_r), Some(sup_r)) = (unsafe { sub.as_ref() }, unsafe { sup.as_ref() }) else {
        return false;
    };
    cube_dims_subset(&sub_r.to_rust(), &sup_r.to_rust())
}

// ============================================================================
// 2. v2_soa_prune.c (64-cell seek dir, lead Bloom, zone-map block pruning)
// ============================================================================

/// # Safety
/// `cd`, `need_bytes_out`, `pruned_all_out`, and `budget_exceeded_out` must be valid;
/// `hdr_buf` must be valid for `hdr_len` readable bytes when `hdr_len > 0`.
pub(crate) unsafe fn sift_preagg_soa_try_skip(
    cd: *const SiftPreaggCubeDesc,
    hdr_buf: *const u8,
    hdr_len: usize,
    wlen: u64,
    spec: *const SiftPreaggReadSpec,
    need_bytes_out: *mut u32,
    pruned_all_out: *mut bool,
    budget_exceeded_out: *mut bool,
) -> bool {
    if need_bytes_out.is_null() || pruned_all_out.is_null() || budget_exceeded_out.is_null() {
        return false;
    }
    // SAFETY: non-null caller output pointers.
    unsafe {
        *need_bytes_out = 0;
        *pruned_all_out = false;
        *budget_exceeded_out = false;
    }
    // SAFETY: `spec` is null or valid.
    let Some(spec_ref) = (unsafe { spec.as_ref() }) else {
        return true;
    };
    if wlen == 0 || (spec_ref.max_stored_work <= 0.0 && spec_ref.bound_mask == 0) {
        return true;
    }
    // SAFETY: caller passes valid `cd`.
    let Some(cd_ref) = (unsafe { cd.as_ref() }) else {
        return false;
    };
    // SAFETY: caller guarantees `hdr_buf` holds `hdr_len` readable bytes.
    let Some(hdr_slice) = (unsafe { req_bytes(hdr_buf, hdr_len) }) else {
        return false;
    };
    // SAFETY: caller guarantees span pointers in `spec_ref` are valid.
    let r_spec = unsafe { read_spec_to_rust(spec_ref) };
    let Ok(verdict) = soa_try_skip(&cd_ref.to_rust(), hdr_slice, wlen, &r_spec) else {
        return false;
    };
    // SAFETY: output pointers are valid.
    unsafe {
        *need_bytes_out = verdict.need_bytes;
        *pruned_all_out = verdict.pruned_all;
        *budget_exceeded_out = verdict.budget_exceeded;
        if verdict.budget_exceeded {
            if !spec_ref.budget_work.is_null() {
                *spec_ref.budget_work = verdict.budget_work;
            }
            if !spec_ref.budget_all_blocks.is_null() {
                *spec_ref.budget_all_blocks = verdict.budget_all_blocks;
            }
        }
    }
    true
}

// ============================================================================
// 3. v2_soa_codec.c (vector codecs, bitmaps, sub-vectors, measure heads)
// ============================================================================

/// # Safety
/// `out` must point to a valid `SiftPartBuf`; `flags` valid for `n` readable bytes when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_soa_put_bitmap(flags: *const u8, n: u32, out: *mut SiftPartBuf) {
    let n = n as usize;
    if n == 0 || flags.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees `flags` holds `n` bytes and `out` is valid.
    let flag_slice = unsafe { slice::from_raw_parts(flags, n) };
    let mut tmp = Vec::with_capacity(n.div_ceil(8));
    put_bitmap(flag_slice, &mut tmp);
    // SAFETY: `out` is a valid `SiftPartBuf`.
    unsafe {
        let _ = part_buf_append(&mut *out, &tmp);
    }
}

/// # Safety
/// `vals` must hold `n` readable `u64`s when `n > 0`; `out` must point to a valid `SiftPartBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_soa_encode_u64(
    vals: *const u64,
    n: u32,
    is_signed: bool,
    allow_exc: bool,
    out: *mut SiftPartBuf,
) -> u8 {
    let n = n as usize;
    if n == 0 || vals.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `vals` holds `n` readable `u64`s.
    let src = unsafe { slice::from_raw_parts(vals, n) };
    let mut tmp = Vec::new();
    let codec = encode_u64(src, is_signed, allow_exc, &mut tmp);
    // SAFETY: `out` is a valid `SiftPartBuf`.
    unsafe {
        let _ = part_buf_append(&mut *out, &tmp);
    }
    codec
}

/// # Safety
/// `data` must hold `len` readable bytes when `len > 0`; `out` holds `n` writable `u64`s when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_soa_decode_u64(
    codec: u8,
    data: *const u8,
    len: u32,
    n: u32,
    is_signed: bool,
    out: *mut u64,
) -> bool {
    let n = n as usize;
    let len = len as usize;
    if n > 0 && out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `data` holds `len` readable bytes.
    let Some(src) = (unsafe { req_bytes(data, len) }) else {
        return false;
    };
    if n == 0 {
        return decode_u64(codec, src, 0, is_signed, &mut []);
    }
    // SAFETY: caller guarantees `out` holds `n` writable `u64`s.
    let dst = unsafe { slice::from_raw_parts_mut(out, n) };
    decode_u64(codec, src, n, is_signed, dst)
}

/// # Safety
/// `out` must be valid; `cnt` and `flg` hold `n` readable `u64`s when `n > 0`; `rows` is null or holds `n` `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_soa_put_meas_head(
    out: *mut SiftPartBuf,
    mflags: u8,
    cnt: *const u64,
    flg: *const u64,
    n: u32,
    rows: *const u64,
) {
    let n = n as usize;
    if out.is_null() || (n > 0 && (cnt.is_null() || flg.is_null())) {
        return;
    }
    let cnt_s = if n == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `cnt` holds `n` `u64`s.
        unsafe { slice::from_raw_parts(cnt, n) }
    };
    let flg_s = if n == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `flg` holds `n` `u64`s.
        unsafe { slice::from_raw_parts(flg, n) }
    };
    let rows_opt = if rows.is_null() {
        None
    } else if n == 0 {
        Some(&[][..])
    } else {
        // SAFETY: caller guarantees `rows` holds `n` `u64`s.
        Some(unsafe { slice::from_raw_parts(rows, n) })
    };
    let mut tmp = Vec::new();
    put_meas_head(&mut tmp, mflags, cnt_s, flg_s, rows_opt);
    // SAFETY: `out` is a valid `SiftPartBuf`.
    unsafe {
        let _ = part_buf_append(&mut *out, &tmp);
    }
}

/// # Safety
/// `sp`, `mflags`, and `dst` (for `n` measures) must be valid; `rows` is null or holds `n` `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_soa_get_meas_head(
    sp: *mut SiftSpan,
    n: u32,
    rows: *const u64,
    mflags: *mut u8,
    dst: *mut SiftPreaggMeasure,
) -> bool {
    let n = n as usize;
    if sp.is_null() || mflags.is_null() || (n > 0 && dst.is_null()) {
        return false;
    }
    // SAFETY: `rows` is null or holds `n` readable `u64`s.
    let rows_opt = unsafe { optional_u64_slice(rows, n) };
    let mut r_dst = vec![PreaggMeasure::default(); n];
    // SAFETY: `sp` is valid.
    let Some(mf) =
        (unsafe { with_c_span(sp, |r_sp| get_meas_head(r_sp, n, rows_opt, &mut r_dst)) })
    else {
        return false;
    };
    // SAFETY: `mflags` and `dst` are valid.
    unsafe {
        *mflags = mf;
        if n > 0 {
            let out_s = slice::from_raw_parts_mut(dst, n);
            for (d, s) in out_s.iter_mut().zip(r_dst) {
                d.count_nonnull = s.count_nonnull;
                d.flags = s.flags;
            }
        }
    }
    true
}

// ============================================================================
// 4. v2_soa_float.c (float measure pack/unpack + SIMD encode helpers)
// ============================================================================
