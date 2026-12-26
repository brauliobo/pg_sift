//! Thin C-ABI FFI bridge for `src/agg/osa/tdigest.h`, backed by
//! `sift_agg_group::osa::tdigest::TDigest` and `#![forbid(unsafe_code)]`
//! `sift_cost::tdigest_codec`.

use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_group::osa::tdigest::{
    TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid,
};
pub use sift_cost::tdigest_codec::SiftTDigestCentroid;
use sift_cost::tdigest_codec::{
    TD_WIRE_HDR_BYTES, TDigestMeta, decode_wire_centroids, decode_wire_header, encode_wire,
    eval_disc, eval_quantile,
};

use crate::agg::plan::common::host_regrow_in;
use crate::agg::plan::common::{c_slice, c_slice_mut};
use crate::c_host::sift_host_free;

/// C-ABI mirror of `SiftTDigest` (`src/agg/osa/tdigest.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftTDigest {
    pub cxt: *mut HostMemCtx,
    pub compression: f64,
    pub total_weight: f64,
    pub min_val: f64,
    pub max_val: f64,
    pub neg_inf_count: u64,
    pub pos_inf_count: u64,
    pub nan_count: u64,
    pub ncents: u32,
    pub cap_cents: u32,
    pub cents: *mut SiftTDigestCentroid,
    pub nbuf: u32,
    pub cap_buf: u32,
    pub buf: *mut f64,
}

impl SiftTDigest {
    #[inline]
    fn meta(&self) -> TDigestMeta {
        TDigestMeta {
            compression: self.compression,
            total_weight: self.total_weight,
            min_val: self.min_val,
            max_val: self.max_val,
            neg_inf_count: self.neg_inf_count,
            pos_inf_count: self.pos_inf_count,
            nan_count: self.nan_count,
        }
    }

    #[inline]
    fn apply_meta(&mut self, m: TDigestMeta) {
        self.compression = m.compression;
        self.total_weight = m.total_weight;
        self.min_val = m.min_val;
        self.max_val = m.max_val;
        self.neg_inf_count = m.neg_inf_count;
        self.pos_inf_count = m.pos_inf_count;
        self.nan_count = m.nan_count;
    }
}

#[inline]
fn buf_limit(td: &SiftTDigest) -> u32 {
    let lim = (td.compression * 5.0) as u32;
    lim.max(TDIGEST_BUF_MIN as u32)
}

/// # Safety
/// `td` must point to an initialized `SiftTDigest` with a valid host memory context.
unsafe fn ensure_cents(td: &mut SiftTDigest, need: u32) {
    // SAFETY: `td.cents` was allocated by `sift_host_alloc` in `td.cxt` with `td.ncents <= td.cap_cents`.
    unsafe {
        host_regrow_in(
            td.cxt,
            &mut td.cents,
            td.ncents,
            &mut td.cap_cents,
            need,
            64,
        )
    };
}

/// # Safety
/// `td` must point to an initialized `SiftTDigest` with a valid host memory context.
unsafe fn ensure_buf(td: &mut SiftTDigest, need: u32) {
    // SAFETY: `td.buf` was allocated by `sift_host_alloc` in `td.cxt` with `td.nbuf <= td.cap_buf`.
    unsafe {
        host_regrow_in(
            td.cxt,
            &mut td.buf,
            td.nbuf,
            &mut td.cap_buf,
            need,
            TDIGEST_BUF_MIN as u32,
        );
    }
}

/// # Safety
/// `td` must be initialized with valid `cents` (`ncents`) and `buf` (`nbuf`) pointers.
unsafe fn load_tdigest(td: &SiftTDigest) -> TDigest {
    // SAFETY: `td.cents` holds `td.ncents` centroids and `td.buf` holds `td.nbuf` f64s.
    let (cents_s, buf_s) = unsafe {
        (
            c_slice(td.cents, td.ncents as usize),
            c_slice(td.buf, td.nbuf as usize),
        )
    };
    let cents = cents_s
        .iter()
        .map(|c| TDigestCentroid {
            mean: c.mean,
            weight: c.weight,
        })
        .collect();
    TDigest::from_raw(
        td.compression,
        td.total_weight,
        td.min_val,
        td.max_val,
        td.neg_inf_count,
        td.pos_inf_count,
        td.nan_count,
        cents,
        buf_s.to_vec(),
    )
}

/// # Safety
/// `td` must be a valid mutable `SiftTDigest`.
unsafe fn store_tdigest(td: &mut SiftTDigest, src: &TDigest) {
    td.compression = src.compression();
    td.total_weight = src.total_weight();
    td.min_val = src.min_val();
    td.max_val = src.max_val();
    td.neg_inf_count = src.neg_inf_count();
    td.pos_inf_count = src.pos_inf_count();
    td.nan_count = src.nan_count();

    let cents = src.centroids();
    let ncents = cents.len() as u32;
    if ncents > 0 {
        // SAFETY: `td` is valid; grows `td.cents` inside `td.cxt`.
        unsafe { ensure_cents(td, ncents) };
        if !td.cents.is_null() && td.cap_cents >= ncents {
            // SAFETY: `td.cents` has at least `ncents` writable centroids.
            let dst = unsafe { c_slice_mut(td.cents, ncents as usize) };
            for (slot, c) in dst.iter_mut().zip(cents.iter()) {
                *slot = SiftTDigestCentroid {
                    mean: c.mean,
                    weight: c.weight,
                };
            }
            td.ncents = ncents;
        }
    } else {
        td.ncents = 0;
    }

    let buf = src.buf();
    let nbuf = buf.len() as u32;
    if nbuf > 0 {
        // SAFETY: `td` is valid; grows `td.buf` inside `td.cxt`.
        unsafe { ensure_buf(td, nbuf) };
        if !td.buf.is_null() && td.cap_buf >= nbuf {
            // SAFETY: `td.buf` has at least `nbuf` writable `f64` elements.
            let dst = unsafe { c_slice_mut(td.buf, nbuf as usize) };
            dst.copy_from_slice(buf);
            td.nbuf = nbuf;
        }
    } else {
        td.nbuf = 0;
    }
}

/// # Safety
/// `t` must be an initialized `SiftTDigest`.
unsafe fn compress_in_place(t: &mut SiftTDigest) {
    if (t.nbuf == 0 && t.ncents <= (t.compression * 1.5) as u32) || (t.ncents == 0 && t.nbuf == 0) {
        return;
    }
    // SAFETY: `t` is initialized.
    let mut rs = unsafe { load_tdigest(t) };
    rs.compress();
    // SAFETY: `t` is valid.
    unsafe { store_tdigest(t, &rs) };
}

/// # Safety
/// `t` must be an initialized `SiftTDigest`.
unsafe fn add_one(t: &mut SiftTDigest, x: f64) {
    let mut meta = t.meta();
    if meta.record_special(x) {
        t.apply_meta(meta);
        return;
    }
    if t.nbuf == t.cap_buf {
        let lim = buf_limit(t);
        if t.nbuf >= lim {
            // SAFETY: `t` is initialized.
            unsafe { compress_in_place(t) };
        } else {
            let target = t
                .cap_buf
                .saturating_mul(2)
                .max(TDIGEST_BUF_MIN as u32)
                .min(lim);
            // SAFETY: `t` is valid.
            unsafe { ensure_buf(t, target) };
        }
    }
    if !t.buf.is_null() && t.nbuf < t.cap_buf {
        // SAFETY: `t.buf` has `t.cap_buf` writable `f64`s and `t.nbuf < t.cap_buf`.
        let buf = unsafe { c_slice_mut(t.buf, t.cap_buf as usize) };
        buf[t.nbuf as usize] = x;
        t.nbuf += 1;
        t.total_weight += 1.0;
        if x < t.min_val {
            t.min_val = x;
        }
        if x > t.max_val {
            t.max_val = x;
        }
    }
}

/// Initializes a `SiftTDigest` (`sift_tdigest_init`).
///
/// # Safety
/// `td` must point to writable memory; `cxt` must be a valid host `MemoryContext` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_init(
    td: *mut SiftTDigest,
    cxt: *mut HostMemCtx,
    compression: f64,
) {
    // SAFETY: caller passes a valid writable `SiftTDigest` pointer.
    let Some(t) = (unsafe { td.as_mut() }) else {
        return;
    };
    *t = SiftTDigest {
        cxt,
        compression: if compression >= 20.0 {
            compression
        } else {
            TDIGEST_DEFAULT_COMPRESSION
        },
        total_weight: 0.0,
        min_val: f64::INFINITY,
        max_val: f64::NEG_INFINITY,
        neg_inf_count: 0,
        pos_inf_count: 0,
        nan_count: 0,
        ncents: 0,
        cap_cents: 0,
        cents: ptr::null_mut(),
        nbuf: 0,
        cap_buf: 0,
        buf: ptr::null_mut(),
    };
}

/// Releases buffers owned by `td` (`sift_tdigest_free`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_free(td: *mut SiftTDigest) {
    // SAFETY: caller passes a valid mutable `SiftTDigest`.
    let Some(t) = (unsafe { td.as_mut() }) else {
        return;
    };
    // SAFETY: `t.cents` and `t.buf` were allocated via `sift_host_alloc` when non-null.
    unsafe {
        if !t.cents.is_null() {
            sift_host_free(t.cents.cast());
        }
        if !t.buf.is_null() {
            sift_host_free(t.buf.cast());
        }
    }
    t.cents = ptr::null_mut();
    t.buf = ptr::null_mut();
    t.cap_cents = 0;
    t.ncents = 0;
    t.cap_buf = 0;
    t.nbuf = 0;
}

/// Inserts a single `f64` observation (`sift_tdigest_add`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_add(td: *mut SiftTDigest, x: f64) {
    // SAFETY: caller passes a valid mutable `SiftTDigest`.
    if let Some(t) = unsafe { td.as_mut() } {
        // SAFETY: `t` is initialized.
        unsafe { add_one(t, x) };
    }
}

/// Inserts a batch of `f64` observations with optional validity bitmap (`sift_tdigest_add_batch_f64`).
///
/// # Safety
/// `td` must be initialized; `vals` must have `n` readable `f64`s when `n > 0`;
/// `valid` must be null or have `ceil(n / 64)` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_add_batch_f64(
    td: *mut SiftTDigest,
    vals: *const f64,
    valid: *const u64,
    n: u16,
) {
    let nwords = usize::from(n).div_ceil(64);
    // SAFETY: caller passes valid `td`, `vals[..n]`, and optional `valid[..nwords]`.
    let (Some(t), val_slice, valid_slice) = (unsafe {
        (
            td.as_mut(),
            c_slice(vals, usize::from(n)),
            c_slice(valid, nwords),
        )
    }) else {
        return;
    };
    if val_slice.is_empty() {
        return;
    }
    let lim = buf_limit(t);
    if t.cap_buf < lim {
        // SAFETY: `t` is valid.
        unsafe { ensure_buf(t, lim) };
    }
    if valid_slice.is_empty() {
        for &x in val_slice {
            // SAFETY: `t` is initialized.
            unsafe { add_one(t, x) };
        }
        return;
    }
    for (w, &raw_bits) in valid_slice.iter().enumerate() {
        let mut bits = raw_bits;
        if (w + 1) * 64 > usize::from(n) {
            bits &= (1u64 << (usize::from(n) & 63)) - 1;
        }
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            // SAFETY: `t` is initialized and `r < val_slice.len()`.
            unsafe { add_one(t, val_slice[r]) };
        }
    }
}

/// Merges `src` into `dst` (`sift_tdigest_merge`).
///
/// # Safety
/// `dst` and `src` must point to initialized `SiftTDigest` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_merge(dst: *mut SiftTDigest, src: *const SiftTDigest) {
    // SAFETY: caller passes valid `SiftTDigest` pointers.
    let (Some(d), Some(s)) = (unsafe { (dst.as_mut(), src.as_ref()) }) else {
        return;
    };
    if s.ncents == 0 && s.nbuf == 0 {
        d.neg_inf_count += s.neg_inf_count;
        d.pos_inf_count += s.pos_inf_count;
        d.nan_count += s.nan_count;
        return;
    }
    // SAFETY: `d` and `s` are initialized.
    let (mut rs_d, rs_s) = unsafe { (load_tdigest(d), load_tdigest(s)) };
    rs_d.merge(&rs_s);
    // SAFETY: `d` is valid.
    unsafe { store_tdigest(d, &rs_d) };
}

/// Returns total observation count including infinities and NaNs (`sift_tdigest_count`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_count(td: *const SiftTDigest) -> u64 {
    // SAFETY: caller passes a valid readable `SiftTDigest`.
    unsafe { td.as_ref() }.map_or(0, |t| t.meta().total_count_u64())
}

/// Estimates continuous quantile `q in [0, 1]` (`sift_tdigest_quantile`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_quantile(td: *mut SiftTDigest, q: f64) -> f64 {
    // SAFETY: caller passes a valid mutable `SiftTDigest`.
    let Some(t) = (unsafe { td.as_mut() }) else {
        return f64::NAN;
    };
    if t.nbuf > 0 {
        // SAFETY: `t` is initialized.
        unsafe { compress_in_place(t) };
    }
    // SAFETY: `t.cents` holds `t.ncents` readable centroids.
    let cents = unsafe { c_slice(t.cents, t.ncents as usize) };
    eval_quantile(&t.meta(), cents, q)
}

/// Estimates discrete quantile `q in [0, 1]` (`sift_tdigest_disc`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_disc(td: *mut SiftTDigest, q: f64) -> f64 {
    // SAFETY: caller passes a valid mutable `SiftTDigest`.
    let Some(t) = (unsafe { td.as_mut() }) else {
        return f64::NAN;
    };
    if t.nbuf > 0 {
        // SAFETY: `t` is initialized.
        unsafe { compress_in_place(t) };
    }
    // SAFETY: `t.cents` holds `t.ncents` readable centroids.
    let cents = unsafe { c_slice(t.cents, t.ncents as usize) };
    eval_disc(&t.meta(), cents, q)
}

/// Returns encoded byte size after compressing any buffered values (`sift_tdigest_encoded_size`).
///
/// # Safety
/// `td` must point to an initialized `SiftTDigest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_encoded_size(td: *mut SiftTDigest) -> usize {
    // SAFETY: caller passes a valid mutable `SiftTDigest`.
    let Some(t) = (unsafe { td.as_mut() }) else {
        return 0;
    };
    if t.nbuf > 0 {
        // SAFETY: `t` is initialized.
        unsafe { compress_in_place(t) };
    }
    TD_WIRE_HDR_BYTES + (t.ncents as usize) * size_of::<SiftTDigestCentroid>()
}

/// Encodes `td` into `dst[..cap]`; returns bytes written or `0` on insufficient capacity.
///
/// # Safety
/// `td` must be initialized; `dst` must be valid for `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_encode(
    td: *mut SiftTDigest,
    dst: *mut u8,
    cap: usize,
) -> usize {
    // SAFETY: caller passes valid `td` and `dst[..cap]`.
    let (Some(t), out) = (unsafe { (td.as_mut(), c_slice_mut(dst, cap)) }) else {
        return 0;
    };
    if t.nbuf > 0 {
        // SAFETY: `t` is initialized.
        unsafe { compress_in_place(t) };
    }
    // SAFETY: `t.cents` holds `t.ncents` readable centroids.
    let cents = unsafe { c_slice(t.cents, t.ncents as usize) };
    encode_wire(&t.meta(), cents, out)
}

/// Decodes a `TDG1` wire payload into `td` (`sift_tdigest_decode`).
///
/// # Safety
/// `td` must be initialized; `src` must be valid for `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tdigest_decode(
    td: *mut SiftTDigest,
    src: *const u8,
    len: usize,
) -> bool {
    // SAFETY: caller passes valid `td` and `src[..len]`.
    let (Some(t), bytes) = (unsafe { (td.as_mut(), c_slice(src, len)) }) else {
        return false;
    };
    let Some((meta, ncents)) = decode_wire_header(bytes) else {
        return false;
    };
    t.apply_meta(meta);
    t.nbuf = 0;
    if ncents > 0 {
        // SAFETY: `t` is valid; grows `t.cents` inside `t.cxt`.
        unsafe { ensure_cents(t, ncents) };
        if t.cents.is_null() || t.cap_cents < ncents {
            t.ncents = 0;
            return true;
        }
        // SAFETY: `t.cents` holds `ncents <= t.cap_cents` writable centroids.
        let dst = unsafe { c_slice_mut(t.cents, ncents as usize) };
        decode_wire_centroids(bytes, dst);
        t.ncents = ncents;
    } else {
        t.ncents = 0;
    }
    true
}
