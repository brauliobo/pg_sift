//! Safe Rust tiny-part packing survey, grouping, batching, and swap matching
//! (`src/col/f2/pack.c`).

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub const SIFT_PACKED_MAX_SLOTS: usize = 16;
pub(crate) const SIFT_PACKED_MIN_BATCH: usize = 2;
pub(crate) const SIFT_PACKED_PAGE_HDR_BYTES: u32 = 272;

#[inline]
const fn maxalign(len: u32) -> u32 {
    (len + 7) & !7
}

/// Filters pack survey candidates by grouping on `from_blks`, keeping standalone parts
/// (`INVALID_BLOCK_NUMBER`) and packed pages whose live bytes are strictly under
/// `page_payload / 2`.
///
/// Writes surviving input indices (sorted by `from_blk`) into `keep_out` and returns the count.
pub fn filter_pack_candidates(
    from_blks: &[u32],
    lens: &[u16],
    page_payload: u32,
    keep_dst: &mut [i32],
) -> usize {
    let n = from_blks.len().min(lens.len());
    let mut order: Vec<usize> = (0..n).collect();
    sift_host::sort::sort_by_key(&mut order[..], |&i| from_blks[i]);

    let half_payload = page_payload / 2;
    let mut keep = 0usize;
    let mut i = 0usize;
    while i < n {
        let from_i = from_blks[order[i]];
        let mut live = SIFT_PACKED_PAGE_HDR_BYTES;
        let mut j = i;
        while j < n && from_blks[order[j]] == from_i {
            live = live.saturating_add(maxalign(u32::from(lens[order[j]])));
            j += 1;
        }
        if from_i == INVALID_BLOCK_NUMBER || live < half_payload {
            for &idx in &order[i..j] {
                if keep < keep_dst.len() {
                    keep_dst[keep] = idx as i32;
                    keep += 1;
                }
            }
        }
        i = j;
    }
    keep
}

/// Counts distinct source pages a batch of candidates reads from.
/// Standalone parts (`INVALID_BLOCK_NUMBER`) each count as their own distinct page.
pub fn count_source_pages(from_blks: &[u32]) -> usize {
    let mut pages = 0usize;
    for (i, &from_i) in from_blks.iter().enumerate() {
        let seen = from_i != INVALID_BLOCK_NUMBER && from_blks[..i].contains(&from_i);
        if !seen {
            pages += 1;
        }
    }
    pages
}

/// One partition's batch slots, sorted ascending by `part_id` for deadlock-free locking.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PackSlotGroup {
    pub part_id: u64,
    pub slots: [i32; SIFT_PACKED_MAX_SLOTS],
    pub n: usize,
}

/// Groups batch slots `0..part_ids.len()` by `part_id` and sorts groups in ascending `part_id`
/// order (`pack.c:group_slots`).
pub fn group_pack_slots(part_ids: &[u64], groups_dst: &mut [PackSlotGroup]) -> usize {
    let n = part_ids.len().min(SIFT_PACKED_MAX_SLOTS);
    let mut grouped = [false; SIFT_PACKED_MAX_SLOTS];
    let mut ng = 0usize;

    for i in 0..n {
        if grouped[i] {
            continue;
        }
        if ng >= groups_dst.len() {
            break;
        }
        let mut g = PackSlotGroup {
            part_id: part_ids[i],
            slots: [0; SIFT_PACKED_MAX_SLOTS],
            n: 0,
        };
        for j in i..n {
            if !grouped[j] && part_ids[j] == part_ids[i] {
                grouped[j] = true;
                g.slots[g.n] = j as i32;
                g.n += 1;
            }
        }
        groups_dst[ng] = g;
        ng += 1;
    }
    sift_host::sort::sort_by_key(&mut groups_dst[..ng], |g| g.part_id);
    ng
}

/// Plans the next greedy pack batch starting at bin `start_bin` / candidate offset `start_at`.
/// Returns `(bins_consumed, slots_in_batch)`. When `slots_in_batch == 0`, the caller skips
/// `bin_counts[start_bin]` candidates and advances `b` by 1.
pub fn plan_next_pack_batch(
    from_blks: &[u32],
    bin_counts: &[i32],
    start_bin: usize,
    start_at: usize,
) -> (usize, usize) {
    let mut b = start_bin;
    let mut n = 0usize;
    while b < bin_counts.len() {
        let bn = bin_counts[b].max(0) as usize;
        if n + bn > SIFT_PACKED_MAX_SLOTS || bn < SIFT_PACKED_MIN_BATCH {
            break;
        }
        let slice_start = start_at + n;
        let slice_end = slice_start + bn;
        if slice_end > from_blks.len() || count_source_pages(&from_blks[slice_start..slice_end]) < 2
        {
            break;
        }
        n += bn;
        b += 1;
    }
    (b - start_bin, n)
}

/// Computes `PackBin` `(used, n)` summaries from candidate lengths and assigned bin indices.
pub fn summarize_pack_bins(
    lens: &[u16],
    assigned: &[i32],
    nbins: usize,
    used_dst: &mut [u32],
    counts_dst: &mut [i32],
) {
    for b in 0..nbins.min(used_dst.len()).min(counts_dst.len()) {
        used_dst[b] = SIFT_PACKED_PAGE_HDR_BYTES;
        counts_dst[b] = 0;
    }
    for (&len, &bin) in lens.iter().zip(assigned.iter()) {
        if bin >= 0 && (bin as usize) < nbins {
            let b = bin as usize;
            used_dst[b] = maxalign(used_dst[b]) + u32::from(len);
            counts_dst[b] += 1;
        }
    }
}

/// Matches a group's candidate `(part_gen, header_blk, from_blk)` entries against live manifest
/// descriptors `(live_gens, live_blks)`.
///
/// For each matched candidate `slots[k]`, writes `(slot_idx, live_part_idx, release_blk_opt)`
/// into `matched_out` and returns the match count.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PackSwapMatch {
    pub slot_idx: i32,
    pub live_part_idx: i32,
    pub release_blk: u32,
}

pub fn match_swap_candidates(
    cand_gens: &[u64],
    cand_blks: &[u32],
    cand_from: &[u32],
    slots: &[i32],
    live_gens: &[u64],
    live_blks: &[u32],
    matched_dst: &mut [PackSwapMatch],
) -> usize {
    let mut nupd = 0usize;
    for &slot in slots {
        if slot < 0 {
            continue;
        }
        let s = slot as usize;
        if s >= cand_gens.len() || s >= cand_blks.len() || s >= cand_from.len() {
            continue;
        }
        let part_gen = cand_gens[s];
        let blk = cand_blks[s];
        let Some(p) = live_gens.iter().position(|&g| g == part_gen) else {
            continue;
        };
        if p >= live_blks.len() || live_blks[p] != blk {
            continue;
        }
        if nupd < matched_dst.len() {
            matched_dst[nupd] = PackSwapMatch {
                slot_idx: slot,
                live_part_idx: p as i32,
                release_blk: if cand_from[s] == INVALID_BLOCK_NUMBER {
                    blk
                } else {
                    INVALID_BLOCK_NUMBER
                },
            };
            nupd += 1;
        }
    }
    nupd
}
