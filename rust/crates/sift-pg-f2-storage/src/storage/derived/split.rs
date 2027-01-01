//! Splits what a refresh has to build again into ranges of granules, and carries over the records that are still right.
use crate::f2::consts::{SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_SRC_PATCHED};
use crate::f2::storage::abi::base::{CGranuleDesc, SIFT_PART_FLAG_DV_SETTLED};
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_RETAINED,
};
use crate::f2::storage::abi::{
    INVALID_BLOCK_NUMBER, PartViewRef, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS,
    SIFT_DERIVED_UNSETTLED_DV, sift_part_granule_dir,
};
use crate::f2::storage::compact::lineage::{CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftCompactLineageView};
use crate::f2::storage::compact::runner::xform_lineage_api::sift_compact_lineage_read_for_ledger;
use crate::f2::storage::l0::delvec::api::sift_dv_read;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::part::base::api::sift_part_open_desc;
use crate::host::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use core::cmp::Reverse;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_derived::dir_codec::{dirty_range_bisect_mid, range_count_dirty, range_has_dirty};

use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CDv;

const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1 << 1;
const SIFT_CLNG_GRAN_FOLDED: u32 = 1 << 2;
const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1 << 3;
/// A record with one of these says something of its source that does not hold for the part compaction made of it.
const BOUND_TO_SOURCE: u32 = SIFT_DERIVED_SRC_PATCHED
    | SIFT_DERIVED_UNSETTLED_DV
    | SIFT_DERIVED_GRANULE_PAYLOAD
    | SIFT_DERIVED_BATCH_CD
    | SIFT_DERIVED_BASE_DICT_REF
    | SIFT_DERIVED_LOOKUP_STAMPS;
const NO_PRIOR: c_int = -1;

/// Granules of one source part to build again. The workers of a parallel refresh read it in shared memory.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DirtyRange {
    pub part_idx: c_int,
    pub first: u32,
    pub end: u32,
    /// The record in [`RangeSplit::priors`] that these granules had, or -1.
    pub prior_idx: c_int,
}
const _: () = assert!(size_of::<DirtyRange>() == 16);
sift_pg_base::from_zeros!(DirtyRange);

/// A source part whose records are out of date, and its place in the plan.
#[derive(Copy, Clone, Debug)]
pub struct StalePart<'a> {
    pub at: c_int,
    pub source: &'a SiftDerivedSourcePart,
    /// A bit for each granule that changed. Any of them may have when it is not known.
    pub dirty: Option<&'a [u64]>,
}

impl StalePart<'_> {
    fn is_dirty(&self, first: u32, span: u32) -> bool {
        range_has_dirty(self.dirty, first, span)
    }

    const fn range(&self, first: u32, end: u32, prior_idx: c_int) -> DirtyRange {
        DirtyRange { part_idx: self.at, first, end, prior_idx }
    }

    const fn has_deletes(&self) -> bool {
        self.source.part.dv_blk != INVALID_BLOCK_NUMBER
    }

    const fn is_unsettled(&self) -> bool {
        self.has_deletes() && self.source.part.flags & SIFT_PART_FLAG_DV_SETTLED as u16 == 0
    }
}

/// An open part and its granules.
#[derive(Copy, Clone)]
struct SplitSourcePart<'a> {
    part: PartViewRef<'a>,
    granules: &'a [CGranuleDesc],
}

impl<'a> SplitSourcePart<'a> {
    fn open(base: &HostRel, source: &SiftDerivedSourcePart, cx: McxtRef<'a>) -> Result<Option<Self>, SiftError> {
        // SAFETY: the relation is open, the descriptor is of a part of it, and what is read lives in the context.
        Ok(cx.switch(|| {
            guard(|| unsafe {
                let part = sift_part_open_desc(base.as_ptr(), (&raw const source.part).cast(), source.part_id);
                PartViewRef::from_ptr(part).map(|part| Self {
                    part,
                    granules: opt_slice(sift_part_granule_dir(base, part.as_ptr()), part.ngranules() as usize),
                })
            })
        })?)
    }

    fn deletes(
        &self,
        base: &HostRel,
        source: &SiftDerivedSourcePart,
        cx: McxtRef<'a>,
    ) -> Result<Option<&'a CDv>, SiftError> {
        let rows = cx.alloc_zeroed_slice(self.granules.len().max(1))?;
        for (rows, granule) in rows.iter_mut().zip(self.granules) {
            *rows = granule.nrows;
        }
        let rows = rows.as_ptr();
        // SAFETY: as in `open`; there is a count of rows for each granule of the part.
        Ok(cx.switch(|| {
            guard(|| unsafe {
                sift_dv_read(base.as_ptr(), (&raw const source.part).cast(), source.part_id, rows).as_ref()
            })
        })?)
    }
}

/// What a part that compaction wrote says of the granules it was made from.
struct Lineage<'a> {
    sources: &'a [CSiftCompactLineageSrc],
    granules: &'a [CSiftCompactLineageGran],
    /// Which columns changed on the way, a set for each granule.
    changed: &'a [u64],
}

impl<'a> Lineage<'a> {
    fn read(
        base: &HostRel,
        part: SplitSourcePart<'a>,
        previous: &SiftDerivedLedger,
    ) -> Result<Option<Self>, SiftError> {
        let mut view = CSiftCompactLineageView::new_zeroed();
        // SAFETY: the relation and the part are open, and the view has the arrays that its header counts.
        Ok(guard(|| unsafe {
            let known = sift_compact_lineage_read_for_ledger(
                base,
                part.part.as_ptr(),
                ptr::from_ref(previous).cast(),
                &raw mut view,
            );
            let granules = view.hdr.ngranules as usize;
            (known && !view.grans.is_null() && granules >= part.granules.len()).then(|| Self {
                sources: opt_slice(view.sources, view.hdr.nsources as usize),
                granules: opt_slice(view.grans, granules),
                changed: if view.gran_att_bloom.is_null() { &[] } else { opt_slice(view.gran_att_bloom, granules) },
            })
        })?)
    }

    /// The record of `previous` that is right for a granule as it is now, and its position.
    fn record(
        &self,
        previous: &SiftDerivedLedger,
        att_bloom: u64,
        granule: u32,
    ) -> Result<Option<(usize, SiftDerivedRecord)>, SiftError> {
        let from = &self.granules[granule as usize];
        let has = |flags| from.flags & flags != 0;
        let columns_kept = !has(SIFT_CLNG_GRAN_COL_LINEAGE | SIFT_CLNG_GRAN_FOLDED)
            || att_bloom != 0 && self.changed.get(granule as usize).is_some_and(|changed| changed & att_bloom == 0);
        let rows_kept = has(SIFT_CLNG_GRAN_EXACT) && !has(SIFT_CLNG_GRAN_DV_EXCISED) && from.src_granule == granule;
        let source = self.sources.get(from.src_idx as usize).filter(|_| columns_kept && rows_kept);
        let Some(source) = source else { return Ok(None) };
        let deletes = if has(SIFT_CLNG_GRAN_COL_LINEAGE) { (0, 0) } else { (source.dv_gen, source.ndead) };
        Ok(previous.find_granule(source.src_gen, granule)?.filter(|(_, record)| {
            let link = &record.link;
            link.derived_gen != 0
                && link.flags & BOUND_TO_SOURCE == 0
                && (link.src_dv_gen, link.src_ndead) == deletes
                && record.payload_range().contains(granule)
        }))
    }
}

/// The work of one refresh: what stays and what is built again. Its arrays are in the context it was made with.
#[derive(Debug)]
pub struct RangeSplit<'a> {
    cx: McxtRef<'a>,
    carried: CountedArray<SiftDerivedRecord>,
    dirty: CountedArray<DirtyRange>,
    priors: CountedArray<SiftDerivedRecord>,
}

impl<'a> RangeSplit<'a> {
    pub fn new_in(cx: McxtRef<'a>) -> Self {
        Self { cx, carried: CountedArray::default(), dirty: CountedArray::default(), priors: CountedArray::default() }
    }

    /// Records that are right as they are here.
    pub fn carried(&self) -> &[SiftDerivedRecord] {
        &self.carried
    }

    pub fn dirty(&self) -> &[DirtyRange] {
        &self.dirty
    }

    /// Records of granules that changed. Their payloads can still give the part of a result that did not.
    pub fn priors(&self) -> &[SiftDerivedRecord] {
        &self.priors
    }

    fn carry(&mut self, record: SiftDerivedRecord) -> Result<(), SiftError> {
        // SAFETY: only this value has the array, and the context outlives it.
        unsafe { self.carried.push_sole(self.cx, record) }
    }

    fn rebuild(&mut self, range: DirtyRange) -> Result<(), SiftError> {
        // SAFETY: as in `carry`.
        unsafe { self.dirty.push_sole(self.cx, range) }
    }

    fn keep_prior(&mut self, record: SiftDerivedRecord) -> Result<c_int, SiftError> {
        let at = self.priors.count();
        // SAFETY: as in `carry`.
        unsafe { self.priors.push_sole(self.cx, record) }?;
        Ok(at)
    }

    /// Takes a part that is built again as a whole.
    pub fn add_part(
        &mut self,
        previous: &SiftDerivedLedger,
        part: StalePart<'_>,
        has_old: bool,
    ) -> Result<(), SiftError> {
        let old = if has_old { previous.find(part.source.part.part_gen)? } else { None };
        let prior = match old {
            Some((_, record)) if record.link.derived_gen != 0 => self.keep_prior(record)?,
            _ => NO_PRIOR,
        };
        self.rebuild(part.range(0, part.source.part.ngranules.max(1), prior))
    }

    /// Splits a part of which the granules before `start` are done.
    ///
    /// False when its records do not cover those. The split is then of no use.
    pub fn split_part(
        &mut self,
        base: &HostRel,
        previous: &SiftDerivedLedger,
        part: StalePart<'_>,
        att_bloom: u64,
        start: u32,
    ) -> Result<bool, SiftError> {
        let (part_gen, ngranules) = (part.source.part.part_gen, part.source.part.ngranules);
        let start = if start < ngranules { start } else { 0 };
        let mut at = previous.lower(part_gen)?;
        let mut next = previous.next_of(part_gen, &mut at)?;
        let mut covered = 0;
        loop {
            if covered >= start {
                break;
            }
            let Some(mut record) = next else { return Ok(false) };
            let range = record.payload_range();
            let end = range.end();
            let fits = range.len != 0 && range.logical_start == covered;
            if !fits || end > start && !record.cut(covered, start - covered, true) {
                return Ok(false);
            }
            self.carry(record)?;
            covered = end.min(start);
            if end <= start {
                next = previous.next_of(part_gen, &mut at)?;
            }
        }
        let Some(mut record) = next.filter(|_| part.dirty.is_some()) else {
            if start == 0 && self.split_by_lineage(base, previous, part, att_bloom)? {
                return Ok(true);
            }
            self.rebuild(part.range(start, ngranules, NO_PRIOR))?;
            return Ok(true);
        };
        let mut opened = None;
        loop {
            let range = record.payload_range();
            let first = range.logical_start.max(start);
            if first > covered {
                self.rebuild(part.range(covered, first, NO_PRIOR))?;
            }
            self.split_record(base, part, record, first, &mut opened)?;
            covered = range.end();
            match previous.next_of(part_gen, &mut at)? {
                Some(following) => record = following,
                None => break,
            }
        }
        if covered < ngranules {
            self.rebuild(part.range(covered, ngranules, NO_PRIOR))?;
        }
        Ok(true)
    }

    /// Splits the granules of one record from `first` on.
    fn split_record(
        &mut self,
        base: &HostRel,
        part: StalePart<'_>,
        record: SiftDerivedRecord,
        first: u32,
        opened: &mut Option<SplitSourcePart<'a>>,
    ) -> Result<(), SiftError> {
        let (range, flags, ngranules) = (record.payload_range(), record.link.flags, part.source.part.ngranules);
        let end = range.end();
        let has_payload = range.payload_id != 0 && flags & SIFT_DERIVED_GRANULE_PAYLOAD == 0;
        let batched = has_payload && end <= ngranules;
        let deletes_open =
            part.is_unsettled() && (record.link.src_dv_gen == 0 || flags & SIFT_DERIVED_UNSETTLED_DV != 0);
        let mut kept = record;
        kept.link.flags = flags & !SIFT_DERIVED_UNSETTLED_DV
            | if deletes_open { SIFT_DERIVED_UNSETTLED_DV } else { 0 }
            | SIFT_DERIVED_BATCH_DV;
        let span = end.saturating_sub(first);
        let clean = batched && !part.is_dirty(first, span);
        if clean && (first == range.logical_start || kept.cut(first, span, true)) {
            return self.carry(kept);
        }
        let prior = if has_payload { self.keep_prior(record)? } else { NO_PRIOR };
        // SAFETY: a setting that only the main thread of a backend writes.
        let by_runs = batched
            && !clean
            && flags & SIFT_DERIVED_BATCH_DV != 0
            && ngranules <= u32::from(u16::MAX)
            && unsafe { sift_format_write_ceiling } >= 4;
        if by_runs && opened.is_none() {
            *opened = SplitSourcePart::open(base, part.source, self.cx)?;
        }
        let Some(open) = opened.filter(|_| by_runs) else {
            return self.rebuild(part.range(first, end, prior));
        };
        let mut at = first;
        loop {
            if at >= end {
                break;
            }
            let dirty = part.is_dirty(at, 1);
            let len = (at..end).take_while(|&granule| part.is_dirty(granule, 1) == dirty).count() as u32;
            let mut kept = kept;
            kept.part.nrows = rows_of(open.granules, at, len);
            if !dirty && kept.cut(at, len, false) {
                self.carry(kept)?;
            } else {
                self.rebuild(part.range(at, at + len, prior))?;
            }
            at += len;
        }
        Ok(())
    }

    /// Splits a part without records by what is known of the parts it was compacted from. False when nothing is.
    fn split_by_lineage(
        &mut self,
        base: &HostRel,
        previous: &SiftDerivedLedger,
        part: StalePart<'_>,
        att_bloom: u64,
    ) -> Result<bool, SiftError> {
        let desc = &part.source.part;
        if previous.is_empty() || part.source.patched || desc.col_delta_nblocks != 0 {
            return Ok(false);
        }
        let Some(open) = SplitSourcePart::open(base, part.source, self.cx)? else { return Ok(false) };
        let Some(lineage) = Lineage::read(base, open, previous)? else { return Ok(false) };
        let mut deletes = None;
        if part.has_deletes() && part.dirty.is_none() {
            deletes = open.deletes(base, part.source, self.cx)?;
            if deletes.is_none() {
                return Ok(false);
            }
        }
        let still_right = |granule| {
            let dirty = match part.dirty {
                Some(_) => part.is_dirty(granule, 1),
                None => deletes.is_some_and(|deletes| has_dead_rows(deletes, granule)),
            };
            if dirty { Ok(None) } else { lineage.record(previous, att_bloom, granule) }
        };
        let (mut at, mut covered) = (0, 0);
        loop {
            if at >= desc.ngranules {
                break;
            }
            let Some((position, mut record)) = still_right(at)? else {
                at += 1;
                continue;
            };
            let range = record.payload_range();
            let source = lineage.granules[at as usize].src_idx;
            let mut end = at + 1;
            for g in (at + 1)..range.end().min(desc.ngranules) {
                if lineage.granules[g as usize].src_idx != source
                    || !still_right(g)?.is_some_and(|(other, _)| other == position)
                {
                    break;
                }
                end = g + 1;
            }
            record.link.src_gen = desc.part_gen;
            record.link.src_dv_gen = 0;
            record.link.src_ndead = 0;
            record.link.flags &= !(SIFT_DERIVED_RETAINED | SIFT_DERIVED_BATCH_DV);
            let whole = at == range.logical_start && end == range.end();
            if !whole {
                record.part.nrows = rows_of(open.granules, at, end - at);
            }
            if whole || record.cut(at, end - at, false) {
                if covered < at {
                    self.rebuild(part.range(covered, at, NO_PRIOR))?;
                }
                self.carry(record)?;
                covered = end;
            }
            at = end;
        }
        if covered > 0 && covered < desc.ngranules {
            self.rebuild(part.range(covered, desc.ngranules, NO_PRIOR))?;
        }
        Ok(covered > 0)
    }

    /// Halves the ranges with the most granules to build until there are `target` of them.
    pub fn bisect<'p>(
        &mut self,
        dirty_of: impl Fn(c_int) -> Option<&'p [u64]>,
        target: usize,
    ) -> Result<(), SiftError> {
        while self.dirty.len() < target {
            let counts = self.dirty.iter().enumerate().map(|(at, range)| {
                (range_count_dirty(dirty_of(range.part_idx), range.first, range.end.saturating_sub(range.first)), at)
            });
            let most = counts.filter(|&(count, _)| count > 1).max_by_key(|&(count, at)| (count, Reverse(at)));
            let Some((count, at)) = most else { break };
            // SAFETY: only this value has the array.
            let range = unsafe { &mut self.dirty.as_mut_slice()[at] };
            let half = dirty_range_bisect_mid(dirty_of(range.part_idx), range.first, range.end, count);
            let rest = DirtyRange { first: half, ..*range };
            range.end = half;
            self.rebuild(rest)?;
        }
        Ok(())
    }

    pub fn free(mut self) {
        // SAFETY: only this value has the arrays, and it ends here.
        unsafe {
            self.carried.free();
            self.dirty.free();
            self.priors.free();
        }
    }
}

fn has_dead_rows(deletes: &CDv, granule: u32) -> bool {
    // SAFETY: the deletes of a part are read as a whole.
    unsafe { sift_dv_granule(deletes, granule).as_ref() }.is_some_and(|granule| granule.ndead > 0)
}

fn rows_of(granules: &[CGranuleDesc], first: u32, len: u32) -> u64 {
    granules[first as usize..][..len as usize].iter().map(|granule| u64::from(granule.nrows)).sum()
}
