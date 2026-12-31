//! Stored segments read again: into one new segment without the dead documents, or to see which of these they hold.
use sift_bm25::read::{Liveness, Segment, SegmentMeta};
use sift_bm25::segment::masks::{OffsetMask, PageMask, has_page, pages_before};
use sift_bm25::write::{Run, merge_runs};
use sift_host::SiftError;

use crate::bridge::SegmentEntry;
use crate::build::{FIELDS, Recipe, WORK};
use crate::documents::DocId;
use crate::files;
use crate::store::{SegmentFile, SegmentPages};

const PAGES_PER_SUPERBLOCK: u64 = 256;

/// Takes the dead documents out of what is read, and notes those that were there.
struct Without<'d> {
    dead: &'d [DocId],
    docs_per_page: u64,
    dropped: Vec<DocId>,
}

impl Without<'_> {
    fn of_superblock(&self, sb: u32) -> &[DocId] {
        let docs = PAGES_PER_SUPERBLOCK * self.docs_per_page;
        let before = |end: u64| self.dead.partition_point(|doc| doc.cast_unsigned() < end * docs);
        &self.dead[before(sb.into())..before(u64::from(sb) + 1)]
    }

    /// The dead documents that were there, ascending, each once however often the segment was read.
    fn into_dropped(mut self) -> Vec<DocId> {
        self.dropped.sort_unstable();
        self.dropped.dedup();
        self.dropped
    }
}

impl Liveness for Without<'_> {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.of_superblock(sb).is_empty())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        let mut found = Vec::new();
        for &doc in self.of_superblock(sb) {
            let (page, offset) = (doc.cast_unsigned() / self.docs_per_page, doc.cast_unsigned() % self.docs_per_page);
            let page = (page % PAGES_PER_SUPERBLOCK) as usize;
            if !has_page(pages, page) {
                continue;
            }
            let (word, bit) = (offset as usize / 64, 1 << (offset % 64));
            let word = &mut rows[pages_before(pages, page)][word];
            if *word & bit != 0 {
                *word &= !bit;
                found.push(doc);
            }
        }
        self.dropped.extend(found);
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.dead.len() as u64)
    }
}

/// How many of these documents the segment holds. They ascend.
pub fn held(path: &str, entry: &SegmentEntry, recipe: &Recipe, docs: &[DocId]) -> Result<usize, SiftError> {
    let file = SegmentFile::open(path)?;
    let meta = SegmentMeta::open(&file, entry)?;
    let mut segment = Segment::new(&file, &meta)?;
    let mut without = Without { dead: docs, docs_per_page: recipe.docs_per_page.into(), dropped: Vec::new() };
    let mut from = 0;
    while let Some(stored) = segment.docs_from(from)? {
        let (sb, mut rows) = (stored.sb, stored.rows().to_vec());
        without.retain(sb, stored.pages(), &mut rows)?;
        from = sb + 1;
    }
    Ok(without.into_dropped().len())
}

#[derive(Debug)]
pub struct Merged {
    /// `None` when no document is left.
    pub entry: Option<SegmentEntry>,
    /// The dead documents the sources still held, ascending.
    pub dropped: Vec<DocId>,
}

/// Writes the sources, each a file and its entry, without the dead documents to the file `to`, synced.
pub fn merge(
    sources: &[(String, SegmentEntry)],
    dead: &[DocId],
    recipe: &Recipe,
    generation: u64,
    slot: u32,
    to: &str,
) -> Result<Merged, SiftError> {
    let mut without = Without { dead, docs_per_page: recipe.docs_per_page.into(), dropped: Vec::new() };
    let mut runs = Vec::new();
    for (path, entry) in sources {
        let file = SegmentFile::open(path)?;
        let meta = SegmentMeta::open(&file, entry)?;
        runs.extend(Run::from_segment(&file, &meta, FIELDS, &mut without, &WORK)?);
    }
    let dropped = without.into_dropped();
    if runs.is_empty() {
        return Ok(Merged { entry: None, dropped });
    }
    let written = SegmentPages::in_file(to.to_owned(), slot).and_then(|pages| {
        let (entry, pages) = merge_runs(runs, pages, recipe.spec(generation), &WORK)?;
        pages.finish().map(|_| entry)
    });
    Ok(Merged { entry: Some(written.inspect_err(|_| files::remove(to))?), dropped })
}
