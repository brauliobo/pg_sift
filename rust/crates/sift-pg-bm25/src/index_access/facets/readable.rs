use super::relations::Relations;
use super::search::PageRows;
use crate::guard::opt_cstr_bytes;
use crate::index_access::pack_tid;
use crate::index_access::sqlstate::INTERNAL_ERROR;
use crate::index_access::visible_rows::{VisibleRows, item_key, item_pointer};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_bm25::mig_heavy::facet_rls::{QueuedPage, RlsHost, decide_batch};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgError};
use sift_pg_base::sys::pg::{self, Datum, ItemPointerData};
use std::ffi::CString;

const TIDARRAYOID: u32 = 1010;
const BATCH_ROWS: u32 = 4096;

/// Asks the row-level security policies of a table which of the matches the user can read.
pub(super) struct ReadableRows<'a> {
    rows: VisibleRows<'a>,
    query: CString,
    pages: Vec<QueuedPage>,
    queued: u32,
    passed: i64,
    stopped: bool,
}

struct ReadableBatch<'b, 'a> {
    rows: &'b mut VisibleRows<'a>,
    query: &'b CStr,
    emit: &'b mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
}

/// Replaces the head of `versions` with those that `query` returns, and returns how many they are.
fn select_readable(query: &CStr, versions: &mut [u64]) -> Result<usize, PgError> {
    let tids: Vec<ItemPointerData> = versions.iter().map(|&version| item_pointer(version)).collect();
    let mut values: Vec<Datum> = tids.iter().map(|tid| pg::PointerGetDatum(ptr::from_ref(tid))).collect();
    // SAFETY: the array copies the rows, and the result is read before the call that frees it.
    crate::pg_guard! {
        if pg::SPI_connect() != pg::SPI_OK_CONNECT as c_int {
            return Err("sift.facets: SPI_connect failed");
        }
        let (size, align) = (size_of::<ItemPointerData>() as c_int, pg::TYPALIGN_SHORT as _);
        let array = pg::construct_array(values.as_mut_ptr(), values.len() as c_int, pg::TIDOID, size, false, align);
        let (mut kind, mut argument) = (TIDARRAYOID, pg::PointerGetDatum(array));
        let (kinds, arguments) = (&raw mut kind, &raw mut argument);
        let status = pg::SPI_execute_with_args(query.as_ptr(), 1, kinds, arguments, ptr::null(), true, 0);
        if status != pg::SPI_OK_SELECT as c_int {
            return Err("sift.facets: the row-level security read failed");
        }
        let (count, table, mut null) = (pg::SPI_processed as usize, pg::SPI_tuptable, false);
        let vals = sift_pg_base::guard::opt_slice((*table).vals, count);
        for (row, version) in versions.iter_mut().enumerate().take(count) {
            let tid = pg::SPI_getbinval(vals[row], (*table).tupdesc, 1, &raw mut null);
            *version = item_key(*pg::DatumGetPointer::<ItemPointerData>(tid));
        }
        pg::SPI_finish();
        Ok(count)
    }?
    .map_err(|message| PgError::new(INTERNAL_ERROR, message))
}

impl RlsHost for ReadableBatch<'_, '_> {
    fn visible_version(&mut self, block: u32, offset: u16) -> Result<u64, SiftError> {
        Ok(self.rows.fetch(pack_tid(block, offset))?.unwrap_or(0))
    }

    fn readable(&mut self, versions: &mut [u64]) -> Result<usize, SiftError> {
        Ok(select_readable(self.query, versions)?)
    }

    fn emit(&mut self, block: u32, rows: &PageRows) -> Result<bool, SiftError> {
        (self.emit)(block, rows)
    }
}

impl<'a> ReadableRows<'a> {
    /// `None` when no policy limits what the user reads.
    pub(super) fn open(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Option<Self>, PgError> {
        let table = relations.table();
        // SAFETY: the table is open.
        let name = crate::pg_guard! {
            let table = table.as_ptr().cast::<pg::RelationData>();
            let policies = pg::check_enable_rls(pg::RelationGetRelid(table), pg::InvalidOid, false);
            (policies == pg::RLS_ENABLED as c_int).then(|| {
                let schema = pg::get_namespace_name((*(*table).rd_rel).relnamespace);
                opt_cstr_bytes(pg::quote_qualified_identifier(schema, pg::RelationGetRelationName(table)))
            })
        }?;
        let Some(name) = name else {
            return Ok(None);
        };
        let condition = b" WHERE ctid OPERATOR(pg_catalog.=) ANY ($1)";
        let query = [b"SELECT ctid FROM ONLY ", name, condition].concat();
        let query = CString::new(query).map_err(|_| PgError::new(INTERNAL_ERROR, "a table name holds a zero byte"))?;
        let rows = VisibleRows::open(table, None, None, cx)?;
        Ok(Some(Self { rows, query, pages: Vec::new(), queued: 0, passed: 0, stopped: false }))
    }

    fn decide(&mut self, emit: &mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>) -> Result<(), SiftError> {
        let mut batch = ReadableBatch { rows: &mut self.rows, query: &self.query, emit };
        let decided = decide_batch(&mut batch, &self.pages)?;
        self.passed += decided.passed as i64;
        self.stopped = decided.stopped;
        self.queued = 0;
        self.pages.clear();
        Ok(())
    }

    pub(super) fn add_page(
        &mut self,
        block: u32,
        rows: &PageRows,
        emit: &mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        self.pages.push(QueuedPage { blk: block, mask: *rows });
        self.queued += rows.iter().map(|word| word.count_ones()).sum::<u32>();
        if self.queued >= BATCH_ROWS {
            self.decide(emit)?;
        }
        Ok(!self.stopped)
    }

    /// Decides the rest, and returns how many rows passed.
    pub(super) fn finish(
        mut self,
        emit: &mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
    ) -> Result<i64, SiftError> {
        if !self.stopped && !self.pages.is_empty() {
            self.decide(emit)?;
        }
        self.rows.close()?;
        Ok(self.passed)
    }
}
