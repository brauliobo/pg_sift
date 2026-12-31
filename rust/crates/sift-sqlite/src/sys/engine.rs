//! Temporary: what the C half of the extension still does for a call of `sift_facets`. It goes when the search is Rust.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::{null, null_mut};
use std::ffi::CString;

use sift_abi::engine::CSiftSegEntry;

use super::{Connection, api, error_text, slice_at, text_at};
use crate::facet_table::FacetTable;
use crate::facets::Matches;

/// `SqFacetInput` of `sqlite/auxfn_facets.c`.
#[repr(C)]
struct FacetInput {
    context: *mut c_void,
    schema: *const c_char,
    table: *const c_char,
    segments: *const CSiftSegEntry,
    segment_count: usize,
    pages: *const u32,
    rows: *const u32,
    page_count: usize,
    budget: usize,
    content: [u64; 2],
    chunk_bytes: u32,
    blocks: u32,
    error: [u8; 1024],
}

unsafe extern "C" {
    fn sq_facet_input(
        tables: &SqConn,
        table: *const c_char,
        facet: *const c_char,
        query: *const c_char,
        query_len: c_int,
        input: &mut FacetInput,
    ) -> bool;
    fn sq_facet_input_free(input: &mut FacetInput);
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
        table: Option<&[u8]>,
        facet: Option<&[u8]>,
        query: Option<&[u8]>,
    ) -> Result<FacetCall, String> {
        let name = |name: Option<&[u8]>| name.map(CString::new).transpose().map_err(|_| "a name with a zero byte");
        let (table, facet) = (name(table)?, name(facet)?);
        let pointer = |name: &Option<CString>| name.as_ref().map_or(null(), |name| name.as_ptr());
        let (text, len) = query.map_or((null(), 0), |query| (query.as_ptr().cast(), query.len()));
        let len = c_int::try_from(len).map_err(|_| "the query is too long")?;
        let mut input = FacetInput::EMPTY;
        // SAFETY: the names end with a zero, the query has `len` bytes, and the function catches its errors.
        let found = unsafe { sq_facet_input(self.0, pointer(&table), pointer(&facet), text, len, &mut input) };
        if found { Ok(input.copied()) } else { Err(error_text(&input.error)) }
    }
}

impl FacetInput {
    const EMPTY: Self = Self {
        context: null_mut(),
        schema: null(),
        table: null(),
        segments: null(),
        segment_count: 0,
        pages: null(),
        rows: null(),
        page_count: 0,
        budget: 0,
        content: [0; 2],
        chunk_bytes: 0,
        blocks: 0,
        error: [0; 1024],
    };

    fn copied(&self) -> FacetCall {
        // SAFETY: the pointers are null, or `sq_facet_input` set them with their counts and they live until the input is dropped.
        let (schema, table, segments, pages, rows) = unsafe {
            let (pages, rows) = (slice_at(self.pages, self.page_count), slice_at(self.rows, self.page_count));
            (text_at(self.schema), text_at(self.table), slice_at(self.segments, self.segment_count), pages, rows)
        };
        let mut matches = Matches::default();
        pages.iter().zip(rows).for_each(|(&page, &row)| matches.add(page, row));
        FacetCall {
            schema,
            table,
            segments: segments.to_vec(),
            matches,
            budget: self.budget,
            content: self.content,
            chunk_bytes: self.chunk_bytes as usize,
            blocks: self.blocks,
        }
    }
}

impl Drop for FacetInput {
    fn drop(&mut self) {
        // SAFETY: what `sq_facet_input` made is freed once.
        unsafe { sq_facet_input_free(self) };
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
