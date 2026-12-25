#![forbid(unsafe_code)]

//! Format 1 maintenance: merge picker, `dvfold` deletion-vector rekey switch
//! contract, write-buffer promotion, and segment merging (`src/col/f1/maint/*`).

use std::collections::HashSet;

use sift_col_api::{ColRow, ColSchema, ColSource, ColStore, ColValue};
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::live::{live1_bits, live1_clear};
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::{publish_dir, read_dir, read_meta, read_seghdr};
use sift_f1_store::tomb::{
    SiftTomb, SiftTombKind, TombLog, XidState, dv_decode, dv_rekey_slots, dv_slots_of,
};
use sift_f1_store::wire::{SiftSegEntry, SiftSegKind};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::build::{
    BuiltF1Segment, F1BuildConfig, build_from_wbuf, build_segment_from_rows, update_meta_hwm,
};
use crate::scan::{F1ColSource, ScanSnapshot};
use crate::wbuf::{WbufStream, wbuf_extents, wbuf_seal};

/// Merge picker configuration (`col/f1/maint/merge_pick.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MergePickPolicy {
    pub min_segs: usize,
    pub max_window: usize,
    pub max_merge_bytes: u64,
}

impl Default for MergePickPolicy {
    fn default() -> Self {
        Self {
            min_segs: 2,
            max_window: 8,
            max_merge_bytes: 256 << 20,
        }
    }
}

/// Picks the smallest-byte contiguous window of immutable segments (same scope class) to merge.
pub fn pick_merge_window(
    segs: &[SiftSegEntry],
    want_scope: bool,
    policy: MergePickPolicy,
) -> Vec<SiftSegEntry> {
    let mut cands: Vec<SiftSegEntry> = segs
        .iter()
        .copied()
        .filter(|s| s.kind == SiftSegKind::Immutable as u8 && s.is_scope() == want_scope)
        .collect();
    if cands.len() < policy.min_segs {
        return Vec::new();
    }
    cands.sort_by_key(|s| s.bytes);
    let mut picked = Vec::new();
    let mut acc = 0u64;
    for s in cands {
        if picked.len() >= policy.max_window {
            break;
        }
        if !picked.is_empty() && acc.saturating_add(s.bytes) > policy.max_merge_bytes {
            break;
        }
        acc = acc.saturating_add(s.bytes);
        picked.push(s);
    }
    if picked.len() < policy.min_segs {
        Vec::new()
    } else {
        picked
    }
}

/// One preserved unit run in the `dvfold` switch contract (`SiftDvMove` in `col/f1/wbuf.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DvMove {
    pub gen_old: u64,
    pub unit_old: u32,
    pub nunits: u32,
    pub gen_new: u64,
    pub unit_new: u32,
}

impl DvMove {
    fn resolve(&self, generation: u64, unit: u32) -> Option<(u64, u32)> {
        if generation != self.gen_old || unit < self.unit_old {
            return None;
        }
        let delta = unit - self.unit_old;
        if delta < self.nunits {
            Some((self.gen_new, self.unit_new + delta))
        } else {
            None
        }
    }
}

/// Outcome of [`dv_rekey`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvRekeyStats {
    pub rekeyed_records: u64,
    pub carried_marks: u64,
}

fn immutable_seg_map<H: Host>(
    host: &H,
    rel: RelHandle,
) -> Result<std::collections::HashMap<u64, SiftSegEntry>, SiftError> {
    let dir = read_dir(host, rel, None)?;
    Ok(dir
        .segs
        .into_iter()
        .filter(|s| s.kind == SiftSegKind::Immutable as u8)
        .map(|s| (s.generation, s))
        .collect())
}

fn for_each_dvec<F>(entries: &[SiftTomb], mut visit: F) -> Result<(), SiftError>
where
    F: FnMut(&[SiftTomb]) -> Result<(), SiftError>,
{
    let mut i = 0usize;
    while i < entries.len() {
        if entries[i].kind != SiftTombKind::Dvec as u16 {
            i += 1;
            continue;
        }
        let Some(n) = dv_slots_of(&entries[i..]) else {
            i += 1;
            continue;
        };
        visit(&entries[i..i + n])?;
        i += n;
    }
    Ok(())
}

/// Folds committed `DVEC` records older than `horizon_xid` into segment `Live1` bitmaps
/// (`sift_col_dv_fold` in `col/f1/maint/dvfold.c`), returning total cleared rows.
pub fn dv_fold<H: Host, X>(
    host: &H,
    rel: RelHandle,
    tomb_log: &TombLog,
    horizon_xid: u32,
    mut xid_state: X,
) -> Result<u64, SiftError>
where
    X: FnMut(u32) -> XidState,
{
    let seg_by_gen = immutable_seg_map(host, rel)?;
    let mut cleared = 0u64;
    for_each_dvec(tomb_log.entries(), |slots| {
        let xid = slots[0].xid;
        if xid == 0 || xid >= horizon_xid || xid_state(xid) != XidState::Committed {
            return Ok(());
        }
        let rec = dv_decode(slots)?;
        if let Some(&seg_entry) = seg_by_gen.get(&rec.generation) {
            let reader = F1SegmentReader::open(host, rel, seg_entry)?;
            if let Some(sbref) = reader.sbdir.get(rec.desc.part as usize) {
                let ranks: Vec<u64> = rec
                    .rows()?
                    .into_iter()
                    .filter(|&r| r < sbref.nrows)
                    .map(|r| sbref.rank_base + u64::from(r))
                    .collect();
                if !ranks.is_empty() {
                    live1_clear(host, rel, &reader.live, rec.desc.part, &ranks)?;
                    cleared += ranks.len() as u64;
                }
            }
        }
        Ok(())
    })?;
    Ok(cleared)
}

/// Implements the `dvfold` switch contract (`sift_col_dv_rekey` in `col/f1/maint/dvfold.c`):
/// - For each live, non-aborted `DVEC` record naming a generation in `old_gens`:
///   - If `(gen, unit)` is covered by `moves`, rewrites the `DVEC` slots under `(gen_new, unit_new)`.
///   - Otherwise carries every still-live deleted row position to a `SiftTombKind::Delete` mark by TID.
pub fn dv_rekey<H: Host, X, A>(
    host: &H,
    rel: RelHandle,
    tomb_log: &mut TombLog,
    old_gens: &[u64],
    moves: &[DvMove],
    mut xid_state: X,
    mut alloc_block: A,
) -> Result<DvRekeyStats, SiftError>
where
    X: FnMut(u32) -> XidState,
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let old_set: HashSet<u64> = old_gens.iter().copied().collect();
    if old_set.is_empty() {
        return Ok(DvRekeyStats::default());
    }
    let seg_by_gen = immutable_seg_map(host, rel)?;

    let snapshot_entries = tomb_log.entries().to_vec();
    let mut to_append: Vec<SiftTomb> = Vec::new();
    let mut stats = DvRekeyStats::default();

    for_each_dvec(&snapshot_entries, |slots| {
        let rec = dv_decode(slots)?;
        if !old_set.contains(&rec.generation)
            || (rec.xid != 0 && xid_state(rec.xid) == XidState::Aborted)
        {
            return Ok(());
        }
        let Some(&seg_entry) = seg_by_gen.get(&rec.generation) else {
            return Ok(());
        };
        let mut reader = F1SegmentReader::open(host, rel, seg_entry)?;
        let Some(sbref) = reader.sbdir.get(rec.desc.part as usize).copied() else {
            return Ok(());
        };
        let live_bm = live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
        let live_rows: Vec<u32> = rec
            .rows()?
            .into_iter()
            .filter(|&r| {
                let idx = r as usize;
                r < sbref.nrows && ((live_bm[idx / 64] >> (idx % 64)) & 1) != 0
            })
            .collect();
        if live_rows.is_empty() {
            return Ok(());
        }

        if let Some((gen2, unit2)) = moves
            .iter()
            .find_map(|m| m.resolve(rec.generation, rec.desc.part))
        {
            let mut copy = slots.to_vec();
            dv_rekey_slots(&mut copy, gen2, unit2)?;
            to_append.extend(copy);
            stats.rekeyed_records += 1;
        } else {
            let urec = reader.read_unit(rec.desc.part as usize)?;
            for r in live_rows {
                if let Some(&tid) = urec.keys.get(r as usize) {
                    to_append.push(SiftTomb {
                        key: tid,
                        xid: rec.xid,
                        cid: rec.cid,
                        succ: 0,
                        kind: SiftTombKind::Delete as u16,
                        flags: 0,
                        seq: 0,
                    });
                    stats.carried_marks += 1;
                }
            }
        }
        Ok(())
    })?;

    if !to_append.is_empty() {
        let _ = tomb_log.append(host, rel, &to_append, &mut alloc_block)?;
    }
    Ok(stats)
}

/// Seals a write buffer, streams its live rows into an immutable segment, publishes the
/// directory, and returns `(BuiltF1Segment, retired_wbuf_extents)` (`col/f1/maint/promote.c`).
pub fn promote_wbuf<H: Host, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    mut wbuf_entry: SiftSegEntry,
    cfg: &F1BuildConfig,
    mut alloc_block: A,
) -> Result<(Option<BuiltF1Segment>, Vec<ExtentRange>), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if wbuf_entry.kind == SiftSegKind::WbufOpen as u8 {
        wbuf_seal(host, rel, &mut wbuf_entry)?;
    }
    let retired = wbuf_extents(host, rel, &wbuf_entry)?;
    let stream = WbufStream::open(host, rel, &wbuf_entry, schema, 0, None, |_, _| None)?;
    let built = build_from_wbuf(host, rel, schema, stream, cfg, &mut alloc_block)?;

    let cur = read_dir(host, rel, None)?;
    let mut new_segs: Vec<SiftSegEntry> = cur
        .segs
        .into_iter()
        .filter(|s| s.generation != wbuf_entry.generation)
        .collect();
    let mut new_meta = read_meta(host, rel)?;
    if let Some(ref b) = built {
        new_segs.push(b.entry);
        new_meta.ndocs = new_meta.ndocs.saturating_add(b.entry.ndocs);
        new_meta.inserted = new_meta.inserted.wrapping_add(b.entry.ndocs as u32);
        new_meta.next_gen = new_meta.next_gen.max(b.entry.generation + 1);
        update_meta_hwm(host, rel, &mut new_meta, &b.entry)?;
    }
    let _pub = publish_dir(
        host,
        rel,
        &mut new_meta,
        &new_segs,
        &[],
        ChainCaps::default(),
        0,
        ChainBelowMode::Defer,
        |_| Ok(Some(alloc_block()?)),
    )?;
    Ok((built, retired))
}

/// Result of [`merge_segments`].
#[derive(Clone, Debug)]
pub struct MergeResult {
    pub built: Option<BuiltF1Segment>,
    pub dv_rekey_stats: DvRekeyStats,
    pub retired_extents: Vec<ExtentRange>,
    pub folded_rows: u64,
}

/// Merges `targets` immutable segments into a fresh segment applying `Live1` + `dvfold` +
/// `dv_rekey` switch contract, publishes the new directory, and returns retired extents.
#[allow(clippy::too_many_arguments)]
pub fn merge_segments<H: Host, X, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    targets: &[SiftSegEntry],
    tomb_log: Option<&mut TombLog>,
    horizon_xid: u32,
    snap: &ScanSnapshot,
    cfg: &F1BuildConfig,
    mut xid_state: X,
    mut alloc_block: A,
) -> Result<MergeResult, SiftError>
where
    X: FnMut(u32) -> XidState,
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let mut folded_rows = 0u64;
    if let Some(tlog) = tomb_log.as_deref() {
        folded_rows = dv_fold(host, rel, tlog, horizon_xid, &mut xid_state)?;
    }

    let target_gens: HashSet<u64> = targets.iter().map(|s| s.generation).collect();
    let old_gens: Vec<u64> = targets.iter().map(|s| s.generation).collect();

    // Collect surviving live rows from target segments via F1ColSource.
    let mut src = F1ColSource::open(
        host,
        rel,
        schema.clone(),
        sift_col_api::SIFT_COLO_NOWBUF,
        snap.clone(),
        None,
        None,
    )?;
    src.begin(&[], 0, u32::MAX)?;
    let mut merged_rows: Vec<ColRow> = Vec::new();
    while let Some(unit) = src.next_unit()? {
        if !target_gens.contains(&unit.seg_gen) {
            continue;
        }
        let sel = src.sel_all(&unit)?;
        if sel.is_empty() {
            continue;
        }
        let tids = src.tids(&unit, &sel)?;
        let mut col_vecs = Vec::with_capacity(schema.ncols());
        for c in 0..schema.ncols() {
            col_vecs.push(src.read_col(&unit, c, Some(&sel))?);
        }
        for (i, &tid) in tids.iter().enumerate() {
            let mut vals = Vec::with_capacity(schema.ncols());
            for (c, def) in schema.cols.iter().enumerate() {
                if def.parent >= 0 {
                    vals.push(ColValue::null());
                    continue;
                }
                let cv = &col_vecs[c];
                if cv.is_ovf(i) {
                    vals.push(ColValue::overflow_with(0, None));
                } else if cv.is_null(i) {
                    vals.push(ColValue::null());
                } else {
                    match def.store {
                        ColStore::Int => vals.push(ColValue::int(cv.ints[i])),
                        ColStore::F4 | ColStore::F8 => vals.push(ColValue::float(cv.floats[i])),
                        ColStore::Str | ColStore::Var => {
                            vals.push(ColValue::bytes(cv.str_at(i).unwrap_or(&[]).to_vec()))
                        }
                    }
                }
            }
            merged_rows.push(ColRow::new(tid, vals));
        }
    }

    let built = if merged_rows.is_empty() {
        None
    } else {
        Some(build_segment_from_rows(
            host,
            rel,
            schema,
            merged_rows,
            cfg,
            &mut alloc_block,
        )?)
    };

    // Execute dv_rekey switch contract BEFORE publishing directory!
    let dv_rekey_stats = if let Some(tlog) = tomb_log {
        dv_rekey(
            host,
            rel,
            tlog,
            &old_gens,
            &[],
            &mut xid_state,
            &mut alloc_block,
        )?
    } else {
        DvRekeyStats::default()
    };

    // Collect retired extents of replaced segments.
    let mut retired_extents = Vec::new();
    for s in targets {
        let hdr = read_seghdr(host, rel, s)?;
        retired_extents.extend(hdr.extents);
        retired_extents.push(ExtentRange::single(BlockNo::new(s.header_blk))?);
        if hdr.live_npages > 0 {
            retired_extents.push(ExtentRange::new(
                BlockNo::new(hdr.live_first),
                hdr.live_npages,
            )?);
        }
    }

    let cur = read_dir(host, rel, None)?;
    let mut new_segs: Vec<SiftSegEntry> = cur
        .segs
        .into_iter()
        .filter(|s| !target_gens.contains(&s.generation))
        .collect();
    let mut new_meta = read_meta(host, rel)?;
    let mut ndocs_total = 0u64;
    if let Some(ref b) = built {
        new_segs.push(b.entry);
        new_meta.next_gen = new_meta.next_gen.max(b.entry.generation + 1);
        update_meta_hwm(host, rel, &mut new_meta, &b.entry)?;
    }
    for s in &new_segs {
        if s.kind == SiftSegKind::Immutable as u8 {
            ndocs_total += s.ndocs;
        }
    }
    new_meta.ndocs = ndocs_total;

    let _pub = publish_dir(
        host,
        rel,
        &mut new_meta,
        &new_segs,
        &[],
        ChainCaps::default(),
        0,
        ChainBelowMode::Defer,
        |_| Ok(Some(alloc_block()?)),
    )?;

    Ok(MergeResult {
        built,
        dv_rekey_stats,
        retired_extents,
        folded_rows,
    })
}
