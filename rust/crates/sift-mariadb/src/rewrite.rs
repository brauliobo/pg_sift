//! Stored segments read again: into one new segment without the dead documents, or to see which of these they hold.
use sift_bm25::read::{Liveness, Segment, SegmentMeta};
use sift_bm25::segment::masks::{OffsetMask, PageMask};
use sift_bm25::write::{Run, merge_runs};
use sift_host::SiftError;

use crate::bridge::SegmentEntry;
use crate::build::{FIELDS, Recipe, WORK};
use crate::documents::DocId;
use crate::files;
use crate::places::Places;
use crate::store::{SegmentFile, SegmentPages};

/// Takes the dead documents out of what is read, and notes those that were there.
struct Without<'d> {
    dead: Places<'d>,
    dropped: Vec<DocId>,
}

impl<'d> Without<'d> {
    const fn new(dead: &'d [DocId], recipe: &Recipe) -> Self {
        Self { dead: Places { docs: dead, docs_per_page: recipe.docs_per_page }, dropped: Vec::new() }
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
        Ok(self.dead.within(sb, sb).is_empty())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        self.dead.each_in(sb, pages, |doc, page, word, bit| {
            if rows[page][word] & bit != 0 {
                rows[page][word] &= !bit;
                self.dropped.push(doc);
            }
        });
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.dead.docs.len() as u64)
    }
}

/// How many of these documents the segment holds. They ascend.
pub fn held(path: &str, entry: &SegmentEntry, recipe: &Recipe, docs: &[DocId]) -> Result<usize, SiftError> {
    let file = SegmentFile::open(path)?;
    let meta = SegmentMeta::open(&file, entry)?;
    let mut segment = Segment::new(&file, &meta)?;
    let mut without = Without::new(docs, recipe);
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
    let mut without = Without::new(dead, recipe);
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
