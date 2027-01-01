use crate::f2::consts::SEC_LOOKUP_ROUTE;
use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::lookup::raw_map::{CDerivedListHdr, route_view_fields_of};
use crate::f2::storage::part::base::api::sift_part_section;
use crate::guard::opt_slice;
use crate::host::{
    SiftConnStamp, SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftLookupDirtyView, open_deps_section,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::marker::PhantomData;
use core::mem::size_of;
use core::ops::Range;
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_derived::lookup::{lookup_route_rdep_budget, lookup_route_record_cap, make_lookup_spec};
use sift_f2_derived::record::{
    SIFT_DERIVED_PART_ID, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN, SIFT_LOOKUP_ROUTE_MAX_LEAVES, SIFT_LOOKUP_ROUTE_SRC_GEN,
    is_lookup_route_gen, is_synthetic_gen,
};
use sift_f2_part::lookup::compute_route_view_hash;
use sift_f2_part::lookup::route_engine::{
    RouteHdrIdentity, RouteLeafData, RouteViewEngine, SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD,
    SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS, SIFT_LOOKUP_ROUTE_VERSION, SIFT_LOOKUP_ROUTE_VERSION_V2,
    build_route_leaf_section_with_version, collect_unique_live_payloads, plan_route_finish, validate_route_leaf_header,
};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, guard};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedListStamps {
    pub journal: [u32; 2],
    pub entity: u32,
    pub stamp: [SiftConnStamp; 2],
}
const _: () = assert!(size_of::<CDerivedListStamps>() == 48);
const _: () = assert!(core::mem::offset_of!(CDerivedListStamps, stamp) == 16);
/// C-ABI mirror of `SiftDerivedListBuildView` (`src/col/f2/journal.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedListBuildView {
    pub status: c_int,
    pub _pad0: u32,
    pub snapshot: *mut sift_abi::HostSnap,
    pub stamps: CDerivedListStamps,
    pub probe: *const c_void,
    pub probe_bytes: usize,
    pub header: CDerivedListHdr,
    pub where_str: *mut c_char,
    pub cx: *mut sift_abi::HostMemCtx,
    pub cache: *mut c_void,
    pub owns_snapshot: bool,
    pub cache_failed: bool,
    pub _pad1: [u8; 6],
}
sift_pg_base::from_zeros!(CDerivedListBuildView);
const _: () = assert!(size_of::<CDerivedListBuildView>() == 280);

/// The view of its lookup tables that a refresh has open.
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct LookupView<'a>(NonNull<CDerivedListBuildView>, PhantomData<&'a CDerivedListBuildView>);

impl LookupView<'_> {
    /// # Safety
    /// The view is open for `'a`, and it is reached only through copies of this value.
    pub const unsafe fn new(view: NonNull<CDerivedListBuildView>) -> Self {
        Self(view, PhantomData)
    }

    pub const fn as_ptr(self) -> *mut CDerivedListBuildView {
        self.0.as_ptr()
    }

    /// For calls that take null for a refresh without a view.
    pub fn raw(view: Option<Self>) -> *mut CDerivedListBuildView {
        view.map_or(ptr::null_mut(), Self::as_ptr)
    }

    const fn inner(&self) -> &CDerivedListBuildView {
        unsafe { self.0.as_ref() }
    }

    pub(super) fn stamped(
        self,
        index: &sift_abi::HostRel,
        stamps: &[SiftConnStamp; 2],
    ) -> crate::host::SiftDerivedListPart {
        let view = self.inner();
        unsafe { crate::host::SiftDerivedListPart::stamped(index, &view.header, view.where_str, Some(stamps)) }
    }

    pub(super) fn header(self) -> CDerivedListHdr {
        self.inner().header
    }

    pub(super) fn cache_failed(self) -> bool {
        self.inner().cache_failed
    }

    /// The states of the two tables that the refresh sees.
    pub const fn stamps(self) -> [SiftConnStamp; 2] {
        self.inner().stamps.stamp
    }

    /// The snapshot of the two tables, or null if they cannot be read.
    pub const fn snapshot(self) -> *mut sift_abi::HostSnap {
        self.inner().snapshot
    }
}
use self::part_section_length as sift_part_section_length;
use self::part_view_section as sift_part_view_section;
use crate::f2::storage::abi::SEC_LOOKUP_DEPS;
use crate::f2::storage::common::part_open_desc;
use crate::f2::storage::common::{part_section_length, part_view_section, part_write};
use crate::f2::storage::compact::runner::adopt_api::sift_manifest_new_gen;
impl LookupView<'_> {
    fn identity(self) -> RouteHdrIdentity {
        let view = self.inner();
        let (h, where_str) = (&view.header, view.where_str);
        let wbytes = if where_str.is_null() { None } else { Some(unsafe { CStr::from_ptr(where_str) }.to_bytes()) };
        let vf = route_view_fields_of(h);
        let vh = compute_route_view_hash(&vf, wbytes);
        RouteHdrIdentity {
            spec64: make_lookup_spec(h.lk_attr_attnum, h.lk_key_attnum[0], h.lk_key_attnum[1]),
            entity_relid: h.entity_relid,
            entity_jrnl_oid: h.entity_jrnl_oid,
            lookup_relid: h.lookup_relid,
            lookup_jrnl_oid: h.lookup_jrnl_oid,
            entity_rel_loc: h.entity_rel_loc,
            entity_jrnl_loc: h.entity_jrnl_loc,
            lookup_rel_loc: h.lookup_rel_loc,
            lookup_jrnl_loc: h.lookup_jrnl_loc,
            view_hash: vh,
        }
    }
}
/// The positions of the records of the routing payloads.
fn route_records(ledger: &SiftDerivedLedger) -> Result<Range<usize>, SiftError> {
    let first = ledger.lower(SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN)?;
    let mut end = first;
    for at in first..ledger.len() {
        if !is_lookup_route_gen(ledger.record(at)?.link.src_gen) {
            break;
        }
        end = at + 1;
    }
    Ok(first..end)
}
unsafe fn open_route_leaf(
    index: &sift_abi::HostRel,
    rr: &SiftDerivedRecord,
    id: &RouteHdrIdentity,
) -> Option<RouteLeafData> {
    unsafe {
        if rr.link.derived_gen == 0 {
            return None;
        }
        let part = part_open_desc(index, &rr.part, SIFT_DERIVED_PART_ID);
        let sec = sift_part_section(part, SEC_LOOKUP_ROUTE);
        if sec.is_null() {
            return None;
        }
        let len = sift_part_section_length(index, &*part, (*sec).tag);
        let data = sift_part_view_section(index, part, sec);
        let bytes = opt_slice(data.cast::<u8>(), len as usize);
        let is_v2 = bytes.len() >= 6 && u16::from_le_bytes([bytes[4], bytes[5]]) == SIFT_LOOKUP_ROUTE_VERSION_V2;
        if is_v2 {
            if validate_route_leaf_header(bytes).is_err() {
                return None;
            }
        } else if !(crate::host::bindings().preagg.sift_lookup_route_validate_header)(data, len).is_null() {
            return None;
        }
        RouteLeafData::from_section(bytes, id)
    }
}
#[derive(Debug)]
pub(super) struct LookupRoutes(core::cell::RefCell<RouteViewEngine>);

impl LookupRoutes {
    pub(super) unsafe fn open(
        index: &sift_abi::HostRel,
        ledger: &SiftDerivedLedger,
        view: LookupView<'_>,
        parent: McxtRef<'_>,
    ) -> Result<Option<Self>, SiftError> {
        let routes = route_records(ledger)?;
        if routes.is_empty() {
            return Ok(None);
        }
        let scratch = PgMemCtx::growing(parent, c"sift lookup route view")?;
        let id = view.identity();
        let mut engine = RouteViewEngine::default();
        for at in routes {
            let rec = ledger.record(at)?;
            let Some(leaf) = scratch.mcxt().guarded(|| unsafe { open_route_leaf(index, &rec, &id) })? else {
                return Ok(None);
            };
            engine.push_leaf(leaf);
        }
        Ok(Some(Self(engine.into())))
    }

    pub(super) unsafe fn affected(&self, dirty: &SiftLookupDirtyView) -> Result<bool, SiftError> {
        let (eids, mhs) = unsafe {
            (
                opt_slice(dirty.entity_ids.keys, dirty.entity_ids.n as usize),
                opt_slice(dirty.map_hashes.keys, dirty.map_hashes.n as usize),
            )
        };
        let (exact, _) = self.0.borrow_mut().affected_bitmap(
            &dirty.key_raw,
            dirty.entity_unchanged,
            dirty.entity_exact,
            dirty.entity_unkeyed_add,
            dirty.lookup_unchanged,
            dirty.lookup_exact,
            eids,
            mhs,
        )?;
        Ok(exact)
    }

    pub(super) fn clean(&self, dirty: &SiftLookupDirtyView, payload: u64) -> bool {
        self.0.borrow().cached_payload_clean(&dirty.key_raw, payload)
    }
}

unsafe fn load_fresh_rdep<'a>(
    cx: McxtRef<'a>,
    index: &sift_abi::HostRel,
    part_desc: &SiftPartDesc,
    spec64: u64,
) -> Result<Option<Option<&'a [u8]>>, SiftError> {
    Ok(cx.guarded(|| unsafe {
        let part = part_open_desc(index, part_desc, SIFT_DERIVED_PART_ID);
        let deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);
        if deps_sec.is_null() {
            return None;
        }
        let dlen = sift_part_section_length(index, &*part, (*deps_sec).tag);
        let ddata = sift_part_view_section(index, part, deps_sec);
        let ng = (*part).hdr().ngranules;
        let bytes = opt_slice(ddata.cast::<u8>(), dlen as usize);
        let section = open_deps_section(bytes, ng, spec64).ok()?;
        if section.is_bypass_only() { Some(None) } else { section.rdep().map(Some) }
    })?)
}

fn publish_leaves(
    build: &mut SiftDerivedBuild<'_>,
    prior: &[SiftDerivedRecord],
    fold: &[bool],
    fresh: Option<SiftDerivedRecord>,
) -> Result<(), SiftError> {
    let carried = prior.iter().zip(fold).filter_map(|(&record, &fold)| (!fold).then_some((record, true)));
    let total = carried.clone().count() + usize::from(fresh.is_some());
    let mut src_gen = SIFT_LOOKUP_ROUTE_SRC_GEN - total as u64;
    for (mut record, reused) in carried.chain(fresh.map(|record| (record, false))) {
        src_gen += 1;
        record.link.src_gen = src_gen;
        build.append(&record, reused)?;
    }
    Ok(())
}

unsafe fn write_leaf(
    index: &sift_abi::HostRel,
    build: &mut SiftDerivedBuild<'_>,
    bytes: &[u8],
) -> Result<SiftDerivedRecord, SiftError> {
    let sec = CSecInput { tag: SEC_LOOKUP_ROUTE, data: bytes.as_ptr(), len: bytes.len() as u64, ..Default::default() };
    let fresh = guard(|| unsafe {
        let generation = sift_manifest_new_gen(index.as_ptr(), 1);
        let input = CPartIn {
            part_id: SIFT_DERIVED_PART_ID,
            part_gen: generation,
            level: 1,
            ncols: 1,
            ngranules: 1,
            sections: &sec,
            nsections: 1,
            inline_extent_cap: -1,
            _pad3: 1,
            ..Default::default()
        };
        let mut fresh = SiftDerivedRecord::default();
        fresh.link.derived_gen = generation;
        fresh.part = part_write(index, ptr::from_ref(&input).cast());
        fresh
    })?;
    build.guard.track_part(&fresh.part, SIFT_DERIVED_PART_ID)?;
    guard(|| unsafe { (crate::host::bindings().preagg.sift_lookup_deps_note_written)(index.as_ptr(), true) })?;
    Ok(fresh)
}

pub unsafe fn lookup_route_finish(
    index: &sift_abi::HostRel,
    previous: Option<&SiftDerivedLedger>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let current = &build.ledger;
    if current.len() == 0
        || !guard(|| unsafe {
            (crate::host::bindings().crt.sift_meta_resolve_minor)(index.as_ptr()) >= SIFT_F2_FMT_2_4
                && (crate::host::bindings().preagg.format_24_ext_write_allowed)()
        })?
    {
        return Ok(());
    }
    if build.partial_step {
        if let Some(previous) = previous {
            for at in route_records(previous)? {
                build.append(&previous.record(at)?, true)?;
            }
        }
        return Ok(());
    }
    let Some(view) = build.lookup_view.filter(|view| !view.snapshot().is_null()) else { return Ok(()) };
    if current.len() as u64 > lookup_route_record_cap(build.budget) {
        return Ok(());
    }
    let scratch = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift lookup route build")?;
    let cx = scratch.mcxt();
    let mut pairs = Vec::with_capacity(current.len());
    for i in 0..current.len() {
        let link = current.record(i)?.link;
        if !is_synthetic_gen(link.src_gen) && link.derived_gen != 0 {
            pairs.push((link.derived_gen, i as u32));
        }
    }
    if pairs.is_empty() {
        return Ok(());
    }
    let id = view.identity();
    let mut prior = Vec::new();
    let mut leaves = Vec::new();
    if let Some(previous) = previous {
        for at in route_records(previous)? {
            let record = previous.record(at)?;
            if let Some(leaf) = cx.guarded(|| unsafe { open_route_leaf(index, &record, &id) })? {
                prior.push(record);
                leaves.push(leaf);
            }
        }
    }
    let live = collect_unique_live_payloads(&pairs);
    let mut plan = plan_route_finish(&live, &leaves, SIFT_LOOKUP_ROUTE_MAX_LEAVES as usize);
    let size = plan.new_leaf_gens.len();
    let mut fresh = None;
    if size > 0 {
        let mut deps = Vec::new();
        for (i, &owner) in plan.owner.iter().enumerate() {
            if owner < 0 {
                let r = current.record(plan.live_rec_idx[i] as usize)?;
                let dep = unsafe { load_fresh_rdep(cx, index, &r.part, id.spec64) }?;
                deps.push((plan.ordinal[i] as u32, dep));
            }
        }
        let budget = lookup_route_rdep_budget(build.budget, size);
        let (version, shards) = if size > SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD {
            (SIFT_LOOKUP_ROUTE_VERSION_V2, SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS)
        } else {
            (SIFT_LOOKUP_ROUTE_VERSION, 1)
        };
        if let Some(bytes) = build_route_leaf_section_with_version(id, &plan, &leaves, &deps, budget, version, shards)?
        {
            fresh = Some(cx.switch(|| unsafe { write_leaf(index, build, &bytes) })?);
        } else {
            plan.prior_fold.fill(false);
        }
    }
    publish_leaves(build, &prior, &plan.prior_fold, fresh)
}
