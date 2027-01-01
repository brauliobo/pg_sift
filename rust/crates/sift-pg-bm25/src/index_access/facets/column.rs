use super::Request;
use super::counts::Sums;
use super::relations::Relations;
use super::search::{IndexState, PageRows, ValueAnalyzer};
use super::stats::{self, Stat};
use crate::bm25::{
    FacetBatch, FacetStore, FacetVisit, sift_facet_column_of_index, sift_facet_column_of_table, sift_facet_scan_column,
};
use crate::consts::LIMIT_FACET_CHUNK_SBS;
use crate::guard::opt_slice;
use crate::index_access::block_sb;
use crate::index_access::child_context;
use crate::index_access::host::system::bm25a_format_version;
use crate::index_access::safe_requests::{count_visit, indexes_of, limit};
use crate::index_access::visible_rows::VisibleRows;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_host::SiftError;
use sift_pg_base::abi::engine::{SIFT_TBR_COMPACT, SiftTidBridge};
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::{IndexRel, LockMode, McxtOps, McxtRef, OpenRel, PgError, guard};
use sift_pg_base::sys::pg::{self, AttrNumber, RelationData};
use sift_pg_core::sys::root::tidbridge::{BridgeBuilder, sift_tidbridge_bytes, sift_tidbridge_create};
use sift_pg_core::sys::root::tidbridge_probe::{sift_tidbridge_finalize, sift_tidbridge_probe_vec};
use std::collections::HashMap;

const VISIT_FLUSH_COUNTS: c_int = 8;
/// What a value costs in the table of the counts, at most.
const COUNTED_VALUE_BYTES: usize = 272;

/// The stored column that holds the values of a keyword index.
struct FacetColumn<'a> {
    table: &'a HostRel,
    /// The index that has the column, unless the table stores it.
    index: Option<OpenRel<IndexRel>>,
    store: FacetStore,
    context: PhantomData<McxtRef<'a>>,
}

/// The rows of the matches, which a scan of the column looks up.
struct Matches<'a> {
    rows: NonNull<SiftTidBridge>,
    context: PhantomData<McxtRef<'a>>,
}

enum Value<'b> {
    Null,
    Stored(&'b [u8]),
    /// Only the table has the value of this row.
    OutOfLine(u64),
}

impl<'a> FacetColumn<'a> {
    /// `None` when no store has the column.
    fn open(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Option<Self>, PgError> {
        let (table, values) = (relations.table(), relations.values());
        // SAFETY: the relations are open.
        let attribute = guard(|| unsafe {
            let keys = (*values.as_ptr().cast::<RelationData>()).rd_index;
            let first = (&raw const (*keys).indkey.values).cast::<AttrNumber>();
            let attribute = if (*keys).indnkeyatts == 1 { *first } else { 0 };
            if attribute <= 0 {
                return None;
            }
            let columns = (*table.as_ptr().cast::<RelationData>()).rd_att;
            let type_id = (*pg::TupleDescAttr(columns, attribute as usize - 1)).atttypid;
            matches!(type_id, pg::TEXTOID | pg::VARCHAROID).then_some(attribute)
        })?;
        let Some(attribute) = attribute else {
            return Ok(None);
        };
        let of = |index, store| Self { table, index, store, context: PhantomData };
        // SAFETY: the table is open.
        if guard(|| unsafe { sift_tbl_is_table(table.as_ptr()) })? {
            // SAFETY: the table is open, and the context outlives the column.
            let store = guard(|| unsafe { sift_facet_column_of_table(table.as_ptr(), attribute, cx.as_ptr()) })?;
            return Ok(store.map(|store| of(None, store)));
        }
        for id in indexes_of(table)? {
            let index = OpenRel::<IndexRel>::open(id, LockMode::ACCESS_SHARE)?;
            // SAFETY: the index is open.
            if let Some(store) = guard(|| unsafe { sift_facet_column_of_index(index.as_ptr(), attribute) })? {
                return Ok(Some(of(Some(index), store)));
            }
        }
        Ok(None)
    }

    fn scan(&self, matches: &Matches<'_>, visit: FacetVisit<'_>) -> Result<(), PgError> {
        // SAFETY: the column and the matches are open.
        guard(|| unsafe {
            let (table, index) = (self.table.as_ptr(), self.index.as_deref().map_or(ptr::null_mut(), |r| r.as_ptr()));
            sift_facet_scan_column(table, index, &self.store, matches.rows.as_ptr(), visit);
        })
    }
}

impl<'a> Matches<'a> {
    fn new(cx: McxtRef<'a>) -> Result<Self, SiftError> {
        // SAFETY: the context owns the rows.
        let rows = guard(|| unsafe { sift_tidbridge_create(cx.as_ptr(), usize::MAX, SIFT_TBR_COMPACT) })?;
        let rows = NonNull::new(rows).ok_or_else(|| SiftError::invariant("no memory for the matches"))?;
        Ok(Self { rows, context: PhantomData })
    }

    fn add_page(&mut self, block: u32, rows: &PageRows) -> Result<(), PgError> {
        // SAFETY: this value owns the rows.
        guard(|| unsafe { BridgeBuilder::borrow(&mut *self.rows.as_ptr()).add_page_mask(block, rows) })??;
        Ok(())
    }

    fn bytes(&self) -> usize {
        // SAFETY: this value owns the rows.
        unsafe { sift_tidbridge_bytes(self.rows.as_ptr()) }
    }

    /// Ends the additions, and returns how many rows there are.
    fn finish(&mut self) -> Result<u64, PgError> {
        // SAFETY: this value owns the rows.
        guard(|| unsafe {
            sift_tidbridge_finalize(self.rows.as_ptr());
            self.rows.as_ref().ntids
        })
    }

    /// The rows of a batch that are matches.
    fn find(&self, batch: &FacetBatch<'_>) -> Vec<u64> {
        let mut found = vec![0; batch.count.div_ceil(64)];
        // SAFETY: the arrays of the batch have `count` entries, and so many bits fit into `found`.
        unsafe {
            let (rows, found) = (self.rows.as_ptr(), found.as_mut_ptr());
            sift_tidbridge_probe_vec(rows, batch.rows, batch.live, batch.count as c_int, found, ptr::null_mut());
        }
        found
    }
}

impl<'b> FacetBatch<'b> {
    fn value(&self, at: usize) -> Value<'b> {
        assert!(at < self.count);
        let column = self.column;
        // SAFETY: each array that is there has an entry for `at`, and the values live as long as the batch.
        unsafe {
            if column.tag.as_ref().is_some_and(|_| *column.tag.add(at) != 0) {
                return Value::OutOfLine(*self.rows.add(at));
            }
            if column.isnull.as_ref().is_some_and(|_| *column.isnull.add(at)) {
                return Value::Null;
            }
            Value::Stored(opt_slice((*column.s.add(at)).cast(), *column.slen.add(at) as usize))
        }
    }
}

/// Counts the values of the matches in memory, and hands them on when the memory is full.
struct ColumnCounter<'a> {
    sums: Sums<'a>,
    analyzer: ValueAnalyzer,
    table_rows: VisibleRows<'a>,
    counts: HashMap<Vec<u8>, i64>,
    memory: usize,
}

impl ColumnCounter<'_> {
    fn hand_on(&mut self, more_follow: bool) -> Result<(), SiftError> {
        count_visit(VISIT_FLUSH_COUNTS);
        self.sums.start(more_follow, 0)?;
        self.counts.drain().try_for_each(|(value, count)| self.sums.add(&value, count))
    }

    fn add(&mut self, value: Value<'_>, scratch: McxtRef<'_>) -> Result<(), SiftError> {
        let analyzed = match value {
            Value::Null => return Ok(()),
            Value::Stored(text) => self.analyzer.value(text, scratch)?,
            Value::OutOfLine(row) => match self.table_rows.document(row)? {
                Some(document) => self.analyzer.value(document.bytes(), document.context())?,
                None => return Ok(()),
            },
        };
        let Some(value) = analyzed else {
            return Ok(());
        };
        if let Some(count) = self.counts.get_mut(value) {
            *count += 1;
            return Ok(());
        }
        self.counts.insert(value.to_vec(), 1);
        if self.counts.len() * COUNTED_VALUE_BYTES >= self.memory / 2 {
            self.hand_on(true)?;
        }
        Ok(())
    }

    fn add_batch(&mut self, batch: &FacetBatch<'_>, matches: &Matches<'_>, cx: McxtRef<'_>) -> Result<(), SiftError> {
        for (word, mut rows) in matches.find(batch).into_iter().enumerate() {
            while rows != 0 {
                self.add(batch.value(word * 64 + rows.trailing_zeros() as usize), cx)?;
                rows &= rows - 1;
            }
        }
        Ok(())
    }
}

struct MatchChunk<'a> {
    matches: Matches<'a>,
    superblocks: u32,
    last: Option<u32>,
    /// The first superblock that did not fit.
    end: Option<u32>,
}

/// Collects the matches from the superblock `first` on until the memory is full.
fn collect<'a>(request: &Request<'_>, first: u32, memory: usize, cx: McxtRef<'a>) -> Result<MatchChunk<'a>, SiftError> {
    let most = limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) as u32;
    let mut searched = IndexState::of_searched(request.relations, cx)?;
    let mut plan = searched.plan(request.query)?;
    let mut chunk = MatchChunk { matches: Matches::new(cx)?, superblocks: 0, last: None, end: None };
    plan.run(request.relations, first, cx, &mut |block, rows| {
        let superblock = block_sb(block);
        if chunk.last != Some(superblock) {
            if chunk.last.is_some() && (chunk.superblocks == most || chunk.matches.bytes() >= memory) {
                chunk.end = Some(superblock);
                return Ok(false);
            }
            chunk.last = Some(superblock);
            chunk.superblocks += 1;
        }
        chunk.matches.add_page(block, rows)?;
        Ok(true)
    })?;
    Ok(chunk)
}

/// Counts the values of the rows that match in a stored column, and tells if there is one.
pub(super) fn count(request: &Request<'_>, cx: McxtRef<'_>) -> Result<bool, SiftError> {
    let relations = request.relations;
    let stored = bm25a_format_version() >= c_int::from(SIFT_F2_FMT_2_1);
    let Some(column) = stored.then(|| FacetColumn::open(relations, cx)).transpose()?.flatten() else {
        stats::add(Stat::ColumnMisses, 1);
        return Ok(false);
    };
    relations.lock_reads()?;
    let memory = (request.work_mem_kb as usize * 1024 / 4).max(1024);
    let mut counter = ColumnCounter {
        sums: Sums::new(request, cx),
        analyzer: ValueAnalyzer::of_values(relations)?,
        table_rows: VisibleRows::open(relations.table(), Some(relations.values()), None, cx)?,
        counts: HashMap::new(),
        memory,
    };
    let (mut first, mut total) = (0, 0);
    loop {
        let chunk_cx = child_context(cx, c"sift f2 facet chunk")?;
        let mut chunk = collect(request, first, memory, chunk_cx.mcxt())?;
        let found = chunk.matches.finish()?;
        if found > 0 {
            let mut added = Ok(());
            chunk_cx.mcxt().switch(|| {
                column.scan(&chunk.matches, &mut |batch| {
                    if added.is_ok() {
                        added = counter.add_batch(batch, &chunk.matches, chunk_cx.mcxt());
                    }
                })
            })?;
            added?;
            stats::add(Stat::ColumnChunks, 1);
            stats::add(Stat::ColumnSuperblocks, chunk.superblocks.into());
        }
        total += found as i64;
        match chunk.end {
            None => break,
            Some(end) if end <= first => {
                return Err(SiftError::invariant(format!("sift.facets f2 chunk made no progress at sb {first}")));
            }
            Some(end) => first = end,
        }
    }
    counter.hand_on(false)?;
    let ColumnCounter { sums, table_rows, .. } = counter;
    table_rows.close()?;
    sums.finish(total)?;
    stats::add(Stat::ColumnHits, 1);
    Ok(true)
}
