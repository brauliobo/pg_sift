//! `KLL1` single-sketch wire encoder, validator, and decoder.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use super::{
    KLL_K_MAX, KLL_K_MIN, KLL_MAGIC, KLL_MAX_LEVELS, KLL_VERSION, KLL_WIRE_HDR_LEN, Kll, align8,
    corrupt, crc32c_with_hole, invalid_param, total_cap,
};

const NEG_ZERO_BITS: u64 = 0x8000_0000_0000_0000;

#[inline]
fn sane_double(bits: u64) -> bool {
    !f64::from_bits(bits).is_nan() && bits != NEG_ZERO_BITS
}

impl Kll {
    /// Encodes the sketch to a `KLL1` wire blob (exact parity with `sift_kll_encode`).
    pub fn encode(&self) -> Vec<u8> {
        let len = self.wire_size();
        let mut out = vec![0u8; len];
        let _ = self.encode_into(&mut out);
        out
    }

    /// Encodes the sketch into a caller-supplied buffer, returning bytes written.
    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, SiftError> {
        let len = self.wire_size();
        if out.len() < len {
            return Err(invalid_param(
                "output buffer too small for KLL wire encoding",
            ));
        }
        let buf = &mut out[..len];
        buf.fill(0);

        let nlevels = self.levels.len();
        let nitems = self.size();
        let pre = KLL_WIRE_HDR_LEN + align8(2 * nlevels);

        buf[0..4].copy_from_slice(&KLL_MAGIC.to_le_bytes());
        buf[4..6].copy_from_slice(&self.k.to_le_bytes());
        buf[6] = KLL_VERSION;
        buf[7] = nlevels as u8;
        buf[8..16].copy_from_slice(&self.n.to_le_bytes());
        let min_bits = if self.n != 0 { self.min.to_bits() } else { 0 };
        let max_bits = if self.n != 0 { self.max.to_bits() } else { 0 };
        buf[16..24].copy_from_slice(&min_bits.to_le_bytes());
        buf[24..32].copy_from_slice(&max_bits.to_le_bytes());
        buf[32..40].copy_from_slice(&self.rng.to_le_bytes());
        buf[40..48].copy_from_slice(&self.parity_bits.to_le_bytes());
        buf[48..52].copy_from_slice(&nitems.to_le_bytes());

        let mut item_off = pre;
        for (h, lvl) in self.levels.iter().enumerate() {
            let c = lvl.len();
            let cnt_off = KLL_WIRE_HDR_LEN + 2 * h;
            buf[cnt_off..cnt_off + 2].copy_from_slice(&(c as u16).to_le_bytes());

            let sorted_l0;
            let slice: &[f64] = if h == 0 && !self.l0_sorted {
                let mut tmp = lvl.clone();
                sift_host::sort::sort_unstable_by(&mut tmp[..], &mut |a, b| f64::total_cmp(a, b));
                sorted_l0 = tmp;
                &sorted_l0
            } else {
                lvl
            };
            for &v in slice {
                buf[item_off..item_off + 8].copy_from_slice(&v.to_bits().to_le_bytes());
                item_off += 8;
            }
        }

        let crc = crc32c_with_hole(buf, KLL_WIRE_HDR_LEN, 52);
        buf[52..56].copy_from_slice(&crc.to_le_bytes());
        Ok(len)
    }

    /// Strictly validates an untrusted `KLL1` wire blob (exact parity with `sift_kll_check`).
    pub fn check_blob(blob: &[u8]) -> Result<(), SiftError> {
        let _ = parse_wire(blob)?;
        Ok(())
    }

    /// Decodes a `KLL1` wire blob after strict validation (exact parity with `sift_kll_decode`).
    pub fn decode(blob: &[u8]) -> Result<Self, SiftError> {
        let hdr = parse_wire(blob)?;
        let mut levels = Vec::with_capacity(hdr.nlevels);
        let mut off = hdr.items_off;
        for l in 0..hdr.nlevels {
            let cnt_off = KLL_WIRE_HDR_LEN + 2 * l;
            let c = usize::from(u16_at(blob, cnt_off));
            let mut lvl = Vec::with_capacity(c);
            for _ in 0..c {
                let bits = u64_at(blob, off);
                lvl.push(f64::from_bits(bits));
                off += 8;
            }
            levels.push(lvl);
        }
        Ok(Self {
            k: hdr.k,
            l0_sorted: true,
            n: hdr.n,
            min: hdr.min,
            max: hdr.max,
            rng: hdr.rng,
            parity_bits: hdr.parity_bits,
            tcap: total_cap(u32::from(hdr.k), hdr.nlevels),
            levels,
        })
    }
}

struct WireHdr {
    k: u16,
    nlevels: usize,
    n: u64,
    min: f64,
    max: f64,
    rng: u64,
    parity_bits: u64,
    items_off: usize,
}

fn parse_wire(blob: &[u8]) -> Result<WireHdr, SiftError> {
    if blob.len() < KLL_WIRE_HDR_LEN {
        return Err(corrupt("KLL blob shorter than 56-byte header"));
    }
    let magic = u32_at(blob, 0);
    if magic != KLL_MAGIC {
        return Err(corrupt("KLL blob magic mismatch"));
    }
    if blob[6] != KLL_VERSION {
        return Err(corrupt("KLL blob version mismatch"));
    }
    let k = u16_at(blob, 4);
    let nlevels = usize::from(blob[7]);
    if !(KLL_K_MIN..=KLL_K_MAX).contains(&k) || !(1..=KLL_MAX_LEVELS).contains(&nlevels) {
        return Err(corrupt("KLL blob k or nlevels out of bounds"));
    }
    let le64 = |off: usize| -> u64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(&blob[off..off + 8]);
        u64::from_le_bytes(a)
    };
    let n = le64(8);
    let min_bits = le64(16);
    let max_bits = le64(24);
    let rng = le64(32);
    let parity_bits = le64(40);
    let nitems = u32_at(blob, 48);
    let stored_crc = u32_at(blob, 52);

    let pre = KLL_WIRE_HDR_LEN + align8(2 * nlevels);
    if nitems >= total_cap(u32::from(k), nlevels) {
        return Err(corrupt("KLL blob nitems exceeds sketch capacity"));
    }
    let expected_len = (nitems as usize)
        .checked_mul(8)
        .and_then(|bytes| pre.checked_add(bytes))
        .ok_or_else(|| corrupt("KLL blob length overflow"))?;
    if blob.len() != expected_len {
        return Err(corrupt("KLL blob length mismatch"));
    }
    if stored_crc != crc32c_with_hole(blob, KLL_WIRE_HDR_LEN, 52) {
        return Err(corrupt("KLL blob CRC32C mismatch"));
    }

    let cnt_bytes = &blob[KLL_WIRE_HDR_LEN..pre];
    let mut sum = 0u32;
    let mut weight = 0u64;
    for l in 0..nlevels {
        let c = u16_at(cnt_bytes, 2 * l);
        sum = sum
            .checked_add(u32::from(c))
            .ok_or_else(|| corrupt("KLL level item count overflow"))?;
        let lvl_w = u64::from(c)
            .checked_shl(l as u32)
            .ok_or_else(|| corrupt("KLL level weight shift overflow"))?;
        weight = weight
            .checked_add(lvl_w)
            .ok_or_else(|| corrupt("KLL total weight overflow"))?;
    }
    if cnt_bytes[2 * nlevels..].iter().any(|&b| b != 0) {
        return Err(corrupt("KLL level count padding bytes must be zero"));
    }
    if sum != nitems || weight != n || (n == 0) != (nitems == 0) || (n == 0 && nlevels != 1) {
        return Err(corrupt(
            "KLL blob level counts/weights inconsistent with header",
        ));
    }
    if !sane_double(min_bits) || !sane_double(max_bits) {
        return Err(corrupt("KLL blob min/max contains NaN or -0.0"));
    }
    let min = f64::from_bits(min_bits);
    let max = f64::from_bits(max_bits);
    if n == 0 {
        if min_bits != 0 || max_bits != 0 {
            return Err(corrupt("empty KLL blob must store zero min/max"));
        }
    } else if min > max {
        return Err(corrupt("KLL blob min exceeds max"));
    }

    let mut off = pre;
    for l in 0..nlevels {
        let c = usize::from(u16_at(cnt_bytes, 2 * l));
        let mut prev = f64::NEG_INFINITY;
        for i in 0..c {
            let bits = u64_at(blob, off);
            if !sane_double(bits) {
                return Err(corrupt("KLL item contains NaN or -0.0"));
            }
            let v = f64::from_bits(bits);
            if v < min || v > max || (i > 0 && v < prev) {
                return Err(corrupt("KLL level items out of range or unsorted"));
            }
            prev = v;
            off += 8;
        }
    }

    Ok(WireHdr {
        k,
        nlevels,
        n,
        min,
        max,
        rng,
        parity_bits,
        items_off: pre,
    })
}
