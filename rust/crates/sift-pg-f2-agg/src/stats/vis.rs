//! What a scan knows of the visibility of the rows of its heap.
use crate::preagg::core::host::{pg_snapshot_is_mvcc, run_pg_res};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{AggVisMap, SiftAggVet};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::scan::vet::{CSiftAggVet, sift_agg_vet_fence};
use sift_pg_base::abi::CSiftPartDesc;
use sift_pg_base::pg::error::{check_interrupts, pg_try};
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::consts::SIFT_SCOPE_READY;
use sift_pg_f2_storage::manifest::core_ext_vis::{
    CSiftVisF2Guard, sift_rs_vis_f2_current, sift_rs_vis_f2_desc, sift_rs_vis_f2_manifest_now, sift_vis_f2_begin,
};
use sift_pg_f2_storage::storage::compact::vacuum_vm::{CVmDirtySet, sift_vm_dirty_free};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::part::vis::{sift_vis_part_inserts_settled, sift_vis_snap_xmin};
use sift_pg_f2_storage::storage::root::dml::track::track_readiness;
use sift_pg_sys::pg;

/// The all-visible pages of a heap as one scan sees them (`AggVisMap` in C).
///
/// A page is trusted for the rows of a part only while the part is current, which `guard` watches.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct VisMap {
    dirty: CVmDirtySet,
    cx: *mut HostMemCtx,
    vmbuf: c_int,
    built: bool,
    sparse: bool,
    fenced: bool,
    mvcc: bool,
    guard: CSiftVisF2Guard,
}
sift_pg_base::from_zeros!(VisMap);
const _: () = assert!(size_of::<VisMap>() == 152);

impl VisMap {
    /// A map that trusts no page.
    ///
    /// # Safety
    /// `cx` lives as long as the map is in use.
    pub unsafe fn new(cx: Option<&HostMemCtx>) -> Self {
        Self { cx: cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr), ..FromZeros::new_zeroed() }
    }

    /// Trusts the pages for the parts that version `manifest_ver` of `index` has.
    ///
    /// # Safety
    /// `index` and `snap` are open as long as the map is in use.
    pub unsafe fn fence(&mut self, index: &HostRel, snap: Option<&HostSnap>, manifest_ver: u64) {
        self.fenced = true;
        self.mvcc = unsafe { pg_snapshot_is_mvcc(snap) };
        unsafe { sift_vis_f2_begin(&mut self.guard, index.as_ptr(), manifest_ver) };
    }

    pub(crate) fn covers(&mut self, tid_max: u64) -> Result<bool, SiftError> {
        Ok(!self.dirty.all_dirty
            && ((tid_max >> 16) as u32) < self.dirty.nheap_blocks
            && !self.guard.remapped
            && self.trusted()?)
    }
    pub(crate) fn dirty_set(&self) -> CVmDirtySet {
        self.dirty
    }

    /// Reads pages one by one when the scan reads few of them, not the whole map at once.
    pub fn set_sparse(&mut self, sparse: bool) {
        self.sparse = sparse;
    }

    /// Turns to the rows of `part`, or to rows of no part.
    pub fn turn_to(&mut self, part: Option<&CSiftPartDesc>) -> Result<(), SiftError> {
        if !self.fenced || part.is_some_and(|part| part.part_gen == self.guard.part_gen) {
            return Ok(());
        }
        unsafe { sift_rs_vis_f2_desc(&mut self.guard, part.map(|p| &*ptr::from_ref(p).cast())) }
    }

    /// Whether what the map said of the rows of the part still holds.
    pub fn trusted(&mut self) -> Result<bool, SiftError> {
        Ok(self.fenced && self.mvcc && is_current(&mut self.guard)?)
    }

    /// Whether the snapshot sees every row of `part` from address `tid_min` to `tid_max`.
    ///
    /// # Safety
    /// `heap` is null or an open relation, the same at each call.
    pub unsafe fn sees_range(
        &mut self,
        heap: Option<&HostRel>,
        part: Option<&CSiftPartDesc>,
        (tid_min, tid_max): (u64, u64),
        sparse_max: u32,
    ) -> Result<bool, SiftError> {
        self.turn_to(part)?;
        if tid_max == 0 || tid_max < tid_min {
            return Ok(false);
        }
        let (lo, hi) = ((tid_min >> 16) as u32, (tid_max >> 16) as u32);
        let clean = if self.sparse {
            hi - lo <= sparse_max && unsafe { self.pages_all_visible(heap, lo, hi)? }
        } else {
            let raw = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
            let mut map = leaf::preaggregate::VmDirtyBuild::new(lo, hi, ptr::from_mut(self).cast(), raw.cast());
            pg_try(|eb| unsafe { map.call(eb) })?;
            map.flag0
        };
        Ok(clean && !self.guard.remapped && self.trusted()?)
    }

    /// Whether the snapshot sees every row of `part`.
    ///
    /// # Safety
    /// As for [`Self::sees_range`].
    pub unsafe fn sees_part(&mut self, heap: Option<&HostRel>, part: &CSiftPartDesc) -> Result<bool, SiftError> {
        unsafe { self.sees_range(heap, Some(part), (part.tid_min, part.tid_max), 256) }
    }

    unsafe fn pages_all_visible(&mut self, heap: Option<&HostRel>, lo: u32, hi: u32) -> Result<bool, SiftError> {
        let is_heap = |heap: &&HostRel| unsafe {
            (*(*heap.as_ptr().cast::<pg::RelationData>()).rd_rel).relam == pg::HEAP_TABLE_AM_OID
        };
        let Some(heap) = heap.filter(is_heap) else {
            return Ok(false);
        };
        for from in (lo..=hi).step_by(0x1_0000) {
            let to = hi.min(from.saturating_add(0xFFFF));
            let vmbuf = &mut self.vmbuf;
            if !guard(|| (from..=to).all(|blk| unsafe { page_all_visible(heap, blk, vmbuf) }))? {
                return Ok(false);
            }
            check_interrupts()?;
        }
        Ok(true)
    }

    /// Gives back the pinned page and the copy of the map.
    pub fn close(&mut self) -> Result<(), SiftError> {
        if self.vmbuf != 0 {
            let vmbuf = core::mem::take(&mut self.vmbuf);
            guard(|| unsafe { pg::ReleaseBuffer(vmbuf) })?;
        }
        if core::mem::take(&mut self.built) {
            unsafe { sift_vm_dirty_free(&mut self.dirty) };
        }
        Ok(())
    }
}

/// # Safety
/// Runs in a guard. `heap` is an open heap, and `vmbuf` is 0 or a page of its map that this backend has pinned.
unsafe fn page_all_visible(heap: &HostRel, blk: u32, vmbuf: &mut c_int) -> bool {
    let status = unsafe { pg::visibilitymap_get_status(heap.as_ptr().cast(), blk, vmbuf) };
    i32::from(status) & pg::VISIBILITYMAP_ALL_VISIBLE != 0
}

fn is_current(guard: &mut CSiftVisF2Guard) -> Result<bool, SiftError> {
    let mut current = false;
    sift_rs_vis_f2_current(guard, &mut current)?;
    Ok(current)
}

/// Whether the index knows of every delete that the snapshot of `vet` sees, so inserts alone decide for its parts.
///
/// # Safety
/// The relations and the snapshot of `vet` are open, and `index` is an index on its heap.
pub unsafe fn ask_index(vet: &mut CSiftAggVet, index: &HostRel) -> Result<(), SiftError> {
    let mut ask = leaf::preaggregate::ColOps::new(ptr::from_mut(vet).cast(), index.as_ptr().cast());
    pg_try(|eb| unsafe { ask.call(eb) })
}

/// As [`ask_index`], with the version of the manifest that the answer is for.
///
/// # Safety
/// As for [`ask_index`].
pub unsafe fn ask_index_ver(vet: &mut CSiftAggVet, index: &HostRel) -> Result<u64, SiftError> {
    let (readiness, version) = unsafe { track_readiness(index, &*vet.heap, vet.snap.as_ref())? };
    if readiness == SIFT_SCOPE_READY {
        vet.heard_xmin = unsafe { sift_vis_snap_xmin(vet.snap) };
    }
    let Some(version) = version else {
        let mut now = 0;
        unsafe { sift_rs_vis_f2_manifest_now(&*index, &mut now)? };
        return Ok(now);
    };
    Ok(version)
}

/// Whether the snapshot of `vet` sees every row of `part`, as told by the part alone.
pub fn part_settled(vet: &CSiftAggVet, part: Option<&CSiftPartDesc>) -> bool {
    part.is_some_and(|part| sift_vis_part_inserts_settled(unsafe { &*ptr::from_ref(part).cast() }, vet.heard_xmin))
}

/// The page of the visibility map that [`vet_row`] read last.
#[derive(Debug)]
pub struct VetPage<'a> {
    pub blk: &'a mut u32,
    pub visible: &'a mut bool,
}

/// Whether the snapshot of `vet` sees the row at `addr`.
///
/// # Safety
/// The relations and the snapshot of `vet` and the index of `guard` are open.
pub unsafe fn vet_row(
    vet: &mut CSiftAggVet,
    part: &mut CSiftVisF2Guard,
    page: VetPage<'_>,
    addr: u64,
) -> Result<bool, SiftError> {
    let blk = (addr >> 16) as u32;
    if blk != *page.blk {
        *page.blk = blk;
        *page.visible = unsafe { pg_snapshot_is_mvcc(vet.snap.as_ref()) }
            && guard(|| unsafe { page_all_visible(&*vet.heap, blk, &mut vet.vmbuf) })?
            && is_current(part)?;
    }
    if *page.visible {
        return Ok(true);
    }
    let mut fetch = leaf::preaggregate::AggVetFetch::new(addr, ptr::from_mut(vet).cast());
    pg_try(|eb| unsafe { fetch.call(eb) })?;
    Ok(fetch.flag0)
}

/// Opens `m` for the rows that `v` vets, and lets `v` trust it.
///
/// # Safety
/// `m` and `v` are the map and the vet of one scan, which stay in place; `index` is null or open.
pub unsafe fn sift_agg_vis_open(m: *mut AggVisMap, v: *mut SiftAggVet, index: Option<&HostRel>) {
    let (map, vet) = (m.cast::<VisMap>(), v.cast::<CSiftAggVet>());
    unsafe {
        *map = VisMap::new(leaf::pg_mcxt_current().cast::<sift_abi::HostMemCtx>().as_ref());
        let Some(index) = index else { return };
        if (*vet).heap.is_null() {
            return;
        }
        let version = run_pg_res(0, || ask_index_ver(&mut *vet, index));
        (*map).fence(index, (*vet).snap.as_ref(), version);
        sift_agg_vet_fence(&mut *vet, Some(sift_agg_vis_trusted), sift_pg_base::pg::borrow::PgRef::from_raw(map));
    }
}
pub unsafe fn sift_agg_vis_part(m: *mut AggVisMap, d: *const CSiftPartDesc) {
    unsafe { run_pg_res((), || (*m.cast::<VisMap>()).turn_to(d.as_ref())) }
}
pub unsafe extern "C" fn sift_agg_vis_init(m: *mut AggVisMap, cx: *mut HostMemCtx) {
    unsafe { *m.cast::<VisMap>() = VisMap::new(cx.as_ref()) };
}
pub unsafe extern "C" fn sift_agg_vis_fence(
    m: *mut AggVisMap,
    index: *mut HostRel,
    snap: *mut HostSnap,
    manifest_ver: u64,
) {
    unsafe { (*m.cast::<VisMap>()).fence(&*index, snap.as_ref(), manifest_ver) };
}
pub unsafe extern "C" fn sift_agg_vis_trusted(arg: *mut c_void) -> bool {
    unsafe { run_pg_res(false, || (*arg.cast::<VisMap>()).trusted()) }
}
pub unsafe extern "C" fn sift_agg_vis_set_sparse(m: *mut AggVisMap, sparse: bool) {
    unsafe { (*m.cast::<VisMap>()).set_sparse(sparse) };
}
pub unsafe extern "C" fn sift_agg_vis_ask_index_ver(v: *mut SiftAggVet, index: *mut HostRel) -> u64 {
    unsafe { run_pg_res(0, || ask_index_ver(&mut *v.cast(), &*index)) }
}
pub unsafe extern "C" fn sift_agg_vis_part_settled(v: *const SiftAggVet, d: *const CSiftPartDesc) -> bool {
    unsafe { part_settled(&*v.cast(), d.as_ref()) }
}
pub unsafe extern "C" fn sift_agg_vis_range_all_visible(
    m: *mut AggVisMap,
    heap: *mut HostRel,
    d: *const CSiftPartDesc,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            (*m.cast::<VisMap>()).sees_range(heap.as_ref(), d.as_ref(), (tid_min, tid_max), sparse_max)
        })
    }
}
pub unsafe extern "C" fn sift_agg_vis_part_visible(
    m: *mut AggVisMap,
    v: *const SiftAggVet,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        let (map, vet) = (&mut *m.cast::<VisMap>(), &*v.cast::<CSiftAggVet>());
        run_pg_res(false, || part_visible(map, vet, d.as_ref()))
    }
}
pub unsafe extern "C" fn sift_agg_vis_free(m: *mut AggVisMap) {
    unsafe { run_pg_res((), || (*m.cast::<VisMap>()).close()) }
}

/// Whether the snapshot of `vet` sees every row of `part`.
///
/// # Safety
/// The heap of `vet` is open.
pub unsafe fn part_visible(
    map: &mut VisMap,
    vet: &CSiftAggVet,
    part: Option<&CSiftPartDesc>,
) -> Result<bool, SiftError> {
    let Some(part) = part else {
        return Ok(false);
    };
    Ok(part_settled(vet, Some(part)) || unsafe { map.sees_part(vet.heap.as_ref(), part)? })
}
