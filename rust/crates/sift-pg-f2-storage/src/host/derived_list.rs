//! An open derived list, and what its granules depend on.

use core::cell::{Cell, OnceCell};
use core::ffi::{CStr, c_char};
use core::ptr;

use sift_abi::{HostMemCtx, HostRel};
use sift_f2_derived::lookup::make_lookup_spec;
use sift_f2_derived::lookup::section::DepsSection;
use sift_f2_part::lookup::list_deps::ListDeps;
use sift_f2_wire::lookup_deps::{DepRef, DepRefs};
use sift_pg_col::host::types::CSiftPart;

#[cfg(feature = "testing")]
use super::sift_preagg_refresh_stats;
use super::{SiftConnStamp, SiftDerivedListHdr, SiftPartDictC};
use crate::f2::consts::{
    F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_V2_POOLED_VAL, F2C_PV_LDEP_V2_VALIDATE, SIFT_DERIVED_LIST_BYPASS_ONLY,
};
use crate::f2::storage::lookup::codecs::CLookupRawCubePart;
use crate::f2::storage::preagg::v2_wire::CPreaggPart;

const REF_VISIT: i32 = 34;
const VARINT_VISIT: i32 = 36;
const POOLED_REF_VARINTS: i32 = 5;

/// A list, its dictionaries and what was read of it live in `cx`. A part made from stamps alone has no `cx`.
#[derive(Debug)]
pub struct SiftDerivedListPart {
    pub cx: *mut HostMemCtx,
    pub source: *mut HostRel,
    pub part: *const CSiftPart,
    pub hdr: SiftDerivedListHdr,
    pub dict: [SiftPartDictC; 2],
    pub preagg: *mut CPreaggPart,
    pub where_str: *mut c_char,
    pub has_raw_cube: bool,
    pub lookup_stale: Cell<bool>,
    pub mvcc_cached: Cell<bool>,
    pub raw_cube: OnceCell<*mut CLookupRawCubePart>,
    list_deps: OnceCell<ListDeps<'static>>,
    section: OnceCell<Option<DepsSection<'static>>>,
    changed: OnceCell<Option<&'static [u8]>>,
}

impl SiftDerivedListPart {
    pub fn new(cx: Option<&HostMemCtx>, source: &HostRel, part: Option<&CSiftPart>, hdr: SiftDerivedListHdr) -> Self {
        Self {
            cx: sift_pg_base::pg::mem::context_ptr(cx),
            source: source.as_ptr(),
            part: part.map_or(ptr::null(), ptr::from_ref),
            hdr,
            dict: [SiftPartDictC::default(); 2],
            preagg: ptr::null_mut(),
            where_str: ptr::null_mut(),
            has_raw_cube: false,
            lookup_stale: Cell::new(false),
            mvcc_cached: Cell::new(false),
            raw_cube: OnceCell::new(),
            list_deps: OnceCell::new(),
            section: OnceCell::new(),
            changed: OnceCell::new(),
        }
    }

    /// A part that only answers whether its stamps are current. None keeps the stamp of `hdr`.
    ///
    /// # Safety
    /// `where_str` is null or a string that outlives the part.
    pub unsafe fn stamped(
        source: &HostRel,
        hdr: &SiftDerivedListHdr,
        where_str: Option<&CStr>,
        stamps: Option<&[SiftConnStamp; 2]>,
    ) -> Self {
        let mut list = Self::new(None, source, None, *hdr);
        if let Some(value) = where_str {
            list.where_str = value.as_ptr().cast_mut();
            list.hdr.where_str_len = value.count_bytes() as u32;
        }
        if let Some([entity, lookup]) = stamps {
            (list.hdr.entity_stamp, list.hdr.lookup_stamp) = (*entity, *lookup);
        }
        list
    }

    pub fn lookup_spec(&self) -> u64 {
        make_lookup_spec(self.hdr.lk_attr_attnum, self.hdr.lk_key_attnum[0], self.hdr.lk_key_attnum[1])
    }

    pub fn set_list_deps(&self, deps: ListDeps<'static>) {
        self.list_deps.get_or_init(|| deps);
    }

    pub fn set_section(&self, section: Option<DepsSection<'static>>) {
        self.section.get_or_init(|| section);
    }

    /// Whether the dependencies section was read, or the part is known to have none.
    pub fn deps_loaded(&self) -> bool {
        self.section.get().is_some()
    }

    /// What the list itself says. Empty when that was not read.
    pub fn list_deps(&self) -> ListDeps<'_> {
        self.list_deps.get().copied().unwrap_or_default()
    }

    pub fn section(&self) -> Option<&DepsSection<'_>> {
        self.section.get()?.as_ref()
    }

    /// The section, when it describes each granule.
    pub fn granule_section(&self) -> Option<&DepsSection<'_>> {
        self.section().filter(|section| section.has_slots())
    }

    /// The section says that no granule reads the lookup.
    pub fn is_bypass_only(&self) -> bool {
        self.section().is_some_and(DepsSection::is_bypass_only)
    }

    /// Whether the granule reads the lookup, by what was read of the dependencies.
    pub fn is_dependent(&self, g: u32) -> bool {
        match self.section() {
            Some(section) => section.is_dependent(g),
            None => {
                self.hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY == 0 && self.list_deps().is_dependent(g).unwrap_or(true)
            }
        }
    }

    /// Whether the part stores lookup rows by granule.
    pub fn stores_refs(&self) -> bool {
        self.granule_section().is_some() || self.list_deps().has_refs()
    }

    /// Bytes stored for the lookup rows of the granule.
    pub fn refs_len(&self, g: u32) -> usize {
        match self.granule_section() {
            Some(section) => section.slot(g).map_or(0, |slot| slot.refs_len as usize),
            None => self.list_deps().span(g).len(),
        }
    }

    /// The granules that a changed key touches, found once. None when the part cannot tell.
    pub fn changed_granules(&self, find: impl FnOnce() -> Option<&'static [u8]>) -> Option<&[u8]> {
        *self.changed.get_or_init(find)
    }
}

/// Opens a dependencies section and leaves the check of its slots to the readers. A `spec` of 0 is any lookup.
pub fn open_deps_section(bytes: &[u8], ngranules: u32, spec: u64) -> Result<DepsSection<'_>, &'static CStr> {
    count_validation();
    (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_LDEP_V2_VALIDATE);
    let section = DepsSection::open(bytes, ngranules)?;
    if section.is_pooled() {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_LDEP_V2_POOL_PARSE);
    }
    if spec == 0 { Ok(section) } else { section.about(spec) }
}

/// Opens a dependencies section and checks all of it.
pub fn check_deps_section(bytes: &[u8], ngranules: u32, spec: u64) -> Result<DepsSection<'_>, &'static CStr> {
    let section = open_deps_section(bytes, ngranules, 0)?;
    for _ in 0..section.check()? {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_LDEP_V2_POOLED_VAL);
    }
    if spec == 0 { Ok(section) } else { section.about(spec) }
}

fn count_validation() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_preagg_refresh_stats.deps_sec_validations += 1;
    }
}

/// Counts the lookup rows as they are read.
pub fn counted_refs<'a>(refs: DepRefs<'a>) -> impl Iterator<Item = Result<DepRef<'a>, &'static CStr>> {
    let varints = if refs.is_pooled() { POOLED_REF_VARINTS } else { 0 };
    refs.inspect(move |_| {
        (crate::host::bindings().preagg.f2c_phase_visit)(REF_VISIT);
        for _ in 0..varints {
            (crate::host::bindings().preagg.f2c_phase_visit)(VARINT_VISIT);
        }
    })
}
