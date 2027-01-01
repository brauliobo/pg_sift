use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_f2_derived::parallel::{PartPlanFlags, ScanPart};
use sift_pg_base::abi::counted::CountedArray;
pub const GRANULE_DIR_LEVELS: usize = 4;
pub use sift_pg_f2_storage::host::SiftConnStamp;
const _: () = assert!(size_of::<SiftConnStamp>() == 16);
pub use sift_pg_f2_storage::host::SiftDerivedLinkHeader;
const _: () = assert!(size_of::<SiftDerivedLinkHeader>() == 48);
pub use sift_pg_f2_storage::host::SiftDerivedLinkEntry;
const _: () = assert!(size_of::<SiftDerivedLinkEntry>() == 32);
pub use sift_pg_f2_storage::host::SiftDerivedRecord;
const _: () = assert!(size_of::<SiftDerivedRecord>() == 384);
const _: () = assert!(offset_of!(SiftDerivedRecord, part) == 32);
const _: () = assert!(offset_of!(SiftDerivedRecord, granule) == 344);
pub use sift_pg_f2_storage::host::SiftDerivedResumeCursor;
const _: () = assert!(size_of::<SiftDerivedResumeCursor>() == 16);
pub use sift_pg_f2_storage::host::SiftDerivedLedger;
const _: () = assert!(size_of::<SiftDerivedLedger>() == 336);
pub use sift_pg_f2_storage::host::SiftDerivedSourcePart;
pub use sift_pg_f2_storage::host::{BuildMem, RecordSort, SiftDerivedBuild};
const _: () = assert!(size_of::<SiftDerivedSourcePart>() == 320);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPartPlan {
    pub source: SiftDerivedSourcePart,
    pub reuse: bool,
    pub unsettled_carry: bool,
    pub has_old: bool,
    pub covered: bool,
    pub has_lineage: bool,
    pub before_cursor: bool,
    pub after_target: bool,
    pub budget_deferred: bool,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub lookup_dirty_granules: u32,
    pub lookup_kinds: u32,
    /// A bit for each granule that changed. It is empty when any of them may have.
    pub dirty: CountedArray<u64>,
    pub dirty_rows: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub est_rewrite_bytes: u64,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
}
impl SiftDerivedPartPlan {
    pub(crate) fn dirty_words(&self) -> Option<&[u64]> {
        (!self.dirty.is_empty()).then_some(&*self.dirty)
    }
    /// Plans to read every granule.
    pub(crate) const fn read_whole(&mut self) {
        let part = &self.source.part;
        self.dirty_granules = self.ngranules;
        self.candidate_rows = part.nrows;
        self.candidate_bytes = part.nbytes;
        self.est_rewrite_bytes = part.nbytes;
    }
    pub(crate) const fn flags(&self) -> PartPlanFlags {
        PartPlanFlags {
            reuse: self.reuse,
            unsettled_carry: self.unsettled_carry,
            has_old: self.has_old,
            covered: self.covered,
            has_lineage: self.has_lineage,
            before_cursor: self.before_cursor,
            after_target: self.after_target,
            budget_deferred: self.budget_deferred,
        }
    }
    pub(crate) const fn scan_part(&self) -> ScanPart {
        ScanPart {
            flags: self.flags(),
            part_gen: self.source.part.part_gen,
            patched: self.source.patched,
            admit_bytes: self.candidate_bytes + self.est_rewrite_bytes,
        }
    }
}
const _: () = assert!(size_of::<SiftDerivedPartPlan>() == 400);
const _: () = assert!(offset_of!(SiftDerivedPartPlan, dirty) == 344);
pub use sift_f2_wire::epoch_wire::DerivedBranchEntry;
const _: () = assert!(size_of::<DerivedBranchEntry>() == 24);
/// How the pages of a directory hang together.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DirShape {
    pub nrecords: c_int,
    pub fan: c_int,
    pub keyed: bool,
    pub v3: bool,
    pub v4: bool,
    pub leaf_ends: CountedArray<c_int>,
    pub prior: *mut c_int,
    pub levels: c_int,
    pub npages: c_int,
    pub count: [c_int; GRANULE_DIR_LEVELS],
    pub offset: [c_int; GRANULE_DIR_LEVELS],
}
sift_pg_base::from_zeros!(DirShape);
const _: () = assert!(size_of::<DirShape>() == 80);

sift_pg_base::from_zeros!(SiftDerivedPartPlan);
