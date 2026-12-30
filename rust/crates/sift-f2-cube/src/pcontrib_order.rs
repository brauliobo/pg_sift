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
        && !e.has_delta_overlay
        && pcontrib_ok
        && e.old_nkeys > 0
        && e.nplans > 0
        && e.nplans.saturating_mul(16) < e.old_nkeys
        && e.old_excl_len == 0
        && e.fresh_excl_len == 0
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
        pi += pat[pi..].iter().take_while(|v| v.key_ord < ord).count();
        let take = pat[pi..].iter().take_while(|v| v.key_ord == ord).count();
        for mut e in pat[pi..pi + take].iter().copied() {
            e.cube_off = e.cube_off.saturating_add(blob_delta);
            out.push(e);
        }
        pi += take;
        cur = hi;
    }
    if cur < old.len() {
        out.extend_from_slice(&old[cur..]);
        untouched_spans += 1;
    }
    (out, untouched_spans)
}

/// Minimum partition count before building a reverse-dependency directory for
/// `member_postings` (`< 4` parts uses direct per-part binary search).
pub const MPOST_RDEP_MIN_PARTS: u32 = 4;

/// Returns whether `member_postings` serialization should build an `rdep` index.
#[inline]
pub const fn mpost_should_build_rdep(nparts: u32, nblocks: u32) -> bool {
    nparts >= MPOST_RDEP_MIN_PARTS && nblocks > 0
}

/// Minimum and maximum in-memory membership run capacities (in 6-byte items).
pub const MEMBER_RUN_MIN: u32 = 8192;
pub const MEMBER_RUN_MAX: u32 = 65536;

/// Computes the in-memory `MEMBER_RUN` cap (in 6-byte `SiftMembershipC` items)
/// from the build memory budget, bounded to `[8192, 65536]` and `<= budget / 128`
/// (staying at `MEMBER_RUN_MIN` for tight `<= 8 MiB` budgets).
#[inline]
pub const fn member_run_cap(budget: usize) -> u32 {
    if budget <= 8 * 1024 * 1024 {
        return MEMBER_RUN_MIN;
    }
    let allowed = (budget / 128) / 6;
    if allowed <= MEMBER_RUN_MIN as usize {
        MEMBER_RUN_MIN
    } else if allowed >= MEMBER_RUN_MAX as usize {
        MEMBER_RUN_MAX
    } else {
        allowed as u32
    }
}

/// A contiguous byte range queued for bulk streaming from one `entity_month`
/// input section to the merged output section.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmCopySpan {
    pub src_idx: usize,
    pub src_off: u64,
    pub len: u64,
    pub dst_off: u64,
}

/// Coalesces adjacent single-source `entity_month` cube+daymask payloads into
/// minimal contiguous stream-range copies while preserving exact output offsets.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmCopySpanCoalescer {
    pending: Option<EmCopySpan>,
}

impl EmCopySpanCoalescer {
    #[inline]
    pub const fn new() -> Self {
        Self { pending: None }
    }

    /// Queues a single-source payload of `len` bytes from `(src_idx, src_off)`.
    /// `cur_written_off` is the current relative output offset (`write_len - base`)
    /// *before* flushing any returned span.
    /// Returns `(span_to_flush, entry_dst_off)`.
    #[inline]
    pub fn push(
        &mut self,
        src_idx: usize,
        src_off: u64,
        len: u64,
        cur_written_off: u64,
    ) -> (Option<EmCopySpan>, u64) {
        if let Some(p) = &mut self.pending {
            if p.src_idx == src_idx && p.src_off + p.len == src_off {
                let entry_dst = p.dst_off + p.len;
                p.len += len;
                return (None, entry_dst);
            }
            let flushed = *p;
            let next_dst = flushed.dst_off + flushed.len;
            *p = EmCopySpan {
                src_idx,
                src_off,
                len,
                dst_off: next_dst,
            };
            return (Some(flushed), next_dst);
        }
        self.pending = Some(EmCopySpan {
            src_idx,
            src_off,
            len,
            dst_off: cur_written_off,
        });
        (None, cur_written_off)
    }

    /// Flushes and clears any pending span. Must be called before writing a
    /// merged cube directly to output and before finishing the section.
    #[inline]
    pub fn flush(&mut self) -> Option<EmCopySpan> {
        self.pending.take()
    }
}

/// Maximum deduplicated `ent_id`s materialized per group in `sift_pg_w5b_probe_via`
/// before falling back to spool-seek replay.
pub const VIA_GRP_ENTS_CAP: usize = 65_536;

/// Reusable deduplicating buffer for a single sorted group run `(cur_grp == g)`
/// during 2-leg `via` probing. Eliminates `O(|K_g| * |M_g|)` spool re-seeking
/// when a group's distinct entity count fits within `VIA_GRP_ENTS_CAP`.
#[derive(Clone, Debug, Default)]
pub struct ViaGroupRun {
    ents: Vec<i64>,
    cap: usize,
    materialized: bool,
}

impl ViaGroupRun {
    #[inline]
    pub fn new() -> Self {
        Self::with_cap(VIA_GRP_ENTS_CAP)
    }

    #[inline]
    pub fn with_cap(cap: usize) -> Self {
        Self {
            ents: Vec::new(),
            cap,
            materialized: true,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.ents.clear();
        self.materialized = true;
    }

    /// Observes the next sorted `ent_id` in the current group run.
    #[inline]
    pub fn push_sorted(&mut self, ent_id: i64) {
        if !self.materialized || self.ents.last().copied() == Some(ent_id) {
            return;
        }
        if self.ents.len() < self.cap {
            self.ents.push(ent_id);
        } else {
            self.materialized = false;
            self.ents.clear();
        }
    }

    /// Returns the deduplicated entity slice when materialized, or `None` if
    /// the group exceeded the cap and must fall back to spool-seek replay.
    #[inline]
    pub fn materialized_ents(&self) -> Option<&[i64]> {
        self.materialized.then_some(self.ents.as_slice())
    }
}
