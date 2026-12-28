//! Safe two-path scope journal changed-member merging, deadlock-free lock
//! scheduling, and floor lineage staleness checks replacing stateful C logic in
//! `src/col/scope/journal.c`.

use std::collections::HashSet;

/// Result of merging changed members across J0 (direct pairs), J2 (via relation),
/// and members belonging to J1-changed groups.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MergedChangedMembers {
    pub keys: Vec<i64>,
    pub kept: Vec<bool>,
    pub added: Vec<bool>,
}

#[derive(Debug)]
pub struct MergeTwoPathChangedArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub k0_keys: &'a0 [i64],
    pub k0_kept: &'a1 [bool],
    pub k0_added: &'a2 [bool],
    pub k2_keys: &'a3 [i64],
    pub k2_kept: &'a4 [bool],
    pub k2_added: &'a5 [bool],
    pub grouped_members: &'a6 [i64],
    pub cap: u32,
    pub via_added: bool,
}
/// Merges sorted `(k0, k2)` journal changed-key sets with `grouped_members` under
/// budget `cap`, returning `None` if unique changed members exceed `cap`.
///
/// Mirrors `journals_changed` in `src/col/scope/journal.c`.
pub fn merge_two_path_changed(
    MergeTwoPathChangedArgs {
        k0_keys,
        k0_kept,
        k0_added,
        k2_keys,
        k2_kept,
        k2_added,
        grouped_members,
        cap,
        via_added,
    }: MergeTwoPathChangedArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Option<MergedChangedMembers> {
    let mut seen: HashSet<i64> = HashSet::with_capacity(
        (k0_keys.len() + k2_keys.len() + grouped_members.len()).min(cap as usize),
    );
    let mut grouped: HashSet<i64> = HashSet::with_capacity(grouped_members.len());
    let mut members: Vec<i64> = Vec::new();
    let cap_usize = cap as usize;

    let mut push_unique = |m: i64| -> bool {
        if seen.contains(&m) {
            return true;
        }
        if members.len() >= cap_usize {
            return false;
        }
        seen.insert(m);
        members.push(m);
        true
    };

    for &m in k0_keys {
        if !push_unique(m) {
            return None;
        }
    }
    for &m in k2_keys {
        if !push_unique(m) {
            return None;
        }
    }
    for &m in grouped_members {
        grouped.insert(m);
        if !push_unique(m) {
            return None;
        }
    }

    members.sort_unstable();
    let n = members.len();
    let mut kept = vec![false; n];
    let mut added = vec![false; n];
    let mut a = 0usize;
    let mut b = 0usize;

    for (i, &m) in members.iter().enumerate() {
        while a < k0_keys.len() && k0_keys[a] < m {
            a += 1;
        }
        while b < k2_keys.len() && k2_keys[b] < m {
            b += 1;
        }
        let from_0 = a < k0_keys.len() && k0_keys[a] == m;
        let from_2 = b < k2_keys.len() && k2_keys[b] == m;
        added[i] = (from_0 && k0_added[a]) || (via_added && from_2 && k2_added[b]);
        kept[i] = !grouped.contains(&m) && (!from_0 || k0_kept[a]) && (!from_2 || k2_kept[b]);
    }

    Some(MergedChangedMembers {
        keys: members,
        kept,
        added,
    })
}

/// Sorts journal lock requests by `(rel_oid, jidx_oid, decl_ord)` and returns
/// deduplicated indices (keeping the first declaration per `jidx_oid`) so
/// concurrent builds lock journal indexes in a single deadlock-free order.
pub fn order_dedup_start_journals(entries: &[(u32, u32, i32)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    sift_host::sort::sort_by(&mut order[..], &mut |&i, &j| entries[i].cmp(&entries[j]));
    let mut out = Vec::with_capacity(order.len());
    let mut prev_jidx: Option<u32> = None;
    for idx in order {
        let jidx = entries[idx].1;
        if prev_jidx == Some(jidx) {
            continue;
        }
        prev_jidx = Some(jidx);
        out.push(idx);
    }
    out
}

/// Returns whether any stored scope-floor journal lineage differs from the
/// current active journal lineages (or expects a missing journal).
pub fn scope_floor_lineage_changed(stored_lineages: &[u64], live_lineages: &[u64]) -> bool {
    for (j, &stored) in stored_lineages.iter().enumerate() {
        let expected = live_lineages.get(j).copied().unwrap_or(0);
        if stored != expected {
            return true;
        }
    }
    false
}

/// Comment prefix marking a sift-managed scope journal (`JOURNAL_MARK` in `col/scope/make.c`).
pub(crate) const JOURNAL_MARK_PREFIX: &str = "Journal of the pairs of ";

/// Checks whether a pg_description comment identifies a sift-managed scope journal.
#[inline]
pub fn is_managed_journal_comment(comment: Option<&str>) -> bool {
    comment.is_some_and(|c| c.starts_with(JOURNAL_MARK_PREFIX))
}

/// State machine tracking empty journals created in the current build command
/// across subtransaction commits and aborts (`src/col/scope/make.c`).
#[derive(Clone, Debug, Default)]
pub struct PendingJournalState {
    entries: Vec<(u32, u32)>, // (index_oid, subxid)
}

impl PendingJournalState {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn add(&mut self, index_oid: u32, subxid: u32) {
        if index_oid != 0 && !self.entries.iter().any(|&(id, _)| id == index_oid) {
            self.entries.push((index_oid, subxid));
        }
    }

    pub fn forget(&mut self, index_oid: u32) {
        self.entries.retain(|&(id, _)| id != index_oid);
    }

    #[inline]
    pub fn contains(&self, index_oid: u32) -> bool {
        index_oid != 0 && self.entries.iter().any(|&(id, _)| id == index_oid)
    }

    pub fn on_subxact(&mut self, is_abort: bool, subxid: u32, parent_subxid: u32) {
        if is_abort {
            self.entries.retain(|&(_, s)| s != subxid);
        } else {
            for (_, s) in &mut self.entries {
                if *s == subxid {
                    *s = parent_subxid;
                }
            }
        }
    }

    pub fn active_oids(&self) -> Vec<u32> {
        self.entries.iter().map(|&(id, _)| id).collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Sorts `(journal_oid, heap_oid)` pairs by ascending `heap_oid` (preserving relative
/// journal order per heap) and returns `(sorted_journal_oids, group_starts)` so
/// concurrent builds lock pair tables in deadlock-free OID order (`sift_scope_journals_validate`).
pub fn order_and_group_journals_by_heap(pairs: &[(u32, u32)]) -> (Vec<u32>, Vec<u32>, Vec<usize>) {
    let mut sorted = pairs.to_vec();
    sift_host::sort::sort_by_key(&mut sorted[..], |&(_, heap)| heap);
    let mut joids = Vec::with_capacity(sorted.len());
    let mut group_heaps = Vec::new();
    let mut group_starts = Vec::new();
    for (i, &(joid, heap)) in sorted.iter().enumerate() {
        joids.push(joid);
        if i == 0 || sorted[i - 1].1 != heap {
            group_heaps.push(heap);
            group_starts.push(i);
        }
    }
    group_starts.push(sorted.len());
    (joids, group_heaps, group_starts)
}

/// Planned scan layout for `fill_journals` (`src/col/scope/journal_fill.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JournalFillPlan {
    pub attrs: Vec<i16>,
    pub lanes: Vec<[i16; 2]>,
    pub workers: i32,
    pub work_kb: i32,
}

/// Computes deduplicated sorted heap attribute list, per-journal 2-lane slot indices (+2),
/// worker count, and per-tuplesort work_kb (`fill_journals` in `journal_fill.c`).
pub fn plan_journal_fill(
    indkeys: &[[i16; 2]],
    blocks: u32,
    can_parallel: bool,
    max_parallel_workers: i32,
    max_parallel_maint_workers: i32,
    maint_kb: i32,
) -> JournalFillPlan {
    let mut attrs: Vec<i16> = Vec::with_capacity(indkeys.len() * 2);
    for &[a, b] in indkeys {
        attrs.push(a);
        attrs.push(b);
    }
    attrs.sort_unstable();
    attrs.dedup();

    let lanes: Vec<[i16; 2]> = indkeys
        .iter()
        .map(|&[a, b]| {
            let la = attrs.binary_search(&a).unwrap_or(0) as i16 + 2;
            let lb = attrs.binary_search(&b).unwrap_or(0) as i16 + 2;
            [la, lb]
        })
        .collect();

    let workers = if can_parallel {
        let cap = max_parallel_workers.min(max_parallel_maint_workers).max(0) as u32;
        blocks.min(cap) as i32
    } else {
        0
    };
    let work_kb = maint_kb / (indkeys.len() as i32 + 1);
    JournalFillPlan {
        attrs,
        lanes,
        workers,
        work_kb,
    }
}

/// Computes the starting block number for parallel journal validation worker `worker`
/// (`range_start` in `src/col/scope/journal_fill.c`).
#[inline]
pub const fn journal_worker_range_start(blocks: u32, workers: i32, worker: i32) -> u32 {
    if workers <= 0 || worker <= 0 {
        return 0;
    }
    ((blocks as u64).saturating_mul(worker as u64) / (workers as u64)) as u32
}
