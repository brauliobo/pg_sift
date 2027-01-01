use crate::guard::{opt_cstr_bytes, opt_slice_mut};
use crate::index_access::build::BuildCtx;
use crate::index_access::build::runs::{build_key_room, build_scan_left};
use crate::index_access::document::{BuildRow, IndexedValue, KeyText};
use crate::index_access::host::system::{bm25a_max_alloc_size, bm25a_mem_sample, bm25a_rel_name};
use crate::index_access::sqlstate::INSUFFICIENT_RESOURCES;
use crate::index_access::stored::Stored;
use crate::index_access::{check_interrupts, child_context};
use core::ptr;
use sift_bm25::SIFT_FIELD_SEP;
use sift_bm25::build_plan::{ValueHost, decode_tsvector};
use sift_bm25::jsonb_walk::{JsonbWalkHost, walk_jsonb_slices};
use sift_host::SiftError;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::pg::{SpillFile, SpillPos};
use sift_pg_base::sys::pg;

const PAGE: usize = 4096;

/// The text of one document, in a temporary file when it is longer than the memory that it may take.
pub(crate) struct BuildText<'a> {
    context: McxtRef<'a>,
    bytes: Vec<u8>,
    room: usize,
    file: Option<SpillFile>,
    len: usize,
}

impl<'a> BuildText<'a> {
    pub(crate) fn new(room: usize, context: McxtRef<'a>) -> Self {
        Self { context, bytes: Vec::new(), room, file: None, len: 0 }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The text, unless it is in a file.
    pub(crate) fn bytes(&self) -> Option<&[u8]> {
        self.file.is_none().then_some(&self.bytes)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if bytes.len() >= bm25a_max_alloc_size().saturating_sub(self.len) {
            return Err(SiftError::invariant("sift: a build document exceeds the maximum text size"));
        }
        if self.file.is_none() && bytes.len() > self.room - self.len {
            self.file.insert(SpillFile::for_query()?).write(&self.bytes)?;
        }
        match &mut self.file {
            Some(file) => file.write(bytes)?,
            None => self.bytes.extend_from_slice(bytes),
        }
        self.len += bytes.len();
        Ok(())
    }

    pub(crate) fn read_at(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), SiftError> {
        match &mut self.file {
            Some(file) => {
                file.seek(SpillPos::after(offset as u64))?;
                file.read(bytes)?;
            }
            None => bytes.copy_from_slice(&self.bytes[offset..offset + bytes.len()]),
        }
        Ok(())
    }

    /// The texts of a row whose keys are all stored texts.
    pub(crate) fn of_stored(row: BuildRow<'_>, context: McxtRef<'a>) -> Result<Self, SiftError> {
        let mut text = Self::new(0, context);
        for (k, key) in row.keys().enumerate() {
            if k > 0 {
                text.write(&[SIFT_FIELD_SEP])?;
            }
            if let Some(key) = key {
                stored(key)?.read(|bytes| text.write(bytes))?;
            }
        }
        Ok(text)
    }
}

fn stored(key: IndexedValue<'_>) -> Result<Stored<'_>, SiftError> {
    key.stored().ok_or_else(|| SiftError::invariant("sift: a build key is not a stored value"))
}

/// The bytes of a stored value, by their offset. A value that is not held as such in its row is read from a file.
enum ValueBytes<'a> {
    Held(&'a [u8]),
    Copied { text: BuildText<'a>, pages: Vec<(usize, [u8; PAGE])>, oldest: usize },
}

impl<'a> ValueBytes<'a> {
    fn of(value: Stored<'a>, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        if let Stored::Plain(bytes) = value {
            return Ok(Self::Held(bytes));
        }
        let mut text = BuildText::new(0, cx);
        value.read(|bytes| text.write(bytes))?;
        Ok(Self::Copied { text, pages: Vec::with_capacity(4), oldest: 0 })
    }

    fn len(&self) -> usize {
        match self {
            Self::Held(bytes) => bytes.len(),
            Self::Copied { text, .. } => text.len(),
        }
    }

    fn read_at(&mut self, offset: i32, mut to: &mut [u8]) -> Result<(), SiftError> {
        let len = self.len();
        let offset = usize::try_from(offset).ok().filter(|&at| at <= len && to.len() <= len - at);
        let mut offset = offset.ok_or_else(|| SiftError::invariant("sift: invalid native build key offset"))?;
        let (text, pages, oldest) = match self {
            Self::Held(bytes) => {
                to.copy_from_slice(&bytes[offset..offset + to.len()]);
                return Ok(());
            }
            Self::Copied { text, pages, oldest } => (text, pages, oldest),
        };
        while !to.is_empty() {
            let (start, within) = (offset - offset % PAGE, offset % PAGE);
            let slot = match pages.iter().position(|page| page.0 == start) {
                Some(slot) => slot,
                None => {
                    let mut page = [0; PAGE];
                    text.read_at(start, &mut page[..PAGE.min(len - start)])?;
                    if pages.len() < pages.capacity() {
                        pages.push((start, page));
                        pages.len() - 1
                    } else {
                        let slot = *oldest;
                        *oldest = (slot + 1) % pages.len();
                        pages[slot] = (start, page);
                        slot
                    }
                }
            };
            let (head, tail) = to.split_at_mut(to.len().min(PAGE - within));
            head.copy_from_slice(&pages[slot].1[within..within + head.len()]);
            offset += head.len();
            to = tail;
        }
        Ok(())
    }
}

/// Writes the text of a jsonb or tsvector value, as its output function would.
struct ValueText<'t, 'a> {
    text: &'t mut BuildText<'a>,
    value: ValueBytes<'a>,
}

impl ValueHost for ValueText<'_, '_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts()
    }
    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
        self.value.read_at(off, dst)
    }
    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.text.write(bytes)
    }
}

impl JsonbWalkHost for ValueText<'_, '_> {
    fn emit_numeric(&mut self, off: i32, len: i32) -> Result<(), SiftError> {
        let mut number = vec![0u64; (len.max(0) as usize).div_ceil(size_of::<u64>())];
        // SAFETY: the words are initialized and exclusively borrowed, and have at least this many bytes.
        let bytes = unsafe { opt_slice_mut(number.as_mut_ptr().cast::<u8>(), len.max(0) as usize) };
        self.value.read_at(off, bytes)?;
        // SAFETY: the walk finds this whole numeric in a jsonb value, and the copy is aligned.
        let digits = guard(|| unsafe {
            let number = pg::PointerGetDatum(number.as_ptr());
            let digits = pg::DirectFunctionCall1Coll(Some(pg::numeric_out), pg::InvalidOid, number);
            opt_cstr_bytes(pg::DatumGetPointer(digits))
        })?;
        let written = self.text.write(digits);
        bm25a_mem_sample();
        // SAFETY: the output function allocated the string, which nobody else has.
        unsafe { pg::pfree(digits.as_ptr().cast_mut().cast()) };
        written
    }
}

fn output_too_large(bs: &BuildCtx<'_>) -> SiftError {
    // SAFETY: the index is open during its build.
    let name = unsafe { sift_pg_base::guard::cstr_or_empty(bm25a_rel_name(bs.index)) };
    PgError::new(INSUFFICIENT_RESOURCES, format!("a converted key of index \"{name}\" exceeds its build memory budget"))
        .hint("Increase maintenance_work_mem.")
        .into()
}

impl BuildCtx<'_> {
    /// Writes the document of a row whose keys need a conversion to text.
    pub(super) fn write_document<'a>(&mut self, text: &mut BuildText<'a>, row: BuildRow<'a>) -> Result<(), SiftError> {
        let mut parked = build_key_room(self, self.key_space)?;
        let written = self.write_keys(text, row, &mut parked);
        let unparked = if parked { self.unpark_inv() } else { Ok(()) };
        written.and(unparked)
    }

    fn write_keys<'a>(
        &mut self,
        text: &mut BuildText<'a>,
        row: BuildRow<'a>,
        parked: &mut bool,
    ) -> Result<(), SiftError> {
        for (k, key) in row.keys().enumerate() {
            if k > 0 {
                text.write(&[SIFT_FIELD_SEP])?;
            }
            let Some(key) = key else { continue };
            match key.text_kind() {
                KeyText::Stored => stored(key)?.read(|bytes| text.write(bytes))?,
                KeyText::Output => self.write_output(text, key, parked)?,
                kind => {
                    let value = ValueBytes::of(stored(key)?, text.context)?;
                    let mut value = ValueText { text, value };
                    if kind == KeyText::Jsonb { walk_jsonb_slices(&mut value) } else { decode_tsvector(&mut value) }?;
                }
            }
            bm25a_mem_sample();
        }
        Ok(())
    }

    fn write_output(
        &mut self,
        text: &mut BuildText<'_>,
        key: IndexedValue<'_>,
        parked: &mut bool,
    ) -> Result<(), SiftError> {
        let left = build_scan_left(self);
        let space = {
            // SAFETY: the current context lives as long as this row, longer than its child.
            let scratch = child_context(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift build key output")?;
            let (string, space) = key.output(scratch.mcxt())?;
            bm25a_mem_sample();
            if space > self.scan_budget {
                return Err(output_too_large(self));
            }
            text.write(string)?;
            space
        };
        if space > left {
            if !*parked {
                *parked = build_key_room(self, space)?;
            }
            if space > build_scan_left(self) {
                return Err(output_too_large(self));
            }
        }
        Ok(())
    }
}
