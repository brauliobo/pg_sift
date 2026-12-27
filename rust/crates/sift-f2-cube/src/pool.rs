//! Memory-bounded `ScopePool`, RAII `BudgetPermit` over `SharedPoolBudget`,
//! `SpillFile` abstraction, and external `ScopeSort` matching `src/col/f2/cube/pool.c`
//! and commits `319ff789df` / `8c114ffdc8`.
//!
//! Compile-time / RAII memory-budget invariants:
//! - Every live buffer in `ScopePool` carries a `BudgetPermit` that automatically
//!   releases its bytes from `SharedPoolBudget` on `Drop`.
//! - When spilling under shared pressure (`over_shared` or retaining inline prefix +
//!   `spill_blk + BLCKSZ > shared.limit`), `pool_fit_spill` clamps the spill block
//!   to `min(room, 32 KiB)` (with `BLCKSZ` floor, matching `8c114ffdc8`) and drops
//!   the inline buffer & its `BudgetPermit` BEFORE charging the spill write buffer
//!   + `BLCKSZ` `BufFile` overhead — guaranteeing peak live bytes never overshoot!

pub use sift_abi::pg::BLCKSZ;

// ---------------------------------------------------------------------------
// SpillFile trait + pure-Rust MemSpillFile
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SharedPoolBudget + RAII BudgetPermit
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ScopePool
// ---------------------------------------------------------------------------
