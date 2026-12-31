use core::cell::RefCell;
use core::ffi::{CStr, c_int};
use std::rc::Rc;

use sift_bm25::read::{Segment, SegmentMeta, StoredLiveness};
use sift_host::SiftError;

use crate::facets::{FacetSegment, Facets, facets};
use crate::store::PageStore;
use crate::sys::engine::{FacetCall, Tables};
use crate::sys::{Arguments, Cell, ChunkBlobs, Connection, RowSet, TableFunction};

/// Pages of the last facet table that stay in memory between calls.
const CACHE_BYTES: usize = 8 << 20;

/// `sift_facets(table, facet, query[, lim[, nulls]])`: the matches of a query for each value of a keyword table.
#[derive(Clone, Debug)]
pub(crate) struct FacetTable {
    connection: Connection<'static>,
    tables: Tables,
    pages: Rc<RefCell<Option<KeptPages>>>,
}

/// The pages of a facet table, as long as it has this content.
#[derive(Debug)]
struct KeptPages {
    schema: String,
    table: String,
    content: [u64; 2],
    store: PageStore<ChunkBlobs<'static>>,
}

impl FacetTable {
    pub(crate) fn new(connection: Connection<'static>, tables: Tables) -> Self {
        Self { connection, tables, pages: Rc::default() }
    }

    fn count(&self, call: &FacetCall, limit: Option<usize>, every: bool) -> Result<Facets, SiftError> {
        let kept = self.pages.take().filter(|kept| kept.belongs_to(call));
        let kept = kept.map_or_else(|| KeptPages::new(self.connection, call), Ok)?;
        let found = Self::count_in(&kept.store, call, limit, every)?;
        kept.store.release();
        self.pages.replace(Some(kept));
        Ok(found)
    }

    fn count_in(
        store: &PageStore<ChunkBlobs<'_>>,
        call: &FacetCall,
        limit: Option<usize>,
        every: bool,
    ) -> Result<Facets, SiftError> {
        let FacetCall { segments, matches, budget, .. } = call;
        let metas = segments.iter().map(|entry| SegmentMeta::open(store, entry)).collect::<Result<Vec<_>, _>>()?;
        let mut opened = Vec::with_capacity(metas.len());
        for (meta, entry) in metas.iter().zip(segments) {
            opened.push(FacetSegment::new(Segment::new(store, meta)?, StoredLiveness::new(store, meta, entry)?));
        }
        facets(matches, &mut opened, limit, every, *budget)
    }
}

impl KeptPages {
    fn new(connection: Connection<'static>, call: &FacetCall) -> Result<Self, SiftError> {
        let (schema, table) = (call.schema.clone(), call.table.clone());
        let store = PageStore::new(ChunkBlobs::new(connection, &schema, &table)?, call.chunk_bytes, CACHE_BYTES);
        store.set_blocks(call.blocks);
        Ok(Self { schema, table, content: call.content, store })
    }

    fn belongs_to(&self, call: &FacetCall) -> bool {
        (&self.schema, &self.table, self.content) == (&call.schema, &call.table, call.content)
    }
}

/// The values with their number of matches. `None` stands for the matches without a value.
pub(crate) struct FacetRows(Vec<(Option<Vec<u8>>, u64)>);

impl RowSet for FacetRows {
    fn count(&self) -> usize {
        self.0.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cell<'_> {
        match (&self.0[row], column) {
            ((Some(value), _), 0) => Cell::Text(value),
            ((_, count), 1) => Cell::Integer(*count as i64),
            _ => Cell::Null,
        }
    }
}

impl TableFunction for FacetTable {
    const NAME: &'static CStr = c"sift_facets";
    const COLUMNS: &'static CStr =
        c"CREATE TABLE x(value, n, \"table\" HIDDEN, facet HIDDEN, q HIDDEN, lim HIDDEN, nulls HIDDEN)";
    const FIRST_ARGUMENT: c_int = 2;
    const REQUIRED: u32 = 3;
    type Rows = FacetRows;

    fn rows(&self, arguments: &Arguments<'_>) -> Result<FacetRows, String> {
        let call = self.tables.facet_call(self.connection, arguments.text(0), arguments.text(1), arguments.text(2));
        let call = call.map_err(|error| error.to_string())?;
        let limit = arguments.integer(3).and_then(|limit| usize::try_from(limit).ok());
        let with_nulls = arguments.integer(4).is_some_and(|nulls| nulls != 0);
        let found = self.count(&call, limit, with_nulls).map_err(|error| error.to_string())?;
        let without_value = call.matches.total() - found.counted;
        let mut rows = found.values.into_iter().map(|(value, count)| (Some(value), count)).collect::<Vec<_>>();
        if with_nulls && without_value > 0 {
            rows.push((None, without_value));
        }
        Ok(FacetRows(rows))
    }
}
