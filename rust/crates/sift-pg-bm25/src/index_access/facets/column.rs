use super::Request;
use super::counts::Sums;
use super::relations::Relations;
use super::search::{IndexState, PageRows, ValueAnalyzer};
use super::stats::{self, Stat};
use crate::consts::LIMIT_FACET_CHUNK_SBS;
use crate::guard::opt_slice;
use crate::index_access::block_sb;
use crate::index_access::child_context;
use crate::index_access::host::system::{bm25a_format_version, bm25a_limit, bm25a_phase_visit};
use crate::index_access::visible_rows::VisibleRows;
use core::ffi::{c_char, c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_host::SiftError;
use sift_pg_base::abi::engine::{SIFT_TBR_COMPACT, SiftTidBridge};
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard, list_oids};
use sift_pg_base::sys::pg::{self, AttrNumber, MemoryContext, Relation};
use sift_pg_core::sys::root::tidbridge::{sift_tidbridge_add_page_mask, sift_tidbridge_bytes, sift_tidbridge_create};
use sift_pg_core::sys::root::tidbridge_probe::{sift_tidbridge_finalize, sift_tidbridge_probe_vec};
use std::collections::HashMap;

const VISIT_FLUSH_COUNTS: c_int = 8;
/// What a value costs in the table of the counts, at most.
const VALUE_BYTES: usize = 272;

/// `SiftFacetColumn`.
#[repr(C)]
struct FacetValues {
    table: Relation,
    index: Relation,
    ops: *const c_void,
    quals: *mut c_void,
    leaf: c_int,
}

/// `SiftFacetBatch`: one column of a batch of rows.
#[repr(C)]
struct RawBatch {
    count: c_int,
    rows: *const u64,
    live: *const u64,
    out_of_line: *const u8,
    nulls: *const bool,
    values: *const *const c_char,
    lengths: *const u32,
}

unsafe extern "C-unwind" {
    fn sift_facet_column_of_table(column: *mut FacetValues, attribute: AttrNumber, cx: MemoryContext) -> bool;
    fn sift_facet_column_of_index(column: *mut FacetValues, index: Relation, attribute: AttrNumber) -> bool;
    fn sift_facet_scan_column(
        column: *const FacetValues,
        rows: *mut SiftTidBridge,
        visit: unsafe extern "C" fn(*mut c_void, *const RawBatch),
        context: *mut c_void,
    );
}

/// The stored column that holds the values of a keyword index.
struct FacetColumn<'a> {
    column: FacetValues,
    context: PhantomData<McxtRef<'a>>,
}

/// The rows of the matches, which a scan of the column looks up.
struct Matches<'a> {
    rows: NonNull<SiftTidBridge>,
    context: PhantomData<McxtRef<'a>>,
}

/// The values of a batch, whose arrays have `count` entries.
struct ColumnBatch<'b> {
    raw: &'b RawBatch,
    count: usize,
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
        let (table, values): (Relation, Relation) = (relations.table().cast(), relations.values().cast());
        let mut column =
            FacetValues { table, index: ptr::null_mut(), ops: ptr::null(), quals: ptr::null_mut(), leaf: 0 };
        // SAFETY: the relations stay open, each index is open while it is asked, and the context outlives the column.
        let found = guard(|| unsafe {
            let keys = (*values).rd_index;
            let first = (&raw const (*keys).indkey.values).cast::<AttrNumber>();
            let attribute = if (*keys).indnkeyatts == 1 { *first } else { 0 };
            if attribute <= 0 {
                return false;
            }
            let type_id = (*pg::TupleDescAttr((*table).rd_att, attribute as usize - 1)).atttypid;
            if !matches!(type_id, pg::TEXTOID | pg::VARCHAROID) {
                return false;
            }
            if sift_tbl_is_table(relations.table()) {
                return sift_facet_column_of_table(&raw mut column, attribute, cx.as_ptr().cast());
            }
            let indexes = pg::RelationGetIndexList(table);
            list_oids(indexes.cast()).any(|id| {
                let index = pg::index_open(id, pg::AccessShareLock);
                let found = sift_facet_column_of_index(&raw mut column, index, attribute);
                if !found {
                    pg::index_close(index, pg::AccessShareLock);
                }
                found
            })
        })?;
        Ok(found.then_some(Self { column, context: PhantomData }))
    }

    fn scan(&self, matches: &Matches<'_>, visit: &mut dyn FnMut(&ColumnBatch<'_>)) -> Result<(), PgError> {
        unsafe extern "C" fn next_batch(visit: *mut c_void, batch: *const RawBatch) {
            // SAFETY: the scan passes what it got below, and a batch that lives for the call.
            let (visit, raw) = unsafe { (&mut *visit.cast::<&mut dyn FnMut(&ColumnBatch<'_>)>(), &*batch) };
            visit(&ColumnBatch { raw, count: raw.count.max(0) as usize });
        }
        let mut visit = visit;
        // SAFETY: the column and the matches are open, and `next_batch` gets the type it expects.
        guard(|| unsafe {
            let (column, rows) = (&raw const self.column, matches.rows.as_ptr());
            sift_facet_scan_column(column, rows, next_batch, (&raw mut visit).cast());
        })
    }

    fn close(self) -> Result<(), PgError> {
        let index = self.column.index;
        // SAFETY: this value owns the index, when the column is in one.
        guard(|| unsafe {
            if !index.is_null() {
                pg::index_close(index, pg::AccessShareLock);
            }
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
        guard(|| unsafe { sift_tidbridge_add_page_mask(self.rows.as_ptr(), block, rows.as_ptr()) })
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
    fn find(&self, batch: &ColumnBatch<'_>) -> Vec<u64> {
        let (raw, mut found) = (batch.raw, vec![0; batch.count.div_ceil(64)]);
        // SAFETY: the arrays of the batch have `count` entries, and so many bits fit into `found`.
        unsafe {
            let (rows, found) = (self.rows.as_ptr(), found.as_mut_ptr());
            sift_tidbridge_probe_vec(rows, raw.rows, raw.live, raw.count, found, ptr::null_mut());
        }
        found
    }
}

impl<'b> ColumnBatch<'b> {
    fn value(&self, at: usize) -> Value<'b> {
        assert!(at < self.count);
        let raw = self.raw;
        // SAFETY: each array that is there has an entry for `at`, and the values live as long as the batch.
        unsafe {
            if raw.out_of_line.as_ref().is_some_and(|_| *raw.out_of_line.add(at) != 0) {
                return Value::OutOfLine(*raw.rows.add(at));
            }
            if raw.nulls.as_ref().is_some_and(|_| *raw.nulls.add(at)) {
                return Value::Null;
            }
            Value::Stored(opt_slice((*raw.values.add(at)).cast(), *raw.lengths.add(at) as usize))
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
        bm25a_phase_visit(VISIT_FLUSH_COUNTS);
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
        if self.counts.len() * VALUE_BYTES >= self.memory / 2 {
            self.hand_on(true)?;
        }
        Ok(())
    }

    fn add_batch(&mut self, batch: &ColumnBatch<'_>, matches: &Matches<'_>, cx: McxtRef<'_>) -> Result<(), SiftError> {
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
    let most = bm25a_limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) as u32;
    let searched = IndexState::of_searched(request.relations, cx)?;
    let plan = searched.plan(request.query)?;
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
        // SAFETY: the relations stay open, and the function that asks has an active snapshot.
        table_rows: unsafe { VisibleRows::open(relations.table(), Some(relations.values()), None, cx) }?,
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
    column.close()?;
    sums.finish(total)?;
    stats::add(Stat::ColumnHits, 1);
    Ok(true)
}
