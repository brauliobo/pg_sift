//! Positional block codec (`posblk`, Format 4+) and LEB128 position record decoder.
//!
//! Matches `src/bm25/posblk.c` and `src/bm25/pos.c` bit-for-bit.

use sift_abi::varint::put_varint;
use sift_host::SiftError;

use crate::varint::get_varint_u32;

pub const SIFT_POS_EVERY: usize = 32;
pub const SIFT_POS_SHIFT: u32 = 5;

const BLK_WIDTH_MASK: u8 = 0x3F;
const BLK_MULTI: u8 = 0x40;
const BLK_RAW: u8 = 0x80;
const RICE_BITS: usize = 4;
const RICE_MAX: usize = 15;

fn walk_pos_record(
    src: &[u8],
    mut out: Option<&mut Vec<u32>>,
    checked_add: bool,
) -> Result<(usize, u32, u32), SiftError> {
    let mut p = 0usize;
    let (v, u) = get_varint_u32(src).ok_or_else(|| SiftError::CorruptIndex {
        msg: "truncated position record header".to_owned(),
        detail: String::new(),
    })?;
    p += u;
    let mut pos = v >> 1;
    let cnt = if (v & 1) != 0 {
        let (n2, u2) = get_varint_u32(&src[p..]).ok_or_else(|| SiftError::CorruptIndex {
            msg: "truncated position record count".to_owned(),
            detail: String::new(),
        })?;
        p += u2;
        if u64::from(n2) + 1 > (src.len() - p) as u64 {
            return Err(SiftError::CorruptIndex {
                msg: "position record count exceeds remaining bytes".to_owned(),
                detail: String::new(),
            });
        }
        n2 + 2
    } else {
        1
    };
    if let Some(vec) = out.as_deref_mut() {
        vec.reserve(cnt as usize);
        vec.push(pos);
    }
    for _ in 1..cnt {
        let (g, ug) = get_varint_u32(&src[p..]).ok_or_else(|| SiftError::CorruptIndex {
            msg: "truncated position gap".to_owned(),
            detail: String::new(),
        })?;
        p += ug;
        pos = if checked_add {
            pos.checked_add(g + 1)
                .ok_or_else(|| SiftError::CorruptIndex {
                    msg: "position overflow".to_owned(),
                    detail: String::new(),
                })?
        } else {
            pos.wrapping_add(g + 1)
        };
        if let Some(vec) = out.as_deref_mut() {
            vec.push(pos);
        }
    }
    Ok((p, cnt, pos))
}

/// Decodes one LEB128 position record at `src`, returning `(positions, bytes_consumed)`.
pub fn pos_decode_record(src: &[u8]) -> Result<(Vec<u32>, usize), SiftError> {
    let mut out = Vec::new();
    let (used, _, _) = walk_pos_record(src, Some(&mut out), true)?;
    Ok((out, used))
}

/// Skips one LEB128 position record, returning `(bytes_consumed, count, last_pos)`.
pub fn pos_skip(src: &[u8]) -> Result<(usize, u32, u32), SiftError> {
    walk_pos_record(src, None, false)
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    n: usize,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, acc: 0, n: 0 }
    }

    fn put(&mut self, v: u64, nb: usize) {
        if nb == 0 {
            return;
        }
        self.acc |= v << self.n;
        self.n += nb;
        while self.n >= 32 {
            self.out.extend_from_slice(&(self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.n -= 32;
        }
    }

    fn unary(&mut self, mut q: u32) {
        while q >= 32 {
            self.put(0, 32);
            q -= 32;
        }
        self.put(1u64 << q, (q + 1) as usize);
    }

    fn finish(mut self) {
        while self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n = self.n.saturating_sub(8);
        }
    }
}

#[inline]
const fn leftmost_one_pos32(v: u32) -> u32 {
    31 - v.leading_zeros()
}

#[inline]
const fn leftmost_one_pos64(v: u64) -> u32 {
    63 - v.leading_zeros()
}

pub fn rice_param(n: u32, sum: u64) -> (usize, u64) {
    let mean_plus_1 = sum / u64::from(n) + 1;
    let lo = (leftmost_one_pos64(mean_plus_1) as usize)
        .saturating_sub(1)
        .min(RICE_MAX);
    let mut best = lo;
    let mut best_bits = u64::MAX;
    for kr in lo..=(lo + 2).min(RICE_MAX) {
        let b = u64::from(n) * (kr as u64) + (sum >> kr);
        if b < best_bits {
            best_bits = b;
            best = kr;
        }
    }
    (best, best_bits + u64::from(n))
}

/// Encodes `k` (`1..=32`) contiguous LEB128 position records from `raw` into a Format 4+
/// `posblk` block appended to `out` (`sift_posblk_put`).
pub fn posblk_put(raw: &[u8], k: usize, out: &mut Vec<u8>) -> Result<(), SiftError> {
    let mut first = [0u32; SIFT_POS_EVERY];
    let mut cnt = [1u32; SIFT_POS_EVERY];
    let mut gap_starts = [0usize; SIFT_POS_EVERY];
    let mut ngap = 0u32;
    let mut maxfirst = 0u32;
    let mut multi = 0u32;
    let mut gsum = 0u64;
    let mut p = 0usize;

    for i in 0..k {
        let (v, u) = get_varint_u32(&raw[p..]).ok_or_else(|| SiftError::CorruptData {
            msg: "truncated raw position record".to_owned(),
            detail: String::new(),
        })?;
        p += u;
        first[i] = v >> 1;
        maxfirst |= first[i];
        cnt[i] = 1;
        if (v & 1) != 0 {
            let (n2, u2) = get_varint_u32(&raw[p..]).ok_or_else(|| SiftError::CorruptData {
                msg: "truncated raw position count".to_owned(),
                detail: String::new(),
            })?;
            p += u2;
            cnt[i] = n2 + 2;
            multi |= 1u32 << i;
            gap_starts[i] = p;
            ngap += cnt[i] - 1;
            for _ in 1..cnt[i] {
                let (g, ug) = get_varint_u32(&raw[p..]).ok_or_else(|| SiftError::CorruptData {
                    msg: "truncated raw position gap".to_owned(),
                    detail: String::new(),
                })?;
                p += ug;
                gsum += u64::from(g);
            }
        }
    }

    let wf = if maxfirst != 0 {
        (leftmost_one_pos32(maxfirst) + 1) as usize
    } else {
        0
    };
    let mut bits = (k as u64) * (wf as u64);
    let mut kr = 0usize;
    if multi != 0 {
        let (r_k, gbits) = rice_param(ngap, gsum);
        kr = r_k;
        bits += (k as u64) + (RICE_BITS as u64) + gbits;
        for (i, &c) in cnt.iter().enumerate().take(k) {
            if ((multi >> i) & 1) != 0 {
                bits += 2 * u64::from(leftmost_one_pos32(c - 1)) + 1;
            }
        }
    }

    if bits.div_ceil(8) > raw.len() as u64 {
        out.push(BLK_RAW);
        out.extend_from_slice(raw);
        return Ok(());
    }

    out.push((wf as u8) | if multi != 0 { BLK_MULTI } else { 0 });
    let mut bw = BitWriter::new(out);
    if multi != 0 {
        bw.put(u64::from(multi), k);
    }
    for &f in &first[..k] {
        bw.put(u64::from(f), wf);
    }
    if multi != 0 {
        bw.put(kr as u64, RICE_BITS);
        for (i, &c) in cnt.iter().enumerate().take(k) {
            if ((multi >> i) & 1) == 0 {
                continue;
            }
            let nb = leftmost_one_pos32(c - 1);
            bw.unary(nb);
            let mask = (1u32 << nb) - 1;
            bw.put(u64::from((c - 1) & mask), nb as usize);
        }
        if kr > 0 {
            let rmask = (1u32 << kr) - 1;
            for i in 0..k {
                if cnt[i] > 1 {
                    let mut q = gap_starts[i];
                    for _ in 1..cnt[i] {
                        if let Some((g, ug)) = get_varint_u32(&raw[q..]) {
                            q += ug;
                            bw.put(u64::from(g & rmask), kr);
                        }
                    }
                }
            }
        }
        for i in 0..k {
            if cnt[i] > 1 {
                let mut q = gap_starts[i];
                for _ in 1..cnt[i] {
                    if let Some((g, ug)) = get_varint_u32(&raw[q..]) {
                        q += ug;
                        bw.unary(g >> kr);
                    }
                }
            }
        }
    }
    bw.finish();
    Ok(())
}

#[inline]
pub fn br_load64(b: &[u8], byte_off: usize) -> u64 {
    let mut tmp = [0u8; 8];
    if byte_off < b.len() {
        let take = (b.len() - byte_off).min(8);
        tmp[..take].copy_from_slice(&b[byte_off..byte_off + take]);
    }
    u64::from_le_bytes(tmp)
}

#[inline]
pub fn br_get(b: &[u8], bp: u64, nb: usize) -> u64 {
    if nb == 0 {
        return 0;
    }
    let x = br_load64(b, (bp >> 3) as usize);
    (x >> (bp & 7)) & ((1u64 << nb) - 1)
}

pub fn br_unary(b: &[u8], bp: &mut u64, nbits: u64) -> Option<u32> {
    let mut n = 0u64;
    loop {
        if *bp >= nbits {
            return None;
        }
        let x = br_load64(b, (*bp >> 3) as usize) >> (*bp & 7);
        if x != 0 {
            let z = u64::from(x.trailing_zeros());
            *bp += z + 1;
            n += z;
            if *bp <= nbits && n <= u64::from(u32::MAX) {
                return Some(n as u32);
            }
            return None;
        }
        n += 56;
        *bp += 56;
    }
}

/// Decoded random-access view over one Format 4+ positional block (`SiftPosBlk`).
#[derive(Clone, Debug)]
pub struct PosBlk {
    data: Vec<u8>,
    nbits: u64,
    k: usize,
    raw: bool,
    wf: usize,
    multi: u32,
    kr: usize,
    first_bp: u64,
    rb: u64,
    ub: u64,
    end_bp: u64,
    cnt: [u32; SIFT_POS_EVERY],
    gofs: [u64; SIFT_POS_EVERY + 1],
}

impl PosBlk {
    /// Opens and validates a `posblk` block of `k` (`1..=32`) postings (`sift_posblk_open`).
    pub fn open(bytes: &[u8], k: usize) -> Result<Self, SiftError> {
        let corrupt = || SiftError::CorruptIndex {
            msg: "malformed posblk position block".to_owned(),
            detail: String::new(),
        };
        if bytes.is_empty() || k == 0 || k > SIFT_POS_EVERY {
            return Err(corrupt());
        }
        let nbits = (bytes.len() as u64) * 8;
        let mut cnt = [1u32; SIFT_POS_EVERY];
        let mut gofs = [0u64; SIFT_POS_EVERY + 1];

        if (bytes[0] & BLK_RAW) != 0 {
            if bytes[0] != BLK_RAW {
                return Err(corrupt());
            }
            let mut q = 1usize;
            for i in 0..k {
                gofs[i] = q as u64;
                let (v, u) = get_varint_u32(&bytes[q..]).ok_or_else(corrupt)?;
                q += u;
                let mut c = 1u32;
                if (v & 1) != 0 {
                    let (n2, u2) = get_varint_u32(&bytes[q..]).ok_or_else(corrupt)?;
                    q += u2;
                    if u64::from(n2) + 1 > (bytes.len() - q) as u64 {
                        return Err(corrupt());
                    }
                    c = n2 + 2;
                    for _ in 1..c {
                        let (_, ug) = get_varint_u32(&bytes[q..]).ok_or_else(corrupt)?;
                        q += ug;
                    }
                }
                cnt[i] = c;
            }
            gofs[k] = q as u64;
            if q != bytes.len() {
                return Err(corrupt());
            }
            return Ok(Self {
                data: bytes.to_vec(),
                nbits,
                k,
                raw: true,
                wf: 0,
                multi: 0,
                kr: 0,
                first_bp: 0,
                rb: 0,
                ub: 0,
                end_bp: nbits,
                cnt,
                gofs,
            });
        }

        let wf = usize::from(bytes[0] & BLK_WIDTH_MASK);
        if wf > 32 {
            return Err(corrupt());
        }
        let mut bp = 8u64;
        let has_multi = (bytes[0] & BLK_MULTI) != 0;
        let multi = if has_multi {
            let m = br_get(bytes, bp, k) as u32;
            bp += k as u64;
            m
        } else {
            0
        };
        let first_bp = bp;
        bp += (k as u64) * (wf as u64);
        let end_bp = bp;
        if bp > nbits || has_multi != (multi != 0) {
            return Err(corrupt());
        }

        let mut kr = 0usize;
        let mut rb = 0u64;
        let mut ub = 0u64;
        if multi != 0 {
            if bp + (RICE_BITS as u64) > nbits {
                return Err(corrupt());
            }
            kr = br_get(bytes, bp, RICE_BITS) as usize;
            bp += RICE_BITS as u64;
            let mut gaps = 0u64;
            for i in 0..k {
                gofs[i] = gaps;
                cnt[i] = 1;
                if ((multi >> i) & 1) == 0 {
                    continue;
                }
                let nb = br_unary(bytes, &mut bp, nbits).ok_or_else(corrupt)?;
                if nb > 31 {
                    return Err(corrupt());
                }
                let x = (1u32 << nb) | (br_get(bytes, bp, nb as usize) as u32);
                bp += u64::from(nb);
                if bp > nbits || u64::from(x) > nbits || x == u32::MAX {
                    return Err(corrupt());
                }
                cnt[i] = x + 1;
                gaps += u64::from(x);
            }
            gofs[k] = gaps;
            rb = bp;
            ub = bp + gaps * (kr as u64);
            if ub + gaps > nbits {
                return Err(corrupt());
            }
        }

        Ok(Self {
            data: bytes.to_vec(),
            nbits,
            k,
            raw: false,
            wf,
            multi,
            kr,
            first_bp,
            rb,
            ub,
            end_bp,
            cnt,
            gofs,
        })
    }

    pub const fn posting_count(&self, i: usize) -> u32 {
        self.cnt[i]
    }

    fn unary_seek(&self, target_gap: u64) -> Option<u64> {
        let mut upos = self.ub;
        let mut skip = target_gap;
        while skip > 0 {
            if upos >= self.nbits {
                return None;
            }
            let sh = upos & 7;
            let mut x = br_load64(&self.data, (upos >> 3) as usize) >> sh;
            let c = u64::from(x.count_ones());
            if c < skip {
                skip -= c;
                upos += 64 - sh;
                continue;
            }
            while skip > 1 {
                x &= x - 1;
                skip -= 1;
            }
            upos += u64::from(x.trailing_zeros()) + 1;
            skip = 0;
        }
        (upos <= self.nbits).then_some(upos)
    }

    /// Decodes the sorted occurrence positions of posting `i` (`0..self.k`) (`sift_posblk_get`).
    pub fn get(&self, i: usize) -> Result<Vec<u32>, SiftError> {
        let corrupt = || SiftError::CorruptIndex {
            msg: "corrupt posblk posting".to_owned(),
            detail: String::new(),
        };
        if i >= self.k {
            return Err(corrupt());
        }
        let n = self.cnt[i] as usize;
        if self.raw {
            let start = self.gofs[i] as usize;
            let end = self.gofs[i + 1] as usize;
            let (positions, _) = pos_decode_record(&self.data[start..end])?;
            return Ok(positions);
        }
        let mut pos = br_get(
            &self.data,
            self.first_bp + (i as u64) * (self.wf as u64),
            self.wf,
        ) as u32;
        let mut out = Vec::with_capacity(n);
        out.push(pos);
        if n == 1 {
            return Ok(out);
        }
        let mut upos = self.unary_seek(self.gofs[i]).ok_or_else(corrupt)?;
        let mut rbp = self.rb + self.gofs[i] * (self.kr as u64);
        for _ in 1..n {
            let q = br_unary(&self.data, &mut upos, self.nbits).ok_or_else(corrupt)?;
            let rem = br_get(&self.data, rbp, self.kr) as u32;
            rbp += self.kr as u64;
            let g = (q << self.kr) | rem;
            pos = pos.checked_add(g + 1).ok_or_else(corrupt)?;
            out.push(pos);
        }
        Ok(out)
    }

    /// Converts posting `i` back to an LEB128 position record (`sift_posblk_record`).
    pub fn to_leb_record(&self, i: usize) -> Result<Vec<u8>, SiftError> {
        if self.raw {
            let start = self.gofs[i] as usize;
            let end = self.gofs[i + 1] as usize;
            return Ok(self.data[start..end].to_vec());
        }
        let positions = self.get(i)?;
        let mut out = Vec::new();
        put_varint(
            &mut out,
            (u64::from(positions[0]) << 1) | u64::from(positions.len() > 1),
        );
        if positions.len() > 1 {
            put_varint(&mut out, (positions.len() - 2) as u64);
            let mut prev = positions[0];
            for &p in &positions[1..] {
                put_varint(&mut out, u64::from(p - prev - 1));
                prev = p;
            }
        }
        Ok(out)
    }

    /// Verifies that the bit stream ends cleanly at the final byte boundary.
    pub fn verify_end(&self) -> bool {
        if self.raw {
            return true;
        }
        if self.multi != 0 {
            let Some(upos) = self.unary_seek(self.gofs[self.k]) else {
                return false;
            };
            upos.div_ceil(8) == self.nbits / 8
        } else {
            self.end_bp.div_ceil(8) == self.nbits / 8
        }
    }
}
