#![forbid(unsafe_code)]

//! Pair-journal directory (`PJD1`/`PJD2` with CRC32C) and `DVEC`/`DVEC_BODY` deletion vectors.

use crate::tomb::*;
use crate::wire::corrupt_data;
use sift_host::SiftError;

// ============================================================================
// Pair Journal Directory (`PJD1` & `PJD2` with CRC32C)
// ============================================================================

// ============================================================================
// Unit Deletion Vectors (`DVEC` / `DVEC_BODY` — `src/core/f1/tomb/dv.c`)
// ============================================================================

/// 16-byte deletion vector descriptor (`SiftDvDesc`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDvDesc {
    pub part: u32,
    pub row_lo: u32,
    pub count: u32,
    pub span: u32,
}

impl SiftDvDesc {
    pub fn to_bytes(&self) -> [u8; SIFT_DV_SLOT_BYTES] {
        let mut b = [0u8; SIFT_DV_SLOT_BYTES];
        b[0..4].copy_from_slice(&self.part.to_le_bytes());
        b[4..8].copy_from_slice(&self.row_lo.to_le_bytes());
        b[8..12].copy_from_slice(&self.count.to_le_bytes());
        b[12..16].copy_from_slice(&self.span.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8; SIFT_DV_SLOT_BYTES]) -> Self {
        Self {
            part: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            row_lo: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            count: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            span: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        }
    }
}

/// Decoded unit deletion vector record (`SiftDvRec`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiftDvRec {
    pub generation: u64,
    pub xid: u32,
    pub cid: u32,
    pub desc: SiftDvDesc,
    pub bitmap: bool,
    pub data: Vec<u8>,
}

impl SiftDvRec {
    /// Sets every deleted row bit in `bits`.
    pub fn or_bits(&self, bits: &mut [u64]) -> Result<(), SiftError> {
        if self.bitmap {
            for i in 0..self.desc.span {
                let byte = *self
                    .data
                    .get((i / 8) as usize)
                    .ok_or_else(|| corrupt_data("DVEC bitmap truncated"))?;
                if ((byte >> (i % 8)) & 1) != 0 {
                    let r = (self.desc.row_lo + i) as usize;
                    if let Some(w) = bits.get_mut(r / 64) {
                        *w |= 1u64 << (r % 64);
                    }
                }
            }
        } else {
            for i in 0..self.desc.count as usize {
                let off_bytes = self
                    .data
                    .get(i * 2..i * 2 + 2)
                    .ok_or_else(|| corrupt_data("DVEC position list truncated"))?;
                let off = u16::from_le_bytes([off_bytes[0], off_bytes[1]]);
                let r = self.desc.row_lo as usize + usize::from(off);
                if let Some(w) = bits.get_mut(r / 64) {
                    *w |= 1u64 << (r % 64);
                }
            }
        }
        Ok(())
    }

    /// Expands all deleted row positions in ascending order.
    pub fn rows(&self) -> Result<Vec<u32>, SiftError> {
        let mut out = Vec::with_capacity(self.desc.count as usize);
        if self.bitmap {
            for i in 0..self.desc.span {
                let byte = *self
                    .data
                    .get((i / 8) as usize)
                    .ok_or_else(|| corrupt_data("DVEC bitmap truncated"))?;
                if ((byte >> (i % 8)) & 1) != 0 {
                    out.push(self.desc.row_lo + i);
                }
            }
        } else {
            for i in 0..self.desc.count as usize {
                let off_bytes = self
                    .data
                    .get(i * 2..i * 2 + 2)
                    .ok_or_else(|| corrupt_data("DVEC position list truncated"))?;
                let off = u16::from_le_bytes([off_bytes[0], off_bytes[1]]);
                out.push(self.desc.row_lo + u32::from(off));
            }
        }
        Ok(out)
    }
}

fn dv_data_slots(bytes: usize) -> usize {
    bytes.div_ceil(SIFT_DV_SLOT_BYTES)
}

fn dv_record_take(rows: &[u32]) -> usize {
    let mut take = 1usize;
    while take < rows.len() {
        let span = (rows[take] - rows[0] + 1) as usize;
        let list_fits =
            (rows[take] - rows[0]) <= u32::from(u16::MAX) && (take + 1) * 2 <= SIFT_DV_DATA_MAX;
        if !list_fits && span.div_ceil(8) > SIFT_DV_DATA_MAX {
            break;
        }
        take += 1;
    }
    take
}

/// Counts how many 32-byte `SiftTomb` slots `rows` (strictly ascending) require as `DVEC` records.
pub fn dv_count_slots(mut rows: &[u32]) -> usize {
    let mut slots = 0usize;
    while !rows.is_empty() {
        let take = dv_record_take(rows);
        let span = (rows[take - 1] - rows[0] + 1) as usize;
        let use_bitmap =
            span.div_ceil(8) < take * 2 || (rows[take - 1] - rows[0]) > u32::from(u16::MAX);
        let bytes = if use_bitmap {
            span.div_ceil(8)
        } else {
            take * 2
        };
        slots += 2 + dv_data_slots(bytes);
        rows = &rows[take..];
    }
    slots
}

/// Encodes strictly ascending deleted row positions into `SIFT_TOMB_DVEC` + `SIFT_TOMB_DVEC_BODY`
/// slots (`sift_dv_encode`).
pub fn dv_encode(
    generation: u64,
    part: u32,
    xid: u32,
    cid: u32,
    mut rows: &[u32],
) -> Result<Vec<SiftTomb>, SiftError> {
    for w in rows.windows(2) {
        if w[1] <= w[0] {
            return Err(SiftError::InvalidParam {
                msg: "dv_encode requires strictly ascending row positions".to_owned(),
            });
        }
    }
    let mut out = Vec::with_capacity(dv_count_slots(rows));
    while !rows.is_empty() {
        let take = dv_record_take(rows);
        let chunk = &rows[..take];
        let span = chunk[take - 1] - chunk[0] + 1;
        let use_bitmap = (span as usize).div_ceil(8) < take * 2
            || (chunk[take - 1] - chunk[0]) > u32::from(u16::MAX);
        let bytes = if use_bitmap {
            (span as usize).div_ceil(8)
        } else {
            take * 2
        };
        let dslots = dv_data_slots(bytes);
        let mut data = vec![0u8; dslots * SIFT_DV_SLOT_BYTES];
        for (i, &r) in chunk.iter().enumerate() {
            let off = r - chunk[0];
            if use_bitmap {
                data[(off / 8) as usize] |= 1u8 << (off % 8);
            } else {
                let le = (off as u16).to_le_bytes();
                data[i * 2] = le[0];
                data[i * 2 + 1] = le[1];
            }
        }
        let key = sift_dv_key(generation, part);
        out.push(SiftTomb {
            key,
            xid,
            cid,
            succ: generation,
            kind: SiftTombKind::Dvec as u16,
            flags: if use_bitmap { SIFT_DV_BITMAP } else { 0 },
            seq: 0,
        });
        let desc = SiftDvDesc {
            part,
            row_lo: chunk[0],
            count: take as u32,
            span,
        };
        let mut desc_slot = SiftTomb {
            key,
            kind: SiftTombKind::DvecBody as u16,
            flags: 1,
            ..SiftTomb::default()
        };
        desc_slot.set_body_payload(&desc.to_bytes());
        out.push(desc_slot);

        for s in 0..dslots {
            let mut body = SiftTomb {
                key,
                kind: SiftTombKind::DvecBody as u16,
                flags: (s + 2) as u16,
                ..SiftTomb::default()
            };
            let mut chunk16 = [0u8; SIFT_DV_SLOT_BYTES];
            chunk16.copy_from_slice(&data[s * SIFT_DV_SLOT_BYTES..(s + 1) * SIFT_DV_SLOT_BYTES]);
            body.set_body_payload(&chunk16);
            out.push(body);
        }
        rows = &rows[take..];
    }
    Ok(out)
}

/// Returns total slot count of the `DVEC` record starting at `slots[0]`, or `None` if invalid.
pub fn dv_slots_of(slots: &[SiftTomb]) -> Option<usize> {
    if slots.len() < 2
        || slots[0].kind != SiftTombKind::Dvec as u16
        || slots[1].kind != SiftTombKind::DvecBody as u16
    {
        return None;
    }
    let desc = SiftDvDesc::from_bytes(&slots[1].body_payload());
    let bitmap = (slots[0].flags & SIFT_DV_BITMAP) != 0;
    let bytes = if bitmap {
        (desc.span as u64).div_ceil(8)
    } else {
        u64::from(desc.count) * 2
    };
    if desc.count == 0 || desc.span == 0 || bytes > SIFT_DV_DATA_MAX as u64 {
        return None;
    }
    let total = 2 + dv_data_slots(bytes as usize);
    if total <= slots.len() {
        Some(total)
    } else {
        None
    }
}

/// Decodes a `DVEC` record from `slots`.
pub fn dv_decode(slots: &[SiftTomb]) -> Result<SiftDvRec, SiftError> {
    let nslots = dv_slots_of(slots).ok_or_else(|| corrupt_data("malformed DVEC slot sequence"))?;
    let key = slots[0].key;
    for (i, s) in slots[1..nslots].iter().enumerate() {
        if s.kind != SiftTombKind::DvecBody as u16 || s.key != key || usize::from(s.flags) != i + 1
        {
            return Err(corrupt_data("corrupt DVEC_BODY slot header"));
        }
    }
    let desc = SiftDvDesc::from_bytes(&slots[1].body_payload());
    let mut data = Vec::with_capacity((nslots - 2) * SIFT_DV_SLOT_BYTES);
    for s in &slots[2..nslots] {
        data.extend_from_slice(&s.body_payload());
    }
    Ok(SiftDvRec {
        generation: slots[0].succ,
        xid: slots[0].xid,
        cid: slots[0].cid,
        desc,
        bitmap: (slots[0].flags & SIFT_DV_BITMAP) != 0,
        data,
    })
}

/// Rekeys a `DVEC` record's slots to `(new_gen, new_part)` (`sift_dv_rekey_slots`).
pub fn dv_rekey_slots(
    slots: &mut [SiftTomb],
    new_gen: u64,
    new_part: u32,
) -> Result<(), SiftError> {
    let n = dv_slots_of(slots).ok_or_else(|| corrupt_data("cannot rekey malformed DVEC slots"))?;
    let mut desc = SiftDvDesc::from_bytes(&slots[1].body_payload());
    desc.part = new_part;
    slots[1].set_body_payload(&desc.to_bytes());
    slots[0].succ = new_gen;
    let new_key = sift_dv_key(new_gen, new_part);
    for s in &mut slots[..n] {
        s.key = new_key;
    }
    Ok(())
}
