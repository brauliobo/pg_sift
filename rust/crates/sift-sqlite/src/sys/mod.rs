//! The interface of SQLite: the only module with unsafe code.
#![allow(unsafe_code)]

mod api;
mod chunks;
pub(crate) mod engine;
mod highlight;
mod merge;
mod search;
mod table_function;
mod write;

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int};
use core::slice;
use std::sync::OnceLock;

use sift_bm25::analyze::{AnalyzerConfig, Stemmer};
use sift_host::{SiftError, SiftErrorKind};

pub(crate) use chunks::ChunkBlobs;
pub(crate) use table_function::{Arguments, Cell, RowSet, TableFunction, register};

#[unsafe(no_mangle)]
pub extern "C" fn sq_simd(level: c_int) -> sift_abi::SiftRsCpu {
    use sift_simd::cpu::{SimdMode, cpu_state, rebind_mode};
    match level {
        0 => rebind_mode(SimdMode::Scalar),
        1 => rebind_mode(SimdMode::Avx2),
        2 => rebind_mode(SimdMode::Auto),
        _ => cpu_state().snapshot(),
    }
}

/// The functions of SQLite that this crate calls.
#[derive(Debug)]
struct Functions {
    errmsg: api::errmsg,
    malloc: api::malloc64,
    free: api::free,
    blob_open: api::blob_open,
    blob_reopen: api::blob_reopen,
    blob_bytes: api::blob_bytes,
    blob_read: api::blob_read,
    blob_write: api::blob_write,
    blob_close: api::blob_close,
    declare_vtab: api::declare_vtab,
    create_module: api::create_module_v2,
    value_text: api::value_text,
    value_bytes: api::value_bytes,
    value_int64: api::value_int64,
    result_text: api::result_text,
    result_int64: api::result_int64,
}

/// A connection of the application.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Connection<'c> {
    db: &'c api::sqlite3,
    functions: &'static Functions,
}

impl<'c> Connection<'c> {
    /// `None` when the SQLite that loads the extension lacks a function.
    fn new(table: &api::sqlite3_api_routines, db: &'c api::sqlite3) -> Option<Self> {
        static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
        let functions = Functions {
            errmsg: table.errmsg?,
            malloc: table.malloc64?,
            free: table.free?,
            blob_open: table.blob_open?,
            blob_reopen: table.blob_reopen?,
            blob_bytes: table.blob_bytes?,
            blob_read: table.blob_read?,
            blob_write: table.blob_write?,
            blob_close: table.blob_close?,
            declare_vtab: table.declare_vtab?,
            create_module: table.create_module_v2?,
            value_text: table.value_text?,
            value_bytes: table.value_bytes?,
            value_int64: table.value_int64?,
            result_text: table.result_text?,
            result_int64: table.result_int64?,
        };
        Some(Self { db, functions: FUNCTIONS.get_or_init(|| functions) })
    }

    fn require(table: &api::sqlite3_api_routines, db: &'c api::sqlite3) -> Result<Self, SiftError> {
        Self::new(table, db).ok_or_else(|| SiftError::invariant("sift: this SQLite lacks a function"))
    }

    /// The error is a result code with the message that SQLite has for it now.
    fn check(&self, code: c_int) -> Result<(), (c_int, String)> {
        if code == api::OK { Ok(()) } else { Err((code, self.message())) }
    }

    fn message(&self) -> String {
        // SAFETY: SQLite keeps the text until the next call, and it is copied before.
        unsafe { text_at((self.functions.errmsg)(self.db)) }
    }
}

fn result_text(functions: &Functions, context: &api::sqlite3_context, text: &[u8]) {
    let len = c_int::try_from(text.len()).unwrap_or(c_int::MAX);
    // SAFETY: SQLite copies the `len` bytes before it returns.
    unsafe { (functions.result_text)(context, text.as_ptr().cast(), len, api::TRANSIENT) };
}

#[repr(C)]
#[derive(Debug)]
pub struct Options {
    k1: f64,
    b: f64,
    prefix_index: c_int,
    case_folding: bool,
    accent_folding: bool,
    keyword: bool,
    positions: bool,
    stemmer: [u8; 16],
    fields: [u8; sift_bm25::analyze::SIFT_FIELDS_BYTES],
}

impl Options {
    fn analyzer(&self) -> Result<AnalyzerConfig, SiftError> {
        let name = |bytes| CStr::from_bytes_until_nul(bytes).map_err(|_| SiftError::invariant("unterminated option"));
        let stemmer = Stemmer::builtin(name(&self.stemmer)?.to_bytes())
            .ok_or_else(|| SiftError::invariant("a stemmer that this build does not have"))?;
        let mut analyzer = AnalyzerConfig::new(self.case_folding, self.accent_folding, stemmer);
        analyzer.prefix_len = self.prefix_index as u8;
        analyzer.fields =
            name(&self.fields)?.to_string_lossy().split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        analyzer.keyword = self.keyword;
        Ok(analyzer)
    }

    fn segment(&self, generation: u64, positions: bool) -> sift_bm25::write::SegmentSpec {
        let format = sift_bm25::seg_abi_consts::SIFT_SEGFMT_RANKBITS;
        sift_bm25::write::SegmentSpec {
            superblock: sift_bm25::write::SuperblockSize::<{ sift_bm25::SIFT_SB_SHIFT }>,
            generation,
            format,
            positions,
            k1: self.k1 as f32,
            b: self.b as f32,
            fields: 0,
            attributes: Default::default(),
            limits: sift_bm25::write::WriteLimits::for_format(format),
        }
    }
}

/// A copy of a C text, empty for null.
///
/// # Safety
/// A pointer that is not null points to bytes with a zero at their end, which do not change during the call.
unsafe fn text_at(at: *const c_char) -> String {
    if at.is_null() {
        return String::new();
    }
    // SAFETY: the promise of the caller.
    unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned()
}

/// The elements of a C array, none for null.
///
/// # Safety
/// A pointer that is not null points to `len` elements, which do not change while the slice is used.
unsafe fn slice_at<'a, T>(at: *const T, len: usize) -> &'a [T] {
    if at.is_null() {
        return &[];
    }
    // SAFETY: the promise of the caller.
    unsafe { slice::from_raw_parts(at, len) }
}

/// `SqStore` of `sqlite/store_int.h`.
#[repr(C)]
#[derive(Debug)]
struct Store {
    _opaque: UnsafeCell<[u8; 0]>,
}

/// `SqFailure` of `sqlite/api.h`: an error on its way between the two halves. None while the text is empty.
#[repr(C)]
#[derive(Debug)]
pub struct Failure {
    /// SQLite says that the database is malformed.
    corrupt: bool,
    text: [u8; 1024],
}

impl Failure {
    const NONE: Self = Self { corrupt: false, text: [0; 1024] };

    /// Keeps the error of a result.
    fn of<T>(&mut self, result: Result<T, SiftError>) -> Option<T> {
        result.map_err(|error| self.set(&error)).ok()
    }

    fn set(&mut self, error: &SiftError) {
        let text = error.to_string();
        let len = text.len().min(self.text.len() - 1);
        self.corrupt = matches!(error.kind(), SiftErrorKind::CorruptIndex { .. } | SiftErrorKind::CorruptData { .. });
        self.text[..len].copy_from_slice(&text.as_bytes()[..len]);
        self.text[len] = 0;
    }

    fn error(&self) -> SiftError {
        let text = CStr::from_bytes_until_nul(&self.text).unwrap_or_default().to_string_lossy();
        if self.corrupt { SiftError::corrupt_index(text) } else { SiftError::invalid(text) }
    }

    fn check(&self) -> Result<(), SiftError> {
        if self.text[0] == 0 { Ok(()) } else { Err(self.error()) }
    }
}
