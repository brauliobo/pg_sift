//! Granule floating-point codecs: ALP (with non-canonical NaN patches),
//! ALP-RD (3-bit left dictionary + right bits + exceptions), and 8-plane
//! `FLOAT_BSS`, mirroring `src/col/granule/{enc_alp,dec_alp,enc,dec_alprd}.c`.
//!
//! All floating-point operations use strict IEEE-754 arithmetic (zero `mul_add`).

use sift_abi::align::align8;
use sift_host::{Host, SiftError};

use crate::chunk::{CcChunk, CcKind, encode_chunk};
use crate::kernels::{
    alprd_decode_f8, bss_decode_f8, bss_encode_f8, read_lsb_bits, write_lsb_bits,
};
use crate::policy::{CcAlg, CcPolicy};
use crate::{
    CC_UPGRADE_HINT, P10_F4, colz_available, colz_compress, colz_decompress, corrupt, f8_from_key,
    f8_key, pad8, put_u32_le, read_u16_le, read_u32_le,
};

/// Granule chunk encoding tags (`SIFT_CENC_*`).
pub const CENC_ALP: u16 = 16;
pub const CENC_FLOAT_BSS: u16 = 20;
pub const CENC_ALP_RD: u16 = 25;

/// ALP-RD constants (`src/col/granule/filter.h`).
pub const ALP_RD_DICT: usize = 8;
pub const ALP_RD_MIN_LEFT: u8 = 8;
pub const ALP_RD_MAX_LEFT: u8 = 16;
pub const ALPRD_HAS_EXC: u8 = 1;
pub const ALPRD_MAX_TZ: u8 = 48;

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

#[inline]
fn alp_patched(v: f64, key: i64) -> bool {
    v.is_nan() && v.to_bits() != f8_from_key(key).to_bits()
}

/// Byte length of the NaN patch section following an ALP `0xC5` blob.
#[inline]
pub const fn alp_patch_len(npatch: u32) -> usize {
    if npatch == 0 {
        0
    } else {
        align8((npatch as usize) * 4) + (npatch as usize) * 8
    }
}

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

/// Encodes `vals` into a granule `SIFT_CENC_ALP` chunk body (`put_alp` + `sift_alp_put`).
///
/// Layout:
/// `[u32 blob_len, u32 npatch, CcChunk(F4|F8) blob padded to 8B,
///   (if npatch > 0) u32 patch_pos[npatch] padded to 8B, f64 patch_bits[npatch]]`.
pub fn encode_alp_chunk<H: Host>(
    out: &mut Vec<u8>,
    vals: &[f64],
    is_f4: bool,
    pol: &CcPolicy,
    host: &H,
) -> Result<u32, SiftError> {
    let mut keys = Vec::with_capacity(vals.len());
    let mut npatch = 0u32;
    for &v in vals {
        let k = f8_key(v);
        if alp_patched(v, k) {
            npatch += 1;
        }
        keys.push(k);
    }
    let mut blob = Vec::new();
    let kind = if is_f4 { CcKind::F4 } else { CcKind::F8 };
    encode_chunk(&mut blob, kind, &keys, None, pol, host)?;

    put_u32_le(out, blob.len() as u32);
    put_u32_le(out, npatch);
    out.extend_from_slice(&blob);
    pad8(out);

    if npatch > 0 {
        for (i, (&v, &k)) in vals.iter().zip(keys.iter()).enumerate() {
            if alp_patched(v, k) {
                put_u32_le(out, i as u32);
            }
        }
        pad8(out);
        for (&v, &k) in vals.iter().zip(keys.iter()) {
            if alp_patched(v, k) {
                out.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
    }
    Ok(npatch)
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

    #[inline]
    pub fn npatch(&self) -> usize {
        self.patch_pos.len()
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
pub fn est_alprd(vals: &[f64], nn: u32, tz: u8) -> u64 {
    let sn = vals.len();
    if sn == 0 {
        return u64::MAX;
    }
    let ubits: Vec<u64> = vals.iter().map(|&v| v.to_bits()).collect();
    let mut best = u64::MAX;

    for lb in (ALP_RD_MIN_LEFT..=ALP_RD_MAX_LEFT).rev() {
        let rb = 64i32 - i32::from(lb) - i32::from(tz);
        if rb < 1 {
            continue;
        }
        let mut val_cnt: Vec<(u16, u32)> = Vec::new();
        for &u in &ubits {
            let top = (u >> (64 - u32::from(lb))) as u16;
            if let Some(entry) = val_cnt.iter_mut().find(|(k, _)| *k == top) {
                entry.1 += 1;
            } else {
                val_cnt.push((top, 1));
            }
        }
        val_cnt.sort_unstable_by_key(|b| std::cmp::Reverse(b.1));
        let hits: u32 = val_cnt.iter().take(ALP_RD_DICT).map(|&(_, c)| c).sum();
        let s_exc = (sn as u32) - hits;
        if s_exc > (sn as u32) / 16 {
            continue;
        }
        let cand = 8
            + 16
            + (u64::from(nn) * 3).div_ceil(8)
            + (u64::from(nn) * (rb as u64)).div_ceil(8)
            + (u64::from(nn) * u64::from(s_exc) / (sn as u64)) * 4;
        best = best.min(cand);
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

/// Encodes `vals` into a granule `SIFT_CENC_ALP_RD` body (`put_alp_rd`).
///
/// Returns `Ok(true)` if encoded (fits `raw_cap` and `<= nn / 16` exceptions),
/// or `Ok(false)` (leaving `out` untouched) when ALP-RD does not beat `raw_cap`.
/// Pass `raw_cap = u64::MAX` to encode whenever the `<= nn / 16` exception
/// threshold is met.
pub fn encode_alprd(out: &mut Vec<u8>, vals: &[f64], raw_cap: u64) -> Result<bool, SiftError> {
    let nn = vals.len();
    if nn == 0 {
        return Ok(false);
    }
    if nn > usize::from(u16::MAX) + 1 {
        return Err(SiftError::limit(
            format!("ALP-RD chunk has {nn} rows, max is 65536"),
            "Split values into granule-sized chunks.",
        ));
    }
    let tz = alprd_trailing_zeros(vals);
    let Some(sel) = alprd_select_best(vals, tz) else {
        return Ok(false);
    };
    if sel.body_len >= raw_cap {
        return Ok(false);
    }

    let lb = sel.lb;
    let rb = 64 - lb - tz;
    let clen = align8((nn * 3).div_ceil(8));
    let rlen = align8((nn * usize::from(rb)).div_ceil(8));
    let mut codes = vec![0u8; clen];
    let mut rights = vec![0u8; rlen];
    let dict = sel.dict;
    let n_dict = sel.n_dict;

    let mut exc_pos: Vec<u16> = Vec::new();
    let mut exc_left: Vec<u16> = Vec::new();
    let rmask = if rb >= 64 { u64::MAX } else { (1u64 << rb) - 1 };

    for (i, &v) in vals.iter().enumerate() {
        let u = v.to_bits();
        let left = (u >> (64 - u32::from(lb))) as u16;
        let code = match dict[..n_dict].iter().position(|&d| d == left) {
            Some(pos) => pos as u64,
            None => {
                exc_pos.push(i as u16);
                exc_left.push(left);
                0
            }
        };
        write_lsb_bits(&mut codes, (i as u64) * 3, code, 3);
        write_lsb_bits(
            &mut rights,
            (i as u64) * u64::from(rb),
            (u >> tz) & rmask,
            rb,
        );
    }

    let n_exc = exc_pos.len() as u32;
    let mut hdr = [0u8; 8];
    hdr[0] = lb;
    hdr[1] = n_dict as u8;
    hdr[2] = tz;
    hdr[3] = if n_exc > 0 { ALPRD_HAS_EXC } else { 0 };
    hdr[4..8].copy_from_slice(&n_exc.to_le_bytes());

    out.extend_from_slice(&hdr);
    for &d in &dict {
        out.extend_from_slice(&d.to_le_bytes());
    }
    out.extend_from_slice(&codes);
    out.extend_from_slice(&rights);
    if n_exc > 0 {
        for &p in &exc_pos {
            out.extend_from_slice(&p.to_le_bytes());
        }
        for &l in &exc_left {
            out.extend_from_slice(&l.to_le_bytes());
        }
        pad8(out);
    }
    Ok(true)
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
    pub const fn n_exc(&self) -> u32 {
        self.n_exc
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

/* ===================== Granule FLOAT_BSS (CENC_FLOAT_BSS = 20) ===================== */

/// Encodes `vals` into 8 contiguous byte planes (`put_f8_bss`).
pub fn encode_float_bss(vals: &[f64], out: &mut Vec<u8>) {
    let start = out.len();
    out.resize(start + vals.len() * 8, 0);
    bss_encode_f8(vals, &mut out[start..]);
}

/// Decodes range `[k0, k0 + out.len())` from 8-plane `FLOAT_BSS`.
pub fn decode_float_bss_range(
    planes: &[u8],
    nvals: usize,
    k0: usize,
    out: &mut [f64],
) -> Result<(), SiftError> {
    let need = nvals
        .checked_mul(8)
        .ok_or_else(|| corrupt("FLOAT_BSS length overflow"))?;
    if planes.len() < need {
        return Err(corrupt("FLOAT_BSS planes truncated"));
    }
    let end = k0
        .checked_add(out.len())
        .ok_or_else(|| corrupt("FLOAT_BSS range overflow"))?;
    if end > nvals {
        return Err(corrupt("FLOAT_BSS range out of bounds"));
    }
    if !out.is_empty() {
        bss_decode_f8(planes, nvals, k0, out);
    }
    Ok(())
}

/// Decodes all `nvals` doubles from 8-plane `FLOAT_BSS`.
pub fn decode_float_bss(planes: &[u8], nvals: usize, out: &mut [f64]) -> Result<(), SiftError> {
    if out.len() < nvals {
        return Err(corrupt("FLOAT_BSS output buffer too small"));
    }
    decode_float_bss_range(planes, nvals, 0, &mut out[..nvals])
}

/// Decodes selected rows `idx` from 8-plane `FLOAT_BSS`.
pub fn decode_float_bss_sel(
    planes: &[u8],
    nvals: usize,
    idx: &[u32],
    out: &mut [f64],
) -> Result<(), SiftError> {
    let need = nvals
        .checked_mul(8)
        .ok_or_else(|| corrupt("FLOAT_BSS length overflow"))?;
    if planes.len() < need {
        return Err(corrupt("FLOAT_BSS planes truncated"));
    }
    if out.len() < idx.len() {
        return Err(corrupt("FLOAT_BSS select output buffer too small"));
    }
    for (k, &row) in idx.iter().enumerate() {
        let r = row as usize;
        if r >= nvals {
            return Err(corrupt("FLOAT_BSS row out of bounds"));
        }
        out[k] = f64::from_le_bytes([
            planes[r],
            planes[nvals + r],
            planes[2 * nvals + r],
            planes[3 * nvals + r],
            planes[4 * nvals + r],
            planes[5 * nvals + r],
            planes[6 * nvals + r],
            planes[7 * nvals + r],
        ]);
    }
    Ok(())
}

/// Encodes `vals` with 8-plane `FLOAT_BSS` and compresses via `Host`.
pub fn encode_float_bss_compressed<H: Host>(
    vals: &[f64],
    alg: CcAlg,
    level: i32,
    host: &H,
) -> Result<Vec<u8>, SiftError> {
    if !colz_available(host, alg) {
        return Err(SiftError::unsupported(
            format!("compression algorithm {alg:?} is not available in this host"),
            CC_UPGRADE_HINT,
        ));
    }
    let mut planes = Vec::with_capacity(vals.len() * 8);
    encode_float_bss(vals, &mut planes);
    match colz_compress(host, alg, level, &planes)? {
        Some(buf) => Ok(buf),
        None => Err(SiftError::Invariant {
            msg: "host compression produced empty output".to_owned(),
        }),
    }
}

/// Decompresses and decodes a compressed `FLOAT_BSS` stream via `Host`.
pub fn decode_float_bss_compressed<H: Host>(
    src: &[u8],
    nvals: usize,
    alg: CcAlg,
    host: &H,
    out: &mut [f64],
) -> Result<(), SiftError> {
    let raw_len = nvals
        .checked_mul(8)
        .ok_or_else(|| corrupt("FLOAT_BSS length overflow"))?;
    if out.len() < nvals {
        return Err(corrupt("FLOAT_BSS output buffer too small"));
    }
    let mut planes = vec![0u8; raw_len];
    colz_decompress(host, alg, src, &mut planes)?;
    decode_float_bss(&planes, nvals, out)
}
