//! A payload of a derived index while it is put together: its sections, and the part that they become.
use super::distinct::SiftDictEnc;
use super::lookup::orch::sift_lookup_deps_note_written;
#[cfg(feature = "testing")]
use super::sift_preagg_refresh_stats;
use crate::f2::preagg::common::{SIFT_DERIVED_PART_ID, sift_part_open_desc};
use crate::host::{
    UncommittedGuard, sift_deps_writer_close, sift_deps_writer_has_rdep, sift_dicts_section, sift_r3_part_write,
};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedRecord};
use crate::shared::{CPartIn, CSecInput, SiftLookupDepsWriter, SiftPartDesc};
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_derived::lookup::SIFT_LDEP_HDR_HAS_RDEP;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::manifest::mf::rt_parts::new_gen_inner;
use sift_pg_f2_storage::storage::part::base::api::part_section;
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_in_memory;

/// No payload has more sections than this.
const MAX_SECTIONS: usize = 9;

/// A section of a payload. Its bytes are at hand, or a writer of lookup dependencies makes them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PayloadSection<'a> {
    input: CSecInput,
    bytes: PhantomData<&'a [u8]>,
}

impl<'a> PayloadSection<'a> {
    pub fn new(tag: SiftSectionTag, bytes: &'a [u8]) -> Self {
        let input =
            CSecInput { tag: tag as u16, data: bytes.as_ptr(), len: bytes.len() as u64, ..CSecInput::default() };
        Self { input, bytes: PhantomData }
    }

    /// The section that C or a writer described, or `None` if it has no content.
    ///
    /// # Safety
    /// The content stays in place for `'a`. A writer of lookup dependencies fills a section that has no bytes.
    pub fn from_input(input: CSecInput) -> Option<Self> {
        (!input.data.is_null() || input.fill.is_some()).then_some(Self { input, bytes: PhantomData })
    }

    crate::scope::store::pg::pg_safe_methods! {
            /// The bytes, or `None` if they are made while the payload is written.
            pub bytes(&self) -> Option<&'a [u8]> => {
    // SAFETY: `new` and `from_input` have the bytes in place for `'a`.
            (!self.input.data.is_null()).then(|| { opt_slice(self.input.data, self.input.len as usize) })
            };
        }

    pub const fn tag(&self) -> u16 {
        self.input.tag
    }

    pub const fn is(&self, tag: SiftSectionTag) -> bool {
        self.input.tag == tag as u16
    }

    const fn writer(&self) -> *mut SiftLookupDepsWriter {
        if self.input.fill.is_some() { self.input.fill_arg.cast() } else { ptr::null_mut() }
    }

    crate::scope::store::pg::pg_safe_methods! {
            /// Whether lookup dependencies come with the granules of each key.
            has_reverse_deps(&self) -> bool => {
    match self.bytes() {
                Some(bytes) => section_flags(bytes) & SIFT_LDEP_HDR_HAS_RDEP != 0,
                // SAFETY: `from_input` requires a live writer.
                None => { sift_deps_writer_has_rdep(self.writer().as_ref()) },
            }
            };
        }

    /// Ends the writer of the section, if one makes it.
    pub fn close(self) -> Result<(), SiftError> {
        if self.input.fill.is_none() {
            return Ok(());
        }
        // SAFETY: as above, and the section is gone afterwards.
        Ok(guard(|| unsafe { sift_deps_writer_close(self.writer().as_mut()) })?)
    }
}

/// What a payload says about itself beside its sections.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PayloadShape {
    pub level: u16,
    pub ncols: c_int,
    pub rows: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
}

/// The sections of a payload, in the order that they are written.
#[derive(Debug, Default)]
pub(crate) struct Payload<'a> {
    sections: [CSecInput; MAX_SECTIONS],
    len: usize,
    bytes: PhantomData<&'a [u8]>,
}

impl<'a> Payload<'a> {
    pub fn new(first: PayloadSection<'a>) -> Self {
        let mut payload = Self::default();
        payload.push(first);
        payload
    }

    pub fn push(&mut self, section: PayloadSection<'a>) {
        self.sections[self.len] = section.input;
        self.len += 1;
    }

    /// Adds the section that `part` has of `tag`, if it has one.
    ///
    /// # Safety
    /// `part` is an open part of `index`, and the current context outlives the payload.
    pub fn push_copy(&mut self, index: &HostRel, part: &'a CSiftPart, tag: SiftSectionTag) -> Result<(), SiftError> {
        let bytes = part_section(index, part, tag as u16)?;
        if let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) {
            self.push(PayloadSection::new(tag, bytes));
        }
        Ok(())
    }

    crate::scope::store::pg::pg_safe_methods! {
            /// Adds the dictionaries of the `ncols` columns, if there are any.
            ///
            /// # Safety
            /// `dicts` has `ncols` dictionaries or nulls, and the current context outlives the payload.
            pub push_dicts(&mut self, dicts: *const *const SiftDictEnc, ncols: c_int, compress_alg: c_int,) -> Result<(), SiftError> => {
    // SAFETY: the caller upholds the same contract.
            let encs: Vec<_> = { opt_slice(dicts, ncols as usize) }
                .iter()
                .map(|d| { d.cast::<sift_pg_f2_storage::storage::abi::base::CDictEnc>().as_ref() })
                .collect();
            let made = guard(|| sift_dicts_section(&encs, compress_alg, &Default::default()))?;
            if made.len > 0 {
                // SAFETY: the buffer has its length, and nobody else has it.
                let bytes = { opt_slice(made.data.cast::<u8>(), made.len as usize) };
                self.push(PayloadSection::new(SiftSectionTag::SecDicts, bytes));
            }
            Ok(())
            };
        }

    pub fn iter(&self) -> impl Iterator<Item = PayloadSection<'a>> {
        self.sections[..self.len].iter().map(|&input| PayloadSection { input, bytes: PhantomData })
    }

    fn part_in(&self, shape: PayloadShape) -> CPartIn {
        CPartIn {
            part_id: SIFT_DERIVED_PART_ID,
            level: shape.level,
            ncols: shape.ncols as u16,
            nrows: shape.rows,
            ngranules: shape.ngranules,
            granule_rows: shape.granule_rows,
            sections: self.sections.as_ptr(),
            nsections: self.len as c_int,
            inline_extent_cap: -1,
            ..CPartIn::default()
        }
    }

    fn put(
        &self,
        index: &HostRel,
        part_gen: u64,
        input: CPartIn,
        record: &mut SiftDerivedRecord,
        blocks: Option<&mut UncommittedGuard>,
    ) -> Result<(), SiftError> {
        let mut written: SiftPartDesc = FromZeros::new_zeroed();
        // SAFETY: the relation is open, the sections live as long as the payload, and both types are the same row.
        unsafe {
            let desc = sift_r3_part_write(index, &CPartIn { part_gen, ..input })?;
            (&raw mut written).cast::<sift_pg_f2_storage::storage::abi::base::CPartDesc>().write(desc);
        }
        (record.link.derived_gen, record.part) = (part_gen, written);
        if let Some(blocks) = blocks {
            blocks.track_part(&record.part, SIFT_DERIVED_PART_ID)?;
        }
        if let Some(deps) = self.iter().find(|section| section.is(SiftSectionTag::SecLookupDeps)) {
            // SAFETY: as above.
            guard(|| sift_lookup_deps_note_written(index.as_ptr(), deps.has_reverse_deps()))?;
        }
        Ok(())
    }

    /// Writes granules that move to another part. They are under a new generation, which `record` gets.
    /// `blocks` gives the part back if the refresh fails.
    pub fn relink(
        &self,
        index: &HostRel,
        shape: PayloadShape,
        record: &mut SiftDerivedRecord,
        blocks: &mut UncommittedGuard,
    ) -> Result<(), SiftError> {
        self.put(index, next_generation(index)?, self.part_in(shape), record, Some(blocks))
    }

    /// Writes the payload under a new generation, which `record` gets. `blocks` gives it back if the refresh fails.
    pub fn write(
        &self,
        index: &HostRel,
        shape: PayloadShape,
        record: &mut SiftDerivedRecord,
        blocks: &mut UncommittedGuard,
    ) -> Result<(), SiftError> {
        self.write_as(index, next_generation(index)?, shape, record, blocks)
    }

    /// Writes the payload under `part_gen`, for sections that name it.
    pub fn write_as(
        &self,
        index: &HostRel,
        part_gen: u64,
        shape: PayloadShape,
        record: &mut SiftDerivedRecord,
        blocks: &mut UncommittedGuard,
    ) -> Result<(), SiftError> {
        self.put(index, part_gen, self.part_in(shape), record, Some(blocks))?;
        #[cfg(feature = "testing")]
        count_written(record);
        Ok(())
    }

    /// Writes the payload of a source at the end of the file, for a build that may keep its parts in a list.
    pub fn write_source(
        &self,
        index: &HostRel,
        shape: PayloadShape,
        record: &mut SiftDerivedRecord,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let listed = build.ledger.output.pending.is_some();
        let blocks = (!listed).then_some(&mut build.guard);
        self.put(index, next_generation(index)?, CPartIn { bulk_tail: true, ..self.part_in(shape) }, record, blocks)?;
        #[cfg(feature = "testing")]
        count_written(record);
        Ok(())
    }

    /// Makes a part of the payload that is in no file. It lives in the current context.
    pub fn in_memory(
        &self,
        index: &HostRel,
        shape: PayloadShape,
    ) -> Result<(*const CSiftPart, SiftPartDesc), SiftError> {
        let (desc, part) = unsafe {
            let (written, part) = sift_r3_part_in_memory(Some(index), &self.part_in(shape))?;
            (*ptr::from_ref(&written).cast::<SiftPartDesc>(), part)
        };
        let part = part.into_raw().cast_const();
        Ok((part, desc))
    }
}

/// The flags of a section, which every section has behind its magic and its version.
pub(crate) fn section_flags(section: &[u8]) -> u16 {
    section.get(6..8).map_or(0, |flags| u16::from_ne_bytes([flags[0], flags[1]]))
}

/// A generation that no part of the index has.
pub(crate) fn next_generation(index: &HostRel) -> Result<u64, SiftError> {
    new_gen_inner(index, 1)
}

crate::scope::store::pg::pg_safe_fns! {
    /// Opens a payload in the current context.
    ///
    /// # Safety
    /// `part` is a payload of `index`, and nobody uses it once the current context is gone.
    pub(crate) open_payload(index: &HostRel, part: &SiftPartDesc) -> Result<*const CSiftPart, SiftError> => {
// SAFETY: the caller upholds the same contract.
    Ok(guard(|| { sift_part_open_desc(index.as_ptr(), part, SIFT_DERIVED_PART_ID).cast_const() })?)
    };
}

#[cfg(feature = "testing")]
fn count_written(record: &SiftDerivedRecord) {
    // SAFETY: a counter of this backend.
    unsafe { sift_preagg_refresh_stats.payload_bytes_written += record.part.nbytes as i64 };
}
