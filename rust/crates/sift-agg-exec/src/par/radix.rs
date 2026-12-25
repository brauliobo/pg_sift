//! Partitioned radix record exchange (`RadixExchange`) with bounded-memory spill
//! and atomic partition claiming (`src/agg/par/radix.h`, `src/agg/par/radix.c`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::bytes::i16_at;
use sift_abi::bytes::i32_at;
use sift_abi::bytes::i64_at;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use std::sync::Mutex;

use sift_agg_group::{GroupRow, GroupVal};
use sift_host::SiftError;
use sift_ht::{MemBufFile, MemSpillStore, SpillFile, SpillStore, hash_bytes, hash_radix};
use sift_vec::{Interval16, Num256, PgDatum, Uuid16};

use crate::dim_cache::encode_single_val;
use crate::par::dsm::{AGGREC_DIST_INT, ParDistRec, ParRecHdr};

/// One partitioned wire record exchanged across workers via [`RadixExchange`].
#[derive(Clone, Debug)]
pub struct ParWireRecord {
    pub hdr: ParRecHdr,
    pub payload: Vec<u8>,
}

/// Concurrent radix partition exchange backing `TwoStage`, `RadixGrouped`, and
/// `RadixUngroupedDist`.
///
/// Each partition holds in-memory chunks up to `part_mem_limit` and overflows
/// seamlessly into a per-partition [`MemBufFile`] when memory is tight.
#[derive(Debug)]
pub struct RadixExchange {
    nparts: u32,
    radix_bits: u32,
    part_mem_limit: usize,
    parts: Vec<Mutex<RadixPartition>>,
    next_claim: AtomicU32,
    total_recs: AtomicU64,
    total_bytes: AtomicU64,
    spilled_parts: AtomicU32,
    spill_bytes: AtomicU64,
}

#[derive(Debug)]
struct RadixPartition {
    in_mem: Vec<ParWireRecord>,
    mem_bytes: usize,
    spill_file: Option<MemBufFile>,
    spilled_recs: u64,
}

impl RadixPartition {
    fn new() -> Self {
        Self {
            in_mem: Vec::new(),
            mem_bytes: 0,
            spill_file: None,
            spilled_recs: 0,
        }
    }
}

impl RadixExchange {
    pub fn new(nparts: u32, part_mem_limit: usize) -> Self {
        let nparts = nparts.next_power_of_two().clamp(1, 256);
        let radix_bits = nparts.trailing_zeros();
        let parts = (0..nparts)
            .map(|_| Mutex::new(RadixPartition::new()))
            .collect();
        Self {
            nparts,
            radix_bits,
            part_mem_limit: part_mem_limit.max(4096),
            parts,
            next_claim: AtomicU32::new(0),
            total_recs: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
            spilled_parts: AtomicU32::new(0),
            spill_bytes: AtomicU64::new(0),
        }
    }

    #[inline]
    pub const fn nparts(&self) -> u32 {
        self.nparts
    }

    /// Computes target partition index using the top `radix_bits` of `hash64`
    /// (`SIFT_HASH_RADIX`, matching `sift_ht::hash_radix`).
    #[inline]
    pub const fn partition_of(&self, hash64: u64) -> usize {
        if self.radix_bits == 0 {
            0
        } else {
            hash_radix(hash64, self.radix_bits) & ((self.nparts as usize) - 1)
        }
    }

    /// Publishes one record into its target radix partition (spilling to a temp file
    /// if the partition exceeds `part_mem_limit`).
    pub fn put(&self, rec: ParWireRecord) -> Result<(), SiftError> {
        let p = self.partition_of(rec.hdr.hash64);
        let bytes = 32usize.saturating_add(rec.payload.len());
        let mut guard = self.parts[p].lock().map_err(|_| SiftError::Invariant {
            msg: "RadixExchange partition mutex poisoned".to_owned(),
        })?;
        if guard.mem_bytes.saturating_add(bytes) > self.part_mem_limit && !guard.in_mem.is_empty() {
            let is_new_spill = guard.spill_file.is_none();
            let to_spill: Vec<ParWireRecord> = guard.in_mem.drain(..).collect();
            let mut store = MemSpillStore::new();
            let file = match guard.spill_file.as_mut() {
                Some(f) => f,
                None => {
                    let f = store.create_temp()?;
                    guard.spill_file = Some(f);
                    guard
                        .spill_file
                        .as_mut()
                        .ok_or_else(|| SiftError::Invariant {
                            msg: "spill file missing after creation".to_owned(),
                        })?
                }
            };
            if is_new_spill {
                self.spilled_parts.fetch_add(1, Ordering::Relaxed);
            }
            let mut written = 0u64;
            let count = to_spill.len() as u64;
            for r in &to_spill {
                written = written.saturating_add(write_wire_rec(file, r)?);
            }
            guard.spilled_recs = guard.spilled_recs.saturating_add(count);
            guard.mem_bytes = 0;
            self.spill_bytes.fetch_add(written, Ordering::Relaxed);
        }
        guard.mem_bytes = guard.mem_bytes.saturating_add(bytes);
        guard.in_mem.push(rec);
        self.total_recs.fetch_add(1, Ordering::Relaxed);
        self.total_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Atomically claims the next unclaimed partition index (`0..nparts`).
    pub fn claim_partition(&self) -> Option<u32> {
        let p = self.next_claim.fetch_add(1, Ordering::AcqRel);
        (p < self.nparts).then_some(p)
    }

    /// Drains every record (in-memory + spilled) from partition `part_idx`.
    pub fn drain_partition(&self, part_idx: u32) -> Result<(Vec<ParWireRecord>, bool), SiftError> {
        let idx = part_idx as usize;
        if idx >= self.parts.len() {
            return Ok((Vec::new(), false));
        }
        let mut guard = self.parts[idx].lock().map_err(|_| SiftError::Invariant {
            msg: "RadixExchange partition mutex poisoned".to_owned(),
        })?;
        let mut out = Vec::new();
        let was_spilled = guard.spill_file.is_some();
        if let Some(mut f) = guard.spill_file.take() {
            f.seek(0)?;
            while let Some(rec) = read_wire_rec(&mut f)? {
                out.push(rec);
            }
        }
        out.append(&mut guard.in_mem);
        guard.mem_bytes = 0;
        Ok((out, was_spilled))
    }

    #[inline]
    pub fn total_recs(&self) -> u64 {
        self.total_recs.load(Ordering::Acquire)
    }

    #[inline]
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn spilled_parts(&self) -> u32 {
        self.spilled_parts.load(Ordering::Acquire)
    }

    #[inline]
    pub fn spill_bytes(&self) -> u64 {
        self.spill_bytes.load(Ordering::Acquire)
    }
}

fn write_wire_rec<F: SpillFile>(f: &mut F, rec: &ParWireRecord) -> Result<u64, SiftError> {
    let mut hdr_bytes = [0u8; 32];
    hdr_bytes[0..4].copy_from_slice(&rec.hdr.len.to_le_bytes());
    hdr_bytes[4..6].copy_from_slice(&rec.hdr.set_idx.to_le_bytes());
    hdr_bytes[6..8].copy_from_slice(&rec.hdr.flags.to_le_bytes());
    hdr_bytes[8..16].copy_from_slice(&rec.hdr.hash64.to_le_bytes());
    hdr_bytes[16..24].copy_from_slice(&rec.hdr.key[0].to_le_bytes());
    hdr_bytes[24..32].copy_from_slice(&rec.hdr.key[1].to_le_bytes());
    let plen = rec.payload.len() as u32;
    f.write_all(&hdr_bytes)?;
    f.write_all(&plen.to_le_bytes())?;
    f.write_all(&rec.payload)?;
    Ok(36u64.saturating_add(u64::from(plen)))
}

fn read_wire_rec<F: SpillFile>(f: &mut F) -> Result<Option<ParWireRecord>, SiftError> {
    let mut hdr_bytes = [0u8; 32];
    let n = f.read_maybe_eof(&mut hdr_bytes)?;
    if n == 0 {
        return Ok(None);
    }
    let mut plen_bytes = [0u8; 4];
    f.read_exact(&mut plen_bytes)?;
    let plen = u32::from_le_bytes(plen_bytes) as usize;
    let mut payload = vec![0u8; plen];
    f.read_exact(&mut payload)?;
    let hdr = ParRecHdr {
        len: u32_at(&hdr_bytes, 0),
        set_idx: u16_at(&hdr_bytes, 4),
        flags: u16_at(&hdr_bytes, 6),
        hash64: u64_at(&hdr_bytes, 8),
        key: [u64_at(&hdr_bytes, 16), u64_at(&hdr_bytes, 24)],
    };
    Ok(Some(ParWireRecord { hdr, payload }))
}

/// Serializes a partial [`GroupRow`] into a radix-routable [`ParWireRecord`].
pub fn encode_group_row_record(row: &GroupRow) -> ParWireRecord {
    let mut key_buf = Vec::with_capacity(32);
    for k in &row.keys {
        encode_single_val(k, &mut key_buf);
    }
    let hash64 = hash_bytes(&key_buf);
    let mut payload = Vec::with_capacity(64);
    payload.extend_from_slice(&(row.keys.len() as u32).to_le_bytes());
    payload.extend_from_slice(&(row.aggs.len() as u32).to_le_bytes());
    for k in &row.keys {
        encode_val_typed(k, &mut payload);
    }
    for a in &row.aggs {
        encode_val_typed(a, &mut payload);
    }
    let total_len = ((32 + payload.len() + 7) & !7) as u32;
    ParWireRecord {
        hdr: ParRecHdr {
            len: total_len,
            set_idx: row.set_idx as u16,
            flags: 0,
            hash64,
            key: [0, 0],
        },
        payload,
    }
}

/// Deserializes a [`ParWireRecord`] back into a [`GroupRow`].
pub fn decode_group_row_record(rec: &ParWireRecord) -> Result<GroupRow, SiftError> {
    let p = rec.payload.as_slice();
    if p.len() < 8 {
        return Err(SiftError::CorruptData {
            msg: "truncated ParWireRecord payload".to_owned(),
            detail: format!("len={}", p.len()),
        });
    }
    let nkeys = u32_at(p, 0) as usize;
    let naggs = u32_at(p, 4) as usize;
    let mut pos = 8usize;
    let mut keys = Vec::with_capacity(nkeys);
    for _ in 0..nkeys {
        keys.push(decode_val_typed(p, &mut pos)?);
    }
    let mut aggs = Vec::with_capacity(naggs);
    for _ in 0..naggs {
        aggs.push(decode_val_typed(p, &mut pos)?);
    }
    Ok(GroupRow {
        keys,
        aggs,
        set_idx: usize::from(rec.hdr.set_idx),
    })
}

/// Encodes one integer distinct value into a [`ParWireRecord`] carrying [`ParDistRec`] semantics.
pub fn encode_dist_int_record(slot: u16, val: i64) -> ParWireRecord {
    let hash64 = hash_bytes(&val.to_le_bytes());
    let drec = ParDistRec {
        len: 32,
        plen: 0,
        flags: AGGREC_DIST_INT,
        hash64,
        value: val,
        slot,
        pad: 0,
        pad2: 0,
    };
    let mut payload = Vec::with_capacity(16);
    payload.extend_from_slice(&drec.value.to_le_bytes());
    payload.extend_from_slice(&drec.slot.to_le_bytes());
    ParWireRecord {
        hdr: ParRecHdr {
            len: 48,
            set_idx: drec.slot,
            flags: drec.flags,
            hash64: drec.hash64,
            key: [drec.value as u64, u64::from(drec.slot)],
        },
        payload,
    }
}

/// Decodes a [`ParWireRecord`] created by [`encode_dist_int_record`] into `(slot, value)`.
pub fn decode_dist_int_record(rec: &ParWireRecord) -> Result<(u16, i64), SiftError> {
    if rec.payload.len() < 10 {
        return Err(SiftError::CorruptData {
            msg: "truncated ParDistRec payload".to_owned(),
            detail: format!("len={}", rec.payload.len()),
        });
    }
    let val = i64::from_le_bytes([
        rec.payload[0],
        rec.payload[1],
        rec.payload[2],
        rec.payload[3],
        rec.payload[4],
        rec.payload[5],
        rec.payload[6],
        rec.payload[7],
    ]);
    let slot = u16::from_le_bytes([rec.payload[8], rec.payload[9]]);
    Ok((slot, val))
}

fn encode_val_typed(v: &GroupVal, out: &mut Vec<u8>) {
    crate::step::encode_group_val_bytes(v, false, out);
}

fn take_bytes<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], SiftError> {
    let end = pos.saturating_add(len);
    if end > buf.len() {
        return Err(SiftError::CorruptData {
            msg: "truncated GroupVal wire record".to_owned(),
            detail: format!("need {end}, have {}", buf.len()),
        });
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn decode_val_typed(buf: &[u8], pos: &mut usize) -> Result<GroupVal, SiftError> {
    let tag = take_bytes(buf, pos, 1)?[0];
    match tag {
        0 => Ok(GroupVal::Null),
        1 => Ok(GroupVal::Bool(take_bytes(buf, pos, 1)?[0] != 0)),
        2 => {
            let b = take_bytes(buf, pos, 4)?;
            Ok(GroupVal::I32(i32_at(b, 0)))
        }
        3 => {
            let b = take_bytes(buf, pos, 8)?;
            Ok(GroupVal::I64(i64_at(b, 0)))
        }
        4 => {
            let sb = take_bytes(buf, pos, 2)?;
            let vb = take_bytes(buf, pos, 16)?;
            let mut arr = [0u8; 16];
            arr.copy_from_slice(vb);
            Ok(GroupVal::I128 {
                val: i128::from_le_bytes(arr),
                scale: i16_at(sb, 0),
            })
        }
        5 => {
            let sb = take_bytes(buf, pos, 2)?;
            let mut words = [0u64; 4];
            for w in &mut words {
                let wb = take_bytes(buf, pos, 8)?;
                *w = u64_at(wb, 0);
            }
            Ok(GroupVal::Num256 {
                val: Num256(words),
                scale: i16_at(sb, 0),
            })
        }
        6 => Ok(GroupVal::Nan),
        7 => {
            let b = take_bytes(buf, pos, 8)?;
            Ok(GroupVal::F64(f64::from_bits(u64_at(b, 0))))
        }
        8 => {
            let lb = take_bytes(buf, pos, 4)?;
            let n = u32_at(lb, 0) as usize;
            Ok(GroupVal::Bytes(take_bytes(buf, pos, n)?.to_vec()))
        }
        9 => {
            let hb = take_bytes(buf, pos, 8)?;
            let lb = take_bytes(buf, pos, 8)?;
            Ok(GroupVal::Uuid(Uuid16 {
                hi: u64_at(hb, 0),
                lo: u64_at(lb, 0),
            }))
        }
        10 => {
            let mb = take_bytes(buf, pos, 4)?;
            let db = take_bytes(buf, pos, 4)?;
            let tb = take_bytes(buf, pos, 8)?;
            Ok(GroupVal::Interval(Interval16 {
                month: i32_at(mb, 0),
                day: i32_at(db, 0),
                time: i64_at(tb, 0),
            }))
        }
        11 => {
            let b = take_bytes(buf, pos, 8)?;
            Ok(GroupVal::Datum(PgDatum(u64_at(b, 0) as usize)))
        }
        _ => Err(SiftError::CorruptData {
            msg: format!("unknown GroupVal wire tag {tag}"),
            detail: String::new(),
        }),
    }
}
