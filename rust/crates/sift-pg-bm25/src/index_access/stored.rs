use crate::guard::opt_slice;
use crate::index_access::check_interrupts;
use core::ffi::c_void;
use sift_bm25::toast::{Compression, decode};
use sift_host::SiftError;
use sift_pg_base::pg::{PgError, guard};
use sift_pg_base::sys::pg::{
    self, Oid, Relation, ToastCompressionId, varatt_external, varatt_indirect, vartag_external,
};

const FETCH_BYTES: usize = 8192;
const HEADER: usize = size_of::<u32>();

/// The bytes of a value after its header.
///
/// # Safety
/// `value` must hold its bytes itself, uncompressed or read as they are stored, for all of `'a`.
pub(crate) unsafe fn payload<'a>(value: *const c_void) -> &'a [u8] {
    // SAFETY: the header holds the size of the value.
    unsafe { opt_slice(pg::VARDATA_ANY(value).cast(), pg::VARSIZE_ANY_EXHDR(value)) }
}

#[derive(Clone, Copy)]
pub(crate) struct Packing {
    compression: Compression,
    len: usize,
}

/// A value of variable length in the form in which its row holds it.
#[derive(Clone, Copy)]
pub(crate) enum Stored<'r> {
    Plain(&'r [u8]),
    Packed(&'r [u8], Packing),
    External(External),
}

/// A value outside its row, in the table for such values.
#[derive(Clone, Copy)]
pub(crate) struct External {
    table: Oid,
    id: Oid,
    size: usize,
    packing: Option<Packing>,
}

impl Stored<'_> {
    /// Finds out how the value is held, or returns `None` for a value that is only expanded in memory.
    ///
    /// # Safety
    /// `value` must be a value of a type of variable length that lives for the lifetime of the result.
    pub(crate) unsafe fn of(value: *const c_void) -> Option<Self> {
        // SAFETY: the caller passes a live value, and its header tells which of the forms it has.
        unsafe {
            if !pg::VARATT_IS_EXTERNAL(value) {
                return Some(Self::inline(value));
            }
            let pointer = value.byte_add(pg::VARHDRSZ_EXTERNAL);
            match pg::VARTAG_EXTERNAL(value) {
                vartag_external::VARTAG_INDIRECT => {
                    Self::of(pointer.cast::<varatt_indirect>().read_unaligned().pointer.cast())
                }
                vartag_external::VARTAG_ONDISK => {
                    let external = pointer.cast::<varatt_external>().read_unaligned();
                    Some(Self::External(External {
                        table: external.va_toastrelid,
                        id: external.va_valueid,
                        size: pg::toast_datum_size(pg::PointerGetDatum(value)),
                        packing: Packing::of(value),
                    }))
                }
                _ => None,
            }
        }
    }

    /// # Safety
    /// As for `of`, and the value must not be external.
    unsafe fn inline(value: *const c_void) -> Self {
        // SAFETY: the value holds its bytes itself, and a compressed one has its length before them.
        unsafe {
            let bytes = payload(value);
            match Packing::of(value) {
                Some(packing) => Self::Packed(&bytes[HEADER..], packing),
                None => Self::Plain(bytes),
            }
        }
    }

    /// Passes the bytes of the value to `write` without holding all of them in memory.
    pub(crate) fn read(self, mut write: impl FnMut(&[u8]) -> Result<(), SiftError>) -> Result<(), SiftError> {
        match self {
            Self::Plain(bytes) => write(bytes),
            Self::Packed(mut rest, packing) => packing.read(
                |bytes| {
                    let Some((head, tail)) = rest.split_at_checked(bytes.len()) else { return Ok(false) };
                    bytes.copy_from_slice(head);
                    rest = tail;
                    Ok(true)
                },
                write,
            ),
            Self::External(external) => {
                let mut chunks = Chunks::open(external)?;
                let Some(packing) = external.packing else {
                    while chunks.advance()? {
                        check_interrupts()?;
                        write(chunks.rest())?;
                    }
                    return Ok(());
                };
                if !chunks.fill(&mut [0; HEADER])? {
                    return Err(SiftError::invariant("sift: truncated toast header for build"));
                }
                packing.read(|bytes| chunks.fill(bytes), write)
            }
        }
    }
}

impl Packing {
    /// # Safety
    /// `value` must be a live value of variable length.
    unsafe fn of(value: *const c_void) -> Option<Self> {
        // SAFETY: both functions read only the header of the value.
        unsafe {
            let compression = match pg::toast_get_compression_id(value.cast_mut().cast()) {
                ToastCompressionId::TOAST_PGLZ_COMPRESSION_ID => Compression::Pglz,
                ToastCompressionId::TOAST_LZ4_COMPRESSION_ID => Compression::Lz4,
                _ => return None,
            };
            Some(Self { compression, len: pg::toast_raw_datum_size(pg::PointerGetDatum(value)) - HEADER })
        }
    }

    fn read(
        self,
        read: impl FnMut(&mut [u8]) -> Result<bool, SiftError>,
        mut write: impl FnMut(&[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let decoded = decode(self.compression, self.len, read, |bytes| {
            check_interrupts()?;
            write(bytes)
        })?;
        if decoded { Ok(()) } else { Err(SiftError::invariant("sift: invalid compressed toast input for build")) }
    }
}

/// Reads an external value a block at a time.
struct Chunks {
    table: Relation,
    external: External,
    fetched: usize,
    chunk: Vec<u32>,
    at: usize,
    end: usize,
}

impl Chunks {
    fn open(external: External) -> Result<Self, PgError> {
        // SAFETY: opening a table by its id is possible for every id, and raises for one that has none.
        let table = guard(|| unsafe { pg::table_open(external.table, pg::AccessShareLock) })?;
        Ok(Self { table, external, fetched: 0, chunk: vec![0; 1 + FETCH_BYTES / HEADER], at: 0, end: 0 })
    }

    fn rest(&self) -> &[u8] {
        // SAFETY: the words after the header are initialized, and `end` is at most their size.
        unsafe { opt_slice(self.chunk.as_ptr().add(1).cast::<u8>(), self.end) }.split_at(self.at).1
    }

    /// Fetches the next bytes, and returns false at the end of the value.
    fn advance(&mut self) -> Result<bool, PgError> {
        let count = (self.external.size - self.fetched).min(FETCH_BYTES);
        if count == 0 {
            return Ok(false);
        }
        let External { id, size, .. } = self.external;
        // SAFETY: the table is open, and the chunk has room for a header and a block.
        guard(|| unsafe {
            let chunk = self.chunk.as_mut_ptr().cast();
            pg::table_relation_fetch_toast_slice(self.table, id, size as i32, self.fetched as i32, count as i32, chunk);
        })?;
        self.fetched += count;
        (self.at, self.end) = (0, count);
        Ok(true)
    }

    /// Fills `bytes`, or returns false when the value ends before.
    fn fill(&mut self, mut bytes: &mut [u8]) -> Result<bool, SiftError> {
        while !bytes.is_empty() {
            if self.at == self.end && !self.advance()? {
                return Ok(false);
            }
            let count = bytes.len().min(self.end - self.at);
            let (head, tail) = bytes.split_at_mut(count);
            head.copy_from_slice(&self.rest()[..count]);
            self.at += count;
            bytes = tail;
        }
        Ok(true)
    }
}

impl Drop for Chunks {
    fn drop(&mut self) {
        // SAFETY: this value opened the table with this lock.
        unsafe { pg::table_close(self.table, pg::AccessShareLock) };
    }
}
