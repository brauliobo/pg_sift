#![forbid(unsafe_code)]

//! `SiftColRel` metadata cache, `amcanreturn` / Index-Only Scan eligibility,
//! key attribute & key-order resolution, and build lock planning
//! (`src/col/am/{rel.c,key_attrs.c,key_order.c,ioss.c,lock.c}`).

use crate::dispatch::FormatMajor;
use crate::options::SiftColOptions;

/// Lock strength required on the target heap table for `CREATE INDEX ... USING sift_col` (`lock.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BuildHeapLock {
    ShareLock,
    ShareRowExclusiveLock,
}

/// Pure-Rust decision for `sift_col_build_lock` (`lock.c`):
/// Plain Format 2 builds without tracking/connect/scope/list_lookup on a non-partitioned
/// plain heap table can take `ShareLock`; everything else reserves `ShareRowExclusiveLock`
/// upfront to avoid lock-upgrade deadlocks.
pub fn plan_build_heap_lock(
    build_major: FormatMajor,
    opts: &SiftColOptions,
    is_repack_replacement: bool,
    is_plain_nonpartitioned_heap: bool,
) -> BuildHeapLock {
    let plain_build = !is_repack_replacement
        && build_major.tracks_addresses()
        && opts.track_changes == "off"
        && (opts.connect.is_empty() || opts.connect == "off" || opts.connect == "auto:")
        && (opts.scope.is_empty() || opts.scope == "off")
        && opts.list_lookup.as_deref().unwrap_or("").is_empty();
    if plain_build && is_plain_nonpartitioned_heap {
        BuildHeapLock::ShareLock
    } else {
        BuildHeapLock::ShareRowExclusiveLock
    }
}
