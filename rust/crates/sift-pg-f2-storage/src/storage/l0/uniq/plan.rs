//! The plan of the published rows of an index, narrowed to those that can hold one key.

use crate::f2::manifest::core_f2::PlanPartMatch;
use crate::f2::manifest::mf::rt_tail::sift_plan_hydrated_get_matching;
use crate::f2::storage::col_delta::CF2KeyRange;
use crate::f2::storage::part::prune::{CF2KeySet, sift_f2_part_overlaps};
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ops::Range;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostF2Scan, HostRel};
use sift_f2_l0::scan_algo::{first_reaching_partition, last_overlapping_partition};
use sift_f2_manifest::bounds::bound_overlaps;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::{CSiftPartDesc, SiftPlanPartList};
use sift_pg_base::pg::{McxtOps as _, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::{CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot};

/// A plan that lives in memory of `'a`.
#[derive(Clone, Copy, Debug)]
pub struct UniquePlan<'a>(&'a CSiftPlanSnapshot);

/// The parts of one partition.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub(super) struct PartList<'a>(SiftPlanPartList, PhantomData<&'a [CSiftPartDesc]>);

impl<'a> PartList<'a> {
    /// The same partition with other parts.
    pub(super) const fn with_parts(self, parts: &'a [CSiftPartDesc]) -> Self {
        Self(SiftPlanPartList { nparts: parts.len() as i32, parts: parts.as_ptr().cast_mut(), ..self.0 }, PhantomData)
    }
}

/// The partitions that a range of keys meets, and the range as the parts compare it.
pub(super) struct KeyReach {
    pub(super) partitions: Range<usize>,
    pub(super) bounded: bool,
    keys: Box<CF2KeySet>,
}

impl KeyReach {
    pub(super) fn meets(&self, part: &CSiftPartDesc) -> bool {
        // SAFETY: both are complete, and the set lists no values.
        unsafe { sift_f2_part_overlaps(ptr::from_ref(part).cast(), &raw const *self.keys) }
    }
}

type Bound = [u8; SIFT_BOUND_BYTES];

const fn bounds(range: &CF2KeyRange) -> (Option<&Bound>, Option<&Bound>) {
    (if range.has_lo { Some(&range.lo) } else { None }, if range.has_hi { Some(&range.hi) } else { None })
}

impl<'a> UniquePlan<'a> {
    /// The current plan of an index, with what its partitions hold in slabs.
    ///
    /// With a range only the partitions that meet it are complete.
    pub(super) fn current(
        index: &HostRel,
        range: Option<&CF2KeyRange>,
        memory: McxtRef<'a>,
    ) -> Result<Self, SiftError> {
        unsafe extern "C" fn meets(entry: *const SiftPartitionEntry, range: *mut HostF2Scan) -> bool {
            // SAFETY: the plan passes one of its partitions and the range that `current` gave it.
            unsafe {
                let (entry, range) = (&*entry, &*range.cast::<CF2KeyRange>());
                let (low, high) = bounds(range);
                bound_overlaps(&entry.key_lo, &entry.key_hi, low, high)
            }
        }
        let (only, range): (Option<PlanPartMatch>, _) = match range {
            Some(range) => (Some(meets), ptr::from_ref(range).cast_mut()),
            None => (None, ptr::null_mut()),
        };
        // SAFETY: the index is open, and the plan is made in this memory or stays cached for the transaction.
        unsafe {
            let plan = guard(|| sift_plan_hydrated_get_matching(index.as_ptr(), memory.as_ptr(), only, range.cast()))?;
            plan.cast::<CSiftPlanSnapshot>()
                .as_ref()
                .map(Self)
                .ok_or_else(|| SiftError::invariant("an index has no plan"))
        }
    }

    pub(crate) const fn as_ptr(self) -> *const c_void {
        ptr::from_ref(self.0).cast()
    }

    pub(super) const fn version(self) -> (u64, u64) {
        (self.0.manifest_version, self.0.scope_dir_gen)
    }

    pub(super) const fn parts_print(self) -> u64 {
        self.0.parts_fp
    }

    pub(super) const fn visibility_print(self) -> u64 {
        self.0.visibility_fp
    }

    pub(super) const fn len(self) -> usize {
        self.0.npartitions()
    }

    pub(super) fn partitions(self) -> &'a [CSiftPartitionEntry] {
        // SAFETY: a plan has an entry for each partition.
        self.0.partitions()
    }

    pub(super) fn visit_parts<T>(
        self,
        rel: &HostRel,
        partition: usize,
        f: impl FnMut(&CSiftPartDesc) -> core::ops::ControlFlow<T>,
    ) -> Result<core::ops::ControlFlow<T>, SiftError> {
        self.0.visit_parts(rel, partition, f)
    }

    pub(super) fn part_at(
        self,
        rel: &HostRel,
        partition: usize,
        at: usize,
    ) -> Result<Option<CSiftPartDesc>, SiftError> {
        self.0.part_at(rel, partition, at)
    }

    pub(super) fn list_stub(self, partition: usize) -> PartList<'a> {
        let ent = &self.partitions()[partition];
        PartList(
            sift_pg_base::abi::sift_types::SiftPlanPartList {
                part_id: ent.part_id,
                manifest_gen: ent.manifest_gen,
                nparts: 0,
                parts: ptr::null_mut(),
            },
            core::marker::PhantomData,
        )
    }

    fn tails(self) -> Option<&'a [CSiftPartTailView]> {
        // SAFETY: as above. The plan can lack all of them.
        if !self.0.has_tails() { None } else { Some(self.0.tails()) }
    }

    /// The first block of the slab of each partition.
    pub(super) fn slabs(self) -> impl Iterator<Item = u32> + use<'a> {
        let tails = self.tails();
        let own = move |(at, entry): (usize, &CSiftPartitionEntry)| tails.map_or(entry.l0_slab_blk, |t| t[at].l0_head);
        self.partitions().iter().enumerate().map(own)
    }

    pub(super) fn is_empty(self) -> bool {
        self.slabs().all(|slab| slab == INVALID_BLOCK_NUMBER) && self.0.total_nparts() == 0
    }

    pub(super) fn reach(self, range: &CF2KeyRange) -> KeyReach {
        let (partitions, (low, high)) = (self.partitions(), bounds(range));
        let of = |at: usize| (&partitions[at].key_lo, &partitions[at].key_hi);
        let first = first_reaching_partition(partitions.len(), low, of);
        let last = last_overlapping_partition(partitions.len(), first, high, of);
        let mut keys: Box<CF2KeySet> = Box::new(FromZeros::new_zeroed());
        (keys.n, keys.range[0]) = (1, *range);
        let end = usize::try_from(last).map_or(first, |last| (last + 1).max(first));
        KeyReach { partitions: first..end, bounded: range.has_lo || range.has_hi, keys }
    }

    /// The plan with the partitions of `at` alone, which have these parts.
    pub(super) fn with_parts(
        self,
        at: Range<usize>,
        lists: &'a [PartList<'a>],
        memory: McxtRef<'a>,
    ) -> Result<Self, SiftError> {
        let (partitions, tails) = (&self.partitions()[at.clone()], self.tails().map(|tails| &tails[at]));
        if partitions.len() != lists.len() {
            return Err(SiftError::invariant("a plan needs one list of parts for each partition"));
        }
        let mut next = *self.0;
        // SAFETY: the entries, their lists and their tails are of the plan that this one is cut from.
        unsafe {
            next.set_partitions(partitions.as_ptr().cast_mut(), lists.len() as i32);
            next.set_raw_partlists(lists.as_ptr().cast_mut().cast());
            next.set_tails(tails.map_or(ptr::null(), <[_]>::as_ptr));
        }
        next.part_id_ht = ptr::null_mut();
        next.part_id_mask = 0;
        next.nscopes = 0;
        next.scopes = ptr::null_mut();
        next.card_view = ptr::null_mut();
        next.fingerprinted = false;
        Ok(Self(memory.alloc(next)?))
    }

    /// The plan without the slabs of these partitions.
    pub(super) fn without_slabs(self, of: &[usize], memory: McxtRef<'a>) -> Result<Self, SiftError> {
        let (partitions, Some(tails)) = (memory.alloc_slice(self.partitions())?, self.tails()) else {
            return Err(SiftError::invariant("a plan lists no slabs"));
        };
        let tails = memory.alloc_slice(tails)?;
        for &at in of {
            partitions[at].l0_slab_blk = INVALID_BLOCK_NUMBER;
            tails[at].l0_head = INVALID_BLOCK_NUMBER;
        }
        let mut next = *self.0;
        // SAFETY: `memory` keeps both for as long as the plan.
        unsafe {
            next.set_partitions(partitions.as_mut_ptr(), partitions.len() as i32);
            next.set_tails(tails.as_ptr());
        }
        Ok(Self(memory.alloc(next)?))
    }

    pub(super) const fn has_slabs(self) -> bool {
        self.0.has_tails()
    }
}
