use crate::analyze_doc::unique_term;
use crate::consts::SIFT_MAX_TF;
use crate::guard::copy_opt;
use crate::index_access::build::text::BuildText;
use crate::index_access::build::{BuildCtx, PageDoc, source::analyze_source};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::document::BuildRow;
use crate::index_access::host::system::{bm25a_blcksz, bm25a_mem_sample};
use crate::index_access::safe_requests::limit;
use crate::index_access::sqlstate::PROGRAM_LIMIT_EXCEEDED;
use crate::index_access::stored::Stored;
use crate::index_access::temp_file::SearchTempFile;
use crate::index_access::{check_interrupts, pack_tid};
use crate::runs::entry::{run_new_home, runs_run_note_term};
use crate::runs::{
    CRunIO, CSiftRun, io_put_attrs_rs, io_put_rs, io_varint_rs, sift_rs_r3_io_init_write, sift_rs_r3_run_finish,
    sift_rs_r3_run_sample,
};
use core::ffi::c_int;
use sift_abi::varint::write_varint;
use sift_bm25::doc_sort::{
    DocOccurrence, accum_doc_field_dl, coalesce_occurrence, decode_event, encode_doc_term_prefix, encode_event,
    fill_step_varints,
};
use sift_bm25::varint::term_hash;
use sift_bm25::{SIFT_FIELD_BASE, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};
use sift_host::SiftError;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::{McxtRef, guard};
use sift_pg_base::zero::FromZeros;

const SORT_KB: i32 = 64;
const POSITION_BLOCK: usize = 8192;
const EVENT_BYTES: usize = 2 * SIFT_MAX_TERM_BYTES + 1 + 3 * 4 + 1;
const LIMIT_TERM_TF: c_int = 1;
const LIMIT_DOC_LENGTH: c_int = 2;
const LIMIT_DOC_TERMS: c_int = 4;
const SIFT_MAX_DL: u64 = 65535;
const SIFT_MAX_DOC_TERMS: u64 = 1048576;

/// The memory that a document needs when it becomes a run of its own.
pub(crate) fn build_document_space() -> usize {
    SORT_KB as usize * 1024 + 65536 + 7 * bm25a_blcksz()
}

/// Where the text of a document comes from.
pub(crate) enum DocumentSource<'s, 'a> {
    Bytes(&'s [u8]),
    Text(&'s mut BuildText<'a>),
    Row(BuildRow<'a>),
}

/// The words of a document in the order of the document.
struct Words<'a> {
    cx: McxtRef<'a>,
    sort: ByteSort<'a>,
    pending: Vec<DocOccurrence>,
}

/// The words of a document in the order of their bytes.
struct SortedWords<'a> {
    sort: SortedBytes<'a>,
    next: Option<DocOccurrence>,
}

struct Term {
    name: [u8; SIFT_MAX_TERM_BYTES],
    len: usize,
    count: u32,
    first: u32,
    position_bytes: usize,
    positioned: bool,
}

struct Limits {
    term_count: u32,
    length: u32,
    terms: u64,
}

impl<'a> Words<'a> {
    fn new(cx: McxtRef<'a>, reads: Reads) -> Result<Self, SiftError> {
        let pending = vec![DocOccurrence::default(); (bm25a_blcksz() / size_of::<DocOccurrence>()).max(1)];
        Ok(Self { cx, sort: ByteSort::begin(SORT_KB, reads, cx)?, pending })
    }

    fn put(&mut self, occurrence: &DocOccurrence) -> Result<(), SiftError> {
        let mut bytes = [0; EVENT_BYTES];
        let len = encode_event(occurrence, &mut bytes);
        Ok(self.sort.put(&bytes[..len])?)
    }

    fn add(&mut self, term: &[u8], position: u32, positioned: bool) -> Result<(), SiftError> {
        let slot = term_hash(term) as usize % self.pending.len();
        match coalesce_occurrence(&mut self.pending[slot], term, position, positioned) {
            Some(evicted) => self.put(&evicted),
            None => Ok(()),
        }
    }

    fn analyze(&mut self, bs: &mut BuildCtx<'_>, source: DocumentSource<'_, '_>) -> Result<u32, SiftError> {
        let bytes = match source {
            DocumentSource::Bytes(bytes) => bytes,
            DocumentSource::Text(text) => return self.analyze_text(bs, text),
            DocumentSource::Row(row) => match row.only_key().and_then(|key| key.stored()) {
                Some(Stored::Plain(bytes)) => bytes,
                _ => return self.analyze_text(bs, &mut BuildText::of_stored(row, self.cx)?),
            },
        };
        let read = |offset: usize, to: &mut [u8]| {
            to.copy_from_slice(&bytes[offset..offset + to.len()]);
            Ok(())
        };
        analyze_source(&bs.analyzer, bytes.len(), read, |term, at, positioned| self.add(term, at, positioned))
    }

    fn analyze_text(&mut self, bs: &mut BuildCtx<'_>, text: &mut BuildText<'_>) -> Result<u32, SiftError> {
        let length = text.len();
        let read = |offset: usize, to: &mut [u8]| text.read_at(offset, to);
        analyze_source(&bs.analyzer, length, read, |term, at, positioned| self.add(term, at, positioned))
    }

    fn sorted(mut self) -> Result<SortedWords<'a>, SiftError> {
        for occurrence in core::mem::take(&mut self.pending).iter().filter(|occurrence| occurrence.len > 0) {
            self.put(occurrence)?;
        }
        let mut words = SortedWords { sort: self.sort.finish()?, next: None };
        words.advance()?;
        Ok(words)
    }
}

impl SortedWords<'_> {
    fn advance(&mut self) -> Result<(), SiftError> {
        let Some(bytes) = self.sort.next()? else {
            self.next = None;
            return Ok(());
        };
        if decode_event(bytes, self.next.get_or_insert_default()) {
            Ok(())
        } else {
            Err(SiftError::invariant("sift: invalid term in document sort"))
        }
    }

    fn rewind(&mut self) -> Result<(), SiftError> {
        self.sort.rewind()?;
        self.advance()
    }

    /// The next term with all its occurrences. Its positions after the first go to the start of `positions`.
    fn next_term(&mut self, mut positions: Option<&mut SearchTempFile<'_>>) -> Result<Option<Term>, SiftError> {
        let Some(first) = self.next else { return Ok(None) };
        let mut term = Term {
            name: first.term,
            len: first.len as usize,
            count: 0,
            first: first.pos,
            position_bytes: 0,
            positioned: first.positioned,
        };
        let mut last = first.pos;
        while let Some(word) = &self.next {
            if word.len as usize != term.len || word.term[..term.len] != term.name[..term.len] {
                break;
            }
            if let Some(file) = positions.as_deref_mut().filter(|_| term.positioned) {
                if term.count > 0 {
                    let mut gap = [0; 10];
                    let len = write_varint(&mut gap, u64::from(word.pos - last - 1));
                    file.write(&gap[..len])?;
                    term.position_bytes += len;
                }
                term.position_bytes += write_steps(file, word)?;
                last = word.pos + (word.count - 1) * word.step;
            }
            term.count += word.count;
            self.advance()?;
        }
        Ok(Some(term))
    }

    fn field_lengths(&mut self, fields: usize, limits: &Limits) -> Result<[u16; SIFT_MAX_FIELDS], SiftError> {
        let mut lengths = [0; SIFT_MAX_FIELDS];
        if fields > 0 {
            while let Some(term) = self.next_term(None)? {
                let (count, lengths) = (term.count, &mut lengths[..fields]);
                accum_doc_field_dl(term.name(), count, fields, limits.term_count, limits.length, lengths);
            }
            self.rewind()?;
        }
        Ok(lengths)
    }
}

/// Writes the gaps between the occurrences that `word` counts, and returns their bytes.
fn write_steps(file: &mut SearchTempFile<'_>, word: &DocOccurrence) -> Result<usize, SiftError> {
    let mut left = word.count - 1;
    if left == 0 {
        return Ok(0);
    }
    let mut bytes = [0; POSITION_BLOCK];
    let (gap, held) = fill_step_varints(word.step, left, &mut bytes);
    let total = left as usize * gap;
    while left > 0 {
        let count = left.min(held as u32);
        check_interrupts()?;
        file.write(&bytes[..count as usize * gap])?;
        left -= count;
    }
    Ok(total)
}

impl Term {
    fn name(&self) -> &[u8] {
        &self.name[..self.len]
    }

    /// The length of the field of the term, or `None` for a term of the whole document.
    fn field_length(&self, lengths: &[u16]) -> Option<u32> {
        lengths.get(usize::from(self.name[0].checked_sub(SIFT_FIELD_BASE)?)).map(|&length| u32::from(length))
    }
}

impl Limits {
    fn current() -> Self {
        Self {
            term_count: limit(LIMIT_TERM_TF, u64::from(SIFT_MAX_TF)) as u32,
            length: limit(LIMIT_DOC_LENGTH, SIFT_MAX_DL) as u32,
            terms: limit(LIMIT_DOC_TERMS, SIFT_MAX_DOC_TERMS),
        }
    }

    #[cold]
    fn too_many_terms(&self) -> SiftError {
        let message = format!("sift: document has more than {} distinct terms", self.terms);
        PgError::new(PROGRAM_LIMIT_EXCEEDED, message).hint("Index smaller documents.").into()
    }
}

/// Writes the run of one document.
struct DocumentRun {
    io: CRunIO,
    run: *mut CSiftRun,
    key: u64,
}

impl DocumentRun {
    fn begin(bs: &BuildCtx<'_>, doc: &PageDoc, length: u32, field_lengths: &[u16]) -> Result<Self, SiftError> {
        let fields = field_lengths.len();
        // SAFETY: the build owns the home of its runs, and a run lives in the context of the build.
        let run = guard(|| unsafe { run_new_home(bs.cxt.as_ref(), bs.home.cast(), fields as c_int) })?;
        let mut writer = Self { io: CRunIO::new_zeroed(), run, key: pack_tid(doc.blk, doc.off_num) };
        let io = &mut writer.io;
        let run_lengths: Vec<u64> = field_lengths.iter().map(|&length| length.into()).collect();
        // SAFETY: the run is new, and it has room for the length of each field after it.
        unsafe {
            sift_rs_r3_io_init_write(io, run, bs.budget)?;
            (*run).ndocs = 1;
            (*run).sum_dl = u64::from(length);
            copy_opt(run_lengths.as_ptr(), run.add(1).cast(), fields);
        }
        for value in [1, u64::from(bs.positions), fields as u64, u64::from(bs.attr_layout), writer.key, length.into()] {
            io_varint_rs(io, value)?;
        }
        for length in run_lengths {
            io_varint_rs(io, length)?;
        }
        if bs.attr_layout != 0 {
            // SAFETY: the document has a value for every column that a layout can name.
            unsafe { io_put_attrs_rs(io, bs.attr_layout, doc.attrs.as_ptr(), doc.nulls) }?;
        }
        Ok(writer)
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        // SAFETY: the bytes are borrowed for the call.
        unsafe { io_put_rs(&mut self.io, bytes.as_ptr(), bytes.len()) }
    }

    fn write_term(
        &mut self,
        term: &Term,
        length: u32,
        max_count: u32,
        positions: Option<&mut SearchTempFile<'_>>,
    ) -> Result<(), SiftError> {
        let mut head = [0; SIFT_MAX_TERM_BYTES + 80];
        let Term { count, first, positioned, position_bytes, .. } = *term;
        let (head_bytes, position_head) =
            encode_doc_term_prefix(term.name(), count, first, positioned, self.key, length, max_count, &mut head);
        // SAFETY: the name is borrowed for the call.
        unsafe { sift_rs_r3_run_sample(&raw mut self.io, term.name.as_ptr(), term.len as c_int) }?;
        self.put(&head[..head_bytes])?;
        if let Some(file) = positions.filter(|_| position_bytes > 0) {
            let mut block = [0; POSITION_BLOCK];
            for start in (0..position_bytes).step_by(POSITION_BLOCK) {
                let bytes = &mut block[..POSITION_BLOCK.min(position_bytes - start)];
                check_interrupts()?;
                file.read_at(start, bytes)?;
                self.put(bytes)?;
            }
            file.seek(0)?;
        }
        // SAFETY: this writer owns the run until `finish`.
        unsafe { runs_run_note_term(self.run, term.len as c_int, 1, (position_head + position_bytes) as u64) };
        Ok(())
    }

    fn finish(mut self) -> Result<*mut CSiftRun, SiftError> {
        // SAFETY: as above.
        unsafe { sift_rs_r3_run_finish(self.run, &raw mut self.io) }?;
        Ok(self.run)
    }
}

/// Sorts the words of one document on disk and writes them as a run.
pub(crate) fn build_document_run(
    bs: &mut BuildCtx<'_>,
    doc: &PageDoc,
    source: DocumentSource<'_, '_>,
    cx: McxtRef<'_>,
) -> Result<*mut CSiftRun, SiftError> {
    let fields = usize::from(bs.cfg.nfields);
    let mut words = Words::new(cx, if fields > 0 { Reads::Again } else { Reads::Once })?;
    let mut length = words.analyze(bs, source)?;
    if doc.keyed {
        words.add(&unique_term(doc.key), 0, false)?;
        length = length.max(1);
    }
    let mut words = words.sorted()?;
    let limits = Limits::current();
    let field_lengths = words.field_lengths(fields, &limits)?;
    let field_lengths = &field_lengths[..fields];
    let mut positions = if bs.positions { Some(SearchTempFile::create(cx)?) } else { None };
    let mut run = DocumentRun::begin(bs, doc, length, field_lengths)?;
    let mut terms = 0;
    while let Some(term) = words.next_term(positions.as_mut())? {
        terms += 1;
        if terms > limits.terms {
            return Err(limits.too_many_terms());
        }
        let term_length = term.field_length(field_lengths).unwrap_or(length);
        run.write_term(&term, term_length, limits.term_count, positions.as_mut())?;
        check_interrupts()?;
    }
    bm25a_mem_sample();
    run.finish()
}
