//! Granule floating-point codecs: ALP (with non-canonical NaN patches),
//! ALP-RD (3-bit left dictionary + right bits + exceptions).
//!
//! All floating-point operations use strict IEEE-754 arithmetic (zero `mul_add`).

use sift_abi::align::align8;
use sift_host::{Host, SiftError};

use crate::chunk::CcChunk;
use crate::kernels::{alprd_decode_f8, read_lsb_bits};

use crate::{P10_F4, corrupt, f8_from_key, read_u16_le, read_u32_le};

/// ALP-RD constants (`src/col/granule/filter.h`).
pub(crate) const ALP_RD_DICT: usize = 8;
pub(crate) const ALP_RD_MIN_LEFT: u8 = 8;
pub(crate) const ALP_RD_MAX_LEFT: u8 = 16;
pub(crate) const ALPRD_HAS_EXC: u8 = 1;
pub(crate) const ALPRD_MAX_TZ: u8 = 48;

/* ===================== Granule ALP (CENC_ALP = 16) ===================== */

const F8_EST_P10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];
const F8_EST_P10I: [i64; 16] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
];
const ALP_FAST_MAX: f64 = 2.0e15;

/// Estimates encoded byte size of `ALP` on a float sample (`sift_f8_est_alp`).
/// Returns `u64::MAX` when fewer than 90% of sampled values encode cleanly.
pub fn est_alp(samp: &[f64], nn: u32, is_f4: bool) -> u64 {
    let sn = samp.len() as u32;
    if sn == 0 {
        return u64::MAX;
    }
    let emax = if is_f4 { 11 } else { 16 };
    let sample_digit = |v: f64, e: usize| -> Option<i64> {
        if is_f4 {
            let x = v as f32;
            if !v.is_finite() || f64::from(x) != v {
                return None;
            }
            let t = x * P10_F4[e];
            if t.abs() >= 16_777_216.0_f32 {
                return None;
            }
            let d = t.round_ties_even() as i64;
            let rt = f64::from(((d as i32) as f32) / P10_F4[e]);
            (rt.to_bits() == v.to_bits()).then_some(d)
        } else {
            let t = v * F8_EST_P10[e];
            if !t.is_finite() || t.abs() >= ALP_FAST_MAX {
                return None;
            }
            let d = t.round_ties_even() as i64;
            let rt = (d as f64) / F8_EST_P10[e];
            (rt.to_bits() == v.to_bits()).then_some(d)
        }
    };

    let mut best = 0u32;
    let mut best_e = 0usize;
    for e in 0..emax {
        let mut cnt = 0u32;
        for &v in samp {
            if sample_digit(v, e).is_some() {
                cnt += 1;
            }
        }
        if cnt > best {
            best = cnt;
            best_e = e;
            if best == sn {
                break;
            }
        }
    }
    if u64::from(best) * 100 < u64::from(sn) * 90 {
        return u64::MAX;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut f = best_e;
    for &v in samp {
        if let Some(r) = sample_digit(v, best_e) {
            lo = lo.min(r);
            hi = hi.max(r);
            while f > 0 && r % F8_EST_P10I[f] != 0 {
                f -= 1;
            }
        }
    }
    let span = (hi as u64).wrapping_sub(lo as u64) / (F8_EST_P10I[f] as u64);
    let bw = if span == 0 {
        0u64
    } else {
        u64::from(64 - span.leading_zeros())
    };
    24 + (u64::from(nn) * bw).div_ceil(8)
        + (u64::from(nn) * u64::from(sn - best) / u64::from(sn)) * 12
}

/// Validated reader for a granule `SIFT_CENC_ALP` chunk (`dec_alp.c`).
#[derive(Debug)]
pub struct AlpChunk<'a> {
    cc: CcChunk<'a>,
    patch_pos: Vec<u32>,
    patch_bits: &'a [u8],
}

impl<'a> AlpChunk<'a> {
    /// Opens and validates a granule `SIFT_CENC_ALP` body of `nn` values.
    pub fn open<H: Host>(
        body: &'a [u8],
        nn: u32,
        verify: bool,
        host: &H,
    ) -> Result<Self, SiftError> {
        if body.len() < 8 {
            return Err(corrupt("ALP chunk header truncated"));
        }
        let blob_len = read_u32_le(body, 0)? as usize;
        let npatch = read_u32_le(body, 4)?;
        let whole = 8usize
            .checked_add(align8(blob_len))
            .ok_or_else(|| corrupt("ALP chunk length overflow"))?;
        if whole > body.len() {
            return Err(corrupt("ALP codec blob truncated"));
        }
        let cc = CcChunk::open_rows(&body[8..8 + blob_len], verify, nn, host)?;
        if npatch == 0 {
            return Ok(Self {
                cc,
                patch_pos: Vec::new(),
                patch_bits: &[],
            });
        }
        let pos_bytes = (npatch as usize)
            .checked_mul(4)
            .ok_or_else(|| corrupt("ALP patch count overflow"))?;
        let pos_padded = align8(pos_bytes);
        let bits_bytes = (npatch as usize)
            .checked_mul(8)
            .ok_or_else(|| corrupt("ALP patch count overflow"))?;
        let need = whole
            .checked_add(pos_padded)
            .and_then(|x| x.checked_add(bits_bytes))
            .ok_or_else(|| corrupt("ALP patch length overflow"))?;
        if need > body.len() {
            return Err(corrupt(format!(
                "the {npatch} patched NaNs of a float chunk do not fit its {} bytes",
                body.len()
            )));
        }
        let mut patch_pos = Vec::with_capacity(npatch as usize);
        let pos_slice = &body[whole..whole + pos_bytes];
        for i in 0..(npatch as usize) {
            let p = read_u32_le(pos_slice, i * 4)?;
            if p >= nn || (i > 0 && p <= patch_pos[i - 1]) {
                return Err(corrupt(format!(
                    "patch {i} of a float chunk is at {p}, out of order or past its {nn} values"
                )));
            }
            patch_pos.push(p);
        }
        let patch_bits = &body[whole + pos_padded..whole + pos_padded + bits_bytes];
        Ok(Self {
            cc,
            patch_pos,
            patch_bits,
        })
    }

    #[inline]
    pub fn chunk(&self) -> &CcChunk<'a> {
        &self.cc
    }

    /// Decodes range `[k0, k0 + out.len())` with exact NaN patches (`sift_alp_f8`).
    pub fn decode_range(&self, k0: u32, out: &mut [f64]) -> Result<(), SiftError> {
        let nn = self.cc.nrows();
        let n = u32::try_from(out.len()).map_err(|_| corrupt("ALP range out of bounds"))?;
        if k0 > nn || n > nn - k0 {
            return Err(corrupt("ALP range out of bounds"));
        }
        if n == 0 {
            return Ok(());
        }
        if k0 == 0 && n == nn {
            self.cc.decode_f8(out)?;
        } else {
            let mut keys = vec![0i64; out.len()];
            self.cc.decode_range(k0, &mut keys)?;
            for (d, &k) in out.iter_mut().zip(keys.iter()) {
                *d = f8_from_key(k);
            }
        }
        let k1 = k0 + n;
        let mut idx = self.patch_pos.partition_point(|&p| p < k0);
        while idx < self.patch_pos.len() && self.patch_pos[idx] < k1 {
            let pos = self.patch_pos[idx];
            let b = &self.patch_bits[idx * 8..idx * 8 + 8];
            out[(pos - k0) as usize] = f64::from_bits(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]));
            idx += 1;
        }
        Ok(())
    }

    /// Decodes all values into `out`.
    pub fn decode_all(&self, out: &mut [f64]) -> Result<(), SiftError> {
        let nn = self.cc.nrows() as usize;
        if out.len() < nn {
            return Err(corrupt("ALP output buffer too small"));
        }
        self.decode_range(0, &mut out[..nn])
    }

    /// Decodes selected rows `idx` (ascending or arbitrary order) (`sift_alp_f8_sel`).
    pub fn decode_sel(&self, idx: &[u32], out: &mut [f64]) -> Result<(), SiftError> {
        if out.len() < idx.len() {
            return Err(corrupt("ALP select output buffer too small"));
        }
        if idx.is_empty() {
            return Ok(());
        }
        let mut keys = vec![0i64; idx.len()];
        self.cc.decode_sel(idx, &mut keys)?;
        for (d, &k) in out[..idx.len()].iter_mut().zip(keys.iter()) {
            *d = f8_from_key(k);
        }
        if !self.patch_pos.is_empty() {
            for (j, &row) in idx.iter().enumerate() {
                if let Ok(pidx) = self.patch_pos.binary_search(&row) {
                    let b = &self.patch_bits[pidx * 8..pidx * 8 + 8];
                    out[j] = f64::from_bits(u64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ]));
                }
            }
        }
        Ok(())
    }
}

/* ===================== Granule ALP-RD (CENC_ALP_RD = 25) ===================== */

/// Estimates byte size of ALP-RD on a sample (`f8_est_alprd`).
pub fn est_alprd<const N: usize>(sample: &[f64; N], sn: u32, nn: u32, tz: u8) -> u64 {
    if sn == 0 {
        return u64::MAX;
    }
    let mut best = u64::MAX;
    for lb in (ALP_RD_MIN_LEFT..=ALP_RD_MAX_LEFT).rev() {
        let mut val = [0u16; N];
        let mut cnt = [0u32; N];
        let (mut nv, mut hits) = (0usize, 0u32);
        let rb = 64 - i32::from(lb) - i32::from(tz);
        if rb < 1 {
            continue;
        }
        for &v in &sample[..sn as usize] {
            let top = (v.to_bits() >> (64 - lb)) as u16;
            let mut d = 0;
            while d < nv && val[d] != top {
                d += 1;
            }
            if d == nv {
                val[nv] = top;
                cnt[nv] = 0;
                nv += 1;
            }
            cnt[d] += 1;
        }
        for k in 1..nv {
            let mut j = k;
            while j > 0 && cnt[j - 1] < cnt[j] {
                cnt.swap(j, j - 1);
                j -= 1;
            }
        }
        for &c in &cnt[..nv.min(ALP_RD_DICT)] {
            hits += c;
        }
        let s_exc = sn - hits;
        if s_exc > sn / 16 {
            continue;
        }
        let cand = 8
            + 16
            + ((nn as u64) * 3).div_ceil(8)
            + ((nn as u64) * (rb as u64)).div_ceil(8)
            + ((nn as u64) * (s_exc as u64) / (sn as u64)) * 4;
        if cand < best {
            best = cand;
        }
    }
    best
}
#[derive(Copy, Clone, Default)]
struct RdTop {
    n: usize,
    left: [u16; ALP_RD_DICT],
    cnt: [u32; ALP_RD_DICT],
}

impl RdTop {
    fn add(&mut self, left: u16, cnt: u32) {
        if self.n == ALP_RD_DICT {
            if cnt <= self.cnt[self.n - 1] {
                return;
            }
            self.n -= 1;
        }
        let mut j = self.n;
        self.n += 1;
        while j > 0 && self.cnt[j - 1] < cnt {
            self.left[j] = self.left[j - 1];
            self.cnt[j] = self.cnt[j - 1];
            j -= 1;
        }
        self.left[j] = left;
        self.cnt[j] = cnt;
    }

    fn from_sorted(pv: &[u16], pn: &[u32], shift: u32) -> Self {
        let mut t = Self::default();
        let mut i = 0usize;
        while i < pv.len() {
            let key = pv[i] >> shift;
            let mut cnt = 0u32;
            while i < pv.len() && (pv[i] >> shift) == key {
                cnt += pn[i];
                i += 1;
            }
            t.add(key, cnt);
        }
        t
    }
}

#[inline]
fn rd_body_len(nn: usize, rb: u8, n_exc: usize) -> u64 {
    (8 + 2 * ALP_RD_DICT
        + align8((nn * 3).div_ceil(8))
        + align8((nn * usize::from(rb)).div_ceil(8))
        + align8(n_exc * 4)) as u64
}

/// Computes the common trailing zero bit count `tz` (`0..=48`) across `vals`.
pub fn alprd_trailing_zeros(vals: &[f64]) -> u8 {
    let mut all_or = 0u64;
    for &v in vals {
        all_or |= v.to_bits();
    }
    if all_or == 0 {
        0
    } else {
        (all_or.trailing_zeros() as u8).min(ALPRD_MAX_TZ)
    }
}

/// Selected ALP-RD dictionary and bit-split parameters for a slice of `f64`s.
#[derive(Copy, Clone, Debug)]
pub struct AlpRdSelection {
    pub lb: u8,
    pub body_len: u64,
    pub n_dict: usize,
    pub dict: [u16; ALP_RD_DICT],
}

/// Searches `ALP_RD_MIN_LEFT..=ALP_RD_MAX_LEFT` for the smallest ALP-RD body.
pub fn alprd_select_best(vals: &[f64], tz: u8) -> Option<AlpRdSelection> {
    let nn = vals.len();
    let mut hist = vec![0u32; 1 << 16];
    for &v in vals {
        hist[(v.to_bits() >> 48) as usize] += 1;
    }
    let mut pv = Vec::new();
    let mut pn = Vec::new();
    for (v, &c) in hist.iter().enumerate() {
        if c != 0 {
            pv.push(v as u16);
            pn.push(c);
        }
    }

    let mut best_len = u64::MAX;
    let mut best_lb = 0u8;
    let mut best = RdTop::default();

    for lb in (ALP_RD_MIN_LEFT..=ALP_RD_MAX_LEFT).rev() {
        let rb_i = 64i32 - i32::from(lb) - i32::from(tz);
        if rb_i < 1 {
            continue;
        }
        let rb = rb_i as u8;
        let top = RdTop::from_sorted(&pv, &pn, u32::from(16 - lb));
        let hits: u32 = top.cnt[..top.n].iter().sum();
        let n_exc = nn - (hits as usize);
        let len = rd_body_len(nn, rb, n_exc);
        if n_exc <= nn / 16 && len < best_len {
            best_len = len;
            best_lb = lb;
            best = top;
        }
    }

    if best_lb == 0 {
        return None;
    }
    let mut dict = [0u16; ALP_RD_DICT];
    dict[..best.n].copy_from_slice(&best.left[..best.n]);
    Some(AlpRdSelection {
        lb: best_lb,
        body_len: best_len,
        n_dict: best.n,
        dict,
    })
}

/// Validated ALP-RD reader (`SiftAlpRd` in `dec_alprd.c`).
#[derive(Debug)]
pub struct AlpRd<'a> {
    codes: &'a [u8],
    rights: &'a [u8],
    exc: &'a [u8],
    nn: u32,
    n_exc: u32,
    nd: u8,
    rb: u8,
    tz: u8,
    dict: [u16; ALP_RD_DICT],
}

impl<'a> AlpRd<'a> {
    /// Opens and validates an `SIFT_CENC_ALP_RD` body of `nn` values (`sift_alp_rd_open`).
    pub fn open(body: &'a [u8], nn: u32) -> Result<Self, SiftError> {
        let head = 8 + ALP_RD_DICT * 2;
        if body.len() < head {
            return Err(corrupt("ALP-RD header truncated"));
        }
        let lb = body[0];
        let nd = body[1];
        let tz = body[2];
        let flags = body[3];
        let n_exc = read_u32_le(body, 4)?;

        if !(ALP_RD_MIN_LEFT..=ALP_RD_MAX_LEFT).contains(&lb)
            || usize::from(nd) > ALP_RD_DICT
            || tz > ALPRD_MAX_TZ
            || lb.saturating_add(tz) >= 64
            || (flags & !ALPRD_HAS_EXC) != 0
            || ((flags & ALPRD_HAS_EXC) == 0 && n_exc != 0)
            || n_exc > nn
        {
            return Err(corrupt(format!(
                "split-bits chunk of {} bytes has invalid parameters for {nn} values (lb={lb}, nd={nd}, tz={tz}, n_exc={n_exc})",
                body.len()
            )));
        }
        let rb = 64 - lb - tz;
        let clen = align8((u64::from(nn) * 3).div_ceil(8) as usize);
        let rlen = align8((u64::from(nn) * u64::from(rb)).div_ceil(8) as usize);
        let elen = align8(
            (n_exc as usize)
                .checked_mul(4)
                .ok_or_else(|| corrupt("ALP-RD exc overflow"))?,
        );
        let need = head
            .checked_add(clen)
            .and_then(|x| x.checked_add(rlen))
            .and_then(|x| x.checked_add(elen))
            .ok_or_else(|| corrupt("ALP-RD length overflow"))?;
        if body.len() < need {
            return Err(corrupt("ALP-RD chunk body truncated"));
        }

        let mut dict = [0u16; ALP_RD_DICT];
        for (i, slot) in dict.iter_mut().enumerate() {
            *slot = read_u16_le(body, 8 + i * 2)?;
        }
        let codes = &body[head..head + clen];
        let rights = &body[head + clen..head + clen + rlen];
        let exc = &body[head + clen + rlen..head + clen + rlen + elen];

        // Validate exception positions are strictly ascending and within `0..nn`.
        let mut prev = 0u32;
        for k in 0..(n_exc as usize) {
            let pos = u32::from(read_u16_le(exc, k * 2)?);
            if pos >= nn || (k > 0 && pos <= prev) {
                return Err(corrupt(
                    "ALP-RD exception positions out of order or out of bounds",
                ));
            }
            prev = pos;
        }

        Ok(Self {
            codes,
            rights,
            exc,
            nn,
            n_exc,
            nd,
            rb,
            tz,
            dict,
        })
    }

    #[inline]
    pub const fn nrows(&self) -> u32 {
        self.nn
    }

    #[inline]
    fn exc_pos(&self, k: u32) -> u32 {
        let off = (k as usize) * 2;
        u32::from(u16::from_le_bytes([self.exc[off], self.exc[off + 1]]))
    }

    #[inline]
    fn exc_left(&self, k: u32) -> u16 {
        let off = (self.n_exc as usize) * 2 + (k as usize) * 2;
        u16::from_le_bytes([self.exc[off], self.exc[off + 1]])
    }

    fn exc_seek(&self, mut lo: u32, target: u32) -> u32 {
        let mut hi = self.n_exc;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if self.exc_pos(m) < target {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        lo
    }

    fn row_f8(&self, i: u32, x: &mut u32) -> Result<f64, SiftError> {
        let code = read_lsb_bits(self.codes, u64::from(i) * 3, 3);
        if code >= u64::from(self.nd) {
            return Err(corrupt(format!(
                "split-bits chunk holds code {code} of table size {}",
                self.nd
            )));
        }
        let mut left = u64::from(self.dict[code as usize]);
        if *x < self.n_exc && self.exc_pos(*x) == i {
            left = u64::from(self.exc_left(*x));
            *x += 1;
        }
        let right = read_lsb_bits(self.rights, u64::from(i) * u64::from(self.rb), self.rb);
        let u = ((left << self.rb) | right) << self.tz;
        Ok(f64::from_bits(u))
    }

    /// Decodes rows `[k0, k0 + out.len())` (`sift_alp_rd_f8`).
    pub fn decode_range(&self, k0: u32, out: &mut [f64]) -> Result<(), SiftError> {
        let n = u32::try_from(out.len()).map_err(|_| corrupt("ALP-RD range out of bounds"))?;
        if k0 > self.nn || n > self.nn - k0 {
            return Err(corrupt("ALP-RD range out of bounds"));
        }
        if n == 0 {
            return Ok(());
        }
        if !alprd_decode_f8(
            self.codes,
            self.rights,
            &self.dict,
            self.nd,
            self.rb,
            self.tz,
            k0,
            out,
        ) {
            return Err(corrupt("split-bits chunk holds invalid dictionary code"));
        }
        if self.n_exc > 0 {
            let k1 = k0 + n;
            let rmask = ((1u64 << self.rb) - 1) << self.tz;
            let lshift = u32::from(self.rb) + u32::from(self.tz);
            let mut x = self.exc_seek(0, k0);
            while x < self.n_exc {
                let pos = self.exc_pos(x);
                if pos >= k1 {
                    break;
                }
                let l = u64::from(self.exc_left(x));
                let slot = &mut out[(pos - k0) as usize];
                let u = (slot.to_bits() & rmask) | (l << lshift);
                *slot = f64::from_bits(u);
                x += 1;
            }
        }
        Ok(())
    }

    /// Decodes all `nn` doubles into `out`.
    pub fn decode_all(&self, out: &mut [f64]) -> Result<(), SiftError> {
        let nn = self.nn as usize;
        if out.len() < nn {
            return Err(corrupt("ALP-RD output buffer too small"));
        }
        self.decode_range(0, &mut out[..nn])
    }

    /// Decodes selected rows `idx` (`sift_alp_rd_f8_sel`).
    pub fn decode_sel(&self, idx: &[u32], out: &mut [f64]) -> Result<(), SiftError> {
        if out.len() < idx.len() {
            return Err(corrupt("ALP-RD select output buffer too small"));
        }
        let nn = self.nn;
        let nd = u64::from(self.nd);
        let rb = self.rb;
        let tz = self.tz;
        if self.n_exc == 0 {
            for (k, &row) in idx.iter().enumerate() {
                if row >= nn {
                    return Err(corrupt(format!(
                        "row {row} is out of bounds for ALP-RD chunk of {nn} values"
                    )));
                }
                let r64 = u64::from(row);
                let code = read_lsb_bits(self.codes, r64 * 3, 3);
                if code >= nd {
                    return Err(corrupt(format!(
                        "split-bits chunk holds code {code} of table size {}",
                        self.nd
                    )));
                }
                let left = u64::from(self.dict[code as usize]);
                let right = read_lsb_bits(self.rights, r64 * u64::from(rb), rb);
                let u = ((left << rb) | right) << tz;
                out[k] = f64::from_bits(u);
            }
            return Ok(());
        }
        let mut x = 0u32;
        for (k, &row) in idx.iter().enumerate() {
            if row >= nn {
                return Err(corrupt(format!(
                    "row {row} is out of bounds for ALP-RD chunk of {nn} values"
                )));
            }
            if k > 0 && row > idx[k - 1] {
                if x < self.n_exc && self.exc_pos(x) < row {
                    x += 1;
                    if x < self.n_exc && self.exc_pos(x) < row {
                        x = self.exc_seek(x, row);
                    }
                }
            } else {
                x = self.exc_seek(0, row);
            }
            out[k] = self.row_f8(row, &mut x)?;
        }
        Ok(())
    }
}
