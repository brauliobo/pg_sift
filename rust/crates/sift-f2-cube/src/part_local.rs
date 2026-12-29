//! Pure-Rust helpers for `part_local` gating, header-only root folding,
//! sorted multi-source merge, and `building` progress preservation.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Computes whether a joined L2 root may be emitted as `SIFT_L2_PART_LOCAL`.
pub fn compute_part_local(
    allow_part_local: bool,
    l1_meas: bool,
    spec_legacy_f2: bool,
    src0_part_aligned: bool,
    node_part_ids: impl IntoIterator<Item = u64>,
) -> bool {
    if !allow_part_local || !l1_meas || spec_legacy_f2 || !src0_part_aligned {
        return false;
    }
    let mut first_pid = 0u64;
    for pid in node_part_ids {
        if pid == 0 {
            continue;
        }
        if first_pid == 0 {
            first_pid = pid;
        } else if pid != first_pid {
            return true;
        }
    }
    false
}

/// Minimal root header fields needed for O(N_src) header-only `part_local` fold.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PartLocalRootInput {
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub nmonths: u16,
    pub null_time_known: bool,
    pub has_null_time: bool,
    pub has_monthmap: bool,
}

/// Folded L2 root metadata produced without decoding partition cubes or dayblocks.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PartLocalRootMeta {
    pub row_count: u64,
    pub has_time: bool,
    pub time_min: i64,
    pub time_max: i64,
    pub has_null_time: bool,
}

/// Folds clean `part_local` source root headers in O(N_src).
/// Returns `None` if any non-empty source lacks `SIFT_L2_NULL_TIME_KNOWN` when
/// `has_time_col` is true, signalling the caller to fall back to full merge.
pub fn fold_part_local_roots(
    roots: impl IntoIterator<Item = PartLocalRootInput>,
    has_time_col: bool,
) -> Option<PartLocalRootMeta> {
    let mut out = PartLocalRootMeta::default();
    for rr in roots {
        if rr.row_count == 0 {
            continue;
        }
        out.row_count += rr.row_count;
        if !has_time_col {
            continue;
        }
        if !rr.null_time_known {
            return None;
        }
        if rr.has_null_time {
            out.has_null_time = true;
        }
        let rr_has_time = rr.time_min != 0
            || rr.time_max != 0
            || !rr.has_null_time
            || rr.nmonths > 0
            || rr.has_monthmap;
        if rr_has_time {
            if !out.has_time {
                out.has_time = true;
                out.time_min = rr.time_min;
                out.time_max = rr.time_max;
            } else {
                if rr.time_min < out.time_min {
                    out.time_min = rr.time_min;
                }
                if rr.time_max > out.time_max {
                    out.time_max = rr.time_max;
                }
            }
        }
    }
    Some(out)
}

/// K-way merge over `ns` sorted key sources, grouping all matching sources for
/// each distinct key before invoking `on_key(dst_ord, &[(src_idx, src_ord, R)])`.
/// Sources within each group are ordered by ascending `src_idx`.
pub fn merge_sorted_sources_grouped<R, ReadFn, EmitFn, E>(
    ns: usize,
    mut read_next: ReadFn,
    mut on_key: EmitFn,
) -> Result<u32, E>
where
    ReadFn: FnMut(usize, u32) -> Result<Option<(i64, R)>, E>,
    EmitFn: FnMut(u32, &[(usize, u32, R)]) -> Result<(), E>,
{
    if ns == 0 {
        return Ok(0);
    }
    let mut pos = vec![0u32; ns];
    let mut cur: Vec<Option<(i64, R)>> = Vec::with_capacity(ns);
    for s in 0..ns {
        cur.push(read_next(s, 0)?);
    }
    let mut group: Vec<(usize, u32, R)> = Vec::with_capacity(ns);
    let mut dst_ord = 0u32;
    if ns <= 4 {
        loop {
            let mut min_key: Option<i64> = None;
            for item in cur.iter().flatten() {
                min_key = Some(match min_key {
                    Some(k) => k.min(item.0),
                    None => item.0,
                });
            }
            let Some(mk) = min_key else {
                break;
            };
            group.clear();
            for s in 0..ns {
                if cur[s].as_ref().is_some_and(|(k, _)| *k == mk) {
                    let ord = pos[s];
                    if let Some((_, root)) = cur[s].take() {
                        group.push((s, ord, root));
                    }
                }
            }
            on_key(dst_ord, &group)?;
            for &(s, _, _) in &group {
                pos[s] += 1;
                cur[s] = read_next(s, pos[s])?;
            }
            dst_ord += 1;
        }
    } else {
        let mut heap: BinaryHeap<Reverse<(i64, usize)>> = BinaryHeap::with_capacity(ns);
        for (s, item) in cur.iter().enumerate() {
            if let Some((k, _)) = item {
                heap.push(Reverse((*k, s)));
            }
        }
        while let Some(Reverse((mk, first_s))) = heap.pop() {
            group.clear();
            if let Some((_, root)) = cur[first_s].take() {
                group.push((first_s, pos[first_s], root));
            }
            while let Some(&Reverse((k, s))) = heap.peek() {
                if k != mk {
                    break;
                }
                heap.pop();
                if let Some((_, root)) = cur[s].take() {
                    group.push((s, pos[s], root));
                }
            }
            on_key(dst_ord, &group)?;
            for &(s, _, _) in &group {
                pos[s] += 1;
                cur[s] = read_next(s, pos[s])?;
                if let Some((next_k, _)) = cur[s] {
                    heap.push(Reverse((next_k, s)));
                }
            }
            dst_ord += 1;
        }
    }
    Ok(dst_ord)
}

/// K-way merge over `ns` sorted key sources, caching each source's current root
/// and using a min-heap when `ns > 4`.
pub fn merge_sorted_sources<R, ReadFn, EmitFn, E>(
    ns: usize,
    read_next: ReadFn,
    mut on_match: EmitFn,
) -> Result<u32, E>
where
    ReadFn: FnMut(usize, u32) -> Result<Option<(i64, R)>, E>,
    EmitFn: FnMut(u32, usize, u32, &R) -> Result<(), E>,
{
    merge_sorted_sources_grouped(ns, read_next, |dst_ord, group| {
        for (s, ord, root) in group {
            on_match(dst_ord, *s, *ord, root)?;
        }
        Ok(())
    })
}

/// Whether `sift_rs_f2b_am_build` should refresh `old` instead of discarding it.
#[inline]
pub const fn should_refresh_old(
    has_old: bool,
    building: bool,
    step_cap: u64,
    workers: i32,
) -> bool {
    has_old && !(building && step_cap == 0 && workers > 0)
}

/// Whether `sift_rs_f2b_am_build` should slice a rebuild under `step_cap`.
#[inline]
pub const fn should_slice_rebuild(
    step_cap: u64,
    has_old: bool,
    keep_ready: bool,
    building: bool,
    workers: i32,
) -> bool {
    step_cap > 0 && ((!has_old && workers <= 0) || keep_ready || (building && has_old))
}
