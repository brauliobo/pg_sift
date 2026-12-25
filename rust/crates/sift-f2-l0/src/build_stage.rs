//! Staged bulk builder (`src/col/f2/build/{stage*.c,stream_*.c,validate.c}`):
//!
//! Splits input rows into bounded sorted runs per partition, collects Pass-1 summaries,
//! performs K-way `LoserTree` merge into sorted `GRN2` granules (`EmittedPart`), optionally
//! builds `UniqFilter` (`UFLT`) + `DelVec` (`DV20`), and runs builder validation checks.

use std::collections::BTreeMap;

use sift_granule::{CompressTier, GRANULE_ROWS, GranuleDesc, GranuleView};
use sift_host::{Host, SiftError};

use crate::build_loser::{LoserTree, RowBufCursor};
use crate::build_p1::{BuildSharedCodecs, P1WorkerSummary, merge_p1_summaries};
use crate::cluster::{ClusterGate, cluster_rows_gated};
use crate::delvec::{DelVec, DvMark};
use crate::rowbuf::{Cell, PartSpec, RowBuf};
use crate::uniq::{UniqFilter, UniqKey};
use crate::wire::{INVALID_SUBXID, KeyBound, XidOracle};

/// Deferred delete attached to a row inside a staged run (`SiftF2StageDel`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BuildStageDel {
    pub row_idx: u32,
    pub xmax: u32,
    pub cmax: u32,
}

/// One sorted in-memory run produced during Phase 1 scan (`SiftF2StageSlice`).
#[derive(Clone, Debug)]
pub struct BuildStageRun {
    pub part_id: u32,
    pub rb: RowBuf,
    pub dels: Vec<BuildStageDel>,
}

/// Validated part emitted by Phase 2 K-way merge.
#[derive(Clone, Debug)]
pub struct EmittedPart {
    pub part_id: u32,
    pub part_gen: u64,
    pub key_lo: KeyBound,
    pub key_hi: KeyBound,
    pub tid_min: u64,
    pub tid_max: u64,
    pub nrows: u64,
    pub granules: Vec<(Vec<u8>, GranuleDesc)>,
    pub delvec: Option<DelVec>,
    pub uniq_filter: Option<UniqFilter>,
}

/// Staged bulk builder orchestrating Phase 1 (sorted runs + `P1WorkerSummary`)
/// and Phase 2 (K-way `LoserTree` merge -> `EmittedPart` + validation).
#[derive(Debug)]
pub struct BulkStageBuilder {
    pub spec: PartSpec,
    pub run_max_rows: usize,
    pub tier: CompressTier,
    pub unique_cols: Option<Vec<usize>>,
    runs_by_part: BTreeMap<u32, Vec<BuildStageRun>>,
    active_by_part: BTreeMap<u32, (RowBuf, Vec<BuildStageDel>)>,
    pub summary: P1WorkerSummary,
}

impl BulkStageBuilder {
    pub fn new(spec: PartSpec, run_max_rows: usize, tier: CompressTier) -> Self {
        let summary = P1WorkerSummary::new(&spec, 0x51F7_B01D);
        Self {
            spec,
            run_max_rows: run_max_rows.max(1),
            tier,
            unique_cols: None,
            runs_by_part: BTreeMap::new(),
            active_by_part: BTreeMap::new(),
            summary,
        }
    }

    pub fn with_unique_cols(mut self, cols: Vec<usize>) -> Self {
        self.unique_cols = Some(cols);
        self
    }

    /// Ingests one row into partition `part_id`, flushing a sorted run once `run_max_rows`
    /// is reached.
    pub fn add_row(
        &mut self,
        part_id: u32,
        tid: u64,
        xmin: u32,
        cmin: u32,
        cells: &[Cell],
        del: Option<(u32, u32)>,
    ) -> Result<(), SiftError> {
        let key = self.spec.row_key(cells, tid);
        let entry = self
            .active_by_part
            .entry(part_id)
            .or_insert_with(|| (RowBuf::new(&self.spec), Vec::new()));
        let row_idx = entry.0.len() as u32;
        entry
            .0
            .add_row(tid, xmin, cmin, INVALID_SUBXID, key, cells, None)?;
        if let Some((xmax, cmax)) = del {
            entry.1.push(BuildStageDel {
                row_idx,
                xmax,
                cmax,
            });
        }
        if entry.0.len() >= self.run_max_rows {
            self.seal_part_run(part_id);
        }
        Ok(())
    }

    fn seal_part_run(&mut self, part_id: u32) {
        let Some((mut rb, mut dels)) = self.active_by_part.remove(&part_id) else {
            return;
        };
        if rb.is_empty() {
            return;
        }
        self.summary.observe_rowbuf(&rb);
        let perm = rb.sort_perm(&self.spec);
        // Remap `BuildStageDel.row_idx` through the inverse permutation before permuting `rb`.
        if !dels.is_empty() {
            let mut inv = vec![0u32; rb.len()];
            for (new_pos, &old_pos) in perm.iter().enumerate() {
                inv[old_pos] = new_pos as u32;
            }
            for d in &mut dels {
                d.row_idx = inv[d.row_idx as usize];
            }
            dels.sort_by_key(|d| d.row_idx);
        }
        rb.permute(&perm);
        self.runs_by_part
            .entry(part_id)
            .or_default()
            .push(BuildStageRun { part_id, rb, dels });
    }

    /// Seals all remaining active buffers and returns the merged `BuildSharedCodecs`.
    pub fn finish_phase1(&mut self) -> BuildSharedCodecs {
        let part_ids: Vec<u32> = self.active_by_part.keys().copied().collect();
        for pid in part_ids {
            self.seal_part_run(pid);
        }
        merge_p1_summaries(&self.spec, core::slice::from_ref(&self.summary))
    }

    /// Runs Phase 2 K-way `LoserTree` merge across every partition's runs and emits
    /// validated `EmittedPart`s.
    pub fn emit_parts<H: Host, O: XidOracle + ?Sized>(
        &mut self,
        base_part_gen: u64,
        host: &H,
        oracle: &O,
    ) -> Result<Vec<EmittedPart>, SiftError> {
        let _codecs = self.finish_phase1();
        let mut out = Vec::new();
        let mut gen_seq = base_part_gen.max(1);

        for (&part_id, runs) in &self.runs_by_part {
            if runs.is_empty() {
                continue;
            }
            let part = emit_one_partition(
                part_id,
                gen_seq,
                &self.spec,
                runs,
                self.tier,
                self.unique_cols.as_deref(),
                host,
                oracle,
            )?;
            validate_emitted_part(&part, &self.spec, host)?;
            out.push(part);
            gen_seq += 1;
        }
        Ok(out)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_one_partition<H: Host, O: XidOracle + ?Sized>(
    part_id: u32,
    part_gen: u64,
    spec: &PartSpec,
    runs: &[BuildStageRun],
    tier: CompressTier,
    unique_cols: Option<&[usize]>,
    host: &H,
    oracle: &O,
) -> Result<EmittedPart, SiftError> {
    let cursors: Vec<RowBufCursor<'_>> = runs
        .iter()
        .map(|r| RowBufCursor::new(&r.rb, spec))
        .collect();
    let mut del_pos = vec![0usize; runs.len()];
    let mut tree = LoserTree::new(cursors);

    let mut gran_buf = RowBuf::new(spec);
    let mut gran_dels: Vec<(u16, u32, u32)> = Vec::new();
    let mut granules: Vec<(Vec<u8>, GranuleDesc)> = Vec::new();
    let mut all_marks: Vec<DvMark> = Vec::new();
    let mut granule_rows: Vec<u16> = Vec::new();
    let mut uniq_fps: Vec<u64> = Vec::new();
    let mut prev_uniq_key: Option<Vec<Cell>> = None;

    let mut key_lo = KeyBound::ZERO;
    let mut key_hi = KeyBound::ZERO;
    let mut has_key = false;
    let mut tid_min = u64::MAX;
    let mut tid_max = 0u64;
    let mut total_rows = 0u64;
    let mut gate = ClusterGate::default();

    while let Some((run_idx, cur)) = tree.winner() {
        let r = cur.pos;
        let src = &runs[run_idx].rb;
        let tid = src.tid[r];
        let key = src.keys[r];

        if !has_key {
            key_lo = key;
            key_hi = key;
            has_key = true;
        } else {
            if key < key_lo {
                key_lo = key;
            }
            if key > key_hi {
                key_hi = key;
            }
        }
        tid_min = tid_min.min(tid);
        tid_max = tid_max.max(tid);

        // Check if this row carries a staged delete in `runs[run_idx].dels`.
        let rdels = &runs[run_idx].dels;
        while del_pos[run_idx] < rdels.len() && (rdels[del_pos[run_idx]].row_idx as usize) < r {
            del_pos[run_idx] += 1;
        }
        let row_del =
            if del_pos[run_idx] < rdels.len() && (rdels[del_pos[run_idx]].row_idx as usize) == r {
                let d = rdels[del_pos[run_idx]];
                del_pos[run_idx] += 1;
                Some((d.xmax, d.cmax))
            } else {
                None
            };

        if let Some(ucols) = unique_cols
            && row_del.is_none()
        {
            let kcells: Vec<Cell> = ucols.iter().map(|&c| src.cell(c, r)).collect();
            let uk = UniqKey::from_cells(
                0,
                &kcells,
                &ucols.iter().map(|&c| spec.kinds[c]).collect::<Vec<_>>(),
            );
            if !uk.has_null {
                if let Some(prev) = &prev_uniq_key
                    && prev == &kcells
                {
                    return Err(SiftError::InvalidParam {
                        msg: "duplicate key value violates unique constraint during bulk build"
                            .to_owned(),
                    });
                }
                uniq_fps.push(uk.fp64);
                prev_uniq_key = Some(kcells);
            }
        }

        let local_row = gran_buf.len() as u16;
        gran_buf.copy_row_from(src, r, src.xmin[r], src.cmin[r], INVALID_SUBXID)?;
        if let Some((xmax, cmax)) = row_del {
            gran_dels.push((local_row, xmax, cmax));
        }
        total_rows += 1;
        let _ = tree.advance();

        if gran_buf.len() >= GRANULE_ROWS {
            flush_granule(
                &mut gran_buf,
                &mut gran_dels,
                spec,
                tier,
                &mut gate,
                &mut granules,
                &mut all_marks,
                &mut granule_rows,
                host,
            )?;
        }
    }

    if !gran_buf.is_empty() {
        flush_granule(
            &mut gran_buf,
            &mut gran_dels,
            spec,
            tier,
            &mut gate,
            &mut granules,
            &mut all_marks,
            &mut granule_rows,
            host,
        )?;
    }

    let delvec = if all_marks.is_empty() {
        None
    } else {
        let base = DelVec::new(part_gen, 1, granules.len() as u32);
        Some(base.merge_marks(&all_marks, 1, &granule_rows, oracle)?)
    };

    let uniq_filter = unique_cols.map(|_| {
        let mut f = UniqFilter::new(uniq_fps.len() as u32);
        for fp in &uniq_fps {
            f.insert_fp(*fp);
        }
        f
    });

    Ok(EmittedPart {
        part_id,
        part_gen,
        key_lo,
        key_hi,
        tid_min,
        tid_max,
        nrows: total_rows,
        granules,
        delvec,
        uniq_filter,
    })
}

#[allow(clippy::too_many_arguments)]
fn flush_granule<H: Host>(
    gran_buf: &mut RowBuf,
    gran_dels: &mut Vec<(u16, u32, u32)>,
    spec: &PartSpec,
    tier: CompressTier,
    gate: &mut ClusterGate,
    granules: &mut Vec<(Vec<u8>, GranuleDesc)>,
    all_marks: &mut Vec<DvMark>,
    granule_rows: &mut Vec<u16>,
    host: &H,
) -> Result<(), SiftError> {
    // Only cluster when there are no per-row delete indices to preserve.
    if gran_dels.is_empty() {
        let _ = cluster_rows_gated(gran_buf, spec, tier, gate);
    }
    let gid = granules.len() as u32;
    let nrows = gran_buf.len();
    let (bytes, desc) = gran_buf.encode_granule_slice(spec, 0, nrows, tier, host)?;
    for &(row, xmax, cmax) in gran_dels.iter() {
        all_marks.push(DvMark {
            granule: gid,
            row,
            xmax,
            cmax,
        });
    }
    granule_rows.push(nrows as u16);
    granules.push((bytes, desc));
    *gran_buf = RowBuf::new(spec);
    gran_dels.clear();
    Ok(())
}

/// Validates an emitted part (`src/col/f2/build/validate.c`): verifies every `GRN2` granule
/// header, row count sum, TID bounds, and non-decreasing key order across granule boundaries.
pub fn validate_emitted_part<H: Host>(
    part: &EmittedPart,
    spec: &PartSpec,
    host: &H,
) -> Result<(), SiftError> {
    let mut sum_rows = 0u64;
    let mut prev_last_key: Option<KeyBound> = None;

    for (gid, (bytes, desc)) in part.granules.iter().enumerate() {
        let view = GranuleView::open(bytes, Some(desc), None)?;
        if view.nrows() != usize::from(desc.nrows) || view.nrows() == 0 {
            return Err(SiftError::CorruptData {
                msg: format!("build validate: granule {gid} row count mismatch"),
                detail: String::new(),
            });
        }
        let tids = view.decode_tids(host)?;
        if tids.len() != usize::from(desc.nrows) {
            return Err(SiftError::CorruptData {
                msg: format!("build validate: granule {gid} TID length mismatch"),
                detail: String::new(),
            });
        }
        for &t in &tids {
            if t < part.tid_min || t > part.tid_max {
                return Err(SiftError::CorruptData {
                    msg: format!("build validate: granule {gid} TID outside part envelope"),
                    detail: String::new(),
                });
            }
        }
        if !spec.sort_cols.is_empty() {
            let mut rb = RowBuf::new(spec);
            rb.append_from_granule(&view, spec, 0, 0, 0, view.nrows(), None, host)?;
            if let Some(prev) = prev_last_key
                && rb.keys[0] < prev
            {
                return Err(SiftError::CorruptData {
                    msg: format!("build validate: granule {gid} key order regression"),
                    detail: String::new(),
                });
            }
            for r in 1..rb.len() {
                if rb.cmp_rows(spec, r - 1, r) == core::cmp::Ordering::Greater {
                    return Err(SiftError::CorruptData {
                        msg: format!("build validate: granule {gid} unsorted row {r}"),
                        detail: String::new(),
                    });
                }
            }
            prev_last_key = rb.keys.last().copied();
        }
        sum_rows += u64::from(desc.nrows);
    }

    if sum_rows != part.nrows {
        return Err(SiftError::CorruptData {
            msg: format!(
                "build validate: granule row sum {sum_rows} != part.nrows {}",
                part.nrows
            ),
            detail: String::new(),
        });
    }
    Ok(())
}
