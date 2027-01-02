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
use sift_pg_f2_storage::storage::compact::vacuum_vm::{AggVisState, CVmDirtySet, sift_vm_dirty_free};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::part::vis::{sift_vis_part_inserts_settled, sift_vis_snap_xmin};
use sift_pg_f2_storage::storage::root::dml::track::track_readiness;
use sift_pg_sys::pg;

/// The all-visible pages of a heap as one scan sees them (`AggVisMap` in C).
///
/// A page is trusted for the rows of a part only while the part is current, which `guard` watches.
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct VisMap(AggVisState);
sift_pg_base::from_zeros!(VisMap);

impl VisMap {
    fn from_agg_mut(m: &mut AggVisMap) -> &mut Self {
        // SAFETY: `VisMap` is `#[repr(transparent)]` over `AggVisState` (`AggVisMap` in C).
        unsafe { &mut *ptr::from_mut(m).cast::<Self>() }
    }
    fn vet_ref(v: &SiftAggVet) -> &CSiftAggVet {
        // SAFETY: `SiftAggVet` is the C-ABI handle for `CSiftAggVet`.
        unsafe { &*ptr::from_ref(v).cast() }
    }
    fn vet_mut(v: &mut SiftAggVet) -> &mut CSiftAggVet {
        // SAFETY: `SiftAggVet` is the C-ABI handle for `CSiftAggVet`.
        unsafe { &mut *ptr::from_mut(v).cast() }
    }

    /// A map that trusts no page.
    pub fn new(cx: Option<&HostMemCtx>) -> Self {
        Self(AggVisState { cx: cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr), ..FromZeros::new_zeroed() })
    }

    /// Trusts the pages for the parts that version `manifest_ver` of `index` has.
    pub fn fence(&mut self, index: &HostRel, snap: Option<&HostSnap>, manifest_ver: u64) {
        self.0.fenced = true;
        self.0.mvcc = pg_snapshot_is_mvcc(snap);
        sift_vis_f2_begin(&mut self.0.guard, Some(index), manifest_ver);
    }

    pub(crate) fn covers(&mut self, tid_max: u64) -> Result<bool, SiftError> {
        Ok(!self.0.dirty.all_dirty
            && ((tid_max >> 16) as u32) < self.0.dirty.nheap_blocks
            && !self.0.guard.remapped
            && self.trusted()?)
    }
    pub(crate) fn dirty_set(&self) -> CVmDirtySet {
        self.0.dirty
    }

    /// Reads pages one by one when the scan reads few of them, not the whole map at once.
    pub fn set_sparse(&mut self, sparse: bool) {
        self.0.sparse = sparse;
    }

    /// Turns to the rows of `part`, or to rows of no part.
    pub fn turn_to(&mut self, part: Option<&CSiftPartDesc>) -> Result<(), SiftError> {
        if !self.0.fenced || part.is_some_and(|part| part.part_gen == self.0.guard.part_gen) {
            return Ok(());
        }
        unsafe { sift_rs_vis_f2_desc(&mut self.0.guard, part.map(|p| &*ptr::from_ref(p).cast())) }
    }

    /// Whether what the map said of the rows of the part still holds.
    pub fn trusted(&mut self) -> Result<bool, SiftError> {
        Ok(self.0.fenced && self.0.mvcc && is_current(&mut self.0.guard)?)
    }

    /// Whether the snapshot sees every row of `part` from address `tid_min` to `tid_max`.
    pub fn sees_range(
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
        let clean = if self.0.sparse {
            hi - lo <= sparse_max && self.pages_all_visible(heap, lo, hi)?
        } else {
            let raw = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
            let mut map = crate::leaf::preaggregate::VmDirtyBuild::new(lo, hi, ptr::from_mut(self).cast(), raw.cast());
            pg_try(|eb| unsafe { map.call(eb) })?;
            map.flag0
        };
        Ok(clean && !self.0.guard.remapped && self.trusted()?)
    }

    /// Whether the snapshot sees every row of `part`.
    pub fn sees_part(&mut self, heap: Option<&HostRel>, part: &CSiftPartDesc) -> Result<bool, SiftError> {
        self.sees_range(heap, Some(part), (part.tid_min, part.tid_max), 256)
    }

    fn pages_all_visible(&mut self, heap: Option<&HostRel>, lo: u32, hi: u32) -> Result<bool, SiftError> {
        let is_heap = |heap: &&HostRel| unsafe {
            (*(*heap.as_ptr().cast::<pg::RelationData>()).rd_rel).relam == pg::HEAP_TABLE_AM_OID
        };
        let Some(heap) = heap.filter(is_heap) else {
            return Ok(false);
        };
        for from in (lo..=hi).step_by(0x1_0000) {
            let to = hi.min(from.saturating_add(0xFFFF));
            let vmbuf = &mut self.0.vmbuf;
            if !guard(|| (from..=to).all(|blk| page_all_visible(heap, blk, vmbuf)))? {
                return Ok(false);
            }
            check_interrupts()?;
        }
        Ok(true)
    }

    /// Gives back the pinned page and the copy of the map.
    pub fn close(&mut self) -> Result<(), SiftError> {
        // SAFETY: `vmbuf` and `dirty` are owned by this `VisMap`.
        unsafe {
            if self.0.vmbuf != 0 {
                let vmbuf = core::mem::take(&mut self.0.vmbuf);
                guard(|| pg::ReleaseBuffer(vmbuf))?;
            }
            if core::mem::take(&mut self.0.built) {
                sift_vm_dirty_free(&mut self.0.dirty);
            }
        }
        Ok(())
    }
}

crate::scan::pg_safe_fns! {
    page_all_visible(heap: &HostRel, blk: u32, vmbuf: &mut c_int) -> bool => {
    let status = { pg::visibilitymap_get_status(heap.as_ptr().cast(), blk, vmbuf) };
    i32::from(status) & pg::VISIBILITYMAP_ALL_VISIBLE != 0
    };
}

fn is_current(guard: &mut CSiftVisF2Guard) -> Result<bool, SiftError> {
    let mut current = false;
    sift_rs_vis_f2_current(guard, &mut current)?;
    Ok(current)
}

crate::scan::pg_safe_fns! {
    /// Whether the index knows of every delete that the snapshot of `vet` sees, so inserts alone decide for its parts.
    pub ask_index(vet: &mut CSiftAggVet, index: &HostRel) -> Result<(), SiftError> => {
    let mut ask = crate::leaf::preaggregate::ColOps::new(ptr::from_mut(vet).cast(), index.as_ptr().cast());
    pg_try(|eb| { ask.call(eb) })
    };
}

crate::scan::pg_safe_fns! {
    /// As [`ask_index`], with the version of the manifest that the answer is for.
    pub ask_index_ver(vet: &mut CSiftAggVet, index: &HostRel) -> Result<u64, SiftError> => {
    // SAFETY: `index`, `vet.heap`, and `vet.snap` are open for the scan.
    {
        let (readiness, version) = track_readiness(index, &*vet.heap, vet.snap.as_ref())?;
        if readiness == SIFT_SCOPE_READY {
            vet.heard_xmin = sift_vis_snap_xmin(vet.snap);
        }
        let Some(version) = version else {
            let mut now = 0;
            sift_rs_vis_f2_manifest_now(index, &mut now)?;
            return Ok(now);
        };
        Ok(version)
    }
    };
}

crate::scan::pg_safe_fns! {
    /// Whether the snapshot of `vet` sees every row of `part`, as told by the part alone.
    pub part_settled(vet: &CSiftAggVet, part: Option<&CSiftPartDesc>) -> bool => {
    part.is_some_and(|part| sift_vis_part_inserts_settled({ &*ptr::from_ref(part).cast() }, vet.heard_xmin))
    };
}

/// The page of the visibility map that [`vet_row`] read last.
#[derive(Debug)]
pub struct VetPage<'a> {
    pub blk: &'a mut u32,
    pub visible: &'a mut bool,
}

crate::scan::pg_safe_fns! {
    /// Whether the snapshot of `vet` sees the row at `addr`.
    ///
    /// # Safety
    /// The relations and the snapshot of `vet` and the index of `guard` are open.
    pub vet_row(vet: &mut CSiftAggVet, part: &mut CSiftVisF2Guard, page: VetPage<'_>, addr: u64,) -> Result<bool, SiftError> => {
    let blk = (addr >> 16) as u32;
    // SAFETY: the relations and snapshot of `vet` are open for the scan.
    {
        if blk != *page.blk {
            *page.blk = blk;
            *page.visible = pg_snapshot_is_mvcc(vet.snap.as_ref())
                && guard(|| page_all_visible(&*vet.heap, blk, &mut vet.vmbuf))?
                && is_current(part)?;
        }
        if *page.visible {
            return Ok(true);
        }
        let mut fetch = crate::leaf::preaggregate::AggVetFetch::new(addr, ptr::from_mut(vet).cast());
        pg_try(|eb| fetch.call(eb))?;
        Ok(fetch.flag0)
    }
    };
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
pub extern "C" fn sift_agg_vis_init(m: &mut AggVisMap, cx: Option<&HostMemCtx>) {
    *VisMap::from_agg_mut(m) = VisMap::new(cx);
}
pub extern "C" fn sift_agg_vis_fence(m: &mut AggVisMap, index: &HostRel, snap: Option<&HostSnap>, manifest_ver: u64) {
    VisMap::from_agg_mut(m).fence(index, snap, manifest_ver);
}
pub unsafe extern "C" fn sift_agg_vis_trusted(arg: *mut c_void) -> bool {
    unsafe { run_pg_res(false, || (*arg.cast::<VisMap>()).trusted()) }
}
pub extern "C" fn sift_agg_vis_set_sparse(m: &mut AggVisMap, sparse: bool) {
    VisMap::from_agg_mut(m).set_sparse(sparse);
}
pub extern "C" fn sift_agg_vis_ask_index_ver(v: &mut SiftAggVet, index: &HostRel) -> u64 {
    run_pg_res(0, || ask_index_ver(VisMap::vet_mut(v), index))
}
pub extern "C" fn sift_agg_vis_part_settled(v: &SiftAggVet, d: Option<&CSiftPartDesc>) -> bool {
    part_settled(VisMap::vet_ref(v), d)
}
pub extern "C" fn sift_agg_vis_range_all_visible(
    m: &mut AggVisMap,
    heap: Option<&HostRel>,
    d: Option<&CSiftPartDesc>,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
) -> bool {
    run_pg_res(false, || VisMap::from_agg_mut(m).sees_range(heap, d, (tid_min, tid_max), sparse_max))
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

crate::scan::pg_safe_fns! {
    /// Whether the snapshot of `vet` sees every row of `part`.
    pub part_visible(map: &mut VisMap, vet: &CSiftAggVet, part: Option<&CSiftPartDesc>) -> Result<bool, SiftError> => {
    let Some(part) = part else {
        return Ok(false);
    };
    Ok(part_settled(vet, Some(part)) || map.sees_part({ vet.heap.as_ref() }, part)?)
    };
}
