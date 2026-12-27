//! Restamp-only parsing and refresh sizing helpers (`src/col/f2/scope/refresh.c`).

pub(crate) const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;
pub(crate) const SIFT_SCOPE_SECTIONS_CAP: u32 = 32;
pub(crate) const SEC_SCOPE_HDR: u16 = 1025;

/// Computes the step cap remaining after reserving `publication_cost`.
#[inline]
pub const fn compute_storage_refresh_cap(cap: u64, pub_cost: u64) -> u64 {
    if cap > pub_cost {
        cap - pub_cost
    } else if cap > 0 {
        1
    } else {
        0
    }
}

/// Computes the bounded maintenance reader LRU slot count (`cap_maint_reader_lru`).
#[inline]
pub const fn compute_maint_lru_slots(room: usize, chunk_bytes: usize, max_slots: u32) -> u32 {
    if chunk_bytes == 0 {
        return max_slots;
    }
    let want = room / chunk_bytes;
    let clamped_lo = if want < 2 { 2 } else { want };
    if clamped_lo > max_slots as usize {
        max_slots
    } else {
        clamped_lo as u32
    }
}

/// Parses a `SiftScopeTrailer` (16 bytes: `magic: u32, nsec: u32, dir_off: u64`)
/// and validates it for `refresh_restamp_only`. Returns `(nsec, dir_off)`.
pub fn parse_restamp_trailer(trailer: &[u8]) -> Option<(u32, u64)> {
    if trailer.len() < 16 {
        return None;
    }
    let magic = u32::from_le_bytes(trailer[0..4].try_into().ok()?);
    let nsec = u32::from_le_bytes(trailer[4..8].try_into().ok()?);
    let dir_off = u64::from_le_bytes(trailer[8..16].try_into().ok()?);
    if magic != SIFT_SCOPE_META_MAGIC || nsec == 0 || nsec > SIFT_SCOPE_SECTIONS_CAP {
        return None;
    }
    Some((nsec, dir_off))
}

/// Finds the byte offset of `SEC_SCOPE_HDR` inside `SiftScopeSecEntry[nsec]`
/// (24 bytes each: `tag: u16, flags: u16, pad: u32, off: u64, len: u64`).
pub fn find_restamp_hdr_offset(dir_bytes: &[u8], nsec: u32, min_hdr_len: u64) -> Option<u64> {
    let n = nsec as usize;
    if dir_bytes.len() < n * 24 {
        return None;
    }
    for i in 0..n {
        let e = &dir_bytes[i * 24..(i + 1) * 24];
        let tag = u16::from_le_bytes(e[0..2].try_into().ok()?);
        let off = u64::from_le_bytes(e[8..16].try_into().ok()?);
        let len = u64::from_le_bytes(e[16..24].try_into().ok()?);
        if tag == SEC_SCOPE_HDR && len >= min_hdr_len {
            return Some(off);
        }
    }
    None
}

/// Decides whether `rebuild_smaller` (`refresh.c`) triggers a full rebuild.
#[inline]
pub const fn rebuild_smaller_precheck(reread: u64, live: u64) -> bool {
    reread.saturating_mul(4) > live.saturating_mul(3)
}

pub const SIFT_SCOPE_REFRESH_REBUILD: i32 = 0;
pub const SIFT_SCOPE_REFRESH_READY: i32 = 1;
pub const SIFT_SCOPE_REFRESH_MORE: i32 = 2;
pub const SIFT_SCOPE_REFRESH_DEFERRED: i32 = 3;
pub const SIFT_SCOPE_REFRESH_FRONTIER: i32 = 4;

pub const SIFT_SCOPE_FRESH: i32 = 0;

/// Bitmask of `SIFT_SMETA_*` flags preserved across incremental refresh writes
/// (`refresh_write_budgeted` in `src/col/f2/scope/refresh.c`).
pub(crate) const REFRESH_PRESERVE_FLAGS_MASK: u32 = (1u32 << 3)
    | (1u32 << 7)
    | (1u32 << 1)
    | (1u32 << 6)
    | (1u32 << 14)
    | (1u32 << 15)
    | (1u32 << 25)
    | (1u32 << 21)
    | (1u32 << 22)
    | (1u32 << 23)
    | (1u32 << 24);

/// Dispatch arm for `refresh_object` in `src/col/f2/scope/refresh.c`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RefreshObjMode {
    Dirty = 0,
    Parts = 1,
    Combined = 2,
}

/// Plans `refresh_object` dispatch mode and whether to install `rebuild_smaller`
/// (`refresh_object` in `refresh.c`).
#[inline]
pub const fn plan_refresh_object(
    has_parts: bool,
    nd: u32,
    is_partial: bool,
    has_chunk_reader: bool,
) -> (RefreshObjMode, bool) {
    let mode = if has_parts && nd > 0 {
        RefreshObjMode::Combined
    } else if has_parts {
        RefreshObjMode::Parts
    } else {
        RefreshObjMode::Dirty
    };
    let use_rebuild_cost = has_parts && !is_partial && has_chunk_reader;
    (mode, use_rebuild_cost)
}

/// Masks `old_flags` to the metadata flags preserved by an incremental rewrite.
#[inline]
pub const fn refresh_preserve_flags(old_flags: u32) -> u32 {
    old_flags & REFRESH_PRESERVE_FLAGS_MASK
}

/// Decides whether an incremental refresh may emit a `SEC_SCOPE_DELTA_JOURNAL`
/// (`refresh_write_budgeted` in `refresh.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn refresh_delta_journal_ok(
    has_build: bool,
    opt_stream_v2: bool,
    ranged: bool,
    partial: bool,
    nchanged: u32,
    nretired: u32,
    excl_len: u64,
    nkeys: u32,
) -> bool {
    has_build
        && opt_stream_v2
        && !ranged
        && !partial
        && nchanged == 0
        && nretired == 0
        && excl_len == 0
        && nkeys > 0
}

/// Decides whether `refresh_write_budgeted` may defer to a full rebuild.
#[inline]
pub const fn refresh_can_defer_rebuild(
    has_sibling: bool,
    partial: bool,
    separate_summaries: bool,
    par_defer_ok: bool,
) -> bool {
    !has_sibling && !partial && (separate_summaries || par_defer_ok)
}

/// Evaluates whether an existing summary is schema-compatible with `cfg`
/// (`refresh_incremental` in `refresh.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn refresh_schema_compatible(
    schema_hash_eq: bool,
    base_bins_ok: bool,
    maps_ok: bool,
    lists_ok: bool,
    stored_measures: u16,
    cfg_nmeas: u16,
    map_cuts_ok: bool,
    lists_buckets_ok: bool,
    old_has_dsets: bool,
    cfg_ndsets: u8,
    old_dset_filter: i32,
    cfg_dset_filter: i32,
) -> bool {
    let want_filter = if cfg_ndsets >= 2 { cfg_dset_filter } else { -1 };
    schema_hash_eq
        && base_bins_ok
        && maps_ok
        && lists_ok
        && stored_measures == cfg_nmeas
        && map_cuts_ok
        && lists_buckets_ok
        && (old_has_dsets == (cfg_ndsets > 0))
        && old_dset_filter == want_filter
}

/// Computes estimated full-rebuild step count from partition byte totals and step `cap`.
#[inline]
pub fn compute_rebuild_steps(entry_bytes: &[u64], cap: u64) -> u64 {
    if cap == 0 {
        return 1;
    }
    let total: u64 = entry_bytes.iter().copied().fold(0u64, u64::saturating_add);
    total.div_ceil(cap).max(1)
}

/// Returns true iff any of the first `nj` journal stamps differ bytewise.
#[inline]
pub fn stamps_differ(fresh: &[[u8; 16]], old: &[[u8; 16]], nj: usize) -> bool {
    let n = nj.min(fresh.len()).min(old.len());
    (0..n).any(|j| fresh[j] != old[j])
}

/// Decides whether incremental refresh can skip rewriting because live overlays
/// still cover the changes (`refresh_incremental` in `refresh.c`).
/// `mode`: 0 = DUE, 1 = FORCED, 2 = MERGED.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn refresh_overlay_skippable(
    composed: bool,
    can_restamp: bool,
    ranged: bool,
    mode: i32,
    nretired: u32,
    has_folded: bool,
    due_tier: i32,
) -> bool {
    !composed
        && !can_restamp
        && !ranged
        && mode != 1
        && !(mode == 2 && nretired > 0)
        && !has_folded
        && due_tier == SIFT_SCOPE_FRESH
}

/// Classifies the final return status of `sift_scope_storage_refresh` (`refresh.c`).
#[inline]
pub const fn classify_storage_refresh_result(
    lock_waiter: bool,
    patched: bool,
    ref_active: bool,
    partial: bool,
    held: bool,
) -> i32 {
    if lock_waiter {
        SIFT_SCOPE_REFRESH_DEFERRED
    } else if !patched {
        SIFT_SCOPE_REFRESH_REBUILD
    } else if !ref_active {
        SIFT_SCOPE_REFRESH_DEFERRED
    } else if partial {
        SIFT_SCOPE_REFRESH_MORE
    } else if held {
        SIFT_SCOPE_REFRESH_FRONTIER
    } else {
        SIFT_SCOPE_REFRESH_READY
    }
}
