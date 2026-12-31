use std::path::Path;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::read::{Liveness, SegmentMeta, StoredLiveness};
use sift_bm25::write::{Run, SegmentSpec, TemporaryFile, Workspace, merge_runs};
use sift_host::SiftError;

use crate::store::{ChunkRows, NewPages, NewRows, PageStore};

/// Fields whose lengths are stored. The format of these tables has none.
const FIELDS: usize = 0;
const TEMPORARY_DIR: &str = "/tmp";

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
