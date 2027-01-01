use std::path::Path;

use sift_abi::engine::CSiftSegEntry;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::abi_consts::SIFT_SEG_DIRTY;
use sift_bm25::merge_policy::{MergePlanSeg, pick_merge_plan};
use sift_bm25::read::{Liveness, SegmentMeta, StoredLiveness};
use sift_bm25::write::{Run, SegmentSpec, TemporaryFile, Workspace, merge_runs};
use sift_host::SiftError;

use crate::store::{ChunkRows, NewPages, NewRows, PageStore};

/// Fields whose lengths are stored. The format of these tables has none.
const FIELDS: usize = 0;
const TEMPORARY_DIR: &str = "/tmp";
/// Segments below this size are one tier.
const TIER_BASE: u64 = 1024 * 1024;
/// A lone dirty segment with at least this percent of dead documents is rewritten.
const DEAD_PCT: u64 = 25;

#[derive(Copy, Clone, Debug)]
pub(crate) struct Work {
    pub(crate) budget: usize,
}

impl Workspace for Work {
    type Spool = TemporaryFile;

    fn budget(&self) -> usize {
        self.budget
    }

    fn spool(&self, memory: usize) -> Result<TemporaryFile, SiftError> {
        Ok(TemporaryFile::new(Path::new(TEMPORARY_DIR), memory))
    }

    fn check(&self) -> Result<(), SiftError> {
        Ok(())
    }
}

/// A segment that was written, and how many blocks the table has with it.
#[derive(Copy, Clone, Debug)]
pub struct Written {
    pub entry: CSiftSegEntry,
    pub blocks: u32,
}

/// Writes the live documents of `segments` as one segment behind the `blocks` of the table. `None` when no document lives.
pub fn merge<R: ChunkRows, W: NewRows>(
    store: &PageStore<R>,
    segments: &[CSiftSegEntry],
    spec: SegmentSpec,
    rows: W,
    row_bytes: usize,
    blocks: u32,
    budget: usize,
) -> Result<Option<Written>, SiftError> {
    let work = Work { budget };
    let mut runs = Vec::with_capacity(segments.len());
    for entry in segments {
        let meta = SegmentMeta::open(store, entry)?;
        let mut live = StoredLiveness::new(store, &meta, entry)?;
        if live.dead_docs()? == entry.ndocs {
            continue;
        }
        runs.extend(Run::from_segment(store, &meta, FIELDS, &mut live, &work)?);
    }
    store.release();
    if runs.is_empty() {
        return Ok(None);
    }
    let pages = NewPages::new(rows, row_bytes, blocks)?;
    let first = pages.first();
    let (entry, pages) = merge_runs(runs, pages, spec, &work)?;
    Ok(Some(Written { entry: CSiftSegEntry { reserved: first, ..entry }, blocks: pages.finish()? }))
}

/// Picks segments to merge by the tiered policy, or a lone dirty segment with at least `DEAD_PCT`% dead documents.
pub fn pick<S: sift_page::PageSource + Clone>(
    store: S,
    segments: &[CSiftSegEntry],
    force: bool,
    fanin: i32,
) -> Result<Vec<u64>, SiftError> {
    let mut immut: Vec<&CSiftSegEntry> = segments.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).collect();
    immut.sort_by_key(|e| e.bytes);
    let ordered: Vec<MergePlanSeg> = immut
        .iter()
        .map(|e| MergePlanSeg { bytes: e.bytes, ndocs: e.ndocs, dirty: e.flags & SIFT_SEG_DIRTY != 0 })
        .collect();
    let (first, picked) =
        pick_merge_plan(&ordered, ordered.len(), ordered.len() as i32, TIER_BASE, fanin, 0, u64::MAX, false, force);
    if picked >= 0 {
        return Ok(immut[first..first + picked as usize].iter().map(|e| e.generation).collect());
    }
    let mut found = Vec::new();
    for e in immut {
        if e.flags & SIFT_SEG_DIRTY == 0 {
            continue;
        }
        let meta = SegmentMeta::open(store.clone(), e)?;
        let dead = StoredLiveness::new(store.clone(), &meta, e)?.dead_docs()?;
        let live = e.ndocs.saturating_sub(dead);
        if live * 100 <= e.ndocs * (100 - DEAD_PCT) {
            found.push(e.generation);
            break;
        }
    }
    Ok(found)
}
