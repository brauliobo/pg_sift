#![forbid(unsafe_code)]

//! `track_changes` old-row/CTID tracking, batched `DVEC` writer, superseded
//! held tombstones, and orphan trigger cleanup (`src/col/f1/track/*`, `supersede.c`).

use std::collections::{BTreeMap, HashSet};

use sift_col_api::HostAttrNum;
use sift_f1_store::tomb::{
    SIFT_TOMB_HOT, SIFT_TOMB_KEPT, SiftTomb, SiftTombKind, TombLog, dv_encode,
};
use sift_f1_store::wire::SiftKey;
use sift_host::{BlockNo, Host, RelHandle, SiftError};

/// `track_changes` reloption mode (`col/f1/rowkey.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum TrackMode {
    #[default]
    Off,
    Ctid,
    RowKey(HostAttrNum),
}

/// One old row captured by a statement/row DELETE or UPDATE trigger (`sift_col_f1_track_old_rows`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TrackedOldRow {
    pub tid: SiftKey,
    pub key_val: Option<i64>,
    pub new_tid: Option<SiftKey>,
    pub new_key_val: Option<i64>,
    pub hot_update: bool,
    /// Optional resolved immutable segment `(seg_gen, unit_idx, row_ord)` for `DVEC` batching.
    pub unit_loc: Option<(u64, u32, u32)>,
}

/// Held-back tombstone buffer flushed on reads or before parallel workers (`col/f1/supersede.c`).
#[derive(Clone, Debug, Default)]
pub struct SupersedeBuffer {
    held: Vec<SiftTomb>,
    pub max_held: usize,
}

impl SupersedeBuffer {
    pub fn new(max_held: usize) -> Self {
        Self {
            held: Vec::new(),
            max_held: max_held.max(64),
        }
    }

    pub fn push(&mut self, entry: SiftTomb) -> bool {
        self.held.push(entry);
        self.held.len() >= self.max_held
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn flush<H: Host, A>(
        &mut self,
        host: &H,
        rel: RelHandle,
        tomb_log: &mut TombLog,
        alloc_block: A,
    ) -> Result<usize, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if self.held.is_empty() {
            return Ok(0);
        }
        let batch = core::mem::take(&mut self.held);
        let n = batch.len();
        let _ = tomb_log.append(host, rel, &batch, alloc_block)?;
        Ok(n)
    }

    pub fn discard(&mut self) {
        self.held.clear();
    }
}

/// Outcome of [`track_old_rows`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TrackWriteSummary {
    pub dvec_rows: u64,
    pub mark_entries: u64,
    pub keychg_entries: u64,
}

/// Emits tombstone marks, batched unit `DVEC` deletion vectors, and parent `KEYCHG` journal
/// records for deleted/updated old rows (`sift_col_f1_track_old_rows` + `col/f1/track/dv.c`).
pub fn track_old_rows<H: Host, A>(
    host: &H,
    rel: RelHandle,
    tomb_log: &mut TombLog,
    mode: TrackMode,
    xid: u32,
    cid: u32,
    rows: &[TrackedOldRow],
    mut alloc_block: A,
) -> Result<TrackWriteSummary, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if mode == TrackMode::Off || rows.is_empty() {
        return Ok(TrackWriteSummary::default());
    }
    let mut summary = TrackWriteSummary::default();
    let mut dv_groups: BTreeMap<(u64, u32), Vec<u32>> = BTreeMap::new();
    let mut marks: Vec<SiftTomb> = Vec::new();
    let write_keychg = matches!(mode, TrackMode::RowKey(_)) && tomb_log.hdr.has_keys;

    for row in rows {
        if let Some((seg_gen, part, ord)) = row.unit_loc
            && !row.hot_update
        {
            dv_groups.entry((seg_gen, part)).or_default().push(ord);
        } else {
            let (kind, succ, flags) = if let Some(new_tid) = row.new_tid {
                (
                    SiftTombKind::Update as u16,
                    new_tid,
                    if row.hot_update { SIFT_TOMB_HOT } else { 0 },
                )
            } else {
                (SiftTombKind::Delete as u16, 0, 0)
            };
            marks.push(SiftTomb {
                key: row.tid,
                xid,
                cid,
                succ,
                kind,
                flags,
                seq: 0,
            });
            summary.mark_entries += 1;
        }

        if write_keychg && let Some(old_k) = row.key_val {
            let kept = row.new_key_val == Some(old_k);
            marks.push(SiftTomb {
                key: sift_f1_store::tomb::SIFT_TOMB_KEYS_KEY,
                xid,
                cid,
                succ: old_k as u64,
                kind: SiftTombKind::KeyChg as u16,
                flags: if kept { SIFT_TOMB_KEPT } else { 0 },
                seq: 0,
            });
            summary.keychg_entries += 1;
        }
    }

    let mut all_slots = Vec::new();
    for ((seg_gen, part), mut ords) in dv_groups {
        ords.sort_unstable();
        ords.dedup();
        summary.dvec_rows += ords.len() as u64;
        let dv_slots = dv_encode(seg_gen, part, xid, cid, &ords)?;
        all_slots.extend(dv_slots);
    }
    all_slots.extend(marks);

    if !all_slots.is_empty() {
        let _ = tomb_log.append(host, rel, &all_slots, &mut alloc_block)?;
    }
    Ok(summary)
}

/// Orphan change-tracking trigger registry & cleaner (`col/f1/track/drop.c`).
#[derive(Clone, Debug, Default)]
pub struct OrphanTriggerCleaner {
    /// `(trigger_oid, index_oid)` bindings installed on a heap table.
    triggers: Vec<(u32, u32)>,
}

impl OrphanTriggerCleaner {
    pub fn register(&mut self, trigger_oid: u32, index_oid: u32) {
        self.triggers.push((trigger_oid, index_oid));
    }

    /// Removes and returns triggers whose owning index is no longer in `live_indexes`.
    pub fn clean_orphans(&mut self, live_indexes: &HashSet<u32>) -> Vec<u32> {
        let mut dropped = Vec::new();
        self.triggers.retain(|&(trig, idx)| {
            if live_indexes.contains(&idx) {
                true
            } else {
                dropped.push(trig);
                false
            }
        });
        dropped
    }
}
