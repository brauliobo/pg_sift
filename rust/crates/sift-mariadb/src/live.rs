//! The live segment: the rows of the queue that no drain has taken yet, as segments in memory, so that a query sees them at once.
//!
//! A query asks how many rows wait and the highest number among them. The cached live segment answers when both are what it was
//! made over. When rows were added it grows by a small second segment over the first one, which stays as it is; the small one is
//! made again from its few documents and the new ones, until it outgrows the square root of the first. A row that is not the next
//! one, because its transaction committed late, cannot be told from the rows read: then the whole queue is read again.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::SiftError;

use crate::bridge::Mapped;
use crate::build::Builder;
use crate::documents::{Change, DocId, Key, KeyMap, contains, union};
use crate::index::Index;
use crate::table::{QueueRow, Table, Waiting};

const BUDGET: usize = 64 << 20;
const MAX_DOCUMENTS: usize = 500_000;
/// Documents a small segment may hold, whatever the first one has.
const MIN_SMALL: usize = 64;
/// From this many documents on a segment keeps a map of its keys.
const MIN_KEY_MAP: usize = 64;
const TRIES: usize = 8;
const FIRST_SLOT: u32 = 255;
const SMALL_SLOT: u32 = 254;
/// Generations that the caches of the engine never keep.
const GENERATION: u64 = 0xFFFF << 48;

#[derive(Clone, Debug)]
struct Document {
    doc: DocId,
    key: Key,
    text: Arc<[u8]>,
}

/// Documents in a segment of their own, ascending.
#[derive(Debug, Default)]
struct Part {
    documents: Vec<Document>,
    by_key: Option<KeyMap<DocId>>,
    segment: Option<Arc<Mapped>>,
}

#[derive(Debug)]
pub struct Live {
    epoch: u64,
    /// The rows of the queue it was made over: those after this one, up to the last one, and how many.
    after: i64,
    waiting: Waiting,
    first: Arc<Part>,
    small: Option<Part>,
    /// The documents that rows of the queue retire, in the segments of the index and in `first`.
    dead: Vec<DocId>,
}

impl Part {
    fn new(index: &Index, documents: Vec<Document>, slot: u32) -> Result<Self, SiftError> {
        static MADE: AtomicU64 = AtomicU64::new(0);
        if documents.is_empty() {
            return Ok(Self::default());
        }
        let mut builder = Builder::new(&index.recipe, BUDGET)?;
        documents.iter().try_for_each(|document| builder.add(document.doc, &document.text))?;
        let generation = GENERATION | (MADE.fetch_add(1, Ordering::Relaxed) + 1);
        let segment = Some(Arc::new(builder.into_memory(generation, slot)?));
        let by_key = (documents.len() >= MIN_KEY_MAP).then(|| documents.iter().map(|d| (d.key, d.doc)).collect());
        Ok(Self { documents, by_key, segment })
    }

    fn find(&self, doc: DocId) -> Option<&Document> {
        self.documents.binary_search_by_key(&doc, |d| d.doc).ok().map(|i| &self.documents[i])
    }

    fn document_of(&self, key: Key) -> Option<DocId> {
        match &self.by_key {
            Some(map) => map.get(&key).copied(),
            None => self.documents.iter().find(|d| d.key == key).map(|d| d.doc),
        }
    }
}

impl Live {
    fn parts(&self) -> impl Iterator<Item = &Part> {
        core::iter::once(&*self.first).chain(&self.small)
    }

    pub fn is_over(&self, after: i64, epoch: u64) -> bool {
        self.after == after && self.epoch == epoch
    }

    pub fn segments(&self) -> impl Iterator<Item = &Arc<Mapped>> {
        self.parts().filter_map(|part| part.segment.as_ref())
    }

    pub fn dead(&self) -> &[DocId] {
        &self.dead
    }

    pub fn len(&self) -> usize {
        self.parts().map(|part| part.documents.len()).sum()
    }

    /// Key and document of everything in it, dead ones included.
    pub fn documents(&self) -> impl Iterator<Item = (Key, DocId)> {
        self.parts().flat_map(|part| &part.documents).map(|d| (d.key, d.doc))
    }

    fn find(&self, doc: DocId) -> Option<&Document> {
        self.parts().find_map(|part| part.find(doc))
    }

    fn found(&self, doc: DocId) -> Result<&Document, SiftError> {
        self.find(doc).ok_or_else(|| SiftError::invariant(format!("sift: document {doc} is not in the live segment")))
    }

    pub fn key(&self, doc: DocId) -> Result<Key, SiftError> {
        self.found(doc).map(|d| d.key)
    }

    pub fn text(&self, doc: DocId) -> Result<&[u8], SiftError> {
        self.found(doc).map(|d| &*d.text)
    }

    pub fn live_document(&self, key: Key) -> Option<DocId> {
        let doc = self.small.as_ref().and_then(|small| small.document_of(key));
        doc.or_else(|| self.first.document_of(key)).filter(|&doc| !contains(&self.dead, doc))
    }
}

/// The live segment for the queue as it is now; `None` when the queue holds nothing that the segments lack.
pub fn current(index: &Index, table: &mut dyn Table) -> Result<Option<Arc<Live>>, SiftError> {
    for _ in 0..TRIES {
        let (after, epoch) = {
            let state = index.read()?;
            (state.manifest.drained, state.epoch)
        };
        let waiting = table.waiting(after)?;
        if waiting.rows == 0 {
            return Ok(None);
        }
        let known = index.live().clone().filter(|live| live.is_over(after, epoch));
        if let Some(live) = known.as_ref().filter(|live| live.waiting == waiting) {
            return Ok(Some(Arc::clone(live)));
        }
        let made = match extended(index, table, known.as_deref(), waiting)? {
            Made::No => rebuilt(index, table, known.as_deref(), after, epoch)?,
            made => made,
        };
        match made {
            Made::Moved => {}
            Made::No => return Ok(None),
            Made::Yes(live) => {
                let live = Arc::new(live);
                *index.live() = Some(Arc::clone(&live));
                return Ok(Some(live));
            }
        }
    }
    Err(SiftError::invalid(format!("sift: index \"{}\" kept changing while the query read its queue", index.name)))
}

enum Made {
    Yes(Live),
    No,
    /// A drain or a rebuild published meanwhile: look at the queue again.
    Moved,
}

/// `known` with the rows after it in a small segment, when the queue is exactly its rows and those, and the small one stays small.
fn extended(index: &Index, table: &mut dyn Table, known: Option<&Live>, waiting: Waiting) -> Result<Made, SiftError> {
    let grown = |live: &&Live| live.waiting.last < waiting.last && live.waiting.rows < waiting.rows;
    let Some(known) = known.filter(grown) else {
        return Ok(Made::No);
    };
    let rows = table.queue(known.waiting.last)?;
    let inserts = rows.iter().filter(|row| row.change == Change::Insert).count();
    let small = known.small.as_ref().map_or(0, |small| small.documents.len());
    let limit = MIN_SMALL.max(known.first.documents.len().isqrt());
    let fits = !known.first.documents.is_empty() && small + inserts <= limit;
    if !fits || rows.is_empty() || rows.len() != waiting.rows - known.waiting.rows {
        return Ok(Made::No);
    }
    let waiting = Waiting { rows: known.waiting.rows + rows.len(), last: rows[rows.len() - 1].seq };
    make(index, table, &rows, Some(known), Base { after: known.after, epoch: known.epoch, waiting, small: true })
}

fn rebuilt(
    index: &Index,
    table: &mut dyn Table,
    known: Option<&Live>,
    after: i64,
    epoch: u64,
) -> Result<Made, SiftError> {
    let rows = table.queue(after)?;
    let Some(last) = rows.last() else {
        return Ok(Made::No);
    };
    let waiting = Waiting { rows: rows.len(), last: last.seq };
    make(index, table, &rows, known, Base { after, epoch, waiting, small: false })
}

struct Base {
    after: i64,
    epoch: u64,
    waiting: Waiting,
    small: bool,
}

/// Makes a live segment from rows of the queue. Texts that `known` has are not read again.
fn make(
    index: &Index,
    table: &mut dyn Table,
    rows: &[QueueRow],
    known: Option<&Live>,
    base: Base,
) -> Result<Made, SiftError> {
    // the last row of a key says what it is now
    let last: BTreeMap<Key, &QueueRow> = rows.iter().map(|row| (row.key, row)).collect();
    let doc_base = index.read()?.manifest.doc_base;
    let mut documents = Vec::new();
    let mut asked = Vec::new();
    for row in last.values().filter(|row| row.change == Change::Insert) {
        let doc = row.seq + doc_base;
        match known.and_then(|live| live.find(doc)) {
            Some(document) => documents.push(document.clone()),
            None => asked.push((doc, row.key)),
        }
    }
    if asked.len() > MAX_DOCUMENTS {
        let count = asked.len();
        return Err(SiftError::invalid(format!("sift: {count} rows are waiting in the queue: run sift_sync")));
    }
    let keys: Vec<_> = asked.iter().map(|&(_, key)| key).collect();
    let texts = if keys.is_empty() { Vec::new() } else { table.texts(&keys)? };
    let read = asked.iter().zip(texts);
    documents.extend(read.filter_map(|(&(doc, key), text)| Some(Document { doc, key, text: text?.into() })));

    let grown = known.filter(|_| base.small);
    let mut retired: Vec<DocId> = {
        let state = index.read()?;
        if state.manifest.drained != base.after || state.epoch != base.epoch {
            return Ok(Made::Moved);
        }
        last.keys().filter_map(|&key| state.documents.live_document(key)).collect()
    };
    retired.extend(last.keys().filter_map(|&key| grown?.live_document(key)));
    retired.sort_unstable();
    let dead = union(&retired, grown.map_or(&[], |live| live.dead()));
    let small = grown.and_then(|live| live.small.as_ref());
    documents.extend(small.into_iter().flat_map(|part| &part.documents).filter(|d| !contains(&dead, d.doc)).cloned());
    documents.sort_unstable_by_key(|d| d.doc);

    let (first, small) = match grown {
        Some(live) => (Arc::clone(&live.first), Some(Part::new(index, documents, SMALL_SLOT)?)),
        None => (Arc::new(Part::new(index, documents, FIRST_SLOT)?), None),
    };
    Ok(Made::Yes(Live { epoch: base.epoch, after: base.after, waiting: base.waiting, first, small, dead }))
}
