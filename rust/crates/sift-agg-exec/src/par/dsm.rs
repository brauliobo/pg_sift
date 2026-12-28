//! Zero-pointer `#[repr(C)]` Parallel DSM shared-memory layout & synchronization
//! protocol (`src/agg/gen/gen.h`, `src/agg/par/dsm.c`, `src/agg/par/plan.c`).
//!
//! Every shared struct placed in DSM contains strictly offsets and atomics (zero raw
//! pointers), with compile-time layout assertions verifying PostgreSQL cache-line
//! isolation (`64B` / `128B`) and `SiftAggRecHdr` / `SiftAggDistRec` wire offsets.

pub const AGGREC_DIST_FUSED: u16 = 0x0020;
