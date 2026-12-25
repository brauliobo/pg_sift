//! Dead-row classification (`dead.{h,c}`), concurrent/unsettled delete adoption
//! (`adopt.{h,c}`), compaction results & actions (`compact.h`, `outputs.c`), and
//! wide-blob / `SFWP` wide-part compaction helpers (`wide.{h,c}`).

use std::collections::HashMap;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_l0::{
    DelVec, DvExtentRef, DvMark, INVALID_XID, PendDelRec, RowBuf, SIFT_DV_FLAG_ALL_SETTLED,
    XidOracle, XidStatus, read_delvec, write_dv_stream,
};
use sift_f2_manifest::SiftPartDesc;
use sift_f2_part::{
    PartHost, PartWriteResult, SecInput, WideWriteOpts, open_part, write_wide_part,
};
use sift_f2_wire::tags::{SIFT_PART_FLAG_DV_SETTLED, SIFT_PARTHDR_VERSION_2_4, SiftSectionTag};
use sift_granule::{COLTAG_WIDE_BLOB, GranuleDesc, GranuleView};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::alloc::FsmPartAlloc;
use crate::epoch::EpochSink;

pub const SIFT_PAG_BUDGET_SLACK: u64 = 65_536;
pub const SIFT_COMPACT_ADOPT_MAX: usize = (i32::MAX / 2) as usize;

/// Reason a compaction attempt declined to commit (`SiftCompactFailReason`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum CompactFailReason {
    #[default]
    None,
    LockBusy,
    UnsettledDv,
    StaleInput,
    DeleteRace,
    FoldConflict,
}

/// Requested compaction strategy (`SiftCompactAction`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum CompactAction {
    #[default]
    TryJoin,
    JoinOnly,
    DropDead,
}

/// Summary statistics returned by a compaction run (`SiftCompactResult`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactResult {
    pub new_gen: u64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub frozen: u64,
    pub stripped_xid: u64,
    pub granules_copied: u64,
    pub granules_written: u64,
    pub bytes_out: u64,
    pub writer_bytes: u64,
    pub dict_cols_remapped: u64,
    pub dict_codes_remapped: u64,
    pub nparts_in: usize,
    pub nparts_out: usize,
    pub promoted: bool,
    pub fail_reason: CompactFailReason,
}

/// Compact per-granule bitmap of dead rows (`DeadBits`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeadBits {
    pub granules: Vec<Option<Vec<u64>>>,
}

impl DeadBits {
    pub fn with_granules(ngranules: usize) -> Self {
        Self {
            granules: vec![None; ngranules],
        }
    }

    #[inline]
    pub fn is_dead(&self, g: usize, row: u16) -> bool {
        let Some(Some(words)) = self.granules.get(g) else {
            return false;
        };
        let w = (row as usize) >> 6;
        w < words.len() && ((words[w] >> (row & 63)) & 1) != 0
    }

    pub fn set_dead(&mut self, g: usize, row: u16, nrows: u16) {
        if g >= self.granules.len() {
            self.granules.resize(g + 1, None);
        }
        let words = self.granules[g]
            .get_or_insert_with(|| vec![0u64; usize::from(nrows).div_ceil(64).max(1)]);
        let w = (row as usize) >> 6;
        if w >= words.len() {
            words.resize(w + 1, 0);
        }
        words[w] |= 1u64 << (row & 63);
    }

    pub fn clear_dead(&mut self, g: usize, row: u16) {
        if let Some(Some(words)) = self.granules.get_mut(g) {
            let w = (row as usize) >> 6;
            if w < words.len() {
                words[w] &= !(1u64 << (row & 63));
            }
        }
    }

    pub fn count_dead(&self) -> u64 {
        self.granules
            .iter()
            .filter_map(Option::as_ref)
            .flat_map(|w| w.iter())
            .map(|&word| u64::from(word.count_ones()))
            .sum()
    }
}

/// Three-way DV classification against an MVCC horizon (`SiftCompactDead`):
/// - `all`: every row present in the `DV20`
/// - `settled`: rows whose deleter committed before `horizon` (safe to physically drop)
/// - `committed`: `settled` + rows whose deleter committed after `horizon` (carried in joins)
#[derive(Clone, Debug, Default)]
pub struct CompactDead {
    pub all: DeadBits,
    pub settled: DeadBits,
    pub committed: DeadBits,
    pub stripped_xid: u64,
    pub stream_len: u32,
    pub unsettled: bool,
}

/// Classifies a [`DelVec`] against `horizon` via `oracle` (`sift_compact_bits_of`).
pub fn classify_delvec<O: XidOracle + ?Sized>(
    desc: &SiftPartDesc,
    dv: Option<&DelVec>,
    ngranules: usize,
    grows: &[u16],
    horizon: u64,
    oracle: &O,
) -> CompactDead {
    let mut out = CompactDead {
        all: DeadBits::with_granules(ngranules),
        settled: DeadBits::with_granules(ngranules),
        committed: DeadBits::with_granules(ngranules),
        ..CompactDead::default()
    };
    let Some(dv) = dv else {
        return out;
    };
    let sealed = (desc.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
        && desc.dv_max_xid != 0
        && desc.dv_max_xid < horizon;
    if sealed {
        out.stripped_xid = desc.dv_max_xid;
    }

    for g in 0..ngranules {
        let Some(dg) = dv.granule(g as u32) else {
            continue;
        };
        let nrows = grows.get(g).copied().unwrap_or(8192);
        for (&row, &xm) in dg.rows.iter().zip(dg.xmax.iter()) {
            out.all.set_dead(g, row, nrows);
            if sealed || xm.xmax == INVALID_XID {
                out.settled.set_dead(g, row, nrows);
                out.committed.set_dead(g, row, nrows);
                continue;
            }
            match oracle.status(xm.xmax) {
                XidStatus::Committed => {
                    let fx = u64::from(xm.xmax);
                    out.committed.set_dead(g, row, nrows);
                    if fx < horizon {
                        out.settled.set_dead(g, row, nrows);
                        out.stripped_xid = out.stripped_xid.max(fx);
                    } else {
                        out.unsettled = true;
                    }
                }
                XidStatus::InProgress => {
                    out.unsettled = true;
                }
                XidStatus::Aborted => {}
            }
        }
    }
    out
}

/// Reads and classifies a part's on-disk `DV20` (if present) against `horizon`.
pub fn load_compact_dead<H: Host, O: XidOracle + ?Sized>(
    host: &H,
    rel: RelHandle,
    desc: &SiftPartDesc,
    ngranules: usize,
    grows: &[u16],
    horizon: u64,
    oracle: &O,
) -> Result<CompactDead, SiftError> {
    if !BlockNo::new(desc.dv_blk).is_valid() || desc.dv_nblocks == 0 {
        return Ok(classify_delvec(
            desc, None, ngranules, grows, horizon, oracle,
        ));
    }
    let dv_ref = DvExtentRef {
        blk: BlockNo::new(desc.dv_blk),
        nblocks: desc.dv_nblocks,
        dv_gen: desc.dv_gen,
        stream_len: 0,
    };
    let dv = read_delvec(host, rel, dv_ref, desc.part_gen, grows, oracle)?;
    Ok(classify_delvec(
        desc,
        Some(&dv),
        ngranules,
        grows,
        horizon,
        oracle,
    ))
}

/// Deletes collected for adoption onto compacted output parts (`SiftCompactDeletes`).
#[derive(Clone, Debug, Default)]
pub struct CompactDeletes {
    pub recs: Vec<PendDelRec>,
}

impl CompactDeletes {
    pub fn push(&mut self, rec: PendDelRec) -> Result<(), SiftError> {
        if self.recs.len() >= SIFT_COMPACT_ADOPT_MAX {
            return Err(SiftError::limit(
                "adopted deletes exceed compaction cap",
                "Retry compaction after concurrent deletes settle.",
            ));
        }
        self.recs.push(rec);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.recs.is_empty()
    }
}

fn collect_dv_excluding<O: XidOracle + ?Sized>(
    dv: &DelVec,
    granule_tids: &[Vec<u64>],
    exclude: &DeadBits,
    oracle: &O,
    out: &mut CompactDeletes,
) -> Result<(), SiftError> {
    for (g, tids) in granule_tids.iter().enumerate() {
        let Some(dg) = dv.granule(g as u32) else {
            continue;
        };
        for (&row, &xm) in dg.rows.iter().zip(dg.xmax.iter()) {
            if exclude.is_dead(g, row) {
                continue;
            }
            if xm.xmax != INVALID_XID && oracle.status(xm.xmax) == XidStatus::Aborted {
                continue;
            }
            if let Some(&tid) = tids.get(usize::from(row)) {
                out.push(PendDelRec {
                    tid,
                    xmax: xm.xmax,
                    cmax: xm.cmax,
                })?;
            }
        }
    }
    Ok(())
}

/// Collects unsettled deletes (rows in `all` not in `settled` whose deleter did not abort)
/// from `dv` and granule TID arrays (`sift_compact_collect_unsettled_dead`).
pub fn collect_unsettled_dead<O: XidOracle + ?Sized>(
    dv: &DelVec,
    granule_tids: &[Vec<u64>],
    settled: &DeadBits,
    oracle: &O,
    out: &mut CompactDeletes,
) -> Result<(), SiftError> {
    collect_dv_excluding(dv, granule_tids, settled, oracle, out)
}

/// Collects deletes that arrived in `now_dv` after `committed` was captured
/// (`sift_compact_collect_meanwhile`).
pub fn collect_meanwhile_deletes<O: XidOracle + ?Sized>(
    now_dv: &DelVec,
    granule_tids: &[Vec<u64>],
    committed: &DeadBits,
    oracle: &O,
    out: &mut CompactDeletes,
) -> Result<(), SiftError> {
    collect_dv_excluding(now_dv, granule_tids, committed, oracle, out)
}

/// Applies adopted [`CompactDeletes`] onto output parts by matching TIDs in each output's
/// granules and writing a `DV20` stream via [`write_dv_stream`] (`sift_compact_adopt_deletes`).
#[allow(clippy::too_many_arguments)]
pub fn adopt_deletes_to_outputs<H: Host, L: BlockLifecycleHooks, O: XidOracle + ?Sized>(
    fsm: &FsmEngine<'_, H, L>,
    host: &H,
    rel: RelHandle,
    part_id: u32,
    del: &CompactDeletes,
    outputs: &mut [SiftPartDesc],
    next_dv_gen: &mut u64,
    horizons: &FsmHorizons,
    lifecycle: &L,
    oracle: &O,
) -> Result<Vec<DvExtentRef>, SiftError> {
    if del.is_empty() {
        return Ok(Vec::new());
    }
    let mut by_tid: HashMap<u64, Vec<(u32, u32)>> = HashMap::with_capacity(del.recs.len());
    for r in &del.recs {
        by_tid.entry(r.tid).or_default().push((r.xmax, r.cmax));
    }

    let mut written = Vec::new();
    for out in outputs.iter_mut() {
        if !BlockNo::new(out.header_blk).is_valid() || out.nrows == 0 {
            continue;
        }
        let part = open_part(host, rel, out.header_blk, out.part_gen, part_id)?;
        let Some(gdir_bytes) =
            part.read_section(host, rel, SiftSectionTag::SecGranuleDir as u16)?
        else {
            continue;
        };
        let Some(data_bytes) = part.read_section(host, rel, SiftSectionTag::SecGranules as u16)?
        else {
            continue;
        };
        let ng = part.hdr.ngranules as usize;
        let mut grows = Vec::with_capacity(ng);
        let mut marks = Vec::new();
        for g in 0..ng {
            let off = g * sift_granule::GRANULE_DESC_SIZE;
            let gd = GranuleDesc::from_bytes(&gdir_bytes[off..])?;
            grows.push(gd.nrows);
            let start = gd.data_off as usize;
            let end = start + gd.data_len as usize;
            let gv = GranuleView::open(&data_bytes[start..end], Some(&gd), None)?;
            let tids = gv.decode_tids(host)?;
            for (r, &tid) in tids.iter().enumerate() {
                if let Some(entries) = by_tid.get(&tid) {
                    for &(xmax, cmax) in entries {
                        marks.push(DvMark {
                            granule: g as u32,
                            row: r as u16,
                            xmax,
                            cmax,
                        });
                    }
                }
            }
        }
        if marks.is_empty() {
            continue;
        }
        let dv_gen = *next_dv_gen;
        *next_dv_gen += 1;
        let base_dv = DelVec::new(out.part_gen, dv_gen, part.hdr.ngranules);
        let dv = base_dv.merge_marks(&marks, dv_gen, &grows, oracle)?;
        let bytes = dv.encode_v2(oracle)?;
        let dv_ref = write_dv_stream(fsm, host, rel, part_id, dv_gen, &bytes, horizons, lifecycle)?;
        out.dv_blk = dv_ref.blk.as_u32();
        out.dv_nblocks = dv_ref.nblocks;
        out.dv_gen = dv_ref.dv_gen;
        out.ndead = dv.ndead_total();
        out.dv_max_xid = dv.stream_xid_max;
        if (dv.stream_flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
            out.flags |= SIFT_PART_FLAG_DV_SETTLED as u16;
        } else {
            out.flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
        }
        written.push(dv_ref);
    }
    Ok(written)
}

/// Computes preagg budget slack proportional to the live rows being compacted
/// (`sift_compact_preagg_slack`).
pub fn preagg_slack(parts: &[SiftPartDesc], gens: &[u64]) -> u64 {
    let live = |d: &SiftPartDesc| d.nrows.saturating_sub(d.ndead.min(d.nrows));
    let mut mine = 0u64;
    let mut all = 0u64;
    for p in parts {
        let lr = live(p);
        all = all.saturating_add(lr);
        if gens.contains(&p.part_gen) {
            mine = mine.saturating_add(lr);
        }
    }
    SIFT_PAG_BUDGET_SLACK
        .saturating_mul(mine)
        .checked_div(all)
        .unwrap_or(SIFT_PAG_BUDGET_SLACK)
}

/// Output row cap derived from a maintenance memory budget (`sift_compact_output_row_cap`).
#[inline]
pub fn output_row_cap(budget_bytes: usize) -> usize {
    (budget_bytes / 64).max(1024).min(i32::MAX as usize)
}

/// Compacts out zero-row output descriptors and updates `EpochSink` join slots
/// (`sift_compact_drop_dead_outputs`).
pub fn drop_dead_outputs(out: &mut Vec<SiftPartDesc>, from: usize, es: &mut EpochSink) {
    let n = out.len();
    if from >= n {
        return;
    }
    let mut map = vec![0usize; n - from];
    let mut live = from;
    for i in from..n {
        if out[i].nrows == 0 {
            continue;
        }
        map[i - from] = live;
        if live != i {
            out[live] = out[i];
        }
        live += 1;
    }
    out.truncate(live);
    if es.items.len() > 1 {
        for slot in &mut es.items {
            for j in &mut slot.join_slots {
                if *j >= from {
                    *j = map[*j - from];
                }
            }
        }
    }
}

/// Hook for reclaiming out-of-line wide-blob extents owned by dropped rows or dropped columns
/// (`SiftF2HostOps.release_wide_ref` / `wide.c`).
pub trait WideRefReclaimer {
    fn release_wide_ref(&mut self, payload: &[u8], out: &mut Vec<ExtentRange>);
}

/// Visits wide-blob cells (`COLTAG_WIDE_BLOB`) in row `row` of `rb` and collects their extents
/// (`sift_compact_drop_row_wide`).
pub fn drop_row_wide_refs(
    rb: &RowBuf,
    row: usize,
    reclaimer: &mut dyn WideRefReclaimer,
    out: &mut Vec<ExtentRange>,
) {
    for c in 0..rb.ncols() {
        if rb.is_child(c) {
            continue;
        }
        let col = &rb.cols[c];
        if col.has_tags
            && col.has_xpay
            && row < col.tags.len()
            && col.tags[row] == COLTAG_WIDE_BLOB
            && let Some(Some(payload)) = col.xpay.get(row)
        {
            reclaimer.release_wide_ref(payload, out);
        }
    }
}

/// Writes a Format 2.1–2.5 wide column-stream (`SFWP`) compacted part through [`FsmPartAlloc`]
/// (`write_wide_part`), returning the write result and promoting all allocated extents to `Live`.
#[allow(clippy::too_many_arguments)]
pub fn compact_wide_part<H: Host + PartHost, L: BlockLifecycleHooks>(
    fsm: &FsmEngine<'_, H, L>,
    host: &H,
    rel: RelHandle,
    part_id: u32,
    part_gen: u64,
    level: u8,
    ncols: u16,
    nrows: u64,
    ngranules: u32,
    sections: Vec<SecInput>,
    horizons: &FsmHorizons,
    lifecycle: &L,
) -> Result<PartWriteResult, SiftError> {
    let mut alloc = FsmPartAlloc::new(fsm, lifecycle, horizons);
    let mut opts = WideWriteOpts::default();
    opts.part.version = SIFT_PARTHDR_VERSION_2_4;
    opts.part.part_id = part_id;
    opts.part.part_gen = part_gen;
    opts.part.level = u16::from(level);
    opts.part.ncols = ncols;
    opts.part.nrows = nrows;
    opts.part.ngranules = ngranules;
    let res = write_wide_part(host, rel, &mut alloc, &opts, sections)?;
    if let Some(ref proof) = res.commit_proof {
        alloc.promote_all(proof, sift_host::BlockOwnerKind::PartData, part_gen);
    }
    Ok(res)
}
