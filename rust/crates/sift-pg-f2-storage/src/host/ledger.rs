//! Reads the records of a derived index wherever they are kept.
use super::{DerivedPayloadRange, LedgerHint, RecordSort, SiftDerivedLedger, SiftDerivedRecord};
use sift_f2_derived::host_io::DerivedRecReader;
use sift_f2_derived::host_io::ledger_queries::{granule_record_pos_io, lower_bound_io};
use sift_f2_derived::record::{DerivedRecord, is_synthetic_gen};
use sift_f2_wire::abi_consts::derived_cube::{SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_GRANULE_PAYLOAD};
use sift_f2_wire::abi_consts::shared::{F2C_PV_DER_LEDGER_GENS, F2C_PV_DER_LOWER, F2C_PV_RECORD_AT};
use sift_f2_wire::caps::SIFT_DERIVED_PAYLOAD_SLICE;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::spool::RecordSpool;

/// A payload that was built and is not published. An aborted refresh gives its blocks back.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PendingPart {
    pub pgen: u64,
    pub block: u32,
}
sift_pg_base::from_zeros!(PendingPart);

/// Where a refresh puts the records it makes, and what it knows of them without a read.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedOutput {
    pub records: Option<RecordSpool<SiftDerivedRecord>>,
    pub sort: Option<RecordSort>,
    pub pending: Option<RecordSpool<PendingPart>>,
    pub last_gen: u64,
    /// Whether the ledger has an output. Otherwise its records are where they were read to.
    pub open: bool,
    pub lookup_refs: bool,
    pub has_slices: bool,
    pub has_contrib_nodes: bool,
}

impl From<DerivedRecord> for SiftDerivedRecord {
    fn from(record: DerivedRecord) -> Self {
        let DerivedRecord { link, part, granule, payload_slice, lookup_stamp } = record;
        Self { link, part, granule, payload_slice, lookup_stamp }
    }
}

impl SiftDerivedRecord {
    pub const fn is_slice(&self) -> bool {
        self.link.flags & SIFT_DERIVED_PAYLOAD_SLICE != 0
    }

    /// The first granule of the payload that this record is about.
    pub const fn slice_offset(&self) -> u32 {
        if self.is_slice() { self.payload_slice & 0xFFFF } else { 0 }
    }

    pub const fn granule_span(&self) -> u32 {
        if self.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD != 0 {
            1
        } else if self.is_slice() {
            self.payload_slice >> 16
        } else {
            self.part.ngranules
        }
    }

    pub const fn payload_range(&self) -> DerivedPayloadRange {
        DerivedPayloadRange {
            payload_id: self.link.derived_gen,
            logical_start: self.granule,
            physical_start: self.slice_offset(),
            len: self.granule_span(),
        }
    }

    /// Whether both records are about the same stored payload.
    pub const fn shares_payload(&self, other: &Self) -> bool {
        self.link.derived_gen != 0
            && self.link.derived_gen == other.link.derived_gen
            && self.part.header_blk == other.part.header_blk
    }

    /// Makes the record speak of `len` of its granules from `start` alone. It stays as it is when it cannot.
    #[must_use]
    pub fn cut(&mut self, start: u32, len: u32, prorate_rows: bool) -> bool {
        let range = self.payload_range();
        let ends = [(start, len), (range.logical_start, range.len)].map(|(at, len)| u64::from(at) + u64::from(len));
        if len == 0 || start < range.logical_start || ends[0] > ends[1] {
            return false;
        }
        if start == range.logical_start && len == range.len {
            return true;
        }
        let physical = range.physical_start + (start - range.logical_start);
        if self.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD != 0
            || range.payload_id == 0
            || physical > u32::from(u16::MAX)
            || len > u32::from(u16::MAX)
            || u64::from(physical) + u64::from(len) > u64::from(self.part.ngranules)
        {
            return false;
        }
        if prorate_rows {
            self.part.nrows = self.part.nrows * u64::from(len) / u64::from(range.len);
        }
        self.part.ndead = 0;
        self.granule = start;
        self.link.flags |= SIFT_DERIVED_PAYLOAD_SLICE;
        self.payload_slice = len << 16 | physical;
        true
    }
}

impl SiftDerivedLedger {
    /// The number of records.
    pub const fn len(&self) -> usize {
        if self.n > 0 { self.n as usize } else { 0 }
    }

    pub const fn is_empty(&self) -> bool {
        self.n <= 0
    }

    /// The spool of the records, unless they are in memory or in a sort.
    pub const fn spool(&self) -> Option<RecordSpool<SiftDerivedRecord>> {
        if self.output.records.is_some() { self.output.records } else { self.input }
    }

    /// Whether the records are kept, rather than only counted.
    pub const fn has_records(&self) -> bool {
        self.spool().is_some() || self.records.count() > 0
    }

    pub fn record(&self, at: usize) -> Result<SiftDerivedRecord, SiftError> {
        self.spool().map_or_else(|| Ok(self.records[at]), |spool| spool.read_at(at))
    }

    /// The position of the first record of `src_gen` or of a later source.
    pub fn lower(&self, src_gen: u64) -> Result<usize, SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_DER_LOWER);
        if self.spool().is_none() && !self.records.is_empty() {
            return Ok(self.records.partition_point(|record| record.link.src_gen < src_gen));
        }
        let (hint, mut records) = (self.hint.get(), self);
        let known = hint.src_gen != 0;
        let at = lower_bound_io(&mut records, self.len(), known, hint.pos.max(0) as usize, hint.src_gen, src_gen)?;
        if !self.is_empty() {
            self.hint.set(LedgerHint { src_gen, pos: at as i32 });
        }
        Ok(at)
    }

    /// The record at `at` when it is of `src_gen`. `at` then moves to the next one.
    pub fn next_of(&self, src_gen: u64, at: &mut usize) -> Result<Option<SiftDerivedRecord>, SiftError> {
        if *at >= self.len() {
            return Ok(None);
        }
        let record = self.record(*at)?;
        if record.link.src_gen != src_gen {
            return Ok(None);
        }
        *at += 1;
        Ok(Some(record))
    }

    fn at(&self, at: usize, src_gen: u64) -> Result<Option<(usize, SiftDerivedRecord)>, SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_RECORD_AT);
        Ok(self.next_of(src_gen, &mut { at })?.map(|record| (at, record)))
    }

    /// How many parts of the base the records are about.
    pub fn source_count(&self) -> Result<i32, SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_DER_LEDGER_GENS);
        if !self.gens_valid.get() {
            let (mut sources, mut last) = (0, 0);
            for at in 0..self.len() {
                let src_gen = self.record(at)?.link.src_gen;
                sources += i32::from(!is_synthetic_gen(src_gen) && src_gen != last);
                last = src_gen;
            }
            self.gens.set(sources);
            self.gens_valid.set(true);
        }
        Ok(self.gens.get())
    }

    /// The first record of a source, and its position.
    pub fn find(&self, src_gen: u64) -> Result<Option<(usize, SiftDerivedRecord)>, SiftError> {
        self.at(self.lower(src_gen)?, src_gen)
    }

    /// The record that says what is known of a granule of a source, and its position.
    pub fn find_granule(&self, src_gen: u64, granule: u32) -> Result<Option<(usize, SiftDerivedRecord)>, SiftError> {
        if self.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return self.find(src_gen);
        }
        let mut records = self;
        self.at(granule_record_pos_io(&mut records, self.len(), src_gen, granule)?, src_gen)
    }
}

type RecordBytes = [u8; size_of::<SiftDerivedRecord>()];

impl DerivedRecReader for &SiftDerivedLedger {
    fn raw_slice(&self) -> Option<&[RecordBytes]> {
        // SAFETY: a record is an array of bytes without padding.
        (self.spool().is_none() && self.output.sort.is_none() && !self.records.is_empty())
            .then(|| unsafe { sift_pg_base::guard::opt_slice(self.records.as_ptr().cast(), self.records.len()) })
    }

    fn get_raw(&mut self, at: usize) -> Result<RecordBytes, SiftError> {
        self.record(at).map(|record| {
            let mut raw = [0u8; size_of::<SiftDerivedRecord>()];
            // SAFETY: as in `raw_slice`.
            unsafe {
                sift_pg_base::guard::copy_opt(core::ptr::from_ref(&record).cast::<u8>(), raw.as_mut_ptr(), raw.len())
            };
            raw
        })
    }
}
