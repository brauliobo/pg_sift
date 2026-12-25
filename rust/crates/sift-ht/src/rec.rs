//! Spill `BufFile` abstraction and 8-byte aligned group record wire codec.
//!
//! Mirrors `src/agg/ht/rec.h` and `src/agg/ht/rec.c`.

use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use crate::salted::{AggSlot64, HtConfig, InlineKey16, SaltedHt, SlotAgg};

pub(crate) const REC_FIXED_LEN: usize = 64; // len(4) + flags(4) + hash64(8) + key16(16) + agg(32)

/// Seekable temporary spill file (`BufFile` abstraction).
pub trait SpillFile: core::fmt::Debug {
    fn write_all(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError>;
    fn read_maybe_eof(&mut self, dst: &mut [u8]) -> Result<usize, SiftError>;
    fn seek(&mut self, offset: u64) -> Result<(), SiftError>;
    fn tell(&self) -> u64;
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Factory for temporary spill `BufFile`s (PG `BufFile` in production or `MemSpillStore` in tests).
pub trait SpillStore: core::fmt::Debug {
    type File: SpillFile;
    fn create_temp(&mut self) -> Result<Self::File, SiftError>;
}

/// Pure-Rust in-memory `BufFile` for deterministic testing under `MemHost`.
#[derive(Clone, Debug, Default)]
pub struct MemBufFile {
    data: Vec<u8>,
    pos: usize,
}

impl SpillFile for MemBufFile {
    fn write_all(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let end = self.pos.saturating_add(data.len());
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[self.pos..end].copy_from_slice(data);
        self.pos = end;
        Ok(())
    }

    fn read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = self.pos.saturating_add(dst.len());
        if end > self.data.len() {
            return Err(SiftError::CorruptData {
                msg: "unexpected EOF reading spill BufFile".to_owned(),
                detail: format!(
                    "requested {} bytes at offset {}, file len {}",
                    dst.len(),
                    self.pos,
                    self.data.len()
                ),
            });
        }
        dst.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
        Ok(())
    }

    fn read_maybe_eof(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let avail = self.data.len() - self.pos;
        if avail < dst.len() {
            return Err(SiftError::CorruptData {
                msg: "truncated header in spill BufFile".to_owned(),
                detail: format!("only {avail} bytes remaining, expected {}", dst.len()),
            });
        }
        dst.copy_from_slice(&self.data[self.pos..self.pos + dst.len()]);
        self.pos += dst.len();
        Ok(dst.len())
    }

    fn seek(&mut self, offset: u64) -> Result<(), SiftError> {
        let off = usize::try_from(offset).map_err(|_| SiftError::Range {
            msg: "spill file offset exceeds usize".to_owned(),
        })?;
        if off > self.data.len() {
            return Err(SiftError::Range {
                msg: format!("spill seek past EOF: {off} > {}", self.data.len()),
            });
        }
        self.pos = off;
        Ok(())
    }

    fn tell(&self) -> u64 {
        self.pos as u64
    }

    fn len(&self) -> u64 {
        self.data.len() as u64
    }
}

/// Pure-Rust in-memory `SpillStore` tracking file creation metrics.
#[derive(Clone, Debug, Default)]
pub struct MemSpillStore {
    files_created: u64,
}

impl MemSpillStore {
    pub const fn new() -> Self {
        Self { files_created: 0 }
    }

    pub const fn files_created(&self) -> u64 {
        self.files_created
    }
}

impl SpillStore for MemSpillStore {
    type File = MemBufFile;

    fn create_temp(&mut self) -> Result<Self::File, SiftError> {
        self.files_created = self.files_created.saturating_add(1);
        Ok(MemBufFile::default())
    }
}

/// Record layout metadata describing how `SaltedHt` slots serialize to and from spill records.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RecShape {
    pub wide_key: bool,
    pub inline_ext: bool,
    pub ext_stride: usize,
}

impl RecShape {
    pub fn from_config(cfg: HtConfig) -> Self {
        let ext_stride = (cfg.ext_stride + 15) & !15;
        Self {
            wide_key: cfg.wide_key,
            inline_ext: cfg.inline_ext && ext_stride <= 32,
            ext_stride,
        }
    }

    pub fn to_ht_config(self, min_slots: usize, max_bytes: Option<usize>) -> HtConfig {
        HtConfig {
            min_slots,
            wide_key: self.wide_key,
            ext_stride: self.ext_stride,
            inline_ext: self.inline_ext,
            max_bytes,
            lock_at: None,
        }
    }

    #[inline]
    pub(crate) fn out_of_line_ext_len(self) -> usize {
        if self.inline_ext { 0 } else { self.ext_stride }
    }
}

/// Encodes one slot of `ht` into `dst` (cleared first) as an 8-byte aligned record.
pub(crate) fn encode_slot_record(
    ht: &SaltedHt,
    slot_idx: usize,
    shape: RecShape,
    dst: &mut Vec<u8>,
) {
    dst.clear();
    let slot = ht.slot(slot_idx);
    let ext_bytes = if shape.out_of_line_ext_len() > 0 {
        ht.ext_bytes(slot_idx)
    } else {
        &[]
    };
    let wide_bytes = if shape.wide_key {
        ht.wide_key_bytes(slot_idx)
    } else {
        &[]
    };
    let raw_len = REC_FIXED_LEN + ext_bytes.len() + wide_bytes.len();
    let padded_len = (raw_len + 7) & !7;
    dst.reserve(padded_len);

    dst.extend_from_slice(&(padded_len as u32).to_le_bytes());
    dst.extend_from_slice(&slot.flags.to_le_bytes());
    dst.extend_from_slice(&slot.hash64.to_le_bytes());
    if shape.wide_key {
        let len_word = wide_bytes.len() as u64;
        dst.extend_from_slice(&len_word.to_le_bytes());
        dst.extend_from_slice(&slot.wide_nulls().to_le_bytes());
    } else {
        dst.extend_from_slice(&slot.key.to_le_bytes());
    }
    dst.extend_from_slice(&slot.agg.raw);
    dst.extend_from_slice(ext_bytes);
    dst.extend_from_slice(wide_bytes);
    dst.resize(padded_len, 0);
}

#[inline]
pub(crate) fn record_hash(rec: &[u8]) -> u64 {
    u64_at(rec, 8)
}

#[inline]
pub(crate) fn record_len(rec: &[u8]) -> usize {
    u32_at(rec, 0) as usize
}

struct DecodedRec<'a> {
    hash64: u64,
    flags: u32,
    key: InlineKey16,
    wide_key: &'a [u8],
    wide_nulls: u64,
    agg: SlotAgg,
    ext: &'a [u8],
}

fn decode_record(rec: &[u8], shape: RecShape) -> Result<DecodedRec<'_>, SiftError> {
    if rec.len() < REC_FIXED_LEN {
        return Err(SiftError::CorruptData {
            msg: "spill record shorter than fixed header".to_owned(),
            detail: format!("len={} < {REC_FIXED_LEN}", rec.len()),
        });
    }
    let flags = u32_at(rec, 4);
    let hash64 = record_hash(rec);
    let mut kbytes = [0u8; 16];
    kbytes.copy_from_slice(&rec[16..32]);
    let key = InlineKey16::from_le_bytes(kbytes);

    let mut agg_raw = [0u8; 32];
    agg_raw.copy_from_slice(&rec[32..64]);
    let agg = SlotAgg { raw: agg_raw };

    let ext_len = shape.out_of_line_ext_len();
    let ext_end = REC_FIXED_LEN + ext_len;
    if ext_end > rec.len() {
        return Err(SiftError::CorruptData {
            msg: "spill record truncated before extended state".to_owned(),
            detail: format!("need {ext_end}, have {}", rec.len()),
        });
    }
    let ext = &rec[REC_FIXED_LEN..ext_end];
    let (wide_key, wide_nulls) = if shape.wide_key {
        let klen = (key.words[0] & 0xFFFF_FFFF) as usize;
        let kend = ext_end + klen;
        if kend > rec.len() {
            return Err(SiftError::CorruptData {
                msg: "spill record truncated before wide key".to_owned(),
                detail: format!("need {kend}, have {}", rec.len()),
            });
        }
        (&rec[ext_end..kend], key.words[1])
    } else {
        (&[][..], 0)
    };
    Ok(DecodedRec {
        hash64,
        flags,
        key,
        wide_key,
        wide_nulls,
        agg,
        ext,
    })
}

pub(crate) fn merge_record_into_ht<F>(
    ht: &mut SaltedHt,
    rec: &[u8],
    shape: RecShape,
    merge_slot: &mut F,
) -> Result<(), SiftError>
where
    F: FnMut(&mut AggSlot64, &mut [u8], &AggSlot64, &[u8]),
{
    let d = decode_record(rec, shape)?;
    let outcome = if shape.wide_key {
        ht.upsert_wide(d.hash64, d.wide_key, d.wide_nulls)?
    } else {
        ht.upsert(d.hash64, d.key)?
    };
    let idx = outcome.index().ok_or_else(|| SiftError::Invariant {
        msg: "replay SaltedHt unexpectedly locked".to_owned(),
    })?;
    if outcome.is_inserted() {
        let slot = ht.slot_mut(idx);
        slot.flags = d.flags;
        slot.agg = d.agg;
        if shape.out_of_line_ext_len() > 0 {
            ht.ext_bytes_mut(idx).copy_from_slice(d.ext);
        }
    } else {
        let src_slot = AggSlot64 {
            hash64: d.hash64,
            key: d.key,
            flags: d.flags,
            ext_idx: 0,
            agg: d.agg,
        };
        if shape.ext_stride == 0 {
            let mut empty = [];
            merge_slot(ht.slot_mut(idx), &mut empty, &src_slot, d.ext);
        } else if shape.inline_ext {
            let stride = shape.ext_stride;
            let mut slot_copy = *ht.slot(idx);
            let mut ext_copy = slot_copy.agg.raw;
            merge_slot(&mut slot_copy, &mut ext_copy[..stride], &src_slot, d.ext);
            slot_copy.agg.raw = ext_copy;
            *ht.slot_mut(idx) = slot_copy;
        } else {
            let mut slot_copy = *ht.slot(idx);
            merge_slot(&mut slot_copy, ht.ext_bytes_mut(idx), &src_slot, d.ext);
            *ht.slot_mut(idx) = slot_copy;
        }
    }
    Ok(())
}

pub(crate) fn compare_records(a: &[u8], b: &[u8], shape: RecShape) -> core::cmp::Ordering {
    let ha = record_hash(a);
    let hb = record_hash(b);
    ha.cmp(&hb).then_with(|| {
        let Ok(da) = decode_record(a, shape) else {
            return core::cmp::Ordering::Equal;
        };
        let Ok(db) = decode_record(b, shape) else {
            return core::cmp::Ordering::Equal;
        };
        if shape.wide_key {
            da.wide_nulls
                .cmp(&db.wide_nulls)
                .then_with(|| da.wide_key.cmp(db.wide_key))
        } else {
            da.key.words.cmp(&db.key.words)
        }
    })
}
