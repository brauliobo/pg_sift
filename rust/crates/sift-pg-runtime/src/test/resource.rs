//! Test-only resource/leak hooks ported from `postgres/test/resource.c`.

use sift_pg_base::pg::{PgError, guard, pg_entry};
use sift_pg_sys::pg as pg_sys;
use std::alloc::{Layout, alloc};

unsafe extern "C-unwind" fn ct_burn_inval(_arg: pg_sys::Datum, _relid: pg_sys::Oid) {}

/// Consumes one PostgreSQL relcache callback slot for overflow tests.
#[pg_entry(export, abi = "C", entry = sift_test_consume_relcache_slot)]
pub fn consume_relcache_slot() -> Result<(), PgError> {
    // SAFETY: registers a no-op relcache callback for the test.
    guard(|| unsafe { pg_sys::CacheRegisterRelcacheCallback(Some(ct_burn_inval), 0) })?;
    Ok(())
}

/// Intentionally leaks 256 small allocations to exercise the leak detector.
#[pg_entry(export, abi = "C", entry = sift_test_leak_allocations)]
pub fn leak_allocations() -> Result<(), PgError> {
    for i in 0..256usize {
        if let Ok(layout) = Layout::from_size_align(1000 + i, 8) {
            // SAFETY: intentional test-only leak allocation.
            let p = unsafe { alloc(layout) };
            core::hint::black_box(p);
        }
    }
    Ok(())
}
