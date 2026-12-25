//! `SEC_SCOPE_ENTITY_MONTH` (`0x040F`, `EMN2`) accumulator, hash-partitioned
//! spill/replay (`8cb9107053` 128-measure `SiftMeasMask`), dynamically sized
//! `EmCursor` merge (`327dc1106d`), day-mask legacy + wide (`day_mask_len == 255`)
//! codecs, and section reader matching `src/col/f2/cube/ent_month*.{h,c}`.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;

use sift_f2_wire::meas_mask::{
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask, put_varint_vec, unzigzag, zigzag,
};
use sift_host::{Host, SiftError};

use crate::le;
use crate::lz4;
use crate::pool::{
    BLCKSZ, BudgetPermit, MemSpillFactory, SharedPoolBudget, SpillFile, SpillFileFactory,
};
use crate::shape::{
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP, ScopeRowInput, SiftScopeCubeAcc, SiftScopeLeafAgg,
    SiftScopeShape, day_time_ok, scope_day_of, scope_day_start, scope_month_end, scope_month_of,
    scope_month_start,
};
use crate::wire::{WireCur, decode_cube, encode_cube};

pub const SIFT_ENT_MONTH_MAGIC: u32 = 0x454D_4E32; // "EMN2"
pub const SIFT_ENT_MONTH_FENCE: u32 = 256;
pub const SIFT_EM_DM_WIDE_LEN: u8 = 255;
pub const SIFT_EM_DM_WIRE_BYTES: usize =
    2 + 4 + 2 + 3 * SIFT_SCOPE_MEAS_WORDS * 8 + (SIFT_SCOPE_MEAS_CAP as usize) * 4;
pub const EM_HEADER_SIZE: usize = 40;
pub const EM_ENTRY_SIZE: usize = 32;
pub const EM_DAYMASK_HDR_SIZE: usize = 16;

// ---------------------------------------------------------------------------
// Keys, Headers, Entries
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct EmKey {
    pub entity_id: i64,
    pub part_id: u64,
    pub month_id: i32,
    pub is_excl: u8,
}

impl Ord for EmKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.entity_id
            .cmp(&other.entity_id)
            .then_with(|| self.month_id.cmp(&other.month_id))
            .then_with(|| self.is_excl.cmp(&other.is_excl))
            .then_with(|| self.part_id.cmp(&other.part_id))
    }
}

impl PartialOrd for EmKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

use sift_abi::hash::fmix64;

#[inline]
fn em_hash64(k: &EmKey) -> u64 {
    fmix64(k.entity_id as u64)
        ^ fmix64((u64::from(k.month_id as u32) << 1) | u64::from(k.is_excl))
        ^ fmix64(k.part_id)
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeEntityMonthHeader {
    pub magic: u32,
    pub nentries: u32,
    pub nfences: u32,
    pub npart_ids: u32,
    pub fences_off: u64,
    pub entries_off: u64,
    pub cubes_off: u64,
}

impl SiftScopeEntityMonthHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.nentries.to_le_bytes());
        out.extend_from_slice(&self.nfences.to_le_bytes());
        out.extend_from_slice(&self.npart_ids.to_le_bytes());
        out.extend_from_slice(&self.fences_off.to_le_bytes());
        out.extend_from_slice(&self.entries_off.to_le_bytes());
        out.extend_from_slice(&self.cubes_off.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let b = le::check_len(bytes, EM_HEADER_SIZE, "SiftScopeEntityMonthHeader")?;
        Ok(Self {
            magic: le::u32_at(b, 0),
            nentries: le::u32_at(b, 4),
            nfences: le::u32_at(b, 8),
            npart_ids: le::u32_at(b, 12),
            fences_off: le::u64_at(b, 16),
            entries_off: le::u64_at(b, 24),
            cubes_off: le::u64_at(b, 32),
        })
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeEntityMonthEntry {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub part_slot: u32,
}

impl SiftScopeEntityMonthEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.entity_id.to_le_bytes());
        out.extend_from_slice(&self.month_id.to_le_bytes());
        out.extend_from_slice(&self.cube_len.to_le_bytes());
        out.extend_from_slice(&self.cube_off.to_le_bytes());
        out.push(self.is_excl);
        out.push(self.day_mask_len);
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&self.part_slot.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let Some(b) = bytes.get(..EM_ENTRY_SIZE) else {
            return Err(SiftError::corrupt_data(
                "truncated SiftScopeEntityMonthEntry",
            ));
        };
        let mut c = crate::wire_cur::WireCur::new(b);
        let entity_id = c.get_i64_le();
        let month_id = le::i32_at(c.get_bytes(4), 0);
        let cube_len = le::u32_at(c.get_bytes(4), 0);
        let cube_off = le::u64_at(c.get_bytes(8), 0);
        let is_excl = c.get_u8();
        let day_mask_len = c.get_u8();
        let _pad = c.get_bytes(2);
        let part_slot = le::u32_at(c.get_bytes(4), 0);
        Ok(Self {
            entity_id,
            month_id,
            cube_len,
            cube_off,
            is_excl,
            day_mask_len,
            part_slot,
        })
    }
}

pub use crate::ent_month_day::{
    DecodedEmPartRow, SiftEmDayMasks, decode_em_part_row, encode_em_part_row,
};

// ---------------------------------------------------------------------------
// EntityMonthAcc + Dynamic-Leaf EmCursor Merge (`327dc1106d`, `8cb9107053`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct EmSlot {
    cube: SiftScopeCubeAcc,
    day_mask: u32,
    day_unknown: bool,
    meas_day_mask: Vec<u32>,
}

impl EmSlot {
    fn new(shape: SiftScopeShape) -> Result<Self, SiftError> {
        Ok(Self {
            cube: SiftScopeCubeAcc::new(shape)?,
            day_mask: 0,
            day_unknown: false,
            meas_day_mask: vec![0u32; usize::from(shape.nmeas)],
        })
    }

    fn to_day_masks(&self, key: &EmKey) -> SiftEmDayMasks {
        let mut out = SiftEmDayMasks::default();
        if self.day_unknown || self.day_mask == 0 || key.month_id == SIFT_SCOPE_NO_MONTH {
            return out;
        }
        out.valid = true;
        out.day_mask = self.day_mask;
        for (m, l) in self.cube.leaf.iter().enumerate() {
            if (l.zflags & SIFT_SLA_SKIP) != 0 {
                out.skip_mask.set(m as u32);
            }
            out.meas_day_mask[m] = self.meas_day_mask[m];
        }
        out
    }

    fn record_row_day(&mut self, key: &EmKey, row: &ScopeRowInput<'_>) {
        let Some(ts) = row.time else {
            self.day_unknown = true;
            return;
        };
        if key.month_id == SIFT_SCOPE_NO_MONTH || !day_time_ok(ts) {
            self.day_unknown = true;
            return;
        }
        let d = scope_day_of(ts) - scope_day_of(scope_month_start(key.month_id));
        if !(0..31).contains(&d) {
            self.day_unknown = true;
            return;
        }
        let bit = 1u32 << (d as u32);
        self.day_mask |= bit;
        for m in 0..self.meas_day_mask.len() {
            if matches!(row.meas.get(m).copied().flatten(), Some(Ok(_))) {
                self.meas_day_mask[m] |= bit;
            }
        }
    }
}

#[derive(Debug)]
struct EmSpillRun {
    file: Box<dyn SpillFile>,
    nrecords: usize,
}

#[derive(Debug)]
struct EmPartSpill {
    file: Box<dyn SpillFile>,
    buf: Vec<u8>,
    nrows: usize,
}

/// Spill-run vs in-memory cursor for k-way merge (`EmCursor`).
///
/// Matches commit `327dc1106d`: ONLY the single in-memory cursor holds a dynamically
/// sized `Vec<SiftScopeLeafAgg>` of length `shape.nmeas`; spilled run cursors hold
/// `None`, avoiding `[LeafAgg; 128]` (~15 KiB) bloat per run cursor!
#[derive(Debug)]
pub struct EmCursor {
    pub is_mem_cursor: bool,
    pub mem_leaf_scratch: Option<Vec<SiftScopeLeafAgg>>,
    records: Vec<(EmKey, SiftScopeCubeAcc, SiftEmDayMasks)>,
    pos: usize,
}

impl EmCursor {
    fn from_mem(nmeas: usize, records: Vec<(EmKey, SiftScopeCubeAcc, SiftEmDayMasks)>) -> Self {
        Self {
            is_mem_cursor: true,
            mem_leaf_scratch: Some(vec![SiftScopeLeafAgg::default(); nmeas]),
            records,
            pos: 0,
        }
    }

    fn from_run(records: Vec<(EmKey, SiftScopeCubeAcc, SiftEmDayMasks)>) -> Self {
        Self {
            is_mem_cursor: false,
            mem_leaf_scratch: None,
            records,
            pos: 0,
        }
    }

    #[inline]
    pub fn scratch_len(&self) -> usize {
        self.mem_leaf_scratch.as_ref().map_or(0, Vec::len)
    }

    fn peek_key(&self) -> Option<EmKey> {
        self.records.get(self.pos).map(|(k, _, _)| *k)
    }

    fn next_item(&mut self) -> Option<(EmKey, SiftScopeCubeAcc, SiftEmDayMasks)> {
        if self.pos >= self.records.len() {
            return None;
        }
        let item = self.records[self.pos].clone();
        self.pos += 1;
        Some(item)
    }
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct HeapItem {
    key: EmKey,
    cursor_idx: usize,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .key
            .cmp(&self.key)
            .then_with(|| other.cursor_idx.cmp(&self.cursor_idx))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Entity-month accumulator supporting up to 128 measures, hash-partitioned spill,
/// sorted run spill, and dynamic-sized `EmCursor` k-way merge.
#[derive(Debug)]
pub struct EntityMonthAcc {
    shape: SiftScopeShape,
    bin_cut: Option<Vec<[f64; 2]>>,
    max_in_mem_slots: usize,
    budget: Option<Arc<SharedPoolBudget>>,
    slot_permit: Option<BudgetPermit>,
    factory: Arc<dyn SpillFileFactory>,
    slots: HashMap<EmKey, EmSlot>,
    runs: Vec<EmSpillRun>,
    part_spills: Vec<EmPartSpill>,
    npart_buckets: usize,
    pub spill_count: u64,
    pub part_rows_spilled: u64,
    pub last_merge_cursor_scratch_len: usize,
}

impl EntityMonthAcc {
    pub fn new(
        shape: SiftScopeShape,
        bin_cut: Option<&[[f64; 2]]>,
        max_in_mem_slots: usize,
        npart_buckets: usize,
        budget: Option<Arc<SharedPoolBudget>>,
        factory: Option<Arc<dyn SpillFileFactory>>,
    ) -> Result<Self, SiftError> {
        shape.validate()?;
        let nb = if npart_buckets >= 2 {
            npart_buckets.next_power_of_two().min(8)
        } else {
            0
        };
        Ok(Self {
            shape,
            bin_cut: bin_cut.map(|c| c.to_vec()),
            max_in_mem_slots: max_in_mem_slots.max(1),
            budget,
            slot_permit: None,
            factory: factory.unwrap_or_else(|| Arc::new(MemSpillFactory::default())),
            slots: HashMap::new(),
            runs: Vec::new(),
            part_spills: Vec::new(),
            npart_buckets: nb,
            spill_count: 0,
            part_rows_spilled: 0,
            last_merge_cursor_scratch_len: 0,
        })
    }

    #[inline]
    fn slot_est_bytes(&self) -> u64 {
        let nm = u64::from(self.shape.nmeas);
        96 + nm * (core::mem::size_of::<SiftScopeLeafAgg>() as u64 + 4)
    }

    pub fn add_row(
        &mut self,
        entity_id: i64,
        part_id: u64,
        is_excl: u8,
        row: &ScopeRowInput<'_>,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        let month_id = row.time.map_or(SIFT_SCOPE_NO_MONTH, scope_month_of);
        let key = EmKey {
            entity_id,
            part_id,
            month_id,
            is_excl,
        };
        self.add_row_key(key, row, host)
    }

    fn add_row_key(
        &mut self,
        key: EmKey,
        row: &ScopeRowInput<'_>,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        if let Some(slot) = self.slots.get_mut(&key) {
            slot.cube.add_row(row, self.bin_cut.as_deref());
            slot.record_row_day(&key, row);
            return Ok(());
        }
        if self.slots.len() >= self.max_in_mem_slots {
            if self.npart_buckets >= 2 && self.factory.temp_files_allowed() {
                self.ensure_part_spills()?;
                let bucket = (em_hash64(&key) as usize) & (self.part_spills.len() - 1);
                encode_em_part_row(&self.shape, &key, row, &mut self.part_spills[bucket].buf);
                self.part_spills[bucket].nrows += 1;
                self.part_rows_spilled += 1;
                if self.part_spills[bucket].buf.len() >= BLCKSZ {
                    flush_part_spill(&mut self.part_spills[bucket], host)?;
                }
                return Ok(());
            }
            self.spill_slots_to_run(host)?;
        }
        let mut slot = EmSlot::new(self.shape)?;
        slot.cube.add_row(row, self.bin_cut.as_deref());
        slot.record_row_day(&key, row);
        self.slots.insert(key, slot);
        self.sync_slot_permit();
        Ok(())
    }

    fn sync_slot_permit(&mut self) {
        let need = (self.slots.len() as u64) * self.slot_est_bytes();
        if let Some(ref budget) = self.budget {
            match self.slot_permit.as_mut() {
                Some(p) => {
                    let _ = p.try_resize(need);
                }
                None => {
                    self.slot_permit = Some(
                        budget
                            .try_reserve(need)
                            .unwrap_or_else(|| budget.force_reserve(need)),
                    );
                }
            }
        }
    }

    fn ensure_part_spills(&mut self) -> Result<(), SiftError> {
        if !self.part_spills.is_empty() {
            return Ok(());
        }
        for _ in 0..self.npart_buckets {
            self.part_spills.push(EmPartSpill {
                file: self.factory.create_temp()?,
                buf: Vec::new(),
                nrows: 0,
            });
        }
        Ok(())
    }

    pub fn spill_slots_to_run(&mut self, host: Option<&dyn Host>) -> Result<(), SiftError> {
        if self.slots.is_empty() {
            return Ok(());
        }
        let mut items: Vec<(EmKey, EmSlot)> = self.slots.drain().collect();
        self.sync_slot_permit();
        items.sort_by_key(|a| a.0);

        let mut frame = Vec::new();
        let mut prev_ent = 0u64;
        for (k, slot) in &items {
            let mut cb = Vec::new();
            encode_cube(&slot.cube, host, &mut cb)?;
            let clen = cb.len() as u32;
            let dm = slot.to_day_masks(k);
            let dm_tag = dm.encode(u32::from(self.shape.nmeas), &mut cb);
            let dm_bytes = (cb.len() - clen as usize) as u16;
            let delta = (k.entity_id as u64).wrapping_sub(prev_ent);
            prev_ent = k.entity_id as u64;
            put_varint_vec(&mut frame, delta);
            put_varint_vec(&mut frame, zigzag(i64::from(k.month_id)));
            let meta = (u64::from(clen) << 4)
                | if dm_tag == SIFT_EM_DM_WIDE_LEN { 8 } else { 0 }
                | if dm_bytes != 0 { 4 } else { 0 }
                | if k.part_id != 0 { 2 } else { 0 }
                | u64::from(k.is_excl & 1);
            put_varint_vec(&mut frame, meta);
            if k.part_id != 0 {
                put_varint_vec(&mut frame, k.part_id);
            }
            if dm_bytes != 0 {
                put_varint_vec(&mut frame, u64::from(dm_bytes));
            }
            frame.extend_from_slice(&cb);
        }
        let mut file = self.factory.create_temp()?;
        write_framed_block(file.as_mut(), &frame, host)?;
        self.runs.push(EmSpillRun {
            file,
            nrecords: items.len(),
        });
        self.spill_count += 1;
        Ok(())
    }

    /// Replays hash-partitioned spill files and merges all runs + in-memory slots
    /// into a wire-format `SEC_SCOPE_ENTITY_MONTH` (`EMN2`) section.
    pub fn finish(&mut self, host: Option<&dyn Host>) -> Result<Vec<u8>, SiftError> {
        // 1. Drain hash-partitioned rows by spilling current slots, then folding each bucket.
        if !self.part_spills.is_empty() {
            let mut parts = core::mem::take(&mut self.part_spills);
            for pf in &mut parts {
                flush_part_spill(pf, host)?;
            }
            self.spill_slots_to_run(host)?;
            let prev_nb = self.npart_buckets;
            self.npart_buckets = 0; // fold replayed rows via sorted runs if they exceed slots
            for pf in parts {
                if pf.nrows == 0 {
                    continue;
                }
                let raw_frames = read_all_frames(pf.file.as_ref(), host)?;
                for frame in raw_frames {
                    let mut c = WireCur::new(&frame);
                    while !c.at_end() {
                        let dec = decode_em_part_row(&self.shape, &mut c)?;
                        let row = ScopeRowInput {
                            time: dec.time,
                            meas: &dec.meas,
                            dims: &dec.dims,
                            dsets: &[],
                        };
                        self.add_row_key(dec.key, &row, host)?;
                    }
                }
                self.spill_slots_to_run(host)?;
            }
            self.npart_buckets = prev_nb;
        }

        // 2. Build EmCursors: spilled runs hold `None` scratch; in-mem cursor holds `Vec` of `shape.nmeas`.
        let mut cursors = Vec::with_capacity(self.runs.len() + usize::from(!self.slots.is_empty()));
        for run in self.runs.drain(..) {
            let recs = decode_spill_run(run.file.as_ref(), run.nrecords, host)?;
            cursors.push(EmCursor::from_run(recs));
        }
        if !self.slots.is_empty() {
            let mut mem_items: Vec<(EmKey, EmSlot)> = self.slots.drain().collect();
            self.sync_slot_permit();
            mem_items.sort_by_key(|a| a.0);
            let recs = mem_items
                .into_iter()
                .map(|(k, s)| {
                    let dm = s.to_day_masks(&k);
                    (k, s.cube, dm)
                })
                .collect();
            let mem_cur = EmCursor::from_mem(usize::from(self.shape.nmeas), recs);
            self.last_merge_cursor_scratch_len = mem_cur.scratch_len();
            cursors.push(mem_cur);
        }

        // 3. K-way heap merge & emit `EMN2` section.
        let mut heap = BinaryHeap::new();
        for (idx, cur) in cursors.iter().enumerate() {
            if let Some(key) = cur.peek_key() {
                heap.push(HeapItem {
                    key,
                    cursor_idx: idx,
                });
            }
        }
        let mut out = Vec::new();
        let mut entries: Vec<SiftScopeEntityMonthEntry> = Vec::new();
        let mut fences: Vec<i64> = Vec::new();
        let mut part_ids: Vec<u64> = Vec::new();

        while let Some(top) = heap.peek().copied() {
            let best_key = top.key;
            let mut acc = SiftScopeCubeAcc::new(self.shape)?;
            let mut dm_acc = SiftEmDayMasks {
                valid: true,
                ..SiftEmDayMasks::default()
            };
            while let Some(next) = heap.peek().copied() {
                if next.key != best_key {
                    break;
                }
                let popped = heap.pop();
                if let Some(p) = popped
                    && let Some((_, cube, dm)) = cursors[p.cursor_idx].next_item()
                {
                    acc.merge_from(&cube)?;
                    dm_acc.merge_from(&dm);
                    if let Some(nk) = cursors[p.cursor_idx].peek_key() {
                        heap.push(HeapItem {
                            key: nk,
                            cursor_idx: p.cursor_idx,
                        });
                    }
                }
            }
            let cube_off = out.len() as u64;
            let mut scratch = Vec::new();
            encode_cube(&acc, host, &mut scratch)?;
            let cube_len = scratch.len() as u32;
            let day_mask_len = dm_acc.encode(u32::from(self.shape.nmeas), &mut scratch);
            out.extend_from_slice(&scratch);

            let part_slot = if best_key.part_id == 0 {
                0
            } else if let Some(pos) = part_ids.iter().position(|&pid| pid == best_key.part_id) {
                (pos + 1) as u32
            } else {
                part_ids.push(best_key.part_id);
                part_ids.len() as u32
            };
            if (entries.len() as u32).is_multiple_of(SIFT_ENT_MONTH_FENCE) {
                fences.push(best_key.entity_id);
            }
            entries.push(SiftScopeEntityMonthEntry {
                entity_id: best_key.entity_id,
                month_id: best_key.month_id,
                cube_len,
                cube_off,
                is_excl: best_key.is_excl,
                day_mask_len,
                part_slot,
            });
        }

        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let pad = (8 - (out.len() & 7)) & 7;
        out.resize(out.len() + pad, 0);
        let fences_off = out.len() as u64;
        for f in &fences {
            out.extend_from_slice(&f.to_le_bytes());
        }
        let entries_off = out.len() as u64;
        for e in &entries {
            e.encode(&mut out);
        }
        for pid in &part_ids {
            out.extend_from_slice(&pid.to_le_bytes());
        }
        let hdr = SiftScopeEntityMonthHeader {
            magic: SIFT_ENT_MONTH_MAGIC,
            nentries: entries.len() as u32,
            nfences: fences.len() as u32,
            npart_ids: part_ids.len() as u32,
            fences_off,
            entries_off,
            cubes_off: 0,
        };
        hdr.encode(&mut out);
        Ok(out)
    }
}

fn write_framed_block(
    file: &mut dyn SpillFile,
    raw: &[u8],
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    if raw.is_empty() {
        return Ok(());
    }
    let off = file.file_len();
    let comp = host.and_then(|h| lz4::try_compress(h, raw));
    let (body, comp_len) = match comp {
        Some(ref c) => (c.as_slice(), c.len() as u32),
        None => (raw, 0u32),
    };
    let mut hdr = [0u8; 8];
    hdr[..4].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    hdr[4..8].copy_from_slice(&comp_len.to_le_bytes());
    file.pwrite(off, &hdr)?;
    file.pwrite(off + 8, body)?;
    Ok(())
}

fn flush_part_spill(pf: &mut EmPartSpill, host: Option<&dyn Host>) -> Result<(), SiftError> {
    if pf.buf.is_empty() {
        return Ok(());
    }
    write_framed_block(pf.file.as_mut(), &pf.buf, host)?;
    pf.buf.clear();
    Ok(())
}

fn read_all_frames(
    file: &dyn SpillFile,
    host: Option<&dyn Host>,
) -> Result<Vec<Vec<u8>>, SiftError> {
    let total = file.file_len();
    let mut pos = 0u64;
    let mut frames = Vec::new();
    while pos < total {
        let mut hdr = [0u8; 8];
        file.pread(pos, &mut hdr)?;
        pos += 8;
        let raw_len = le::u32_at(&hdr, 0) as usize;
        let comp_len = le::u32_at(&hdr, 4) as usize;
        let mut raw = vec![0u8; raw_len];
        if comp_len > 0 {
            let h = host.ok_or_else(|| {
                SiftError::unsupported(
                    "compressed EM spill frame requires Host decompression",
                    "Pass a Host supporting LZ4.",
                )
            })?;
            let mut comp = vec![0u8; comp_len];
            file.pread(pos, &mut comp)?;
            pos += comp_len as u64;
            lz4::decompress_exact(h, &comp, &mut raw)?;
        } else {
            file.pread(pos, &mut raw)?;
            pos += raw_len as u64;
        }
        frames.push(raw);
    }
    Ok(frames)
}

fn decode_spill_run(
    file: &dyn SpillFile,
    expected: usize,
    host: Option<&dyn Host>,
) -> Result<Vec<(EmKey, SiftScopeCubeAcc, SiftEmDayMasks)>, SiftError> {
    let frames = read_all_frames(file, host)?;
    let mut out = Vec::with_capacity(expected);
    let mut cur_entity = 0i64;
    for frame in frames {
        let mut c = WireCur::new(&frame);
        while !c.at_end() {
            let delta = c.get_var();
            cur_entity = (cur_entity as u64).wrapping_add(delta) as i64;
            let month_id = unzigzag(c.get_var()) as i32;
            let meta = c.get_var();
            let is_excl = (meta & 1) as u8;
            let part_id = if (meta & 2) != 0 { c.get_var() } else { 0 };
            let dm_bytes = if (meta & 4) != 0 {
                c.get_var() as usize
            } else {
                0
            };
            let dm_wide = (meta & 8) != 0;
            let clen = (meta >> 4) as usize;
            let cbytes = c.get_bytes(clen);
            let dmbytes = c.get_bytes(dm_bytes);
            if c.is_bad() {
                return Err(SiftError::corrupt_data(
                    "entity_month: truncated spill record",
                ));
            }
            let cube = decode_cube(cbytes, host)?;
            let dm = if dm_bytes > 0 {
                SiftEmDayMasks::decode(dmbytes, dm_wide)?
            } else {
                SiftEmDayMasks::default()
            };
            out.push((
                EmKey {
                    entity_id: cur_entity,
                    part_id,
                    month_id,
                    is_excl,
                },
                cube,
                dm,
            ));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// EntityMonthReader (`ent_month_read.c` & `ent_month_day.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmDayPresence {
    pub any_row: bool,
    pub present_mask: SiftMeasMask,
    pub skip_mask: SiftMeasMask,
    pub unknown: bool,
}

#[derive(Debug)]
pub struct EntityMonthReader<'a> {
    bytes: &'a [u8],
    pub hdr: SiftScopeEntityMonthHeader,
}

impl<'a> EntityMonthReader<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, SiftError> {
        if bytes.len() < EM_HEADER_SIZE {
            return Err(SiftError::corrupt_data(
                "truncated SEC_SCOPE_ENTITY_MONTH section",
            ));
        }
        let body_end = (bytes.len() - EM_HEADER_SIZE) as u64;
        let hdr = SiftScopeEntityMonthHeader::decode(&bytes[body_end as usize..])?;
        if hdr.magic != SIFT_ENT_MONTH_MAGIC
            || hdr.nfences != hdr.nentries.div_ceil(SIFT_ENT_MONTH_FENCE)
            || hdr.cubes_off > body_end
            || hdr.fences_off > body_end
            || hdr.entries_off > body_end
            || u64::from(hdr.nfences) * 8 > body_end - hdr.fences_off
            || u64::from(hdr.nentries) * (EM_ENTRY_SIZE as u64) > body_end - hdr.entries_off
            || u64::from(hdr.npart_ids) * 8
                > body_end - hdr.entries_off - u64::from(hdr.nentries) * (EM_ENTRY_SIZE as u64)
        {
            return Err(SiftError::corrupt_data(
                "invalid SEC_SCOPE_ENTITY_MONTH header",
            ));
        }
        Ok(Self { bytes, hdr })
    }

    pub fn entry(&self, idx: u32) -> Result<SiftScopeEntityMonthEntry, SiftError> {
        if idx >= self.hdr.nentries {
            return Err(SiftError::corrupt_data(
                "entity_month entry index out of range",
            ));
        }
        let at = self.hdr.entries_off as usize + (idx as usize) * EM_ENTRY_SIZE;
        SiftScopeEntityMonthEntry::decode(&self.bytes[at..at + EM_ENTRY_SIZE])
    }

    pub fn find_entity(&self, entity_id: i64) -> Result<u32, SiftError> {
        if self.hdr.nentries == 0 {
            return Ok(0);
        }
        let mut lo = 0u32;
        let mut hi = self.hdr.nfences;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fv = le::i64_at(
                self.bytes,
                self.hdr.fences_off as usize + (mid as usize) * 8,
            );
            if fv < entity_id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let f = lo.saturating_sub(1);
        let mut elo = f * SIFT_ENT_MONTH_FENCE;
        let mut ehi = self.hdr.nentries.min(elo + SIFT_ENT_MONTH_FENCE);
        while elo < ehi {
            let mid = elo + (ehi - elo) / 2;
            let e = self.entry(mid)?;
            if e.entity_id < entity_id {
                elo = mid + 1;
            } else {
                ehi = mid;
            }
        }
        Ok(elo)
    }

    pub fn read_entry_cube(
        &self,
        e: &SiftScopeEntityMonthEntry,
        host: Option<&dyn Host>,
    ) -> Result<SiftScopeCubeAcc, SiftError> {
        let start = (self.hdr.cubes_off + e.cube_off) as usize;
        let end = start + e.cube_len as usize;
        if end > self.bytes.len() {
            return Err(SiftError::corrupt_data("entity_month cube outside section"));
        }
        decode_cube(&self.bytes[start..end], host)
    }

    /// Queries per-day presence over `[day_lo, day_hi]` matching `sift_scope_entity_month_day_presence`.
    pub fn query_day_presence(
        &self,
        entity_id: i64,
        day_lo: i32,
        day_hi: i32,
        include_live: bool,
        include_excl: bool,
        meas_mask: SiftMeasMask,
    ) -> Result<EmDayPresence, SiftError> {
        let mo_lo = scope_month_of(scope_day_start(day_lo));
        let mo_hi = scope_month_of(scope_day_start(day_hi));
        let mut out = EmDayPresence::default();
        let mut at = self.find_entity(entity_id)?;
        while at < self.hdr.nentries {
            let e = self.entry(at)?;
            at += 1;
            if e.entity_id != entity_id {
                break;
            }
            if (e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl) {
                continue;
            }
            if e.month_id < mo_lo || e.month_id > mo_hi {
                continue;
            }
            let mo_d0 = scope_day_of(scope_month_start(e.month_id));
            let mo_d1 = scope_day_of(scope_month_end(e.month_id) - 1);
            let w0 = day_lo.max(mo_d0);
            let w1 = day_hi.min(mo_d1);
            if w0 > w1 {
                continue;
            }
            let want_bits = (2u32 << (w1 - mo_d0) as u32) - (1u32 << (w0 - mo_d0) as u32);
            if e.day_mask_len == 0 {
                out.unknown = true;
                return Ok(out);
            }
            let dm_off = (self.hdr.cubes_off + e.cube_off + u64::from(e.cube_len)) as usize;
            let dm_bytes = SiftEmDayMasks::wire_len(self.bytes, dm_off, e.day_mask_len)?;
            let dm = SiftEmDayMasks::decode(
                &self.bytes[dm_off..dm_off + dm_bytes],
                e.day_mask_len == SIFT_EM_DM_WIDE_LEN,
            )?;
            if (dm.day_mask & want_bits) != 0 {
                out.any_row = true;
                out.skip_mask |= dm.skip_mask & meas_mask;
                for m in meas_mask.andnot(out.present_mask) {
                    if (dm.meas_day_mask[m as usize] & want_bits) != 0 {
                        out.present_mask.set(m);
                    }
                }
            }
        }
        Ok(out)
    }
}
