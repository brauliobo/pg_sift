//! Temporary: what the C half of the extension still does for a call of `sift_facets`. It goes when the directory of a table is Rust.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int};
use core::ptr::null;
use std::ffi::CString;

use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;

use super::search::{QueryText, SearchCall};
use super::{Connection, Failure, api, slice_at, text_at};
use crate::facet_table::FacetTable;
use crate::facets::Matches;

/// `SqFacetInput` of `sqlite/auxfn_facets.c`, which makes it.
#[repr(C)]
struct FacetInput<'c> {
    search: SearchCall<'c>,
    query: QueryText,
    query_schema: *const c_char,
    schema: *const c_char,
    table: *const c_char,
    segments: *const CSiftSegEntry,
    segment_count: usize,
    content: [u64; 2],
    query_chunk_bytes: u32,
    chunk_bytes: u32,
    blocks: u32,
}

unsafe extern "C" {
    fn sq_facet_input<'c>(
        tables: &'c SqConn,
        table: *const c_char,
        facet: *const c_char,
        query: *const c_char,
        query_len: c_int,
        input: &mut FacetInput<'c>,
        failure: &mut Failure,
    );
}

/// `SqConn` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SqConn {
    _opaque: UnsafeCell<[u8; 0]>,
}

/// The tables of a connection.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Tables(&'static SqConn);

/// The matches of a query, and where the segments of the facet table are.
#[derive(Debug)]
pub(crate) struct FacetCall {
    pub(crate) schema: String,
    pub(crate) table: String,
    pub(crate) segments: Vec<CSiftSegEntry>,
    pub(crate) matches: Matches,
    pub(crate) budget: usize,
    /// Another value whenever the pages of the facet table may have changed.
    pub(crate) content: [u64; 2],
    pub(crate) chunk_bytes: usize,
    pub(crate) blocks: u32,
}

impl Tables {
    pub(crate) fn facet_call(
        self,
        connection: Connection<'_>,
        table: Option<&[u8]>,
        facet: Option<&[u8]>,
        query: Option<&[u8]>,
    ) -> Result<FacetCall, SiftError> {
        let name = |name: Option<&[u8]>| {
            name.map(CString::new).transpose().map_err(|_| SiftError::invalid("a name with a zero byte"))
        };
        let (table, facet) = (name(table)?, name(facet)?);
        let pointer = |name: &Option<CString>| name.as_ref().map_or(null(), |name| name.as_ptr());
        let (text, len) = query.map_or((null(), 0), |query| (query.as_ptr().cast(), query.len()));
        let len = c_int::try_from(len).map_err(|_| SiftError::invalid("the query is too long"))?;
        let (mut input, mut failure) = (FacetInput::EMPTY, Failure::NONE);
        // SAFETY: the names end with a zero, and the query has `len` bytes.
        unsafe { sq_facet_input(self.0, pointer(&table), pointer(&facet), text, len, &mut input, &mut failure) };
        failure.check()?;
        input.facet_call(connection)
    }
}

impl FacetInput<'_> {
    const EMPTY: Self = Self {
        search: SearchCall::EMPTY,
        query: QueryText::EMPTY,
        query_schema: null(),
        schema: null(),
        table: null(),
        segments: null(),
        segment_count: 0,
        content: [0; 2],
        query_chunk_bytes: 0,
        chunk_bytes: 0,
        blocks: 0,
    };

    fn facet_call(&self, connection: Connection<'_>) -> Result<FacetCall, SiftError> {
        // SAFETY: `sq_facet_input` set the pointers, and the names end with a zero.
        let (query_schema, schema, table, segments) = unsafe {
            (
                text_at(self.query_schema),
                text_at(self.schema),
                text_at(self.table),
                slice_at(self.segments, self.segment_count),
            )
        };
        Ok(FacetCall {
            schema,
            table,
            segments: segments.to_vec(),
            matches: self.search.matches(connection, &query_schema, self.query_chunk_bytes as usize)?,
            budget: self.search.budget,
            content: self.content,
            chunk_bytes: self.chunk_bytes as usize,
            blocks: self.blocks,
        })
    }
}

/// Registers `sift_facets` while SQLite loads the extension. What it is given lives until the connection is closed.
#[unsafe(no_mangle)]
pub extern "C" fn sq_facets_init(
    routines: &api::sqlite3_api_routines,
    db: &'static api::sqlite3,
    tables: &'static SqConn,
) -> c_int {
    let Some(connection) = Connection::new(routines, db) else { return api::ERROR };
    let registered = super::register(connection, FacetTable::new(connection, Tables(tables)));
    registered.err().unwrap_or(api::OK)
}
