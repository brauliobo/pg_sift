#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

//! Shared-memory concurrency primitives with compile-time lock ordering.
//!
//! Encapsulates all `unsafe` shared-memory, `LWLock`, seqlock, and DSA pointer
//! abstractions behind safe, lifetime-checked Rust APIs so higher crates
//! (`sift-quarantine`, `sift-maint`) remain `#![forbid(unsafe_code)]`.

pub mod budget;
pub mod dsmreg;
pub mod host;
pub mod lock;
pub mod morsel;
pub mod morsel_test_ops;
pub mod retired;
pub mod ring_test_ops;
pub mod tid_lease;
pub mod vis;

pub use budget::{ADMIT_SOFT_PCT, AdmitState};
pub use lock::{
    LEVEL_MAINT_SCHED, LEVEL_NONE, LEVEL_QUAR_SHM, LockToken, SIFT_DSM_CODE_ID_BYTES, Seqlock,
    ShmLock,
};
pub use morsel::{MORSEL_LANES, morsel_run};

/// Block number within a PostgreSQL relation file.
pub type BlockNumber = u32;

/// PostgreSQL object identifier.
pub type Oid = u32;

/// Relation file locator `(spc, db, rel_number)` matching PG `RelFileLocator`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RelFileLocator {
    pub spc_oid: Oid,
    pub db_oid: Oid,
    pub rel_number: u32,
}

impl RelFileLocator {
    #[inline]
    pub const fn new(spc_oid: Oid, db_oid: Oid, rel_number: u32) -> Self {
        Self {
            spc_oid,
            db_oid,
            rel_number,
        }
    }
}

impl RelFileLocator {
    #[inline]
    pub const fn hash64(self) -> u64 {
        let x = ((self.spc_oid as u64) << 32) | (self.db_oid as u64);
        fmix64(fold64(x, self.rel_number as u64))
    }
}

/// Murmur3 32-bit and 64-bit finalizers matching `sift_fmix32` / `sift_fmix64`.
pub use sift_abi::hash::{fmix32, fmix64};

/// Mix two 64-bit words matching `sift_fold64`.
#[inline]
pub const fn fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ b.wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
}
