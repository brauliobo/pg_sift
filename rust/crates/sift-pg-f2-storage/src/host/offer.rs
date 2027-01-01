//! The granule or part that a scan offers to an aggregate before it reads the rows.
use super::CSiftF2GranOffer;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::{SiftPartDesc, SiftZone};
use crate::f2::storage::l0::zone_verdict::SiftColPred;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ptr;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostPendingIndex, HostRel, HostSnap};
use sift_pg_base::guard::opt_slice;
use sift_pg_col::abi::sift_types::SiftColDef;
use sift_pg_col::host::types::{CSiftPart, SiftColSchema};
use sift_pg_table::types::{CSiftColDeltaGranMap, CSiftPredSet};

/// An offer whose pointers are valid for `'a`: the same bytes as the C record, read without `unsafe`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default)]
pub struct GranuleOffer<'a>(CSiftF2GranOffer, PhantomData<&'a CSiftF2GranOffer>);

/// The filters of an offer that are still to be checked, with what the scan found out about each.
#[derive(Debug)]
pub struct KeptPreds<'a> {
    preds: Vec<SiftColPred>,
    psets: Vec<CSiftPredSet>,
    decided: Vec<bool>,
    zones: Vec<Option<&'a SiftZone>>,
    exceptions: Vec<bool>,
}

/// What the pointers of an offer lead to.
struct OfferView<'a> {
    desc: Option<&'a SiftPartDesc>,
    schema: Option<&'a SiftColSchema>,
    gd: Option<&'a CGranuleDesc>,
    patch: Option<&'a CSiftColDeltaGranMap>,
    preds: &'a [SiftColPred],
    decided: &'a [bool],
    zones: &'a [Option<&'a SiftZone>],
    exceptions: &'a [bool],
    phys: &'a [i16],
    attnos: &'a [i16],
}

impl<'a> GranuleOffer<'a> {
    /// # Safety
    /// Every pointer of `record` must be null or valid for `'a`, and nothing may write what it points to in that
    /// time, except through `rel`, `part`, `snap`, `psets` and `px`. `preds`, `decided`, `zones` and `exceptions` hold
    /// `npreds` elements, each zone null or valid for `'a`; `phys` and `patch_attno` hold one element for each column
    /// of `schema`.
    #[inline]
    pub const unsafe fn new(record: CSiftF2GranOffer) -> Self {
        Self(record, PhantomData)
    }

    #[inline]
    pub const fn record(&self) -> &CSiftF2GranOffer {
        &self.0
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const CSiftF2GranOffer {
        ptr::from_ref(&self.0)
    }

    /// The offer for other filters: what the scan found out about its own ones does not apply to them.
    #[must_use]
    pub fn with_preds(mut self, preds: &'a [SiftColPred]) -> Self {
        self.0.preds = preds.as_ptr();
        self.0.npreds = preds.len() as c_int;
        self.0.psets = ptr::null_mut();
        self.0.decided = ptr::null();
        self.0.zones = ptr::null();
        self.0.exceptions = ptr::null();
        self.0.rows_pass = false;
        self
    }

    /// The filters for which `keep` holds.
    pub fn keep_preds(&self, keep: impl Fn(usize) -> bool) -> KeptPreds<'a> {
        fn kept<T: Copy>(values: &[T], keep: impl Fn(usize) -> bool) -> Vec<T> {
            values.iter().enumerate().filter(|&(k, _)| keep(k)).map(|(_, &v)| v).collect()
        }
        // SAFETY: the contract of `new`; the sets are only copied here.
        let psets = unsafe { opt_slice(self.0.psets.cast_const(), self.npreds()) };
        KeptPreds {
            preds: kept(self.preds(), &keep),
            psets: kept(psets, &keep),
            decided: kept(self.decided(), &keep),
            zones: kept(self.zones(), &keep),
            exceptions: kept(self.exceptions(), &keep),
        }
    }

    #[must_use]
    pub fn with_kept(mut self, kept: &'a mut KeptPreds<'a>) -> Self {
        fn or_null<T>(values: &[T]) -> *const T {
            if values.is_empty() { ptr::null() } else { values.as_ptr() }
        }
        self.0.npreds = kept.preds.len() as c_int;
        self.0.preds = kept.preds.as_ptr();
        self.0.psets = if kept.psets.is_empty() { ptr::null_mut() } else { kept.psets.as_mut_ptr() };
        self.0.decided = or_null(&kept.decided);
        self.0.zones = or_null(&kept.zones).cast();
        self.0.exceptions = or_null(&kept.exceptions);
        self
    }

    /// The offer for a part that keeps its columns in the order of the schema.
    #[must_use]
    pub const fn unmapped(mut self) -> Self {
        self.0.phys = ptr::null();
        self
    }

    /// The offer with other counts for its granule.
    #[must_use]
    pub const fn with_gd(mut self, gd: &'a CGranuleDesc) -> Self {
        self.0.gd = gd;
        self
    }

    /// A granule on its own, without the part it is in.
    #[inline]
    pub fn of_granule(g: u32, gd: &'a CGranuleDesc) -> Self {
        Self(CSiftF2GranOffer { g, gd, ..Default::default() }, PhantomData)
    }

    /// The flags of [`Self::decided`] after the filters `rewritten` ask for other rows.
    pub fn undecided(&self, rewritten: [c_int; 2]) -> Vec<bool> {
        let mut decided = self.decided().to_vec();
        for k in rewritten {
            if let Some(d) = usize::try_from(k).ok().and_then(|k| decided.get_mut(k)) {
                *d = false;
            }
        }
        decided
    }

    /// [`Self::with_decided`] for a copy of the filters that holds the rewritten ones.
    #[must_use]
    pub fn with_rewritten(self, preds: &'a [SiftColPred], decided: &'a [bool]) -> Self {
        let mut offer = self.with_decided(decided);
        if preds.len() == offer.npreds() {
            offer.0.preds = preds.as_ptr();
        }
        offer
    }

    /// The offer after some of its filters ask for other rows; `decided` is what still holds.
    #[must_use]
    pub fn with_decided(mut self, decided: &'a [bool]) -> Self {
        self.0.decided = if decided.len() == self.npreds() { decided.as_ptr() } else { ptr::null() };
        self.0.rows_pass = false;
        self
    }

    /// The offer of the part the granule is in: what the scan found out about the granule does not hold for the part.
    #[must_use]
    pub const fn for_whole_part(mut self) -> Self {
        self.0.g = 0;
        self.0.gd = ptr::null();
        self.0.phys = ptr::null();
        self.0.decided = ptr::null();
        self.0.zones = ptr::null();
        self.0.exceptions = ptr::null();
        self.0.rows_pass = false;
        self
    }

    /// The offer with its values read from another part of another relation.
    ///
    /// # Safety
    /// `rel` and `part` must be null or valid for `'a`.
    #[must_use]
    pub const unsafe fn with_source(
        mut self,
        rel: Option<&HostRel>,
        part: *const CSiftPart,
        desc: &'a SiftPartDesc,
    ) -> Self {
        self.0.rel = match rel {
            Some(r) => r.as_ptr(),
            None => ::core::ptr::null_mut(),
        };
        self.0.part = part;
        self.0.desc = ptr::from_ref(desc).cast();
        self
    }

    #[inline]
    pub const fn rel(&self) -> *mut HostRel {
        self.0.rel
    }

    #[inline]
    pub const fn part(&self) -> *const CSiftPart {
        self.0.part
    }

    #[inline]
    pub const fn snap(&self) -> *mut HostSnap {
        self.0.snap
    }

    #[inline]
    pub const fn px(&self) -> *const HostPendingIndex {
        self.0.px
    }

    #[inline]
    pub fn desc(&self) -> Option<&'a SiftPartDesc> {
        self.view().desc
    }

    #[inline]
    pub fn schema(&self) -> Option<&'a SiftColSchema> {
        self.view().schema
    }

    /// The granule; `None` when the whole part is offered.
    #[inline]
    pub fn gd(&self) -> Option<&'a CGranuleDesc> {
        self.view().gd
    }

    #[inline]
    pub fn patch(&self) -> Option<&'a CSiftColDeltaGranMap> {
        self.view().patch
    }

    /// The columns of the schema.
    #[inline]
    pub fn columns(&self) -> &'a [SiftColDef] {
        self.schema().map_or(&[], |s| s.cols())
    }

    #[inline]
    pub const fn schema_ptr<T>(&self) -> *const T {
        self.0.schema.cast()
    }

    #[inline]
    pub const fn desc_ptr<T>(&self) -> *const T {
        self.0.desc.cast()
    }

    #[inline]
    pub const fn patch_ptr<T>(&self) -> *const T {
        self.0.patch.cast()
    }

    #[inline]
    pub const fn dead<T>(&self) -> *const T {
        self.0.dead.cast()
    }

    #[inline]
    pub const fn has_patch(&self) -> bool {
        !self.0.patch.is_null()
    }

    #[inline]
    pub const fn has_dead(&self) -> bool {
        !self.0.dead.is_null()
    }

    #[inline]
    pub fn patch_attnum_bloom(&self) -> u64 {
        self.patch().map_or(0, |p| p.attnum_bloom)
    }

    #[inline]
    pub fn read_gen(&self) -> u64 {
        self.desc().map_or(0, |d| d.part_gen)
    }

    /// The rows of the granule, or of the whole part.
    #[inline]
    pub fn nrows(&self) -> u64 {
        self.gd().map_or_else(|| self.desc().map_or(0, |d| d.nrows), |gd| u64::from(gd.nrows))
    }

    /// The rows of the granule; 0 when the whole part is offered.
    #[inline]
    pub fn granule_rows(&self) -> u32 {
        self.gd().map_or(0, |gd| u32::from(gd.nrows))
    }

    #[inline]
    pub fn ngranules(&self) -> u32 {
        self.desc().map_or(0, |d| d.ngranules)
    }

    #[inline]
    pub fn section_flags(&self) -> u32 {
        self.desc().map_or(0, |d| d.section_flags)
    }

    #[inline]
    pub const fn g(&self) -> u32 {
        self.0.g
    }

    #[inline]
    pub const fn vis(&self) -> u32 {
        self.0.vis
    }

    #[inline]
    pub const fn pend_hit(&self) -> bool {
        self.0.pend_hit
    }

    #[inline]
    pub const fn rows_pass(&self) -> bool {
        self.0.rows_pass
    }

    #[inline]
    pub fn preds(&self) -> &'a [SiftColPred] {
        self.view().preds
    }

    /// Whether the zone map alone proves filter `k` for every row; empty when the scan did not look.
    #[inline]
    pub fn decided(&self) -> &'a [bool] {
        self.view().decided
    }

    #[inline]
    pub fn zones(&self) -> &'a [Option<&'a SiftZone>] {
        self.view().zones
    }

    #[inline]
    pub fn exceptions(&self) -> &'a [bool] {
        self.view().exceptions
    }

    #[inline]
    pub fn is_decided(&self, k: usize) -> bool {
        self.decided().get(k).copied().unwrap_or(false)
    }

    /// The zone of filter `k` when it holds for every row of the granule.
    #[inline]
    pub fn exact_zone(&self, k: usize) -> Option<&'a SiftZone> {
        let zone = self.zones().get(k).copied().flatten()?;
        let excepted = self.exceptions().get(k).copied().unwrap_or(false);
        ((zone.flags & SIFT_ZONE_NONE) == 0 && !excepted).then_some(zone)
    }

    /// The prepared set of filter `k`, or null.
    #[inline]
    pub fn pred_set(&self, k: usize) -> *mut CSiftPredSet {
        if self.0.psets.is_null() || k >= self.npreds() {
            return ptr::null_mut();
        }
        self.0.psets.wrapping_add(k)
    }

    /// Whether the part keeps its columns in an order of its own.
    #[inline]
    pub const fn is_remapped(&self) -> bool {
        !self.0.phys.is_null()
    }

    /// The column of the part that holds column `leaf` of the schema; negative when the part has none.
    #[inline]
    pub fn leaf(&self, leaf: c_int) -> c_int {
        match usize::try_from(leaf) {
            Ok(i) if self.is_remapped() => self.view().phys.get(i).map_or(-1, |&c| c_int::from(c)),
            _ => leaf,
        }
    }

    #[inline]
    pub const fn knows_attnos(&self) -> bool {
        !self.0.patch_attno.is_null()
    }

    /// The heap attribute of column `leaf`, when the scan knows it.
    #[inline]
    pub fn attno(&self, leaf: c_int) -> Option<i16> {
        self.view().attnos.get(usize::try_from(leaf).ok()?).copied()
    }

    #[inline]
    fn npreds(&self) -> usize {
        usize::try_from(self.0.npreds).unwrap_or(0)
    }

    #[inline]
    fn view(&self) -> OfferView<'a> {
        let (record, npreds) = (&self.0, self.npreds());
        let zones: *const Option<&'a SiftZone> = record.zones.cast();
        // SAFETY: the contract of `new`; an optional reference has the layout of a pointer that may be null.
        unsafe {
            let schema = record.schema.as_ref();
            let ncols = schema.map_or(0, SiftColSchema::ncols);
            OfferView {
                desc: record.desc.cast::<SiftPartDesc>().as_ref(),
                schema,
                gd: record.gd.as_ref(),
                patch: record.patch.cast::<CSiftColDeltaGranMap>().as_ref(),
                preds: opt_slice(record.preds, npreds),
                decided: opt_slice(record.decided, npreds),
                zones: opt_slice(zones, npreds),
                exceptions: opt_slice(record.exceptions, npreds),
                phys: opt_slice(record.phys, ncols),
                attnos: opt_slice(record.patch_attno, ncols),
            }
        }
    }
}
