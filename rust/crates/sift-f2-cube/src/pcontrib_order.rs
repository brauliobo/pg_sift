//! Pure-Rust state machine and helpers for `part_contrib` in-order fast path
//! and `try_patch` eligibility / route splicing.

/// Mode byte stored in `SiftPartContribWriterC.pad[0]`.
pub const PCW_MODE_ORDERED: u8 = 0;
pub const PCW_MODE_SORT: u8 = 1;

/// Flag bits stored in `SiftPartContribWriterC.pad[1]`.
pub const PCW_FLAG_HAS_DUP_PAIR: u8 = 1 << 0;
pub const PCW_FLAG_HAS_SINGLE_PART: u8 = 1 << 1;
pub const PCW_FLAG_CUR_KEY_MULTI: u8 = 1 << 2;
pub const PCW_FLAG_DIR_INITED: u8 = 1 << 3;

/// Action returned by [`PcontribOrderState::observe_push`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PcontribPushAction {
    /// Append entry directly to `dir_pool` (skipping external `scsort`).
    AppendOrdered,
    /// Transition from ordered mode to external `scsort` (spill `dir_pool` first).
    SpillToSort,
    /// Already in external `scsort` mode; push entry directly to `scsort`.
    PushToSort,
}

/// Finish strategy returned by [`PcontribOrderState::finish_plan`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PcontribFinishPlan {
    /// Entries are strictly sorted with unique `(key_ord, part_id)` and no
    /// single-part keys need dropping: append `dir_pool` + header to `blob_pool`
    /// in-place with zero `scsort` and zero second-pass blob copying.
    ZeroCopyInPlace,
    /// Entries are already sorted by `(key_ord, part_id)` in `dir_pool`, so
    /// `scsort` is skipped, but compaction/merge into `dst_blob` is needed.
    SortedCompact,
    /// Out-of-order entries were pushed; run `scsort_finish` + compaction.
    ExternalSort,
}

/// Compact 2-byte state mirroring `SiftPartContribWriterC.pad[0..2]`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PcontribOrderState {
    pub mode: u8,
    pub flags: u8,
}

impl PcontribOrderState {
    #[inline]
    pub const fn from_pad(pad: [u8; 3]) -> Self {
        Self {
            mode: pad[0],
            flags: pad[1],
        }
    }

    #[inline]
    pub const fn to_pad(self) -> [u8; 3] {
        [self.mode, self.flags, 0]
    }

    #[inline]
    pub const fn dir_inited(self) -> bool {
        (self.flags & PCW_FLAG_DIR_INITED) != 0
    }

    #[inline]
    pub fn set_dir_inited(&mut self, v: bool) {
        if v {
            self.flags |= PCW_FLAG_DIR_INITED;
        } else {
            self.flags &= !PCW_FLAG_DIR_INITED;
        }
    }

    /// Updates ordering state on each pushed `(key_ord, part_id)` entry.
    #[inline]
    pub fn observe_push(
        &mut self,
        prev: Option<(u32, u64)>,
        key_ord: u32,
        part_id: u64,
    ) -> PcontribPushAction {
        if self.mode == PCW_MODE_SORT {
            return PcontribPushAction::PushToSort;
        }
        if let Some((prev_key, prev_part)) = prev {
            if key_ord < prev_key || (key_ord == prev_key && part_id < prev_part) {
                self.mode = PCW_MODE_SORT;
                return PcontribPushAction::SpillToSort;
            }
            if key_ord > prev_key {
                if (self.flags & PCW_FLAG_CUR_KEY_MULTI) == 0 {
                    self.flags |= PCW_FLAG_HAS_SINGLE_PART;
                }
                self.flags &= !PCW_FLAG_CUR_KEY_MULTI;
            } else if part_id > prev_part {
                self.flags |= PCW_FLAG_CUR_KEY_MULTI;
            } else {
                // key_ord == prev_key && part_id == prev_part
                self.flags |= PCW_FLAG_HAS_DUP_PAIR;
            }
        } else {
            self.flags &= !PCW_FLAG_CUR_KEY_MULTI;
        }
        PcontribPushAction::AppendOrdered
    }

    /// Selects the finish path once all entries have been pushed.
    #[inline]
    pub const fn finish_plan(self, nentries: u32, drop_single_part: bool) -> PcontribFinishPlan {
        if self.mode == PCW_MODE_SORT {
            return PcontribFinishPlan::ExternalSort;
        }
        let has_dup = (self.flags & PCW_FLAG_HAS_DUP_PAIR) != 0;
        let last_key_single = nentries > 0 && (self.flags & PCW_FLAG_CUR_KEY_MULTI) == 0;
        let has_single = (self.flags & PCW_FLAG_HAS_SINGLE_PART) != 0 || last_key_single;
        if !has_dup && (!drop_single_part || !has_single) {
            PcontribFinishPlan::ZeroCopyInPlace
        } else {
            PcontribFinishPlan::SortedCompact
        }
    }
}

/// Precondition inputs for `sift_rs_f2a_refresh_try_patch`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TryPatchEligibility {
    pub has_borrow: bool,
    pub legacy_f2: bool,
    pub renumber: bool,
    pub nretired_gens: u32,
    pub nchanged: u32,
    pub track_pcontrib: bool,
    pub has_delta_overlay: bool,
    pub old_nkeys: u32,
    pub nplans: u32,
    pub old_pcontrib_len: u64,
    pub old_part_cubes_len: u64,
    pub old_key_part_route_len: u64,
    pub old_excl_len: u64,
    pub fresh_excl_len: u64,
    pub old_em_len: u64,
    pub fresh_em_len: u64,
    pub off64: bool,
}

/// Evaluates whether `sift_rs_f2a_refresh_try_patch` may run.
/// Allows `track_pcontrib == true` when there is no active `delta_overlay`
/// and `old` has either v3 `key_part_route` or empty `part_contrib`.
#[inline]
pub const fn try_patch_eligible(e: TryPatchEligibility) -> bool {
    let pcontrib_ok = if e.track_pcontrib {
        // Legacy v2 non-empty part_contrib without v3 key_part_route falls back to stream.
        !(e.old_pcontrib_len != 0 && e.old_key_part_route_len == 0)
    } else {
        e.old_pcontrib_len == 0 && e.old_part_cubes_len == 0 && e.old_key_part_route_len == 0
    };
    e.has_borrow
        && !e.legacy_f2
        && !e.renumber
        && e.nretired_gens == 0
        && e.nchanged == 0
        && !e.has_delta_overlay
        && pcontrib_ok
        && e.old_nkeys > 0
        && e.nplans > 0
        && e.nplans.saturating_mul(16) < e.old_nkeys
        && e.old_excl_len == 0
        && e.fresh_excl_len == 0
        && e.old_em_len == 0
        && e.fresh_em_len == 0
        && !e.off64
}

/// Pure-Rust representation of a 24-byte `SiftScopePartContribEntryC` / `ScopeKeyPartEntryC`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PcontribEntry {
    pub key_ord: u32,
    pub cube_len: u32,
    pub part_id: u64,
    pub cube_off: u64,
}

/// Splices `pat` entries (covering `dirty_ords`, strictly ascending) into `old`
/// entries (sorted by `(key_ord, part_id)`), relocating `pat` offsets by `blob_delta`.
/// Returns `(spliced_entries, untouched_copied_ranges)`.
pub fn splice_pcontrib_entries(
    old: &[PcontribEntry],
    dirty_ords: &[u32],
    pat: &[PcontribEntry],
    blob_delta: u64,
) -> (Vec<PcontribEntry>, usize) {
    let mut out = Vec::with_capacity(old.len() + pat.len());
    let mut cur = 0usize;
    let mut pi = 0usize;
    let mut untouched_spans = 0usize;

    for &ord in dirty_ords {
        let lo = cur + old[cur..].partition_point(|e| e.key_ord < ord);
        let hi = lo + old[lo..].partition_point(|e| e.key_ord == ord);
        if lo > cur {
            out.extend_from_slice(&old[cur..lo]);
            untouched_spans += 1;
        }
        while pi < pat.len() && pat[pi].key_ord < ord {
            pi += 1;
        }
        while pi < pat.len() && pat[pi].key_ord == ord {
            let mut e = pat[pi];
            e.cube_off = e.cube_off.saturating_add(blob_delta);
            out.push(e);
            pi += 1;
        }
        cur = hi;
    }
    if cur < old.len() {
        out.extend_from_slice(&old[cur..]);
        untouched_spans += 1;
    }
    (out, untouched_spans)
}
