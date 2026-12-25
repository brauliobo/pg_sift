//! Safe Rust implementations replacing heavy C algorithmic blocks in
//! `f2b_pg_hooks7_ext.c`, `f2b_pg_hooks8b.c`, `f2b_pg_hooks9.c`,
//! `f2b_pg_hooks11.c`, `f2b_pg_hooks12.c`, `f2b_pg_hooks13.c`, and `f2b_pg_hooks14.c`.

use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// 1. Absorb & Delta-Cell Diffing (`f2b_pg_hooks7_ext.c`)
// ---------------------------------------------------------------------------

/// Compact mirror of `SiftScopeAbsorbedCell`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedCellRec {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub val: i64,
}

/// Computes newly settled dead rows in a granule that are not yet in `absorbed_old`,
/// optionally injecting the lowest live row for testing (`sift_f2b_hook_absorb_run`).
pub fn absorb_fresh_dead_rows(
    dg_rows: &[u16],
    dg_settled: &[bool],
    absorbed_old: &[u16],
    inject_live_row: bool,
) -> Vec<u16> {
    let mut out = Vec::new();
    let mut dj = 0usize;
    for (di, &r) in dg_rows.iter().enumerate() {
        while dj < absorbed_old.len() && absorbed_old[dj] < r {
            dj += 1;
        }
        let already = dj < absorbed_old.len() && absorbed_old[dj] == r;
        if !already && dg_settled[di] {
            out.push(r);
        }
    }
    if !out.is_empty() && inject_live_row {
        let mut live = 0u16;
        for &r in dg_rows {
            if r == live {
                live = live.saturating_add(1);
            } else {
                break;
            }
        }
        let at = out.partition_point(|&x| x < live);
        out.insert(at, live);
    }
    out
}

/// Verifies every sorted `absorbed_rows` entry appears in sorted `dg_rows`.
/// Returns `Some(bad_row)` on the first missing row, or `None` if valid.
pub fn verify_absorbed_subset(absorbed_rows: &[u16], dg_rows: &[u16]) -> Option<u16> {
    let mut d = 0usize;
    for &r in absorbed_rows {
        while d < dg_rows.len() && dg_rows[d] < r {
            d += 1;
        }
        if d >= dg_rows.len() || dg_rows[d] != r {
            return Some(r);
        }
    }
    None
}

/// Two-pointer sorted merge diff between old and new absorbed cells
/// (`sift_f2b_hook_absorb_deltas_run`), returning packed `(granule << 16) | row` keys.
pub fn diff_absorbed_cells(
    old_cells: &[AbsorbedCellRec],
    new_cells: &[AbsorbedCellRec],
) -> Vec<u64> {
    let mut moved = Vec::new();
    let (mut wi, mut ni) = (0usize, 0usize);
    while wi < old_cells.len() || ni < new_cells.len() {
        let ord = if wi == old_cells.len() {
            core::cmp::Ordering::Greater
        } else if ni == new_cells.len() {
            core::cmp::Ordering::Less
        } else {
            let a = &old_cells[wi];
            let b = &new_cells[ni];
            a.granule
                .cmp(&b.granule)
                .then_with(|| a.attnum.cmp(&b.attnum))
                .then_with(|| a.row.cmp(&b.row))
        };
        let c = if ord != core::cmp::Ordering::Greater {
            &old_cells[wi]
        } else {
            &new_cells[ni]
        };
        if ord != core::cmp::Ordering::Equal
            || old_cells[wi].flags != new_cells[ni].flags
            || old_cells[wi].val != new_cells[ni].val
        {
            moved.push((u64::from(c.granule) << 16) | u64::from(c.row));
        }
        if ord != core::cmp::Ordering::Greater {
            wi += 1;
        }
        if ord != core::cmp::Ordering::Less {
            ni += 1;
        }
    }
    moved
}

/// Checks whether `leaf` is a plain measure eligible for delta absorption (`f2b_plain_meas`).
pub fn is_plain_measure_leaf(
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
    ring_leaves: &[i32],
    dim_leaves: &[i32],
) -> bool {
    if leaf < 0 || leaf == member_leaf || leaf == time_leaf || leaf == excl_leaf {
        return false;
    }
    !ring_leaves.contains(&leaf) && !dim_leaves.contains(&leaf)
}

// ---------------------------------------------------------------------------
// 2. COW Unretained Extents & Root Validation (`f2b_pg_hooks14.c`)
// ---------------------------------------------------------------------------

/// Minimal extent identity `(header_blk, chunk_gen, len)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CowExtentRef {
    pub chunk_gen: u64,
    pub len: u64,
    pub header_blk: u32,
}

/// Selects indices in `extents` that should have their blocks released
/// (`sift_f2b_hook_cow_part_blocks_run`), replacing the C open-addressed hash table.
pub fn cow_select_unretained_extents(
    extents: &[CowExtentRef],
    keep: &[CowExtentRef],
    owned_only: bool,
    owner_gen: u64,
    part_gen: u64,
    first_gen: u64,
) -> Vec<u32> {
    let keep_set: HashSet<(u32, u64)> = keep
        .iter()
        .filter(|e| e.len != 0)
        .map(|e| (e.header_blk, e.chunk_gen))
        .collect();
    let mut drop_idx = Vec::new();
    for (i, e) in extents.iter().enumerate() {
        if e.len == 0 {
            continue;
        }
        if owned_only && !(owner_gen == part_gen && e.chunk_gen == first_gen + i as u64) {
            continue;
        }
        if !keep_set.contains(&(e.header_blk, e.chunk_gen)) {
            drop_idx.push(i as u32);
        }
    }
    drop_idx
}

/// Validates COW root header fields (`f2b_read_root`).
/// Returns 0 = ok, 1 = invalid root, 2 = truncated extent directory.
#[allow(clippy::too_many_arguments)]
pub fn cow_validate_root_hdr(
    magic: u32,
    expected_magic: u32,
    nextents: u32,
    min_ext: u32,
    max_ext: u32,
    first_gen: u64,
    owner_gen: u64,
    hdr_bytes: u64,
    ext_bytes: u64,
    sec_len: u64,
) -> u8 {
    if magic != expected_magic
        || nextents < min_ext
        || nextents > max_ext
        || first_gen == 0
        || owner_gen == 0
    {
        return 1;
    }
    if hdr_bytes + u64::from(nextents) * ext_bytes > sec_len {
        return 2;
    }
    0
}

// ---------------------------------------------------------------------------
// 3. V3 Partition Scan & Manifest Dirty/Skip Planning (`f2b_pg_hooks12.c`)
// ---------------------------------------------------------------------------

/// Partition summary from `ScopePartitionV3`.
#[derive(Copy, Clone, Debug, Default)]
pub struct V3PartDirItem {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
}

/// Manifest entry summary for `f2b_v3_scan`.
#[derive(Copy, Clone, Debug, Default)]
pub struct V3ManifestItem {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub total_rows: u64,
    pub nparts: u32,
    pub at_watermark: bool,
}

/// Output of [`plan_v3_partition_scan`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct V3ScanPlan {
    pub mr_dirty: Vec<bool>,
    /// `(generation_runs_off, generation_runs_count)` read batches in exact C order.
    pub read_batches: Vec<(u64, u32)>,
    pub total_runs: u32,
    pub dirty_parts: u32,
    pub skipped_parts: u32,
    pub dirty_nman: u32,
    pub skipped_rows: u64,
    pub skipped_nparts: u64,
}

/// Safe Rust replacement for `f2b_v3_find` + `f2b_v3_scan` (`f2b_pg_hooks12.c`).
pub fn plan_v3_partition_scan(
    pdirs: &[V3PartDirItem],
    mr: &[V3ManifestItem],
    force_pids_sorted: &[u64],
    l2_only: bool,
    max_part_gen: u64,
) -> V3ScanPlan {
    let mut plan = V3ScanPlan {
        mr_dirty: vec![false; mr.len()],
        ..Default::default()
    };
    let mut old_seen = vec![false; pdirs.len()];
    let mut mr_pidx: Vec<Option<usize>> = vec![None; mr.len()];

    for (k, me) in mr.iter().enumerate() {
        let forced =
            !force_pids_sorted.is_empty() && force_pids_sorted.binary_search(&me.part_id).is_ok();
        if let Ok(pi) = pdirs.binary_search_by_key(&me.part_id, |p| p.partition_id) {
            old_seen[pi] = true;
            mr_pidx[k] = Some(pi);
            let aw = !l2_only || me.at_watermark;
            let pd_cnt = pdirs[pi].generation_runs_count;
            if !forced
                && aw
                && me.manifest_gen <= max_part_gen
                && u64::from(me.nparts) <= pd_cnt
                && (me.nparts == 0) == (pd_cnt == 0)
            {
                plan.skipped_rows += me.total_rows;
                plan.skipped_nparts += u64::from(me.nparts);
                plan.skipped_parts += 1;
                continue;
            }
            plan.total_runs += pd_cnt as u32;
        }
        plan.mr_dirty[k] = true;
        plan.dirty_parts += 1;
        plan.dirty_nman += me.nparts;
    }

    for (p, pd) in pdirs.iter().enumerate() {
        if !old_seen[p] {
            plan.total_runs += pd.generation_runs_count as u32;
        }
    }

    if plan.total_runs > 0 {
        for (k, &dirty) in plan.mr_dirty.iter().enumerate() {
            if !dirty {
                continue;
            }
            if let Some(pi) = mr_pidx[k] {
                let cnt = pdirs[pi].generation_runs_count as u32;
                if cnt > 0 {
                    plan.read_batches.push((pdirs[pi].generation_runs_off, cnt));
                }
            }
        }
        for (p, pd) in pdirs.iter().enumerate() {
            if !old_seen[p] && pd.generation_runs_count > 0 {
                plan.read_batches
                    .push((pd.generation_runs_off, pd.generation_runs_count as u32));
            }
        }
    }
    plan
}

// ---------------------------------------------------------------------------
// 4. Pair-Map Dedup/Patch, Flat Object Rebuild & Pair-Pages Layout (`f2b_pg_hooks11.c`)
// ---------------------------------------------------------------------------

/// Sorts and deduplicates `(member, key)` pairs in place (`f2b_patch_with`).
pub fn sort_dedup_member_keys(pairs: &mut [(i64, i64)]) -> usize {
    pairs.sort_unstable();
    let mut u = 0usize;
    for i in 0..pairs.len() {
        if u == 0 || pairs[u - 1] != pairs[i] {
            pairs[u] = pairs[i];
            u += 1;
        }
    }
    u
}

/// Rebuilds flat `(member, key)` array from `live` minus `changed_sorted` plus `old_pairs`
/// (`f2b_obj_from_meta`).
pub fn build_obj_from_meta_flat(
    live_members: &[i64],
    live_offsets: &[u64],
    live_ords: &[u32],
    live_keys: &[i64],
    changed_sorted: &[i64],
    old_pairs: &[(i64, i64)],
) -> Vec<(i64, i64)> {
    let mut flat = Vec::with_capacity(live_ords.len() + old_pairs.len());
    for i in 0..live_members.len() {
        let m = live_members[i];
        if changed_sorted.binary_search(&m).is_ok() {
            continue;
        }
        let f = live_offsets[i] as usize;
        let e = live_offsets[i + 1] as usize;
        for &ord in &live_ords[f..e] {
            flat.push((m, live_keys[ord as usize]));
        }
    }
    flat.extend_from_slice(old_pairs);
    flat
}

/// Computes B-tree fence level layout for paged pair maps (`f2b_pil`).
/// Returns `(top_level, cnt[5], base[5])`.
pub fn pair_pages_index_layout(nmembers: u32, fan: u32) -> (i32, [u32; 5], [u64; 5]) {
    let mut cnt = [0u32; 5];
    let mut base = [0u64; 5];
    let mut top = 0usize;
    cnt[0] = nmembers;
    while cnt[top] > fan && top + 1 < 5 {
        top += 1;
        cnt[top] = (cnt[top - 1] - 1) / fan + 1;
        base[top] = base[top - 1] + u64::from(cnt[top]);
    }
    (top as i32, cnt, base)
}

/// Scans packed pair-map offsets & ordinals to count single-key members and detect repeats
/// (`sift_f2b_hook_pair_share_run`).
pub fn pair_share_scan_stats(offsets: &[u64], ords: &[u32]) -> (u32, bool) {
    let mut nsingle = 0u32;
    let mut repeat = false;
    if offsets.len() < 2 {
        return (0, false);
    }
    for i in 0..(offsets.len() - 1) {
        let f = offsets[i] as usize;
        let e = offsets[i + 1] as usize;
        if e - f == 1 {
            nsingle += 1;
        }
        for j in (f + 1)..e {
            if ords[j] == ords[j - 1] {
                repeat = true;
            }
        }
    }
    (nsingle, repeat)
}

// ---------------------------------------------------------------------------
// 5. Entity-Batch Member Row Matching (`f2b_pg_hooks8b.c`)
// ---------------------------------------------------------------------------

/// Filters granule rows against a batch of `members_query` IDs, skipping excluded,
/// null-member, and `gone_sorted` rows (`sift_f2b_hook_members_cubes_batch_run`).
/// Returns `(matched_member_ids, matched_row_indices, matched_query_slots)`.
pub fn match_granule_member_batch(
    members_query: &[i64],
    r_member: &[i64],
    r_member_null: &[u8],
    r_excluded: Option<&[u8]>,
    gone_sorted: &[u16],
) -> (Vec<i64>, Vec<u16>, Vec<u16>) {
    let mut map: HashMap<i64, u16> = HashMap::with_capacity(members_query.len() * 2);
    for (i, &m) in members_query.iter().enumerate() {
        map.entry(m).or_insert(i as u16);
    }
    let mut sm = Vec::new();
    let mut rw = Vec::new();
    let mut ow = Vec::new();
    for ri in 0..r_member.len() {
        if r_excluded.is_some_and(|ex| ex[ri] != 0)
            || r_member_null[ri] != 0
            || gone_sorted.binary_search(&(ri as u16)).is_ok()
        {
            continue;
        }
        if let Some(&slot) = map.get(&r_member[ri]) {
            sm.push(r_member[ri]);
            rw.push(ri as u16);
            ow.push(slot);
        }
    }
    (sm, rw, ow)
}

// ---------------------------------------------------------------------------
// 6. Readiness Retired Classification & Tail COW-Dir Patch (`f2b_pg_hooks9.c`)
// ---------------------------------------------------------------------------

/// Classifies retired generations for `sift_f2b_hook_readiness_eval_uncached`.
/// Returns `(retired_gens, need_bridge_check)`.
pub fn classify_readiness_retired(
    live_gens: &[u64],
    meta_gens: &[u64],
    npartitions: i32,
) -> (Vec<u64>, bool) {
    let live: HashSet<u64> = live_gens.iter().copied().collect();
    let mut retired = Vec::new();
    let mut nint = 0u32;
    for &g in meta_gens {
        if g == 0 {
            continue;
        }
        if live.contains(&g) {
            nint += 1;
        } else {
            retired.push(g);
        }
    }
    let need_bridge = !retired.is_empty() && !(nint > 0 && npartitions > 1);
    (retired, need_bridge)
}

// ---------------------------------------------------------------------------
// 7. Diff Parts Finalization & Replacement Patch Filtering (`f2b_pg_hooks7.c`)
// ---------------------------------------------------------------------------

/// Finalizes `retired` generations (any `old_gens[e]` with `gen != 0 && !seen[e] && !live`)
/// and deduplicates `absorbing` partition IDs (`sift_f2b_hook_diff_parts_run`).
pub fn finalize_diff_retired_and_absorbing(
    old_gens: &[u64],
    seen: &[bool],
    live_gens: &[u64],
    absorbing: &[u64],
) -> (Vec<u64>, Vec<u64>) {
    let live: HashSet<u64> = live_gens.iter().copied().collect();
    let mut retired = Vec::new();
    for (e, &g) in old_gens.iter().enumerate() {
        if g != 0 && !seen.get(e).copied().unwrap_or(false) && !live.contains(&g) {
            retired.push(g);
        }
    }
    retired.sort_unstable();
    retired.dedup();

    let mut abs = absorbing.to_vec();
    abs.sort_unstable();
    abs.dedup();
    (retired, abs)
}

/// Computes `bridged_rows` across added parts covered by bridge (`sift_f2b_hook_diff_parts_run`).
pub fn compute_diff_bridged_rows(
    added_gens: &[u64],
    added_rows: &[u64],
    covered_gens: &[u64],
    bu_rows: u64,
) -> u64 {
    let covered: HashSet<u64> = covered_gens.iter().copied().collect();
    let mut total = 0u64;
    for (&part_gen, &rows) in added_gens.iter().zip(added_rows.iter()) {
        if covered.contains(&part_gen) {
            total = total.saturating_add(rows);
        }
    }
    total.saturating_sub(bu_rows)
}

/// Builds per-row `estart[0..=nrows]` prefix sums for a group column (`f2b_replace_rows`).
pub fn build_group_estart(counts: &[i64], isnull: &[bool]) -> Vec<u32> {
    let n = counts.len().min(isnull.len());
    let mut estart = vec![0u32; n + 1];
    for r in 0..n {
        let add = if isnull[r] { 0 } else { counts[r] as u32 };
        estart[r + 1] = estart[r].wrapping_add(add);
    }
    estart
}

/// Selects unique sorted patched row ordinals from `(attnum, row_ordinal)` patch records,
/// marks `patched_leaves`, and validates `row_ordinal < nrows` (`sift_f2b_hook_replacements_run`).
/// Returns `Err(bad_row_ordinal)` on corruption.
#[allow(clippy::too_many_arguments)]
pub fn select_delta_patch_rows(
    patches: &[(i16, u32)],
    nrows: u32,
    is_table: bool,
    att_first: &[i32],
    ncols: usize,
    has_px: bool,
    want: &[bool],
    patched_leaves: &mut [bool],
) -> Result<Vec<u16>, u32> {
    let nr = nrows as usize;
    let mut sel = vec![false; nr];
    for &(att, row_ord) in patches {
        if row_ord >= nrows {
            return Err(row_ord);
        }
        let leaf = if is_table && att > 0 && (att as usize) < att_first.len() {
            att_first[att as usize]
        } else {
            i32::from(att) - 1
        };
        if leaf >= 0 && (leaf as usize) < ncols {
            patched_leaves[leaf as usize] = true;
        }
        let take = if att == 0 {
            has_px
        } else {
            leaf >= 0 && (leaf as usize) < ncols && want[leaf as usize]
        };
        if take {
            sel[row_ord as usize] = true;
        }
    }
    let mut rows = Vec::new();
    for (ri, &s) in sel.iter().enumerate() {
        if s {
            rows.push(ri as u16);
        }
    }
    Ok(rows)
}

/// Encodes `((g << 16) | row)` replaced keys and filters out dead/uninserted rows
/// (`f2b_replace_rows` in `f2b_pg_hooks7.c`).
pub fn filter_live_replaced_rows(
    g: u32,
    rows: &[u16],
    dead_sorted: &[u16],
    inserted_ok: Option<&[bool]>,
) -> (Vec<u64>, Vec<u16>) {
    let mut encoded = Vec::with_capacity(rows.len());
    let mut live = Vec::with_capacity(rows.len());
    for (i, &r) in rows.iter().enumerate() {
        encoded.push((u64::from(g) << 16) | u64::from(r));
        let is_dead = dead_sorted.binary_search(&r).is_ok();
        let is_ins = inserted_ok.is_none_or(|ins| ins[i]);
        if !is_dead && is_ins {
            live.push(r);
        }
    }
    (encoded, live)
}

/// Computes replacement row limit (`Min(cap, Max(64, eligible / 10))`).
#[inline]
pub const fn replacement_row_limit(cap: u64, eligible: u64) -> u64 {
    let tenth = eligible / 10;
    let floor = if tenth > 64 { tenth } else { 64 };
    if cap < floor { cap } else { floor }
}

// ---------------------------------------------------------------------------
// 8. Scope Ref CAS Matching & COW Tail Relocation (`f2b_pg_hooks9.c`)
// ---------------------------------------------------------------------------

/// Minimal scope manifest reference identity for CAS & superseded matching.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeRefId {
    pub scope_ord: u16,
    pub flags: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

/// Checks whether current manifest scope refs match expected CAS refs
/// (`sift_f2b_hook_commit_scopes_cas_run`).
pub fn scope_refs_cas_match(cur: &[ScopeRefId], expect: &[ScopeRefId]) -> bool {
    let mut by_ord: HashMap<u16, ScopeRefId> = HashMap::with_capacity(cur.len());
    for &r in cur {
        by_ord.insert(r.scope_ord, r);
    }
    for &ex in expect {
        match by_ord.get(&ex.scope_ord) {
            Some(&c) => {
                if ex.flags == 0
                    || c.flags != ex.flags
                    || c.header_blk != ex.header_blk
                    || c.meta_gen != ex.meta_gen
                {
                    return false;
                }
            }
            None => {
                if ex.flags != 0 {
                    return false;
                }
            }
        }
    }
    true
}

/// Pairs superseded `old` refs against updated `refs` (both sorted by `scope_ord`),
/// returning `(old_idx, new_idx)` pairs whose blocks should be released
/// (`sift_f2b_hook_commit_scopes_run`).
pub fn scope_refs_superseded_pairs(
    old: &[ScopeRefId],
    refs: &[ScopeRefId],
    held_flag: u8,
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut j = 0usize;
    for (i, o) in old.iter().enumerate() {
        while j < refs.len() && refs[j].scope_ord < o.scope_ord {
            j += 1;
        }
        if j == refs.len()
            || refs[j].scope_ord != o.scope_ord
            || (o.flags & held_flag) == 0
            || o.header_blk == refs[j].header_blk
        {
            continue;
        }
        pairs.push((i, j));
    }
    pairs
}

/// Patches CoW directory span `header_blk` entries using moved `(part_gen, new_header_blk)` pairs
/// (`sift_f2b_hook_relocate_tail_run`). Returns `true` if any span changed.
pub fn cow_dir_patch_headers(
    span_gens: &[u64],
    span_blks: &mut [u32],
    moved_gens: &[u64],
    moved_new_blks: &[u32],
) -> bool {
    let n = moved_gens.len().min(moved_new_blks.len());
    let mut by_gen: HashMap<u64, u32> = HashMap::with_capacity(n);
    for i in 0..n {
        by_gen.insert(moved_gens[i], moved_new_blks[i]);
    }
    let mut changed = false;
    for (g, blk) in span_gens.iter().zip(span_blks.iter_mut()) {
        if let Some(&nh) = by_gen.get(g)
            && *blk != nh
        {
            *blk = nh;
            changed = true;
        }
    }
    changed
}

/// Checks whether any `span_gens` entry appears in `moved_gens` (`sift_f2b_hook_relocate_tail_run`).
pub fn cow_dir_any_moved(span_gens: &[u64], moved_gens: &[u64]) -> bool {
    let set: HashSet<u64> = moved_gens.iter().copied().collect();
    span_gens.iter().any(|g| set.contains(g))
}

// ---------------------------------------------------------------------------
// 9. Pair Cache Helpers & Paged Lower Bound (`f2b_pg_hooks11.c`)
// ---------------------------------------------------------------------------

/// Merges two `i64` slices into a sorted unique vector (`sift_f2b_hook_object_pairs_run`).
pub fn merge_unique_i64(a: &[i64], b: &[i64]) -> Vec<i64> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    out.extend_from_slice(a);
    out.extend_from_slice(b);
    out.sort_unstable();
    out.dedup();
    out
}

/// Binary-searches `span_ids[0..hi]` for the first index with `span_ids[idx] >= target`
/// (`f2b_plb` in `f2b_pg_hooks11.c`).
#[inline]
pub fn pair_pages_bsearch_span(span_ids: &[i64], target: i64) -> usize {
    span_ids.partition_point(|&id| id < target)
}

/// Computes total cache allocation bytes for a pinned scope pair map entry
/// (`sift_f2b_hook_object_pairs_run`).
#[inline]
pub fn pair_cache_entry_bytes(
    pair_map_size: usize,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    nk: u32,
    nunk: u32,
) -> usize {
    let nm = (nmembers as usize).max(1);
    let nkey = (nkeys as usize).max(1);
    let np = (npairs as usize).max(1);
    pair_map_size
        + 8 * (nm + nkey)
        + 8 * (nmembers as usize + 1)
        + 4 * np
        + 8 * (nk as usize + nunk as usize)
}
