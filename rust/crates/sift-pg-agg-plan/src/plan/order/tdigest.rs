use crate::c::sift_host_free;
use crate::plan::common::host_regrow_in;
use crate::plan::common::{c_slice, c_slice_mut};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_group::osa::tdigest::FromRawArgs;
use sift_agg_group::osa::tdigest::{TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid};
pub use sift_cost::tdigest_codec::SiftTDigestCentroid;
use sift_cost::tdigest_codec::{
    TD_WIRE_HDR_BYTES, TDigestMeta, decode_wire_centroids, decode_wire_header, encode_wire, eval_disc, eval_quantile,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
/// C-ABI mirror of `SiftTDigest` (`src/agg/osa/ffi.h`).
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
unsafe fn ensure_cents(td: &mut SiftTDigest, need: u32) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `td.cxt` and `td.cents[..td.cap_cents]` are valid.
    unsafe { host_regrow_in(td.cxt, &mut td.cents, td.ncents, &mut td.cap_cents, need, 64) }
}
unsafe fn ensure_buf(td: &mut SiftTDigest, need: u32) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `td.cxt` and `td.buf[..td.cap_buf]` are valid.
    unsafe { host_regrow_in(td.cxt, &mut td.buf, td.nbuf, &mut td.cap_buf, need, TDIGEST_BUF_MIN as u32) }
}
/// Raises at an entry point what a step below it could not do.
macro_rules! or_raise {
    ($done:expr) => {
        if let Err(error) = $done {
            pg_global::result(|| Err(error));
        }
    };
}
unsafe fn load_tdigest(td: &SiftTDigest) -> TDigest {
    // SAFETY: caller guarantees `td.cents[..td.ncents]` and `td.buf[..td.nbuf]` are initialized.
    let (cents_s, buf_s) = unsafe { (c_slice(td.cents, td.ncents as usize), c_slice(td.buf, td.nbuf as usize)) };
    let cents = cents_s.iter().map(|c| TDigestCentroid { mean: c.mean, weight: c.weight }).collect();
    TDigest::from_raw(FromRawArgs {
        compression: td.compression,
        total_weight: td.total_weight,
        min_val: td.min_val,
        max_val: td.max_val,
        neg_inf_count: td.neg_inf_count,
        pos_inf_count: td.pos_inf_count,
        nan_count: td.nan_count,
        cents,
        buf: buf_s.to_vec(),
    })
}
unsafe fn store_tdigest(td: &mut SiftTDigest, src: &TDigest) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `td` buffers and memory context are valid.
    unsafe {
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
            ensure_cents(td, ncents)?;
            let dst = c_slice_mut(td.cents, ncents as usize);
            for (slot, c) in dst.iter_mut().zip(cents.iter()) {
                *slot = SiftTDigestCentroid { mean: c.mean, weight: c.weight };
            }
            td.ncents = ncents;
        } else {
            td.ncents = 0;
        }
        let buf = src.buf();
        let nbuf = buf.len() as u32;
        if nbuf > 0 {
            ensure_buf(td, nbuf)?;
            let dst = c_slice_mut(td.buf, nbuf as usize);
            dst.copy_from_slice(buf);
            td.nbuf = nbuf;
        } else {
            td.nbuf = 0;
        }
    }
    Ok(())
}
unsafe fn compress_in_place(t: &mut SiftTDigest) -> Result<(), SiftError> {
    if (t.nbuf == 0 && t.ncents <= (t.compression * 1.5) as u32) || (t.ncents == 0 && t.nbuf == 0) {
        return Ok(());
    }
    // SAFETY: caller guarantees `t` buffers and memory context are valid.
    unsafe {
        let mut rs = load_tdigest(t);
        rs.compress();
        store_tdigest(t, &rs)
    }
}
unsafe fn add_one(t: &mut SiftTDigest, x: f64) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `t` buffers and memory context are valid.
    unsafe {
        let mut meta = t.meta();
        if meta.record_special(x) {
            t.apply_meta(meta);
            return Ok(());
        }
        if t.nbuf == t.cap_buf {
            let lim = buf_limit(t);
            if t.nbuf >= lim {
                compress_in_place(t)?;
            } else {
                let target = t.cap_buf.saturating_mul(2).max(TDIGEST_BUF_MIN as u32).min(lim);
                ensure_buf(t, target)?;
            }
        }
        if !t.buf.is_null() && t.nbuf < t.cap_buf {
            let buf = c_slice_mut(t.buf, t.cap_buf as usize);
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
    Ok(())
}
pub unsafe extern "C" fn sift_tdigest_init(td: *mut SiftTDigest, cxt: *mut HostMemCtx, compression: f64) {
    let Some(t) = (unsafe { td.as_mut() }) else {
        return;
    };
    *t = SiftTDigest {
        cxt,
        compression: if compression >= 20.0 { compression } else { TDIGEST_DEFAULT_COMPRESSION },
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
pub unsafe extern "C" fn sift_tdigest_free(td: *mut SiftTDigest) {
    unsafe {
        let Some(t) = td.as_mut() else {
            return;
        };
        for data in [t.cents.cast::<u8>(), t.buf.cast::<u8>()] {
            if !data.is_null() {
                sift_host_free(data);
            }
        }
        t.cents = ptr::null_mut();
        t.buf = ptr::null_mut();
        t.cap_cents = 0;
        t.ncents = 0;
        t.cap_buf = 0;
        t.nbuf = 0;
    }
}
pub unsafe extern "C" fn sift_tdigest_add(td: *mut SiftTDigest, x: f64) {
    // SAFETY: caller guarantees `td` is null or an initialized `SiftTDigest`.
    unsafe {
        if let Some(t) = td.as_mut() {
            or_raise!(add_one(t, x));
        }
    }
}
pub unsafe extern "C" fn sift_tdigest_add_batch_f64(td: *mut SiftTDigest, vals: *const f64, valid: *const u64, n: u16) {
    unsafe {
        let nwords = usize::from(n).div_ceil(64);
        let (Some(t), val_slice, valid_slice) = (td.as_mut(), c_slice(vals, usize::from(n)), c_slice(valid, nwords))
        else {
            return;
        };
        if val_slice.is_empty() {
            return;
        }
        let lim = buf_limit(t);
        if t.cap_buf < lim {
            or_raise!(ensure_buf(t, lim));
        }
        if valid_slice.is_empty() {
            for &x in val_slice {
                or_raise!(add_one(t, x));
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
                or_raise!(add_one(t, val_slice[r]));
            }
        }
    }
}
pub unsafe extern "C" fn sift_tdigest_merge(dst: *mut SiftTDigest, src: *const SiftTDigest) {
    unsafe {
        let (Some(d), Some(s)) = (dst.as_mut(), src.as_ref()) else {
            return;
        };
        if s.ncents == 0 && s.nbuf == 0 {
            d.neg_inf_count += s.neg_inf_count;
            d.pos_inf_count += s.pos_inf_count;
            d.nan_count += s.nan_count;
            return;
        }
        let stored = {
            let (mut rs_d, rs_s) = (load_tdigest(d), load_tdigest(s));
            rs_d.merge(&rs_s);
            store_tdigest(d, &rs_d)
        };
        or_raise!(stored);
    }
}
pub unsafe extern "C" fn sift_tdigest_count(td: *const SiftTDigest) -> u64 {
    unsafe { td.as_ref() }.map_or(0, |t| t.meta().total_count_u64())
}
pub unsafe extern "C" fn sift_tdigest_quantile(td: *mut SiftTDigest, q: f64) -> f64 {
    unsafe {
        let Some(t) = td.as_mut() else {
            return f64::NAN;
        };
        if t.nbuf > 0 {
            or_raise!(compress_in_place(t));
        }
        let cents = c_slice(t.cents, t.ncents as usize);
        eval_quantile(&t.meta(), cents, q)
    }
}
pub unsafe extern "C" fn sift_tdigest_disc(td: *mut SiftTDigest, q: f64) -> f64 {
    unsafe {
        let Some(t) = td.as_mut() else {
            return f64::NAN;
        };
        if t.nbuf > 0 {
            or_raise!(compress_in_place(t));
        }
        let cents = c_slice(t.cents, t.ncents as usize);
        eval_disc(&t.meta(), cents, q)
    }
}
pub unsafe extern "C" fn sift_tdigest_encoded_size(td: *mut SiftTDigest) -> usize {
    // SAFETY: caller guarantees `td` is null or an initialized `SiftTDigest`.
    unsafe {
        let Some(t) = td.as_mut() else {
            return 0;
        };
        if t.nbuf > 0 {
            or_raise!(compress_in_place(t));
        }
        TD_WIRE_HDR_BYTES + (t.ncents as usize) * size_of::<SiftTDigestCentroid>()
    }
}
pub unsafe extern "C" fn sift_tdigest_encode(td: *mut SiftTDigest, dst: *mut u8, cap: usize) -> usize {
    unsafe {
        let (Some(t), out) = (td.as_mut(), c_slice_mut(dst, cap)) else {
            return 0;
        };
        if t.nbuf > 0 {
            or_raise!(compress_in_place(t));
        }
        let cents = c_slice(t.cents, t.ncents as usize);
        encode_wire(&t.meta(), cents, out)
    }
}
pub unsafe extern "C" fn sift_tdigest_decode(td: *mut SiftTDigest, src: *const u8, len: usize) -> bool {
    unsafe {
        let (Some(t), bytes) = (td.as_mut(), c_slice(src, len)) else {
            return false;
        };
        let Some((meta, ncents)) = decode_wire_header(bytes) else {
            return false;
        };
        t.apply_meta(meta);
        t.nbuf = 0;
        if ncents > 0 {
            or_raise!(ensure_cents(t, ncents));
            let dst = c_slice_mut(t.cents, ncents as usize);
            decode_wire_centroids(bytes, dst);
            t.ncents = ncents;
        } else {
            t.ncents = 0;
        }
        true
    }
}
