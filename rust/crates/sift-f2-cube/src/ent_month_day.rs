//! `SEC_SCOPE_ENTITY_MONTH` legacy & wide (`day_mask_len == 255`) day masks
//! and 128-measure `SiftMeasMask` hash-partitioned spill row codecs
//! (`ent_month_day.c`, `ent_month_part.c`, commit `8cb9107053`).

use sift_f2_wire::meas_mask::{
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask, put_varint_vec, unzigzag, zigzag,
};
use sift_host::SiftError;

use crate::ent_month::{EM_DAYMASK_HDR_SIZE, EmKey, SIFT_EM_DM_WIDE_LEN, SIFT_EM_DM_WIRE_BYTES};
use crate::le;
use crate::shape::{SIFT_SCOPE_DIMS_CAP, ScopeRowInput, SiftScopeShape};
use crate::wire::WireCur;

// ---------------------------------------------------------------------------
// Legacy + Wide (`day_mask_len == 255`) Day Masks (`ent_month_day.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiftEmDayMasks {
    pub valid: bool,
    pub day_mask: u32,
    pub skip_mask: SiftMeasMask,
    pub meas_day_mask: [u32; SIFT_SCOPE_MEAS_CAP as usize],
}

impl Default for SiftEmDayMasks {
    fn default() -> Self {
        Self {
            valid: false,
            day_mask: 0,
            skip_mask: SiftMeasMask::ZERO,
            meas_day_mask: [0u32; SIFT_SCOPE_MEAS_CAP as usize],
        }
    }
}

impl SiftEmDayMasks {
    pub fn merge_from(&mut self, src: &Self) {
        if !self.valid || !src.valid {
            self.valid = false;
            return;
        }
        self.day_mask |= src.day_mask;
        self.skip_mask |= src.skip_mask;
        for m in 0..SIFT_SCOPE_MEAS_CAP as usize {
            self.meas_day_mask[m] |= src.meas_day_mask[m];
        }
    }

    /// Encodes day masks into `out`, returning the wire `day_mask_len` tag:
    /// - `0` when absent/invalid
    /// - `16 + 4*popcount(part)` for legacy `<= 32` measures
    /// - `255` (`SIFT_EM_DM_WIDE_LEN`) sentinel when any measure `>= 32` is active
    pub fn encode(&self, nmeas: u32, out: &mut Vec<u8>) -> u8 {
        if !self.valid || self.day_mask == 0 {
            return 0;
        }
        let lim = nmeas.min(SIFT_SCOPE_MEAS_CAP);
        let start = out.len();
        let mut full = SiftMeasMask::ZERO;
        let mut part = SiftMeasMask::ZERO;
        let skip = self.skip_mask;
        for m in 0..lim {
            let mm = self.meas_day_mask[m as usize] & self.day_mask;
            if mm == 0 {
                continue;
            }
            if mm == self.day_mask {
                full.set(m);
            } else {
                part.set(m);
            }
        }
        if !full.has_high32() && !part.has_high32() && !skip.has_high32() {
            out.extend_from_slice(&self.day_mask.to_le_bytes());
            out.extend_from_slice(&full.low32().to_le_bytes());
            out.extend_from_slice(&part.low32().to_le_bytes());
            out.extend_from_slice(&skip.low32().to_le_bytes());
            for m in part {
                let v = self.meas_day_mask[m as usize] & self.day_mask;
                out.extend_from_slice(&v.to_le_bytes());
            }
            return (out.len() - start) as u8;
        }
        let nwords = SIFT_SCOPE_MEAS_WORDS as u16;
        let total_len =
            (2 + 4 + 2 + 3 * SIFT_SCOPE_MEAS_WORDS * 8 + (part.popcount() as usize) * 4) as u16;
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&self.day_mask.to_le_bytes());
        out.extend_from_slice(&nwords.to_le_bytes());
        for w in full.w {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for w in part.w {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for w in skip.w {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for m in part {
            let v = self.meas_day_mask[m as usize] & self.day_mask;
            out.extend_from_slice(&v.to_le_bytes());
        }
        SIFT_EM_DM_WIDE_LEN
    }

    /// Resolves wire byte length at `off` given `entry_dmlen` (`sift_em_dm_wire_len`).
    pub fn wire_len(sec: &[u8], off: usize, entry_dmlen: u8) -> Result<usize, SiftError> {
        if entry_dmlen < SIFT_EM_DM_WIDE_LEN {
            let l = usize::from(entry_dmlen);
            if off.saturating_add(l) > sec.len() {
                return Err(SiftError::corrupt_data("legacy EM day mask truncated"));
            }
            return Ok(l);
        }
        if off.saturating_add(2) > sec.len() {
            return Err(SiftError::corrupt_data(
                "wide EM day mask length prefix truncated",
            ));
        }
        let wlen = usize::from(le::u16_at(sec, off));
        if !(8..=SIFT_EM_DM_WIRE_BYTES).contains(&wlen) || off.saturating_add(wlen) > sec.len() {
            return Err(SiftError::corrupt_data("invalid wide EM day mask length"));
        }
        Ok(wlen)
    }

    /// Decodes legacy (`wide == false`) or wide (`wide == true`) day masks (`sift_em_dm_decode`).
    pub fn decode(bytes: &[u8], wide: bool) -> Result<Self, SiftError> {
        let mut out = Self::default();
        if !wide {
            if bytes.len() < EM_DAYMASK_HDR_SIZE {
                return Err(SiftError::corrupt_data(
                    "truncated legacy EM day mask header",
                ));
            }
            let day_mask = le::u32_at(bytes, 0);
            let full_mask = le::u32_at(bytes, 4);
            let part_mask = le::u32_at(bytes, 8);
            let skip_mask = le::u32_at(bytes, 12);
            let npart = part_mask.count_ones() as usize;
            if bytes.len() != EM_DAYMASK_HDR_SIZE + npart * 4 {
                return Err(SiftError::corrupt_data(
                    "legacy EM day mask length mismatch",
                ));
            }
            out.valid = true;
            out.day_mask = day_mask;
            out.skip_mask = SiftMeasMask::from_u32(skip_mask);
            for m in SiftMeasMask::from_u32(full_mask) {
                out.meas_day_mask[m as usize] = day_mask;
            }
            let mut p = EM_DAYMASK_HDR_SIZE;
            for m in SiftMeasMask::from_u32(part_mask) {
                out.meas_day_mask[m as usize] = le::u32_at(bytes, p);
                p += 4;
            }
            return Ok(out);
        }
        if bytes.len() < 8 {
            return Err(SiftError::corrupt_data("truncated wide EM day mask header"));
        }
        let total_len = usize::from(le::u16_at(bytes, 0));
        let day_mask = le::u32_at(bytes, 2);
        let nwords = usize::from(le::u16_at(bytes, 6));
        if total_len != bytes.len() || nwords == 0 || nwords > SIFT_SCOPE_MEAS_WORDS {
            return Err(SiftError::corrupt_data("invalid wide EM day mask header"));
        }
        let hdr_sz = 8 + 3 * nwords * 8;
        if bytes.len() < hdr_sz {
            return Err(SiftError::corrupt_data(
                "truncated wide EM day mask bitmasks",
            ));
        }
        let read_mm = |base: usize| -> SiftMeasMask {
            let mut w = [0u64; SIFT_SCOPE_MEAS_WORDS];
            for (i, slot) in w.iter_mut().take(nwords).enumerate() {
                *slot = le::u64_at(bytes, base + i * 8);
            }
            SiftMeasMask { w }
        };
        let full = read_mm(8);
        let part = read_mm(8 + nwords * 8);
        let skip = read_mm(8 + 2 * nwords * 8);
        if bytes.len() != hdr_sz + (part.popcount() as usize) * 4 {
            return Err(SiftError::corrupt_data(
                "wide EM day mask payload length mismatch",
            ));
        }
        out.valid = true;
        out.day_mask = day_mask;
        out.skip_mask = skip;
        for m in full {
            out.meas_day_mask[m as usize] = day_mask;
        }
        let mut p = hdr_sz;
        for m in part {
            out.meas_day_mask[m as usize] = le::u32_at(bytes, p);
            p += 4;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Hash-partitioned row spill (`em_part_row` / `em_replay_row` — 8cb9107053)
// ---------------------------------------------------------------------------

/// Encodes one spilled hash-partition row using 128-measure `SiftMeasMask`
/// (`em_part_row` matching commit `8cb9107053`).
pub fn encode_em_part_row(
    shape: &SiftScopeShape,
    k: &EmKey,
    row: &ScopeRowInput<'_>,
    out: &mut Vec<u8>,
) {
    let mut valid = SiftMeasMask::ZERO;
    let mut skip = SiftMeasMask::ZERO;
    let mut dims = 0u8;
    let mut flags = k.is_excl & 1;
    let mut values: Vec<i64> = Vec::new();

    if k.part_id != 0 {
        flags |= 4;
        values.push(k.part_id as i64);
    }
    if row.time.is_some() {
        flags |= 2;
    }
    for m in 0..usize::from(shape.nmeas) {
        match row.meas.get(m).copied().flatten() {
            Some(Err(())) => skip.set(m as u32),
            Some(Ok(v)) => {
                valid.set(m as u32);
                values.push(v);
            }
            None => {}
        }
    }
    for d in 0..usize::from(shape.ndims) {
        if let Some(&dk) = row.dims.get(d) {
            dims |= 1u8 << d;
            values.push(dk);
        }
    }
    if skip.any() {
        flags |= 8;
    }
    if dims != 0 {
        flags |= 16;
    }
    out.push(flags);
    put_varint_vec(out, zigzag(k.entity_id));
    put_varint_vec(out, zigzag(i64::from(k.month_id)));
    valid.encode_wire(u32::from(shape.nmeas), out);
    if skip.any() {
        skip.encode_wire(u32::from(shape.nmeas), out);
    }
    if dims != 0 {
        out.push(dims);
    }
    if let Some(ts) = row.time {
        out.extend_from_slice(&ts.to_le_bytes());
    }
    for v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// Decoded hash-partition row from [`encode_em_part_row`].
#[derive(Clone, Debug)]
pub struct DecodedEmPartRow {
    pub key: EmKey,
    pub time: Option<i64>,
    pub meas: Vec<Option<Result<i64, ()>>>,
    pub dims: Vec<i64>,
}

/// Decodes one spilled hash-partition row (`em_replay_row` matching `8cb9107053`).
pub fn decode_em_part_row(
    shape: &SiftScopeShape,
    c: &mut WireCur<'_>,
) -> Result<DecodedEmPartRow, SiftError> {
    let flags = c.get_u8();
    let entity_id = unzigzag(c.get_var());
    let month_id = unzigzag(c.get_var()) as i32;
    let valid = c.get_mm(u32::from(shape.nmeas));
    let skip = if (flags & 8) != 0 {
        c.get_mm(u32::from(shape.nmeas))
    } else {
        SiftMeasMask::ZERO
    };
    let dims_mask = if (flags & 16) != 0 { c.get_u8() } else { 0 };
    let time = if (flags & 2) != 0 {
        Some(c.get_i64_le())
    } else {
        None
    };
    if c.is_bad() {
        return Err(SiftError::corrupt_data(
            "entity_month: truncated partition header",
        ));
    }
    let has_part = (flags & 4) != 0;
    let nvals =
        usize::from(has_part) + (valid.popcount() as usize) + (dims_mask.count_ones() as usize);
    let raw_vals = c.get_bytes(nvals * 8);
    if c.is_bad() {
        return Err(SiftError::corrupt_data(
            "entity_month: truncated partition row values",
        ));
    }
    let mut vi = 0usize;
    let next_i64 = |idx: &mut usize| -> i64 {
        let v = le::i64_at(raw_vals, *idx * 8);
        *idx += 1;
        v
    };
    let part_id = if has_part {
        next_i64(&mut vi) as u64
    } else {
        0
    };
    let nm = usize::from(shape.nmeas);
    let mut meas = Vec::with_capacity(nm);
    for m in 0..nm {
        if valid.test(m as u32) {
            meas.push(Some(Ok(next_i64(&mut vi))));
        } else if skip.test(m as u32) {
            meas.push(Some(Err(())));
        } else {
            meas.push(None);
        }
    }
    let nd = usize::from(shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
    let mut dims = vec![crate::shape::SIFT_SCOPE_DIM_NULL; nd];
    for (d, slot) in dims.iter_mut().enumerate() {
        if ((dims_mask >> d) & 1) != 0 {
            *slot = next_i64(&mut vi);
        }
    }
    Ok(DecodedEmPartRow {
        key: EmKey {
            entity_id,
            part_id,
            month_id,
            is_excl: flags & 1,
        },
        time,
        meas,
        dims,
    })
}
