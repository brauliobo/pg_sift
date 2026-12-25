//! Safe Rust staging, framing, and distinct-batching buffers for parallel radix
//! aggregation (`src/agg/par/radix_pg.c`).

use crate::par::dsm::AGGREC_DIST_FUSED;
use sift_abi::align::align8;

/// Default sink framing buffer capacity matching `SINK_BUF` in `radix_pg.c`.
pub const RADIX_SINK_BUF_CAP: usize = 64 * 1024;
/// Distinct batch size matching `DIST_BATCH` in `radix_pg.c`.
pub const PAR_DIST_BATCH: usize = 512;
/// Maximum prefix bytes buffered before flushing (`DIST_PREFIX_MAX` in `radix_pg.c`).
pub const PAR_DIST_PREFIX_MAX: usize = 1 << 20;

const DIST_REC_HDR_BYTES: usize = 32;

/// Computes `SIFT_HASH_RADIX(hash, radix_bits)`.
#[inline]
pub const fn hash_radix_part(hash: u64, radix_bits: u8) -> u32 {
    if radix_bits == 0 {
        0
    } else {
        (hash >> (64 - radix_bits)) as u32
    }
}

/// Per-partition staging buffer replacing `SiftRadixLocal`'s `stage`, `stage_used`,
/// `stage_items`, and `part_items` arrays (`src/agg/par/radix_pg.c`).
#[derive(Debug)]
pub struct RadixStageBuf {
    n_parts: usize,
    radix_bits: u8,
    stage_cap: usize,
    buf: Vec<u8>,
    used: Vec<u32>,
    items: Vec<u32>,
    part_items: Vec<u64>,
}

impl RadixStageBuf {
    /// Allocates staging storage for `n_parts` partitions of `stage_cap` bytes each.
    pub fn new(n_parts: u32, radix_bits: u8, stage_cap: u32) -> Self {
        let np = n_parts as usize;
        let cap = stage_cap as usize;
        Self {
            n_parts: np,
            radix_bits,
            stage_cap: cap,
            buf: vec![0u8; np * cap],
            used: vec![0u32; np],
            items: vec![0u32; np],
            part_items: vec![0u64; np],
        }
    }

    #[inline]
    pub const fn n_parts(&self) -> usize {
        self.n_parts
    }

    #[inline]
    pub const fn stage_cap(&self) -> usize {
        self.stage_cap
    }

    #[inline]
    pub fn part_items(&self) -> &[u64] {
        &self.part_items
    }

    /// Flushes staged bytes for partition `part` via `append_block(part, bytes, n_items)`.
    pub fn flush_part<E, F>(&mut self, part: u32, mut append_block: F) -> Result<(), E>
    where
        F: FnMut(u32, &[u8], u32) -> Result<(), E>,
    {
        let p = part as usize;
        let used = self.used[p] as usize;
        if used == 0 {
            return Ok(());
        }
        let n_items = self.items[p];
        let base = p * self.stage_cap;
        append_block(part, &self.buf[base..base + used], n_items)?;
        self.part_items[p] = self.part_items[p].wrapping_add(u64::from(n_items));
        self.used[p] = 0;
        self.items[p] = 0;
        Ok(())
    }

    /// Reserves a contiguous writable slot of `len` bytes inside partition `part`'s staging buffer,
    /// flushing the partition first if needed. Returns `Ok(None)` when `len > stage_cap`.
    pub fn reserve_slot<E, F>(
        &mut self,
        hash: u64,
        len: usize,
        append_block: F,
    ) -> Result<Option<(usize, usize)>, E>
    where
        F: FnMut(u32, &[u8], u32) -> Result<(), E>,
    {
        if len > self.stage_cap {
            return Ok(None);
        }
        let part = hash_radix_part(hash, self.radix_bits);
        let p = part as usize;
        if (self.used[p] as usize) + len > self.stage_cap {
            self.flush_part(part, append_block)?;
        }
        let off = p * self.stage_cap + (self.used[p] as usize);
        self.used[p] += len as u32;
        self.items[p] += 1;
        Ok(Some((off, len)))
    }

    /// Returns a mutable slice into the flat staging buffer for a reserved `(off, len)`.
    #[inline]
    pub fn slot_mut(&mut self, off: usize, len: usize) -> &mut [u8] {
        &mut self.buf[off..off + len]
    }

    /// Stages or directly appends one record routed by `hash`.
    pub fn put_rec<E, F>(&mut self, hash: u64, rec: &[u8], mut append_block: F) -> Result<(), E>
    where
        F: FnMut(u32, &[u8], u32) -> Result<(), E>,
    {
        let part = hash_radix_part(hash, self.radix_bits);
        if rec.len() > self.stage_cap {
            self.flush_part(part, &mut append_block)?;
            append_block(part, rec, 1)?;
            self.part_items[part as usize] = self.part_items[part as usize].wrapping_add(1);
            return Ok(());
        }
        let p = part as usize;
        if (self.used[p] as usize) + rec.len() > self.stage_cap {
            self.flush_part(part, append_block)?;
        }
        let off = p * self.stage_cap + (self.used[p] as usize);
        self.buf[off..off + rec.len()].copy_from_slice(rec);
        self.used[p] += rec.len() as u32;
        self.items[p] += 1;
        Ok(())
    }

    /// Flushes all non-empty partitions in ascending order.
    pub fn flush_all<E, F>(&mut self, mut append_block: F) -> Result<(), E>
    where
        F: FnMut(u32, &[u8], u32) -> Result<(), E>,
    {
        for p in 0..self.n_parts {
            if self.used[p] != 0 {
                self.flush_part(p as u32, &mut append_block)?;
            }
        }
        Ok(())
    }
}

/// 64 KiB framed record buffer replacing `SiftRadixSink`'s framing logic (`src/agg/par/radix_pg.c`).
#[derive(Debug)]
pub struct RadixSinkBuf {
    cap: usize,
    buf: Vec<u8>,
}

impl Default for RadixSinkBuf {
    fn default() -> Self {
        Self::new(RADIX_SINK_BUF_CAP)
    }
}

impl RadixSinkBuf {
    /// Creates a sink framing buffer with capacity `cap`.
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: Vec::with_capacity(cap),
        }
    }

    /// Appends one framed record (`[len: u32, 0u32, payload, zero-pad-to-8]`), flushing
    /// via `send_chunk` when full or when the record exceeds `cap`.
    pub fn put<E, F>(&mut self, rec: &[u8], mut send_chunk: F) -> Result<(), E>
    where
        F: FnMut(&[u8]) -> Result<(), E>,
    {
        let pad = align8(rec.len()) + 8;
        if self.buf.len() + pad > self.cap && !self.buf.is_empty() {
            send_chunk(&self.buf)?;
            self.buf.clear();
        }
        if pad > self.cap {
            let mut one = vec![0u8; pad];
            one[0..4].copy_from_slice(&(rec.len() as u32).to_ne_bytes());
            one[8..8 + rec.len()].copy_from_slice(rec);
            return send_chunk(&one);
        }
        let start = self.buf.len();
        self.buf.resize(start + pad, 0);
        self.buf[start..start + 4].copy_from_slice(&(rec.len() as u32).to_ne_bytes());
        self.buf[start + 8..start + 8 + rec.len()].copy_from_slice(rec);
        Ok(())
    }

    /// Flushes any remaining buffered framed bytes via `send_chunk`.
    pub fn finish<E, F>(&mut self, mut send_chunk: F) -> Result<(), E>
    where
        F: FnMut(&[u8]) -> Result<(), E>,
    {
        if !self.buf.is_empty() {
            send_chunk(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

/// Unpacks one received `shm_mq` framed message into individual records (`sift_radix_drain`).
pub fn unpack_framed_chunk<E, F>(chunk: &[u8], mut consume: F) -> Result<(), E>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    let mut off = 0usize;
    while off + 8 <= chunk.len() {
        let len = u32::from_ne_bytes(chunk[off..off + 4].try_into().unwrap_or([0; 4])) as usize;
        let end = off + 8 + len;
        if end > chunk.len() {
            break;
        }
        consume(&chunk[off + 8..end])?;
        off += align8(len) + 8;
    }
    Ok(())
}

/// Per-distinct-slot batch buffer (`DistIn` in `src/agg/par/radix_pg.c`).
#[derive(Debug, Default)]
pub struct DistSlotBatch {
    pub off: Vec<u32>,
    pub plen: Vec<u32>,
    pub gid: Vec<u32>,
    pub hash: Vec<u64>,
    pub val: Vec<u64>,
    pub prefix: Vec<u8>,
}

impl DistSlotBatch {
    #[inline]
    pub fn len(&self) -> usize {
        self.val.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.val.is_empty()
    }

    pub fn clear(&mut self) {
        self.off.clear();
        self.plen.clear();
        self.gid.clear();
        self.hash.clear();
        self.val.clear();
        self.prefix.clear();
    }

    fn needs_flush(&self, pl: usize) -> bool {
        self.val.len() >= PAR_DIST_BATCH
            || (!self.val.is_empty() && self.prefix.len() + pl > PAR_DIST_PREFIX_MAX)
    }

    fn push(&mut self, hash: u64, val: u64, pref: &[u8]) {
        self.off.push(self.prefix.len() as u32);
        self.plen.push(pref.len() as u32);
        self.gid.push(0);
        self.hash.push(hash);
        self.val.push(val);
        if !pref.is_empty() {
            self.prefix.extend_from_slice(pref);
        }
    }
}

/// Per-fused-group batch buffer (`FusedIn` in `src/agg/par/radix_pg.c`).
#[derive(Debug, Default)]
pub struct FusedSlotBatch {
    pub base: DistSlotBatch,
    pub mask: Vec<u64>,
}

impl FusedSlotBatch {
    #[inline]
    pub fn len(&self) -> usize {
        self.base.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.base.is_empty()
    }

    pub fn clear(&mut self) {
        self.base.clear();
        self.mask.clear();
    }

    fn push(&mut self, hash: u64, val: u64, mask: u64, pref: &[u8]) {
        self.base.push(hash, val, pref);
        self.mask.push(mask);
    }
}

/// Decoded `SiftAggDistRec` view.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DecodedDistRec<'a> {
    pub slot: u32,
    pub fused: bool,
    pub hash: u64,
    pub val: u64,
    pub mask: u64,
    pub prefix: &'a [u8],
}

/// Decodes a raw `SiftAggDistRec` byte slice (including extended `plen` and fused `mask`).
pub fn decode_dist_rec(rec: &[u8]) -> Option<DecodedDistRec<'_>> {
    if rec.len() < DIST_REC_HDR_BYTES {
        return None;
    }
    let plen16 = u16::from_ne_bytes([rec[4], rec[5]]);
    let flags = u16::from_ne_bytes([rec[6], rec[7]]);
    let hash = u64::from_ne_bytes(rec[8..16].try_into().ok()?);
    let val = u64::from_ne_bytes(rec[16..24].try_into().ok()?);
    let slot = u32::from(u16::from_ne_bytes([rec[24], rec[25]]));
    let fused = (flags & AGGREC_DIST_FUSED) != 0;
    let big = plen16 == u16::MAX;
    let pl = if big {
        if rec.len() < DIST_REC_HDR_BYTES + 4 {
            return None;
        }
        u32::from_ne_bytes(
            rec[DIST_REC_HDR_BYTES..DIST_REC_HDR_BYTES + 4]
                .try_into()
                .ok()?,
        ) as usize
    } else {
        usize::from(plen16)
    };
    let mask_off = DIST_REC_HDR_BYTES + if big { 4 } else { 0 };
    let mask = if fused {
        if rec.len() < mask_off + 8 {
            return None;
        }
        u64::from_ne_bytes(rec[mask_off..mask_off + 8].try_into().ok()?)
    } else {
        0
    };
    let pref_off = mask_off + if fused { 8 } else { 0 };
    if rec.len() < pref_off + pl {
        return None;
    }
    Some(DecodedDistRec {
        slot,
        fused,
        hash,
        val,
        mask,
        prefix: &rec[pref_off..pref_off + pl],
    })
}

/// Partition-owner distinct record batcher replacing `SiftAggParDist`'s `DistIn`/`FusedIn`
/// storage and flush triggers (`src/agg/par/radix_pg.c`).
#[derive(Debug)]
pub struct ParDistBatcher {
    pub slots: Vec<DistSlotBatch>,
    pub fused: Vec<FusedSlotBatch>,
}

impl ParDistBatcher {
    /// Creates a batcher for `ndist` distinct slots and `nfused` fused slots.
    pub fn new(ndist: usize, nfused: usize) -> Self {
        Self {
            slots: (0..ndist.max(1))
                .map(|_| DistSlotBatch::default())
                .collect(),
            fused: (0..nfused).map(|_| FusedSlotBatch::default()).collect(),
        }
    }

    /// Ingests one `SiftAggDistRec`, invoking `flush_slot` or `flush_fused` if full.
    pub fn add_rec<E, FS, FF>(
        &mut self,
        rec: &[u8],
        mut flush_slot: FS,
        mut flush_fused: FF,
    ) -> Result<(), E>
    where
        FS: FnMut(u32, &mut DistSlotBatch) -> Result<(), E>,
        FF: FnMut(u32, &mut FusedSlotBatch) -> Result<(), E>,
    {
        let Some(d) = decode_dist_rec(rec) else {
            return Ok(());
        };
        let sl = d.slot as usize;
        if d.fused {
            let fi = &mut self.fused[sl];
            if fi.base.needs_flush(d.prefix.len()) {
                flush_fused(d.slot, fi)?;
                fi.clear();
            }
            fi.push(d.hash, d.val, d.mask, d.prefix);
        } else {
            let slot = &mut self.slots[sl];
            if slot.needs_flush(d.prefix.len()) {
                flush_slot(d.slot, slot)?;
                slot.clear();
            }
            slot.push(d.hash, d.val, d.prefix);
        }
        Ok(())
    }

    /// Flushes all non-empty distinct and fused batches.
    pub fn flush_all<E, FS, FF>(
        &mut self,
        ndist: usize,
        mut flush_slot: FS,
        mut flush_fused: FF,
    ) -> Result<(), E>
    where
        FS: FnMut(u32, &mut DistSlotBatch) -> Result<(), E>,
        FF: FnMut(u32, &mut FusedSlotBatch) -> Result<(), E>,
    {
        for (k, slot) in self.slots.iter_mut().enumerate().take(ndist) {
            if !slot.is_empty() {
                flush_slot(k as u32, slot)?;
                slot.clear();
            }
        }
        for (f, fi) in self.fused.iter_mut().enumerate() {
            if !fi.is_empty() {
                flush_fused(f as u32, fi)?;
                fi.clear();
            }
        }
        Ok(())
    }

    /// Discards all buffered distinct and fused records without flushing.
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.clear();
        }
        for fi in &mut self.fused {
            fi.clear();
        }
    }
}
