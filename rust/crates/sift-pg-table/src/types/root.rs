use crate::types::{CChainStamp, CSiftPartitionEntry};
use core::ffi::{c_int, c_void};
use core::ops::ControlFlow;
use sift_abi::ffi::{CRelFileLocator, CSiftManifestScopeRef};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_alloc::BudgetVec;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::{CSiftPartDesc, SiftPlanPartList};
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CShmIndexMeta {
    pub locator: CRelFileLocator,
    pub state_flags: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub partdir_root_blk: u32,
    pub scope_dir_blk: u32,
    pub partdir_level: u16,
    pub nscopes: u16,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub meta_flags: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub vm_all_visible_vblocks: u32,
    pub vm_all_frozen_vblocks: u32,
    pub l0_count_plus_one: u64,
    pub vm_total_vblocks: u64,
}
/// Exact C-ABI mirror of `SiftPlanSnapshot` (`src/col/f2/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanSnapshot {
    pub locator: CRelFileLocator,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub tail_appends: u64,
    pub tail_stats: crate::types::CPlanTailStats,
    pub tail_stats_cached: bool,
    npartitions: c_int,
    partitions: *mut CSiftPartitionEntry,
    partlists: *mut SiftPlanPartList,
    tails: *const crate::types::CSiftPartTailView,
    pub part_id_ht: *mut u32,
    pub part_id_mask: u32,
    pub nscopes: c_int,
    pub scopes: *mut CSiftManifestScopeRef,
    scope_maps: *mut c_void,
    nscope_maps: c_int,
    preagg: *mut c_void,
    pub card_view: *mut c_void,
    card_cx: *mut sift_abi::HostMemCtx,
    pub lifecycle_id: u64,
    card_cb: [usize; 3],
    card_old: *mut sift_abi::HostMemCtx,
    pub card_built: bool,
    pub card_schema_hash: u32,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub card_nsampled: c_int,
    pub card_sampled: [crate::types::CPlanCardPart; 16],
    pub checked_plan: u64,
    pub slabs_in_memory: bool,
    cx: *mut sift_abi::HostMemCtx,
    pub size: usize,
    pub pins: c_int,
    pub retired: bool,
    pub used: u64,
    pub node: [usize; 2],
    pub queue: [usize; 2],
    pub fingerprinted: bool,
    pub parts_fp: u64,
    pub visibility_fp: u64,
}
const _: () = assert!(core::mem::offset_of!(CSiftPlanSnapshot, npartitions) == 84);
const _: () = assert!(core::mem::offset_of!(CSiftPlanSnapshot, partitions) == 88);
const _: () = assert!(core::mem::offset_of!(CSiftPlanSnapshot, tails) == 104);
sift_pg_base::from_zeros!(CSiftPlanSnapshot);
pub type PlanPartListVisitFn = fn(
    snap: &CSiftPlanSnapshot,
    rel: &HostRel,
    pi: usize,
    visit: &mut dyn FnMut(&CSiftPartDesc) -> ControlFlow<()>,
) -> Result<ControlFlow<()>, SiftError>;

static PLAN_PARTLIST_VISITOR: std::sync::OnceLock<PlanPartListVisitFn> = std::sync::OnceLock::new();

/// Registers the lazy part-list visitor implementation (called by `sift-pg-f2-storage`).
pub fn register_plan_partlist_visitor(f: PlanPartListVisitFn) {
    let _ = PLAN_PARTLIST_VISITOR.set(f);
}

impl CSiftPlanSnapshot {
    /// Number of partitions in this snapshot.
    #[inline]
    pub const fn npartitions(&self) -> usize {
        if self.npartitions < 0 { 0 } else { self.npartitions as usize }
    }

    #[inline]
    pub fn partitions(&self) -> &[CSiftPartitionEntry] {
        // SAFETY: `set_partitions` was given `npartitions` entries that outlive the snapshot.
        unsafe { sift_pg_base::guard::opt_slice(self.partitions, self.npartitions()) }
    }

    /// The allocation that `set_partitions` was given, for the owner that frees it.
    #[inline]
    pub const fn raw_partitions(&self) -> *mut CSiftPartitionEntry {
        self.partitions
    }

    /// Whether the tails of the partitions were read.
    #[inline]
    pub const fn has_tails(&self) -> bool {
        !self.tails.is_null()
    }

    /// One tail view for each partition, or none when they were not read.
    #[inline]
    pub fn tails(&self) -> &[crate::types::CSiftPartTailView] {
        // SAFETY: `set_tails` was given null or as many views as there are partitions.
        unsafe { sift_pg_base::guard::opt_slice(self.tails, if self.has_tails() { self.npartitions() } else { 0 }) }
    }

    /// # Safety
    /// The entries outlive the snapshot and all its views.
    #[inline]
    pub fn set_partitions(&mut self, entries: &[CSiftPartitionEntry]) {
        (self.partitions, self.npartitions) = (
            if entries.is_empty() { core::ptr::null_mut() } else { entries.as_ptr().cast_mut() },
            entries.len() as c_int,
        );
    }

    /// # Safety
    /// When present, the slice has a view for each partition, which outlive the snapshot and all its views.
    #[inline]
    pub fn set_tails(&mut self, tails: Option<&[crate::types::CSiftPartTailView]>) {
        self.tails = tails.map_or(core::ptr::null(), <[_]>::as_ptr);
    }

    fn list(&self, pi: usize) -> Option<SiftPlanPartList> {
        if pi >= self.npartitions() || self.partlists.is_null() {
            return None;
        }
        Some(unsafe { *self.partlists.add(pi) })
    }

    pub fn cached_parts(&self, pi: usize) -> Option<&[CSiftPartDesc]> {
        let list = self.list(pi)?;
        if list.parts.is_null() {
            return None;
        }
        Some(unsafe { sift_pg_base::guard::opt_slice(list.parts, list.nparts as usize) })
    }

    pub fn partition_nparts(&self, pi: usize) -> usize {
        self.list(pi).map_or(0, |list| list.nparts as usize)
    }

    /// Total number of parts across all partitions (no I/O).
    #[inline]
    pub fn total_nparts(&self) -> usize {
        (0..self.npartitions()).map(|i| self.partition_nparts(i)).sum()
    }

    /// Manifest generation recorded for partition `pi` (no I/O).
    #[inline]
    pub fn partition_manifest_gen(&self, pi: usize) -> u64 {
        self.list(pi).map_or(0, |list| list.manifest_gen)
    }

    #[inline]
    pub const fn cx(&self) -> *mut sift_abi::HostMemCtx {
        self.cx
    }

    #[inline]
    pub fn set_cx(&mut self, cx: *mut sift_abi::HostMemCtx) {
        self.cx = cx;
    }

    #[inline]
    pub const fn preagg_ptr(&self) -> *mut c_void {
        self.preagg
    }

    #[inline]
    pub fn set_preagg_ptr(&mut self, p: *mut c_void) {
        self.preagg = p;
    }

    #[inline]
    pub const fn scope_maps_ptr(&self) -> *mut c_void {
        self.scope_maps
    }

    #[inline]
    pub const fn nscope_maps(&self) -> c_int {
        self.nscope_maps
    }

    #[inline]
    pub fn set_scope_maps(&mut self, ptr: *mut c_void, n: c_int) {
        self.scope_maps = ptr;
        self.nscope_maps = n;
    }

    #[inline]
    pub fn set_lifecycle_state(
        &mut self,
        pins: c_int,
        retired: bool,
        card_cx: *mut sift_abi::HostMemCtx,
        card_old: *mut sift_abi::HostMemCtx,
    ) {
        self.pins = pins;
        self.retired = retired;
        self.card_cx = card_cx;
        self.card_old = card_old;
    }

    /// Visits the part descriptors of partition `pi` in order.
    #[inline]
    pub fn visit_parts<T>(
        &self,
        rel: &HostRel,
        pi: usize,
        mut f: impl FnMut(&CSiftPartDesc) -> ControlFlow<T>,
    ) -> Result<ControlFlow<T>, SiftError> {
        if self.partition_nparts(pi) == 0 {
            return Ok(ControlFlow::Continue(()));
        }
        if let Some(parts) = self.cached_parts(pi) {
            return Ok(parts.iter().try_for_each(f));
        }
        let Some(&visitor) = PLAN_PARTLIST_VISITOR.get() else {
            return Err(SiftError::invariant("plan snapshot lazy partlist visitor not registered"));
        };
        let mut out: Option<T> = None;
        let _ = visitor(self, rel, pi, &mut |desc| match f(desc) {
            ControlFlow::Continue(()) => ControlFlow::Continue(()),
            ControlFlow::Break(v) => {
                out = Some(v);
                ControlFlow::Break(())
            }
        })?;
        Ok(match out {
            Some(v) => ControlFlow::Break(v),
            None => ControlFlow::Continue(()),
        })
    }

    /// Visits the part descriptors of partition `pi` with a fallible callback.
    #[inline]
    pub fn try_visit_parts<T>(
        &self,
        rel: &HostRel,
        pi: usize,
        mut f: impl FnMut(&CSiftPartDesc) -> Result<ControlFlow<T>, SiftError>,
    ) -> Result<ControlFlow<T>, SiftError> {
        let mut err: Option<SiftError> = None;
        let flow = self.visit_parts(rel, pi, |desc| match f(desc) {
            Ok(ControlFlow::Continue(())) => ControlFlow::Continue(()),
            Ok(ControlFlow::Break(v)) => ControlFlow::Break(Some(v)),
            Err(e) => {
                err = Some(e);
                ControlFlow::Break(None)
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        match flow {
            ControlFlow::Break(Some(v)) => Ok(ControlFlow::Break(v)),
            _ => Ok(ControlFlow::Continue(())),
        }
    }

    /// Returns the `pj`-th part descriptor of partition `pi`, if present.
    #[inline]
    pub fn part_at(&self, rel: &HostRel, pi: usize, pj: usize) -> Result<Option<CSiftPartDesc>, SiftError> {
        if pj >= self.partition_nparts(pi) {
            return Ok(None);
        }
        if let Some(parts) = self.cached_parts(pi) {
            return Ok(parts.get(pj).copied());
        }
        let mut idx = 0usize;
        match self.visit_parts(rel, pi, |desc| {
            if idx == pj {
                return ControlFlow::Break(*desc);
            }
            idx += 1;
            ControlFlow::Continue(())
        })? {
            ControlFlow::Break(d) => Ok(Some(d)),
            ControlFlow::Continue(()) => Ok(None),
        }
    }

    /// Collects all part descriptors of partition `pi` into a `Vec`.
    #[inline]
    pub fn parts_vec(&self, rel: &HostRel, pi: usize) -> Result<Vec<CSiftPartDesc>, SiftError> {
        let mut out = Vec::with_capacity(self.partition_nparts(pi));
        let _ = self.visit_parts(rel, pi, |desc| {
            out.push(*desc);
            ControlFlow::Continue::<()>(())
        })?;
        Ok(out)
    }

    /// Cache-internal backing array pointer (only for snapshot loader/slab_view).
    #[inline]
    pub fn raw_partlists(&self) -> *mut SiftPlanPartList {
        self.partlists
    }

    /// # Safety
    /// The array and its initialized descriptors must outlive the snapshot and all its views.
    #[inline]
    pub unsafe fn set_raw_partlists(&mut self, ptr: *mut SiftPlanPartList) {
        self.partlists = ptr;
    }
}
unsafe extern "C" {
    pub fn sift_f2_pg_horizon_vac_begin_try(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_f2_pg_vac_delay_point_try(err: *mut SiftErrBuf) -> SiftStatus;
}
/// The heap addresses of the rows in the slab at `head`, as they were at `stamp`.
#[derive(Debug)]
pub struct SlabAddresses {
    pub head: u32,
    pub stamp: CChainStamp,
    pub lowest: u64,
    pub highest: u64,
    /// All of them, sorted; none if there was no room.
    pub all: Option<BudgetVec<u64>>,
}
impl SlabAddresses {
    pub fn may_hold(&self, tid: u64) -> bool {
        let in_range = (self.lowest..=self.highest).contains(&tid);
        in_range && self.all.as_ref().is_none_or(|all| all.binary_search(&tid).is_ok())
    }
}
/// What is known of the slab of a partition.
#[derive(Debug)]
pub struct SlabEnv {
    pub l0_head: u32,
    pub appends: u64,
    pub l0_known: bool,
    pub addresses: Option<SlabAddresses>,
}
impl Default for SlabEnv {
    fn default() -> Self {
        Self { l0_head: sift_abi::pg::INVALID_BLOCK_NUMBER, appends: 0, l0_known: false, addresses: None }
    }
}
#[derive(Debug)]
pub struct TidIndex {
    pub locator: CRelFileLocator,
    pub relid: u32,
    pub relhash: u32,
    pub manifest_version: u64,
    pub partitions: Vec<(u64, u64)>,
    pub slots: Vec<sift_f2_part::tid_locate::TidSlotC>,
    pub loose: Vec<sift_f2_part::tid_locate::TidSlotC>,
    pub tree_leaves: u32,
    pub tree_max: Vec<u64>,
    pub slabs: Vec<crate::types::SlabEnv>,
    pub last_slot: Option<(i32, i32)>,
    pub tick: u64,
    pub visits: u32,
    pub bytes: usize,
}
impl crate::types::TidIndex {
    pub fn matches(&self, v: &crate::types::CSiftPlanSnapshot) -> bool {
        let np = usize::try_from(v.npartitions).unwrap_or(0);
        if self.partitions.len() != np {
            return false;
        }
        for (i, &(pid, mgen)) in self.partitions.iter().enumerate() {
            let e = unsafe { &*v.partitions.add(i) };
            if e.part_id != pid || e.manifest_gen != mgen {
                return false;
            }
        }
        true
    }
    pub fn visit<F: FnMut(&sift_f2_part::tid_locate::TidSlotC) -> bool>(&self, lo: u64, hi: u64, mut f: F) -> bool {
        unsafe { sift_pg_base::pg::frame::global::result(|| crate::leaf::sift_f2_pg_phase_visit_tbl(2)) };
        let n = self.slots.len();
        if n > 0 {
            let mut stack = [0usize; 64];
            let mut sp = 0usize;
            stack[0] = 1;
            sp += 1;
            let leaves = self.tree_leaves as usize;
            while sp > 0 {
                sp -= 1;
                let node = stack[sp];
                if node >= self.tree_max.len() || self.tree_max[node] < lo {
                    continue;
                }
                if node >= leaves {
                    let idx = node - leaves;
                    if idx < n {
                        let s = &self.slots[idx];
                        if s.tid_min <= hi && s.tid_max >= lo && f(s) {
                            return true;
                        }
                    }
                } else {
                    let left = node * 2;
                    let right = left + 1;
                    if left < self.tree_max.len() && self.tree_max[left] >= lo {
                        stack[sp] = left;
                        sp += 1;
                    }
                    let rmin = right << right.leading_zeros().saturating_sub(leaves.leading_zeros());
                    let r_idx = rmin - leaves;
                    if r_idx < n
                        && self.slots[r_idx].tid_min <= hi
                        && right < self.tree_max.len()
                        && self.tree_max[right] >= lo
                    {
                        stack[sp] = right;
                        sp += 1;
                    }
                }
            }
        }
        for s in &self.loose {
            if f(s) {
                return true;
            }
        }
        false
    }
}
#[derive(Debug, Clone, Copy)]
pub struct TidScanContext<'a> {
    pub rel: &'a HostRel,
    pub store: &'a crate::types::CSiftF2Store,
    pub cx: sift_pg_base::pg::McxtRef<'a>,
}
#[derive(Debug)]
pub struct TidScan<'a> {
    pub rel: &'a HostRel,
    pub store: &'a crate::types::CSiftF2Store,
    pub view: &'a crate::types::CSiftPlanSnapshot,
    pub index: Option<Box<crate::types::TidIndex>>,
}

pub type ScanVisitor<'a> =
    dyn FnMut(&sift_abi::handles::SiftF2GranuleBuf, &CSiftPartitionEntry, u32) -> Result<(), SiftError> + 'a;

pub type RowCheck<'a> = dyn FnMut(&crate::types::CSiftF2Loc) -> Result<(), SiftError> + 'a;
