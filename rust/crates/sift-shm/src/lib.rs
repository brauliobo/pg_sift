#![forbid(unsafe_code)]

//! Shared-memory concurrency primitives with compile-time lock ordering.
//!
//! Pure `#![forbid(unsafe_code)]` shared-memory, slot-math, and visibility
//! abstractions shared by `sift-quarantine`, `sift-maint`, and `sift-pg-runtime`.

use core::sync::atomic::{AtomicU32, Ordering};

pub mod budget;
pub mod dsmreg;
pub mod morsel;
pub mod morsel_test;
pub mod ring_test;
pub mod slot_math;
pub mod tid_lease;
pub mod vis;

pub use budget::{ADMIT_SOFT_PCT, AdmitState};
pub use morsel::{MORSEL_LANES, morsel_run};

/// Byte length of the DSM build code-id field (`SIFT_DSM_CODE_ID_BYTES`).
pub const SIFT_DSM_CODE_ID_BYTES: usize = 16;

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
        Self { spc_oid, db_oid, rel_number }
    }
}

impl RelFileLocator {
    #[inline]
    pub const fn hash64(self) -> u64 {
        let x = ((self.spc_oid as u64) << 32) | (self.db_oid as u64);
        fmix64(fold64(x, self.rel_number as u64))
    }
}

/// A [`RelFileLocator`] in shared memory. Readers check a sequence number to see that its parts belong together.
#[repr(C)]
#[derive(Debug, Default)]
pub struct AtomicLocator([AtomicU32; 3]);

impl AtomicLocator {
    #[inline]
    pub fn load(&self) -> RelFileLocator {
        let [spc_oid, db_oid, rel_number] = [0, 1, 2].map(|i: usize| self.0[i].load(Ordering::Relaxed));
        RelFileLocator { spc_oid, db_oid, rel_number }
    }

    #[inline]
    pub fn store(&self, loc: RelFileLocator) {
        self.0[0].store(loc.spc_oid, Ordering::Relaxed);
        self.0[1].store(loc.db_oid, Ordering::Relaxed);
        self.0[2].store(loc.rel_number, Ordering::Relaxed);
    }
}

/// Murmur3 32-bit and 64-bit finalizers matching `sift_fmix32` / `sift_fmix64`.
pub use sift_abi::hash::{fmix32, fmix64};

/// Mix two 64-bit words matching `sift_fold64`.
#[inline]
pub const fn fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ b.wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
}
