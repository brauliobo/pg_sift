//! Adds the parts a summary names to the parts of a read.
use super::super::bridge_rt::{BridgeDeletes, BridgedPart, sift_f2s_bridge_deletes, sift_f2s_bridge_lookup};
use super::super::pg::{pg_try_copy, sift_pg_w5b_pdel_idx_build};
use super::super::slot_abi::{CPlanSnapshot, sift_pg_w5a_store_time_cols};
use super::super::structs::CScopeParts;
use super::super::structs::CScopeSlot;
use super::bridge_read::{BridgeRead, UnnamedPart};
use crate::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1};
use crate::cube::object::part_at;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePartMapEntryC, SiftScopeReadMaskC};
use crate::f2::cube::api_build::sift_scope_rmask_build;
use crate::f2::cube::api_io::sift_v3_part_phys_first_at;
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::f2::preagg::views::PlanSnapshotView;
use core::ffi::c_void;
use core::ptr;
use sift_f2_scope_store::named_parts::{
    BridgeRecord, NamedParts, NamedPartsHost, PartSource, PlanPartition, resolve_named_parts,
};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::{free_opt, opt_slice_mut};
use sift_pg_base::pg::pg_try_call;
struct Resolver<'a> {
    p: *mut CScopeParts,
    plan: PlanSnapshotView<'a>,
    meta: &'a SiftScopeMetaC,
    bridge: BridgeRead,
    retired: Vec<BridgedPart>,
    dead_indexes: Vec<*const c_void>,
    dead: BridgeDeletes,
    /// The granules the query reads, once asked for; `None` when no part can be skipped.
    mask: Option<Option<SiftScopeReadMaskC>>,
    pinned: bool,
}
/// Resolves the parts `meta` names against `plan` and adds them to `p`.
///
/// # Safety
/// The pointers are the live parts, plan snapshot and open summary of one read, and `p` was
/// allocated in the current memory context.
pub(crate) unsafe fn add_named_parts(
    p: &mut CScopeParts,
    plan: &CPlanSnapshot,
    meta: &SiftScopeMetaC,
) -> Result<NamedParts, SiftError> {
    // SAFETY: by contract.
    let (plan, meta, bridge) = unsafe { (PlanSnapshotView::new(&*plan), &*meta, BridgeRead::of(&*p)) };
    let mut resolver = Resolver {
        p,
        plan,
        meta,
        bridge,
        retired: Vec::new(),
        dead_indexes: Vec::new(),
        dead: BridgeDeletes::default(),
        mask: None,
        pinned: false,
    };
    let gens = resolver.plan_part_gens()?;
    let named =
        (0..meta.hdr.nparts).map(|entry| Ok(resolver.entry(entry)?.part_gen)).collect::<Result<Vec<_>, SiftError>>()?;
    let found = resolve_named_parts(&mut resolver, &partitions(plan), &gens, &named)?;
    resolver.finish(found);
    Ok(found)
}
fn partitions(plan: PlanSnapshotView<'_>) -> Vec<PlanPartition> {
    plan.partitions()
        .iter()
        .enumerate()
        .map(|(k, partition)| PlanPartition {
            part_id: partition.part_id,
            nparts: plan.partition_nparts(k) as u32,
            has_col_delta: plan.tails().get(k).is_some_and(|tail| tail.has_col_delta),
        })
        .collect()
}
impl<'a> Resolver<'a> {
    fn plan_part_gens(&self) -> Result<Vec<u64>, SiftError> {
        let mut gens = Vec::with_capacity(self.plan.total_nparts());
        let rel = unsafe { &*(*self.p).rel };
        for i in 0..self.plan.npartitions() {
            let _ = self.plan.visit_parts(rel, i, |d| {
                gens.push(d.part_gen);
                core::ops::ControlFlow::Continue::<()>(())
            })?;
        }
        Ok(gens)
    }
    fn entry(&self, entry: u32) -> Result<SiftScopePartMapEntryC, SiftError> {
        part_at(self.meta, entry)
    }
    fn desc(&self, source: PartSource) -> Result<CSiftPartDesc, SiftError> {
        match source {
            PartSource::Live { partition, index } => {
                let rel = unsafe { &*(*self.p).rel };
                self.plan
                    .part_at(rel, partition as usize, index as usize)?
                    .ok_or_else(|| SiftError::invariant("named part index out of range"))
            }
            PartSource::Retired(handle) => {
                // SAFETY: `PartDesc` and `CSiftPartDesc` are identical C-ABI mirrors of `SiftPartDesc`.
                Ok(unsafe { *ptr::from_ref(self.retired[handle as usize].desc()).cast::<CSiftPartDesc>() })
            }
        }
    }
    fn dead_index(&self, dead: Option<u32>) -> *const c_void {
        dead.map_or(ptr::null(), |i| self.dead_indexes[i as usize])
    }
    /// Whether a value changed the time of a row in place, so that zones cannot skip parts.
    fn time_dirty(&self) -> bool {
        let (mut first, mut second, mut time_col) = (0, 0, 0);
        // SAFETY: `p` holds the open store and the configuration of the read.
        let time_leaf = unsafe {
            let store = (*self.p).store_ptr().cast();
            sift_pg_w5a_store_time_cols(store, &mut first, &mut second, &mut time_col);
            (*self.p).cfg().time_leaf
        };
        let flag = match time_leaf + 1 {
            col if col == first => Some(SIFT_CDLA_DIRTY_TIME0),
            col if col == second => Some(SIFT_CDLA_DIRTY_TIME1),
            _ => None,
        };
        time_leaf < 0
            || !self.plan.raw().has_tails()
            || self
                .plan
                .tails()
                .iter()
                .any(|tail| tail.has_col_delta && flag.is_none_or(|flag| tail.col_delta.flags & flag != 0))
    }
    fn read_mask(&self) -> Result<Option<SiftScopeReadMaskC>, SiftError> {
        // SAFETY: `p` is live; the mask is built in the current memory context.
        unsafe {
            let p = &*self.p;
            if p.added_span.all || self.time_dirty() {
                return Ok(None);
            }
            pg_try_copy(|| {
                let mut mask = SiftScopeReadMaskC::default();
                let span = (&raw const p.added_span).cast();
                let none = ptr::null();
                sift_scope_rmask_build(
                    self.meta,
                    p.keys.as_ptr(),
                    p.keys.count(),
                    none,
                    0,
                    ptr::null(),
                    span,
                    &mut mask,
                );
                Some(mask)
            })
        }
    }
    fn finish(self, found: NamedParts) {
        // SAFETY: `p` holds `n` slots; the mask and the deletes were allocated by this read.
        unsafe {
            let slots = opt_slice_mut((*self.p).s, (*self.p).n.get().max(0) as usize);
            sift_host::sort::sort_by_key(slots, |slot| slot.base);
            (*self.p).bridged = found.bridged;
            (*self.p).bridge_rows = self.dead.n;
            free_opt(self.mask.flatten().map_or(ptr::null_mut(), |mask| mask.want));
            free_opt(self.dead.tids);
        }
        if found.missing != 0 && self.pinned {
            self.bridge.unpin();
        }
    }
}
impl NamedPartsHost for Resolver<'_> {
    type Error = SiftError;
    fn pin_bridge(&mut self) -> Result<(), SiftError> {
        self.bridge.pin()?;
        self.pinned = true;
        Ok(())
    }
    fn lookup(&mut self, part_gen: u64) -> Result<Option<BridgeRecord>, SiftError> {
        // SAFETY: `p` holds the open relation.
        let found = unsafe { sift_f2s_bridge_lookup(((*self.p).rel).cast::<sift_abi::HostRel>().as_ref(), part_gen) }?;
        Ok(found.map(|part| {
            let record = BridgeRecord {
                handle: self.retired.len() as u32,
                part_id: part.part_id,
                old_gens: part.inputs().iter().map(|d| d.part_gen).collect(),
                new_gens: part.outputs().collect(),
            };
            self.retired.push(part);
            record
        }))
    }
    fn deletes(&mut self, source: PartSource, part_id: u64, sig: u64) -> Result<bool, SiftError> {
        let (desc, dead) = (self.desc(source)?, &raw mut self.dead);
        // SAFETY: `desc` is a part of the plan or of a bridge record held by `self`.
        unsafe {
            let (rel, snap) = ((*self.p).rel, (*self.p).snap);
            pg_try_copy(|| {
                sift_f2s_bridge_deletes(
                    sift_pg_base::pg::held(rel),
                    sift_pg_base::pg::held(snap),
                    (&raw const desc).cast(),
                    part_id,
                    sig,
                    dead,
                )
            })
        }
    }
    fn mark_replacements(&mut self, new_gens: &[(u64, u64)]) -> Result<(), SiftError> {
        self.bridge.mark_replacements(new_gens.iter().map(|&(part_gen, _)| part_gen))
    }
    fn is_replacement(&mut self, part_gen: u64) -> Result<bool, SiftError> {
        Ok(self.bridge.is_replacement(part_gen))
    }
    fn mark_unnamed(&mut self, handle: u32, old: u32, part_id: u64, dead: Option<u32>) -> Result<(), SiftError> {
        let desc = self.retired[handle as usize].inputs()[old as usize];
        let dead = self.dead_index(dead);
        self.bridge.mark_unnamed(UnnamedPart { desc, part_id, dead })
    }
    fn dead_len(&self) -> u32 {
        self.dead.n
    }
    fn index_dead(&mut self, from: u32) -> Result<Option<u32>, SiftError> {
        if from >= self.dead.n {
            return Ok(None);
        }
        let mut index = ptr::null();
        // SAFETY: `tids` holds `n` entries and `from` is below `n`.
        unsafe {
            let tids = self.dead.tids.add(from as usize);
            sift_pg_w5b_pdel_idx_build(tids, (self.dead.n - from) as i32, &mut index)?;
        }
        self.dead_indexes.push(index);
        Ok(Some(self.dead_indexes.len() as u32 - 1))
    }
    fn skippable(&mut self, entry: u32) -> Result<bool, SiftError> {
        let e = self.entry(entry)?;
        let mask = match self.mask {
            Some(mask) => mask,
            None => *self.mask.insert(self.read_mask()?),
        };
        // SAFETY: the mask was built for this summary.
        Ok(mask.is_some_and(|mask| unsafe { !sift_rmask_want_span(&mask, e.base_granule_idx, e.ngranules) }))
    }
    fn add(&mut self, entry: u32, source: PartSource, part_id: u64, dead: Option<u32>) -> Result<(), SiftError> {
        let e = self.entry(entry)?;
        let (desc, dead) = (self.desc(source)?, self.dead_index(dead));
        // SAFETY: `desc` is live and copied into the slot, and the parts are not borrowed.
        unsafe {
            let first = pg_try_call(|| sift_v3_part_phys_first_at(self.meta, entry))?;
            let slot = CScopeSlot::new(&*ptr::from_ref(&desc).cast(), part_id, e.base_granule_idx, e.ngranules, first);
            (*self.p).add_slot(CScopeSlot { bridge_dead: dead, ..slot })?;
        }
        Ok(())
    }
}
