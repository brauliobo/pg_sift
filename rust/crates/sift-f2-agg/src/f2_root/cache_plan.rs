//! Safe Rust plan-snapshot caching algorithms (`src/col/f2/cache.c`, `cache_views.c`).

use std::collections::HashMap;

use sift_shred::sift_fmix64;

/// Per-planning-cycle memo table keyed by `(spc_oid, db_oid, rel_number)` and validated by
/// `(epoch, inval_counter, cid)`.
#[derive(Debug, Default)]
pub struct PlanCycleMemo<V> {
    epoch: u64,
    entries: HashMap<(u32, u32, u32), (u64, u32, V)>,
}

impl<V: Copy> PlanCycleMemo<V> {
    pub fn new() -> Self {
        Self {
            epoch: 0,
            entries: HashMap::new(),
        }
    }

    /// Looks up `(spc, db, rel)` in `epoch`, clearing stale entries if `epoch` changed.
    pub fn get(&mut self, epoch: u64, key: (u32, u32, u32), inval: u64, cid: u32) -> Option<V> {
        if self.epoch != epoch {
            self.entries.clear();
            self.epoch = epoch;
            return None;
        }
        self.entries
            .get(&key)
            .and_then(|&(e_inval, e_cid, val)| (e_inval == inval && e_cid == cid).then_some(val))
    }

    /// Stores `val` for `(spc, db, rel)` at `(epoch, inval, cid)`.
    pub fn put(&mut self, epoch: u64, key: (u32, u32, u32), inval: u64, cid: u32, val: V) {
        if self.epoch != epoch {
            self.entries.clear();
            self.epoch = epoch;
        }
        self.entries.insert(key, (inval, cid, val));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.epoch = 0;
    }
}

pub(crate) const PART_ID_HT_MIN_PARTITIONS: usize = 16;
pub(crate) const SIFT_CARD_VERSION_TOL: u64 = 16;

/// Returns the power-of-two open-addressing table length for `n` partitions.
#[inline]
pub const fn part_id_table_len(n: usize) -> usize {
    let doubled = n.saturating_mul(2);
    let target = if doubled > 32 { doubled } else { 32 };
    target.next_power_of_two()
}

/// Builds a 1-based open-addressing `part_id -> index + 1` hash table into `ht` (power-of-two len).
pub fn build_part_id_table(part_ids: &[u64], ht: &mut [u32]) {
    ht.fill(0);
    if ht.is_empty() || !ht.len().is_power_of_two() {
        return;
    }
    let mask = (ht.len() as u32) - 1;
    for (i, &pid) in part_ids.iter().enumerate() {
        let mut h = (sift_fmix64(pid) as u32) & mask;
        while ht[h as usize] != 0 {
            h = (h + 1) & mask;
        }
        ht[h as usize] = (i as u32) + 1;
    }
}

/// Probes a `part_id` hash table built by [`build_part_id_table`], returning the 0-based index.
#[inline]
pub fn lookup_part_id(part_ids: &[u64], ht: &[u32], mask: u32, part_id: u64) -> Option<usize> {
    if ht.is_empty() {
        return None;
    }
    let mut h = (sift_fmix64(part_id) as u32) & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        if idx < part_ids.len() && part_ids[idx] == part_id {
            return Some(idx);
        }
        h = (h + 1) & mask;
    }
    None
}

/// Matches incoming partition entries `(new_part_ids, new_gens)` against existing snapshot entries
/// `(src_part_ids, src_gens)`, optionally using `src_ht`/`src_mask`.
///
/// Writes the matched source index (or `-1`) to `match_out[i]` and marks `reused_out[k] = true`.
pub fn match_reused_partlists(
    src_part_ids: &[u64],
    src_gens: &[u64],
    src_ht: Option<(&[u32], u32)>,
    new_part_ids: &[u64],
    new_gens: &[u64],
    match_out: &mut [i32],
    reused_out: &mut [bool],
) {
    match_out.fill(-1);
    reused_out.fill(false);
    if src_part_ids.is_empty() {
        return;
    }
    if let Some((ht, mask)) = src_ht {
        for i in 0..new_part_ids.len() {
            if let Some(k) = lookup_part_id(src_part_ids, ht, mask, new_part_ids[i])
                && k < src_gens.len()
                && src_gens[k] == new_gens[i]
            {
                match_out[i] = k as i32;
                reused_out[k] = true;
            }
        }
        return;
    }
    for i in 0..new_part_ids.len() {
        for k in 0..src_part_ids.len() {
            if src_part_ids[k] == new_part_ids[i] && src_gens[k] == new_gens[i] {
                match_out[i] = k as i32;
                reused_out[k] = true;
                break;
            }
        }
    }
}

/// Inputs for `keep_card_view` staleness evaluation.
#[derive(Copy, Clone, Debug, Default)]
pub struct CardViewKeepMeta {
    pub card_built: bool,
    pub card_view_present: bool,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub old_manifest_version: u64,
    pub old_total_rows: u64,
    pub old_total_dead: u64,
    pub old_total_bytes: u64,
    pub new_manifest_version: u64,
    pub new_total_rows: u64,
    pub new_total_dead: u64,
    pub new_total_bytes: u64,
    pub old_npartitions: usize,
    pub new_npartitions: usize,
    pub new_nparts: u32,
}

/// Decides whether an existing cardinality view can be kept across a plan snapshot refresh.
/// Returns `(keep, updated_card_version)`.
pub fn should_keep_card_view(
    m: &CardViewKeepMeta,
    reused: &[bool],
    sampled_parts: &[(u64, u32)],
    live_parts: &[(u64, u32)],
) -> (bool, u64) {
    let mut card_ver = m.card_version;
    if !m.card_built {
        return (false, card_ver);
    }
    let all_reused =
        m.new_npartitions == m.old_npartitions && reused.iter().take(m.old_npartitions).all(|&r| r);
    let new_live = m.new_total_rows.saturating_sub(m.new_total_dead);
    if !m.card_view_present {
        return (new_live == 0, card_ver);
    }
    if new_live == 0 || m.new_manifest_version < m.card_version {
        return (false, card_ver);
    }
    if (m.card_nparts == 0) != (m.new_nparts == 0) {
        return (false, card_ver);
    }
    if all_reused
        && m.new_total_rows == m.old_total_rows
        && m.new_total_dead == m.old_total_dead
        && m.new_total_bytes == m.old_total_bytes
    {
        if m.new_manifest_version >= m.old_manifest_version {
            card_ver = card_ver.wrapping_add(m.new_manifest_version - m.old_manifest_version);
        }
        return (true, card_ver);
    }
    if m.new_manifest_version - m.card_version > SIFT_CARD_VERSION_TOL {
        return (false, card_ver);
    }
    let live_tol = (m.card_live_rows / 8).max(64);
    if new_live.abs_diff(m.card_live_rows) > live_tol {
        return (false, card_ver);
    }
    let parts_tol = u64::from((m.card_nparts / 4).max(4));
    if u64::from(m.new_nparts).abs_diff(u64::from(m.card_nparts)) > parts_tol {
        return (false, card_ver);
    }
    if !all_reused {
        for &sp in sampled_parts {
            if !live_parts.contains(&sp) {
                return (false, card_ver);
            }
        }
    }
    (true, card_ver)
}

/// Merge-joins sorted old scope maps against incoming sorted scope refs.
/// Writes the old index to copy for each incoming scope (or `-1` if not reusable).
pub fn match_next_scope_maps(
    old_loaded: &[bool],
    old_ords: &[u16],
    old_gens: &[u64],
    new_ords: &[u16],
    new_gens: &[u64],
    out_old_idx: &mut [i32],
) {
    out_old_idx.fill(-1);
    let mut k = 0usize;
    let nold = old_loaded.len().min(old_ords.len()).min(old_gens.len());
    for i in 0..new_ords.len().min(new_gens.len()).min(out_old_idx.len()) {
        while k < nold && (!old_loaded[k] || old_ords[k] < new_ords[i]) {
            k += 1;
        }
        if k < nold && old_ords[k] == new_ords[i] && old_gens[k] == new_gens[i] {
            out_old_idx[i] = k as i32;
            k += 1;
        }
    }
}

/// Per-part metadata fed into [`fingerprint_plan_parts`].
#[derive(Copy, Clone, Debug, Default)]
pub struct PlanPartFpEntry {
    pub part_gen: u64,
    pub header_blk: u32,
    pub min_xid: u64,
    pub dv_blk: u32,
    pub dv_gen: u64,
    pub flags: u16,
    pub ext_flags: u8,
}

/// Computes `(parts_fp, visibility_fp, total_parts_visited)` matching `cache.c:fingerprint`.
pub fn fingerprint_plan_parts(
    part_ids: &[u64],
    nparts_per_part: &[u32],
    parts: &[PlanPartFpEntry],
) -> (u64, u64, u64) {
    let mut v = 0u64;
    let mut h = sift_fmix64(part_ids.len() as u64);
    let mut off = 0usize;
    let mut visited = 0u64;
    for (&pid, &np) in part_ids.iter().zip(nparts_per_part.iter()) {
        let count = np as usize;
        h = sift_fmix64(h ^ pid);
        h = sift_fmix64(h ^ (count as u64));
        for d in parts.iter().skip(off).take(count) {
            visited += 1;
            h = sift_fmix64(h ^ d.part_gen);
            h = sift_fmix64(h ^ u64::from(d.header_blk));
            h = sift_fmix64(h ^ d.min_xid);
            v = sift_fmix64(v ^ u64::from(d.dv_blk));
            v = sift_fmix64(v ^ d.dv_gen);
            v = sift_fmix64(v ^ ((u64::from(d.flags) << 8) | u64::from(d.ext_flags)));
        }
        off += count;
    }
    (h, v, visited)
}

#[derive(Debug)]
pub struct AdmitDirectoryBytesArgs<'a0> {
    pub npartitions: usize,
    pub nscopes: usize,
    pub nparts_per_partition: &'a0 [u32],
    pub snap_sz: usize,
    pub scope_ref_sz: usize,
    pub part_list_sz: usize,
    pub part_entry_sz: usize,
    pub part_desc_sz: usize,
}
/// Estimates total snapshot bytes for `cache.c:admit_directory`.
pub fn admit_directory_bytes(
    AdmitDirectoryBytesArgs {
        npartitions,
        nscopes,
        nparts_per_partition,
        snap_sz,
        scope_ref_sz,
        part_list_sz,
        part_entry_sz,
        part_desc_sz,
    }: AdmitDirectoryBytesArgs<'_>,
) -> u64 {
    let mut bytes = (snap_sz as u64)
        .saturating_add((nscopes as u64).saturating_mul(scope_ref_sz as u64))
        .saturating_add((npartitions as u64).saturating_mul((part_list_sz + part_entry_sz) as u64));
    if npartitions > PART_ID_HT_MIN_PARTITIONS {
        bytes = bytes.saturating_add((part_id_table_len(npartitions) as u64).saturating_mul(4));
    }
    for &np in nparts_per_partition.iter().take(npartitions) {
        bytes = bytes.saturating_add(u64::from(np).saturating_mul(part_desc_sz as u64));
    }
    bytes
}

/// Binary-searches `scopes`, ascending by `ord_of`, for `ord`, returning `(position_or_neg1, compare_steps)`.
#[inline]
pub fn scope_ord_position<T>(scopes: &[T], ord: i32, ord_of: impl Fn(&T) -> u16) -> (i32, u64) {
    if scopes.is_empty() {
        return (if ord == 0 { 0 } else { -1 }, 0);
    }
    let mut lo = 0usize;
    let mut hi = scopes.len();
    let mut steps = 0u64;
    while lo < hi {
        let m = lo + ((hi - lo) >> 1);
        steps += 1;
        if i32::from(ord_of(&scopes[m])) < ord {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    steps += 1;
    let pos = if lo < scopes.len() && i32::from(ord_of(&scopes[lo])) == ord {
        lo as i32
    } else {
        -1
    };
    (pos, steps)
}

/// Per-partition summary entry for `sift_plan_cache_nparts`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PlanPartStatInput {
    pub nparts: u32,
    pub uncomp_raw: u64,
    pub has_tail: bool,
}

/// Aggregated part counts matching `SiftPlanPartStats`.
pub use sift_f2_wire::cost_est::CostPartStats as PlanPartStats;

/// Aggregates `nparts`, `uncompacted`, and `tails` across all partitions in a snapshot.
pub fn aggregate_plan_part_stats(entries: &[PlanPartStatInput]) -> PlanPartStats {
    let mut out = PlanPartStats::default();
    for e in entries {
        let np = u64::from(e.nparts);
        out.nparts = out.nparts.wrapping_add(np);
        out.uncompacted = out.uncompacted.wrapping_add(e.uncomp_raw.min(np));
        if e.has_tail {
            out.tails = out.tails.wrapping_add(1);
        }
    }
    out
}
