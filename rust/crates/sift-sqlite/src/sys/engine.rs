//! Temporary: what the C half of the extension still does for a call of `sift_facets`. It goes when the search is Rust.

use core::ffi::{c_char, c_int, c_void};
use core::ptr::{null, null_mut};
use core::slice;
use std::ffi::CString;

use sift_abi::engine::CSiftSegEntry;

use super::{Connection, api, text_at};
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
    error: [c_char; 1024],
}

unsafe extern "C" {
    fn sq_facet_input(
        tables: *mut c_void,
        table: *const c_char,
        facet: *const c_char,
        query: *const c_char,
        query_len: c_int,
        input: *mut FacetInput,
    ) -> bool;
    fn sq_facet_input_free(input: *mut FacetInput);
}

/// The tables of a connection.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Tables(*mut c_void);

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
        // SAFETY: the function catches its errors, fills `input` in either case, and what it points to lives until it is freed.
        unsafe {
            let found = sq_facet_input(self.0, pointer(&table), pointer(&facet), text, len, &raw mut input);
            let result = if found { Ok(input.copied()) } else { Err(text_at(input.error.as_ptr())) };
            sq_facet_input_free(&raw mut input);
            result
        }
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

    /// # Safety
    /// The pointers are those that `sq_facet_input` set.
    unsafe fn copied(&self) -> FacetCall {
        let mut matches = Matches::default();
        // SAFETY: see above; an empty list may be null.
        unsafe {
            for at in 0..self.page_count {
                matches.add(*self.pages.add(at), *self.rows.add(at));
            }
            let segments =
                if self.segment_count == 0 { &[] } else { slice::from_raw_parts(self.segments, self.segment_count) };
            FacetCall {
                schema: text_at(self.schema),
                table: text_at(self.table),
                segments: segments.to_vec(),
                matches,
                budget: self.budget,
                content: self.content,
                chunk_bytes: self.chunk_bytes as usize,
                blocks: self.blocks,
            }
        }
    }
}

/// Registers `sift_facets`.
///
/// # Safety
/// Called while the extension is loaded into `db`, with the functions SQLite passed and the tables of the connection.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sq_facets_init(
    routines: *const api::sqlite3_api_routines,
    db: *mut api::sqlite3,
    tables: *mut c_void,
) -> c_int {
    // SAFETY: passed on.
    let Some(connection) = (unsafe { Connection::new(routines, db) }) else { return api::ERROR };
    let registered = super::register(connection, FacetTable::new(connection, Tables(tables)));
    registered.err().unwrap_or(api::OK)
}
