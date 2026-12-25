//! Visibility Map, Writer Leases, Orphan Tracking & Closed-Vblock Recycling
//! (`src/table/f2/vm/*`).

pub mod recycle;
pub mod state;

pub use recycle::{
    OrphanPrep, OrphanTracker, RecycledRun, VblockRecycler, VmOrphanSeen, VmVacuumInput,
    VmVacuumPass, VmVacuumReport,
};
pub use state::{
    SIFT_VM_ALL_FROZEN, SIFT_VM_ALL_VISIBLE, SIFT_VM_EVEN_BITS, VmBitmap, VmClearRange,
    VmFractions, VmLeaseSlot, VmLeaseTable, VmMeta, VmWalKind, VmWalRecord, vm_horizon_xid,
};
