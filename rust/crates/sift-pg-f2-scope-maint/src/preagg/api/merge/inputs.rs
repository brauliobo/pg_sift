//! Stored summaries that become one: opens them, gives them common dictionaries, and merges their cells.
use super::PreaggMergeJob;
use crate::f2::preagg::common::{SIFT_DERIVED_PART_ID, SIFT_PREAGG_GRANULE, bms_is_member, sift_part_open_desc};
use crate::preagg::api::CPreaggMergePart;
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::api::engine_v2::sift_preagg_part_open_section;
use crate::preagg::api::merge_parts::{merge_parts, sift_preagg_merge_dictionary, sift_preagg_union_part_dicts};
use crate::preagg::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use crate::preagg::dict::{dict_enc_strings, part_dictionary};
use crate::preagg::distinct::SiftDictEnc;
use crate::preagg::images::Images;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::read_api::sift_derived_list_open;
use crate::preagg::merge::{PartCodes, SiftPreaggMergeDictsC};
use crate::preagg::payload::Payload;
use crate::shared::{CPreaggPart, PreaggCorrsOut, SiftPartDesc};
use core::cell::Cell;
use core::ffi::{CStr, c_int};
use core::ops::Range;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_preagg::merge_plan::compose_dict_remap;
use sift_f2_preagg::spec_parse::{build_dict_remap, find_missing_corr_dict_strings};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::host::SiftPartDictC;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_merge_width: u64;
}

/// Rows to take out of merged summaries, or to put into them.
#[derive(Clone, Copy)]
pub(super) struct Corrections<'a> {
    pub rows: &'a PreaggCorrsOut,
    pub filters: &'a [SiftPreaggCorrFilterC],
}

/// The number of granules that the header of a summary says.
pub(super) fn section_granules(section: &[u8]) -> u32 {
    u32::from_ne_bytes([section[8], section[9], section[10], section[11]])
}

/// Whether two lists were made with the same tables, columns and condition.
pub(super) fn same_lookup(a: &SiftDerivedListPart, b: &SiftDerivedListPart) -> bool {
    let key = |list: &SiftDerivedListPart| {
        let hdr = &list.hdr;
        (hdr.entity_relid, hdr.lookup_relid, hdr.fk_leaf, hdr.list_group1, hdr.bypass_leaf, hdr.n_out)
    };
    // SAFETY: the condition of an open list is null or a string.
    let condition =
        |list: &SiftDerivedListPart| unsafe { (!list.where_str.is_null()).then(|| CStr::from_ptr(list.where_str)) };
    key(a) == key(b) && a.hdr.n_out <= 2 && condition(a) == condition(b)
}

/// Open payloads whose summaries become one, and the dictionaries of the result.
pub(super) struct MergeInputs<'a> {
    cx: McxtRef<'a>,
    index: &'a HostRel,
    spec: &'a CPreaggIndexSpec,
    parts: &'a [*const CSiftPart],
    dicts: &'a mut [*mut SiftDictEnc],
    /// For each part and column, the map from its codes to those of the result. Null keeps the codes.
    maps: &'a mut [*const u32],
    derived_dicts: [*mut SiftDictEnc; 2],
    derived_maps: &'a mut [[*const u32; 2]],
}

impl<'a> MergeInputs<'a> {
    /// # Safety
    /// The parts are payloads of `index`, and `cx` is current. Here and below: a guard catches the errors that
    /// PostgreSQL raises.
    pub unsafe fn open<'p>(
        cx: McxtRef<'a>,
        index: &'a HostRel,
        spec: &'a CPreaggIndexSpec,
        parts: impl ExactSizeIterator<Item = &'p SiftPartDesc>,
    ) -> Result<Self, SiftError> {
        let opened = cx.alloc_zeroed_slice::<*const CSiftPart>(parts.len())?;
        for (slot, part) in opened.iter_mut().zip(parts) {
            // SAFETY: the caller upholds the same contract.
            *slot = unsafe { sift_part_open_desc(index.as_ptr(), part, SIFT_DERIVED_PART_ID) };
        }
        // SAFETY: as above.
        unsafe { Self::of_open(cx, index, spec, opened) }
    }

    /// # Safety
    /// As for [`open`](Self::open), and the parts are open.
    pub unsafe fn of_open(
        cx: McxtRef<'a>,
        index: &'a HostRel,
        spec: &'a CPreaggIndexSpec,
        parts: &'a [*const CSiftPart],
    ) -> Result<Self, SiftError> {
        let ncols = spec.plan.ncols.max(0) as usize;
        Ok(Self {
            cx,
            index,
            spec,
            parts,
            dicts: cx.alloc_zeroed_slice(ncols)?,
            maps: cx.alloc_zeroed_slice(ncols * parts.len())?,
            derived_dicts: [ptr::null_mut(); 2],
            derived_maps: cx.alloc_zeroed_slice(parts.len())?,
        })
    }

    pub const fn parts(&self) -> &'a [*const CSiftPart] {
        self.parts
    }

    pub const fn dicts(&self) -> &[*mut SiftDictEnc] {
        self.dicts
    }

    /// For each column, the map from the codes of a payload to those of the result.
    pub fn maps_of(&self, part: usize) -> &[*const u32] {
        let ncols = self.dicts.len();
        &self.maps[part * ncols..][..ncols]
    }

    pub const fn derived_dicts(&self) -> &[*mut SiftDictEnc; 2] {
        &self.derived_dicts
    }

    fn leaves(&self) -> impl Iterator<Item = c_int> + use<'a> {
        // SAFETY: the set belongs to the spec.
        unsafe { bms_iter(self.spec.dict_leaves.cast()) }
    }

    /// Whether a payload may have strings of a column that the base part has no dictionary of.
    fn is_image(&self, leaf: c_int) -> bool {
        // SAFETY: the set belongs to the spec.
        unsafe { bms_is_member(leaf, self.spec.image_leaves.cast()) }
    }

    pub fn has_images(&self) -> bool {
        self.leaves().any(|leaf| self.is_image(leaf))
    }

    fn map_mut(&mut self, part: usize, leaf: c_int) -> &mut *const u32 {
        &mut self.maps[part * self.dicts.len() + leaf as usize]
    }

    /// Takes the dictionaries of the merged base part, whose codes the payloads get. `source_of` says which source of
    /// the merge each payload is of. Returns `false` if a payload has a code that the base part lacks.
    pub fn take_base_dicts(
        &mut self,
        job: &PreaggMergeJob<'_>,
        source_of: impl Fn(usize) -> u32,
    ) -> Result<bool, SiftError> {
        for leaf in self.leaves() {
            let dict = job.dictionary(leaf)?;
            if dict.is_null() {
                return Ok(false);
            }
            self.dicts[leaf as usize] = dict;
            for part in 0..self.parts.len() {
                *self.map_mut(part, leaf) = match job.lineage.codes(source_of(part), leaf) {
                    super::DictMapLookup::Identity => ptr::null(),
                    super::DictMapLookup::Unmapped => return Ok(false),
                    super::DictMapLookup::Mapped { off, .. } => job.lineage.view.codes.wrapping_add(off as usize),
                };
            }
        }
        Ok(true)
    }

    /// Keeps the dictionaries of the only payload. Returns `false` if it lacks one.
    pub unsafe fn keep_dicts(&mut self) -> Result<bool, SiftError> {
        for leaf in self.leaves() {
            // SAFETY: the caller upholds the same contract.
            let dict = unsafe { part_dictionary(sift_pg_base::pg::held(self.index.as_ptr()), &*self.parts[0], leaf) }?;
            if dict.is_null() && !self.is_image(leaf) {
                return Ok(false);
            }
            self.dicts[leaf as usize] = dict;
        }
        Ok(true)
    }

    /// Makes dictionaries with the strings of all payloads. Returns `false` if a payload lacks one, or if they are
    /// too large.
    pub unsafe fn unite_dicts(&mut self) -> Result<bool, SiftError> {
        let (nparts, codes) = (self.parts.len(), self.cx.alloc_zeroed_slice::<*const u32>(self.parts.len())?);
        for leaf in self.leaves() {
            let (index, parts, image) = (self.index.as_ptr(), self.parts.as_ptr(), self.is_image(leaf));
            let (dict, maps) = (&mut self.dicts[leaf as usize], codes.as_mut_ptr());
            // SAFETY: the caller upholds the same contract, and there is a map for each part.
            if !unsafe {
                sift_preagg_union_part_dicts(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    leaf,
                    parts,
                    nparts as c_int,
                    image,
                    dict,
                    maps,
                )
            } {
                return Ok(false);
            }
            if !self.dicts[leaf as usize].is_null() {
                for (part, &codes) in codes.iter().enumerate() {
                    *self.map_mut(part, leaf) = codes;
                }
            }
        }
        Ok(true)
    }

    /// Makes dictionaries with the strings that the lists of the payloads got from lookup tables.
    ///
    /// # Safety
    /// As for [`open`](Self::open), and there is an open list for each part, all of the same lookup.
    pub unsafe fn unite_list_dicts(&mut self, lists: &[&SiftDerivedListPart]) -> Result<bool, SiftError> {
        let sources = self.cx.alloc_zeroed_slice::<*const SiftPartDictC>(lists.len())?;
        let ndicts = usize::from(lists[0].hdr.n_out).min(self.derived_dicts.len());
        for at in 0..ndicts {
            for (source, list) in sources.iter_mut().zip(lists) {
                *source = &raw const list.dict[at];
            }
            let merged = &mut self.derived_dicts[at];
            // SAFETY: the caller upholds the same contract.
            if !unsafe { sift_preagg_merge_dictionary(sources.as_ptr(), lists.len() as c_int, merged) } {
                return Ok(false);
            }
            // SAFETY: a merged dictionary was made for all lists, and has the codes of one behind those of the other.
            let Some(merged) = (unsafe { merged.as_ref() }) else {
                continue;
            };
            let mut first = 0;
            for (maps, list) in self.derived_maps.iter_mut().zip(lists) {
                // SAFETY: as above.
                maps[at] = unsafe { merged.row_codes.add(first) };
                first += list.dict[at].n as usize;
            }
        }
        Ok(true)
    }

    /// Adds the strings of corrected rows that the dictionaries lack. Returns `false` if one cannot be added.
    pub unsafe fn add_strings(&mut self, rows: &PreaggCorrsOut) -> Result<bool, SiftError> {
        // SAFETY: the rows have their spans and their payload, and the dictionaries were just made.
        let missing = unsafe {
            let spans: Vec<_> = rows.corrs.iter().map(|row| (row.payload_off, row.payload_len)).collect();
            let known: Vec<_> =
                self.dicts.iter().map(|dict| dict.as_ref().map(|dict| dict_enc_strings(dict))).collect();
            find_missing_corr_dict_strings(&spans, &rows.payload, &known)
        };
        if missing.is_empty() {
            return Ok(true);
        }
        let dicts = Cell::from_mut(self.cx.alloc_zeroed_slice(self.dicts.len())?).as_slice_of_cells();
        let mut images = Images::begin(self.cx, self.leaves().map(|leaf| leaf as usize), dicts)?;
        let mut grown = vec![false; dicts.len()];
        for &(leaf, string) in &missing {
            if !core::mem::replace(&mut grown[leaf], true) {
                // SAFETY: as above.
                let known = unsafe { self.dicts[leaf].as_ref().map(|dict| dict_enc_strings(dict)) }.unwrap_or_default();
                if known.iter().any(|string| images.intern(leaf, string).is_none()) {
                    return Ok(false);
                }
            }
            if images.intern(leaf, string).is_none() {
                return Ok(false);
            }
        }
        let grown = || grown.iter().enumerate().filter_map(|(leaf, &grown)| grown.then_some(leaf));
        images.finish(grown(), dicts)?;
        for leaf in grown() {
            // SAFETY: as above, and the new dictionary is complete.
            if !unsafe { self.replace_dict(leaf as c_int, dicts[leaf].get()) }? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Puts a dictionary in the place of one whose strings it all has.
    unsafe fn replace_dict(&mut self, leaf: c_int, dict: *const SiftDictEnc) -> Result<bool, SiftError> {
        let (cx, index, parts) = (self.cx, self.index.as_ptr(), self.parts);
        // SAFETY: the caller upholds the same contract. A map has an entry for each string of its part.
        unsafe {
            let (old, new) = (&*self.dicts[leaf as usize], &*dict);
            let Some(moved) = build_dict_remap(&dict_enc_strings(old), &dict_enc_strings(new)) else {
                return Ok(false);
            };
            let moved = &*cx.alloc_slice(&moved)?;
            for (at, &part) in parts.iter().enumerate() {
                let map = self.map_mut(at, leaf);
                if map.is_null() {
                    *map = moved.as_ptr();
                    continue;
                }
                let Some(own) = part_dictionary(&*index, &*part, leaf)?.as_ref() else {
                    return Ok(false);
                };
                let Some(codes) = compose_dict_remap(opt_slice(*map, own.n as usize), moved) else {
                    return Ok(false);
                };
                *map = cx.alloc_slice(&codes.collect::<Vec<_>>())?.as_ptr();
            }
        }
        self.dicts[leaf as usize] = dict.cast_mut();
        Ok(true)
    }

    fn dictionaries(&self) -> SiftPreaggMergeDictsC {
        SiftPreaggMergeDictsC {
            base: self.dicts.as_ptr().cast(),
            derived: self.derived_dicts.as_ptr().cast(),
            ncols: self.dicts.len() as c_int,
            nderived: self.derived_dicts.len() as c_int,
        }
    }

    fn part_codes(&self) -> Vec<PartCodes> {
        let codes = |(at, &derived)| PartCodes { base: self.maps_of(at).as_ptr().cast_mut(), derived };
        self.derived_maps.iter().enumerate().map(codes).collect()
    }

    /// Opens the summary that each payload has in the section of a tag. It is null if there is none.
    pub unsafe fn open_summaries(
        &self,
        tag_of: impl Fn(usize) -> SiftSectionTag,
    ) -> Result<&'a [*const CPreaggPart], SiftError> {
        let summaries = self.cx.alloc_zeroed_slice::<*const CPreaggPart>(self.parts.len())?;
        for (at, (summary, &part)) in summaries.iter_mut().zip(self.parts).enumerate() {
            // SAFETY: the caller upholds the same contract.
            *summary = unsafe {
                sift_preagg_part_open_section(
                    self.index.as_ptr().cast::<sift_abi::HostRel>().as_ref(),
                    part,
                    tag_of(at) as u16,
                )
            };
        }
        Ok(summaries)
    }

    /// Opens the list of each payload. Returns `None` if one lacks it, or if they are not of the same lookup.
    pub unsafe fn open_lists(&self) -> Result<Option<&'a [&'a SiftDerivedListPart]>, SiftError> {
        let mut lists: Vec<&SiftDerivedListPart> = Vec::with_capacity(self.parts.len());
        for &part in self.parts {
            // SAFETY: the caller upholds the same contract, and the list lives as long as its payload.
            let list = guard(|| unsafe { sift_derived_list_open(self.index.as_ptr(), part).as_ref() })?;
            let is_alike = |list: &&SiftDerivedListPart| lists.first().is_none_or(|first| same_lookup(first, list));
            let Some(list) = list.filter(|list| !list.preagg.is_null()).filter(is_alike) else {
                return Ok(None);
            };
            lists.push(list);
        }
        Ok(Some(self.cx.alloc_slice(&lists)?))
    }

    pub fn summaries_of(&self, lists: &[&SiftDerivedListPart]) -> Result<&'a [*const CPreaggPart], SiftError> {
        let summaries = self.cx.alloc_zeroed_slice::<*const CPreaggPart>(lists.len())?;
        summaries.iter_mut().zip(lists).for_each(|(summary, list)| *summary = list.preagg.cast_const().cast());
        Ok(summaries)
    }

    /// Merges the section of a tag that each payload has. Returns `None` if they cannot be merged.
    pub unsafe fn merge_sections(
        &self,
        tag_of: impl Fn(usize) -> SiftSectionTag,
        granularity: u8,
        corrections: Option<Corrections<'_>>,
    ) -> Result<Option<&'a [u8]>, SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: a counter of this backend.
        unsafe {
            sift_merge_width = sift_merge_width.max(self.parts.len() as u64);
        }
        // SAFETY: the caller upholds the same contract.
        let summaries = unsafe { self.open_summaries(tag_of) }?;
        // SAFETY: as above.
        unsafe { self.merge(summaries, |_| 0..0, granularity, corrections) }
    }

    /// Merges some granules of the summary that each payload has. An empty range is all of them.
    ///
    /// # Safety
    /// As for [`open`](Self::open), and the summaries are open or null.
    pub unsafe fn merge(
        &self,
        summaries: &[*const CPreaggPart],
        granules_of: impl Fn(usize) -> Range<u32>,
        granularity: u8,
        corrections: Option<Corrections<'_>>,
    ) -> Result<Option<&'a [u8]>, SiftError> {
        let codes = &*self.cx.alloc_slice(&self.part_codes())?;
        let input = |(at, (&part, codes)): (usize, (&*const CPreaggPart, &PartCodes))| {
            let granules = granules_of(at);
            let (first_gran, ngrans) = (granules.start, granules.len() as u32);
            CPreaggMergePart { rel: self.index.as_ptr(), part, first_gran, ngrans, codes: ptr::from_ref(codes) }
        };
        let inputs = &*self.cx.alloc_slice(&summaries.iter().zip(codes).enumerate().map(input).collect::<Vec<_>>())?;
        let dicts = self.dictionaries();
        // SAFETY: the caller upholds the same contract.
        let merged = unsafe { merge_parts(inputs, c_int::from(granularity), Some(&dicts)) };
        let (Some(section), Some(Corrections { rows, filters })) = (merged, corrections) else {
            return Ok(merged);
        };
        if !rows.complete {
            return Ok(None);
        }
        let (ngranules, by_granule) = (section_granules(section), granularity == SIFT_PREAGG_GRANULE as u8);
        // SAFETY: as above.
        Ok(unsafe {
            sift_preagg_apply_corrections(
                self.spec,
                section,
                dicts.base,
                ngranules,
                by_granule,
                (&rows.corrs, &rows.payload),
                filters,
            )
        })
    }

    /// Adds the dictionaries of the result to its payload.
    pub unsafe fn push_dicts(&self, payload: &mut Payload<'_>) -> Result<(), SiftError> {
        // SAFETY: the caller upholds the same contract.
        unsafe { payload.push_dicts(self.dicts.as_ptr().cast(), self.dicts.len() as c_int, 0) }
    }
}
