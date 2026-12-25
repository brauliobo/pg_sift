#![forbid(unsafe_code)]

//! Format 1 PostgreSQL host-bridge state machines and pure planning helpers
//! (`src/table/f1/{core_pg,scan_pg,vac_pg}.c`).
//!
//! Moves stateful relcache/`rd_amcache` retirement, parallel-scan image queuing,
//! write-buffer directory refresh/lookup/overflow/record planning, version-cache
//! live-generation pruning, and vacuum/auto-defrag policy state machines into
//! `#![forbid(unsafe_code)]` Rust.

use sift_abi::align::align8;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u64_at;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::{HashMap, HashSet};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f1_store::enc::{
    SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_OVF, SIFT_TBL_REC_SPEC,
    SIFT_TBL_ROW_MAX_INLINE,
};
use sift_f1_store::wire::SiftPageType;
use sift_host::SiftError;

use crate::wbuf::{SIFT_TBL_MAX_OFF, TBL_PAGE_INIT, TBL_REC_HDR_SIZE};

const PG_PAGE_HDR_SIZE: usize = 24;
const PG_PD_UPPER_OFF: usize = 14;
const PG_PD_SPECIAL_OFF: usize = 16;
const SIFT_OPAQUE_TYPE_OFF: usize = 0;
const SIFT_OPAQUE_GEN_OFF: usize = 8;
const TBL_HDR_NROWS_OFF: usize = 4;
const TBL_HDR_FLAGS_OFF: usize = 6;
const TBL_HDR_SLOT_OFF: usize = 16;
const TBL_REC_ALIGN: usize = 4;
const TBL_REC_INLINE_LEN_OFF: usize = 14;

/// Format 1 `SiftTblDelState` discriminants matching `src/table/f1/table.h`.
pub const SIFT_TBL_DEL_NONE: i32 = 0;
pub const SIFT_TBL_DEL_SELF: i32 = 1;
pub const SIFT_TBL_DEL_INPROGRESS: i32 = 2;
pub const SIFT_TBL_DEL_DELETED: i32 = 3;
pub const SIFT_TBL_DEL_UPDATED: i32 = 4;

/// Maximum worker maintenance passes (`DEFRAG_TRIES`).
pub const F1_DEFRAG_TRIES: i32 = 20;
/// Consecutive idle passes before the maintenance worker stops (`DEFRAG_IDLE_TRIES`).
pub const F1_DEFRAG_IDLE_TRIES: i32 = 3;

// ============================================================================
// 1. Per-relation cache & `rd_amcache` retirement state machine (`core_pg.c`)
// ============================================================================

/// One live entry in [`F1RelCache`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1RelCacheEntry<S, C> {
    pub state: S,
    pub cxt: C,
    pub relnumber: u32,
    pub used: u64,
    pub invalid: bool,
}

/// Actions produced at transaction end (`COMMIT` / `ABORT` / `PREPARE`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct F1RelXactPlan<S, C> {
    /// Contexts to delete (`retired` contexts + invalidated cache entries).
    pub delete_cxts: Vec<C>,
    /// Live `SiftTblRel` handles to trim (`sift_tbl_fetch_trim` + `sift_tomb_xact_end`).
    pub keep_states: Vec<S>,
}

/// Per-backend Format 1 relation cache with `rd_amcache` invalidation,
/// relfilenode-change retirement, and LRU eviction under `sift.backend_cache_kb`.
#[derive(Clone, Debug)]
pub struct F1RelCache<S, C> {
    entries: HashMap<u32, F1RelCacheEntry<S, C>>,
    retired: Vec<C>,
}

impl<S, C> Default for F1RelCache<S, C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S, C> F1RelCache<S, C> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            retired: Vec::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn retired_len(&self) -> usize {
        self.retired.len()
    }

    /// Marks an existing cached relation entry invalid (e.g. `TRUNCATE`).
    pub fn mark_invalid(&mut self, relid: u32) -> bool {
        if let Some(ent) = self.entries.get_mut(&relid) {
            ent.invalid = true;
            true
        } else {
            false
        }
    }

    /// Looks up `relid`, applying the `rd_amcache` and `relnumber` retirement
    /// state machine.
    ///
    /// - If `relid` is cached and `!has_amcache`, the cached entry is invalidated.
    /// - If the cached entry is invalid or its `relnumber` differs from the
    ///   relation's current `relnumber`, its context is pushed onto `retired`,
    ///   the entry is removed, and `None` is returned so the host allocates and
    ///   installs a fresh `SiftTblRel`.
    /// - Otherwise its LRU tick is updated to `tick` and `Some(state)` is returned.
    pub fn lookup_or_retire(
        &mut self,
        relid: u32,
        relnumber: u32,
        has_amcache: bool,
        tick: u64,
    ) -> Option<S>
    where
        S: Copy,
    {
        let should_retire = {
            let ent = self.entries.get_mut(&relid)?;
            ent.used = tick;
            if !has_amcache {
                ent.invalid = true;
            }
            ent.invalid || ent.relnumber != relnumber
        };
        if should_retire {
            if let Some(old) = self.entries.remove(&relid) {
                self.retired.push(old.cxt);
            }
            None
        } else {
            self.entries.get(&relid).map(|e| e.state)
        }
    }

    /// Installs a freshly created `SiftTblRel` entry for `relid`.
    pub fn install(&mut self, relid: u32, relnumber: u32, tick: u64, state: S, cxt: C) {
        let ent = F1RelCacheEntry {
            state,
            cxt,
            relnumber,
            used: tick,
            invalid: false,
        };
        if let Some(prev) = self.entries.insert(relid, ent) {
            self.retired.push(prev.cxt);
        }
    }

    /// Computes transaction-end cleanup: drains `retired`, removes invalidated
    /// entries, and returns live handles to trim.
    pub fn on_xact_end(&mut self) -> F1RelXactPlan<S, C>
    where
        S: Copy,
    {
        let mut plan = F1RelXactPlan {
            delete_cxts: core::mem::take(&mut self.retired),
            keep_states: Vec::new(),
        };
        let invalid_ids: Vec<u32> = self
            .entries
            .iter()
            .filter_map(|(&id, e)| e.invalid.then_some(id))
            .collect();
        for id in invalid_ids {
            if let Some(e) = self.entries.remove(&id) {
                plan.delete_cxts.push(e.cxt);
            }
        }
        plan.keep_states
            .extend(self.entries.values().map(|e| e.state));
        plan
    }

    /// Returns the least-recently-used tick among entries not used in the active
    /// transaction, or `u64::MAX` if no entry is evictable.
    pub fn oldest_evictable_tick(&self, used_in_xact: impl Fn(u64) -> bool) -> u64 {
        self.oldest_evictable_key(used_in_xact)
            .and_then(|id| self.entries.get(&id))
            .map_or(u64::MAX, |e| e.used)
    }

    /// Evicts the least-recently-used entry not used in the active transaction,
    /// returning its context handle for `sift_cache_delete_context`.
    pub fn evict_oldest(&mut self, used_in_xact: impl Fn(u64) -> bool) -> Option<C> {
        let victim = self.oldest_evictable_key(used_in_xact)?;
        self.entries.remove(&victim).map(|e| e.cxt)
    }

    /// Drains every retired and live context on backend exit.
    pub fn drain_all_on_exit(&mut self) -> Vec<C> {
        let mut out = core::mem::take(&mut self.retired);
        out.extend(self.entries.drain().map(|(_, e)| e.cxt));
        out
    }

    fn oldest_evictable_key(&self, used_in_xact: impl Fn(u64) -> bool) -> Option<u32> {
        let mut best: Option<(u32, u64)> = None;
        for (&relid, ent) in &self.entries {
            if used_in_xact(ent.used) {
                continue;
            }
            if best.is_none_or(|(best_id, best_tick)| {
                ent.used < best_tick || (ent.used == best_tick && relid < best_id)
            }) {
                best = Some((relid, ent.used));
            }
        }
        best.map(|(id, _)| id)
    }
}

// ============================================================================
// 2. Parallel-scan image queue (`src/table/f1/scan_pg.c`)
// ============================================================================

/// Per-transaction parallel scan image queue keyed by `relid`, matching
/// `par_images` in `src/table/f1/scan_pg.c`.
#[derive(Clone, Debug)]
pub struct F1ParImageQueue<P> {
    items: Vec<(u32, P)>,
}

impl<P> Default for F1ParImageQueue<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> F1ParImageQueue<P> {
    #[must_use]
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, relid: u32, image: P) {
        self.items.push((relid, image));
    }

    pub fn take(&mut self, relid: u32) -> Option<P> {
        let pos = self.items.iter().position(|(id, _)| *id == relid)?;
        Some(self.items.remove(pos).1)
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

// ============================================================================
// 3. Write-buffer page_rec, vers rank, directory refresh, overflow & append
// ============================================================================

/// Validates and locates the byte offset of `SiftTblRec` for 1-based TID offset
/// `off` inside an 8 KiB Format 1 write-buffer data page (`sift_tbl_page_rec`).
///
/// Returns `Ok(None)` when the page or slot holds no matching record,
/// `Ok(Some(byte_off))` for a validated record offset from the start of `page`,
/// or `Err(SiftError::CorruptOtherData)` on structural corruption.
pub fn find_page_rec_offset(
    page: &[u8],
    generation: u64,
    off: u32,
) -> Result<Option<usize>, SiftError> {
    if page.len() < SIFT_RS_BLCKSZ {
        return Ok(None);
    }
    // PageIsNew(page): pd_upper == 0
    if u16_at(page, PG_PD_UPPER_OFF) == 0 {
        return Ok(None);
    }
    let special = usize::from(u16_at(page, PG_PD_SPECIAL_OFF));
    if special < PG_PAGE_HDR_SIZE + TBL_PAGE_INIT || special + 16 > SIFT_RS_BLCKSZ {
        return Ok(None);
    }
    let op = &page[special..special + 16];
    let op_type = u16_at(op, SIFT_OPAQUE_TYPE_OFF);
    let op_gen = u64_at(op, SIFT_OPAQUE_GEN_OFF);
    let data = &page[PG_PAGE_HDR_SIZE..special];
    let nrows = u16_at(data, TBL_HDR_NROWS_OFF);
    let flags = u16_at(data, TBL_HDR_FLAGS_OFF);

    if op_type != SiftPageType::WbufData as u16
        || op_gen != generation
        || (flags & SIFT_TBL_PAGE_OVFDATA) != 0
        || off < 1
        || off > u32::from(nrows)
    {
        return Ok(None);
    }
    if off > u32::from(SIFT_TBL_MAX_OFF) {
        return Err(SiftError::CorruptOtherData {
            msg: format!(
                "sift_table write buffer page counts {nrows} rows, at most {SIFT_TBL_MAX_OFF} fit"
            ),
            detail: String::new(),
        });
    }
    let slot_off = TBL_HDR_SLOT_OFF + ((off - 1) as usize) * 2;
    let slot = usize::from(u16_at(data, slot_off));
    if slot == 0 {
        return Ok(None);
    }
    if !slot.is_multiple_of(TBL_REC_ALIGN) {
        return Err(SiftError::CorruptOtherData {
            msg: "sift_table write buffer page holds a record at a misaligned offset".to_owned(),
            detail: String::new(),
        });
    }
    let room = data.len();
    if room < slot || room - slot < TBL_REC_HDR_SIZE {
        return Err(SiftError::CorruptOtherData {
            msg: "sift_table write buffer page holds a record that reaches past the page"
                .to_owned(),
            detail: String::new(),
        });
    }
    let inline_len = usize::from(u16_at(data, slot + TBL_REC_INLINE_LEN_OFF));
    if inline_len > room - slot - TBL_REC_HDR_SIZE {
        return Err(SiftError::CorruptOtherData {
            msg: "sift_table write buffer page holds a record that reaches past the page"
                .to_owned(),
            detail: String::new(),
        });
    }
    Ok(Some(PG_PAGE_HDR_SIZE + slot))
}

/// Computes the index into a `SiftTblVerPage`'s `(xmin, cmin)` arrays for
/// 1-based TID offset `off`, returning `None` if `off` is absent from `offmask`.
#[must_use]
pub fn vers_offmask_rank(
    offmask: &[u64; SIFT_OFFMASK_WORDS],
    first: u32,
    off: u32,
) -> Option<usize> {
    if off == 0 {
        return None;
    }
    let bit = (off - 1) as usize;
    let word = bit / 64;
    let rem = bit % 64;
    if word >= SIFT_OFFMASK_WORDS || ((offmask[word] >> rem) & 1) == 0 {
        return None;
    }
    let mut rank = 0u32;
    for &w in &offmask[..word] {
        rank += w.count_ones();
    }
    if rem != 0 {
        rank += (offmask[word] & ((1u64 << rem) - 1)).count_ones();
    }
    Some((first + rank) as usize)
}

/// Maps each new write-buffer generation to its index in `old_gens` (`-1` if new).
#[must_use]
pub fn match_wbuf_gens(old_gens: &[u64], new_gens: &[u64]) -> Vec<i32> {
    let mut by_gen: HashMap<u64, i32> = HashMap::with_capacity(old_gens.len());
    for (idx, &g) in old_gens.iter().enumerate() {
        by_gen.insert(g, idx as i32);
    }
    new_gens
        .iter()
        .map(|g| by_gen.get(g).copied().unwrap_or(-1))
        .collect()
}

/// Returns a `0`/`1` keep-flag per `cached_gens` entry indicating whether the
/// generation is present in either `dir_gens` or `rel_gens` (`sift_tbl_vers_build`).
#[must_use]
pub fn mark_live_gens(dir_gens: &[u64], rel_gens: &[u64], cached_gens: &[u64]) -> Vec<u8> {
    let mut live: HashSet<u64> = HashSet::with_capacity(dir_gens.len() + rel_gens.len());
    live.extend(dir_gens.iter().copied());
    live.extend(rel_gens.iter().copied());
    cached_gens
        .iter()
        .map(|g| u8::from(live.contains(g)))
        .collect()
}

/// Finds the write-buffer index whose `[vbase, vbase + vcap)` range covers `vblock`.
#[must_use]
pub fn find_wbuf_for_vblock(vbases: &[u64], vcaps: &[u32], vblock: u64) -> Option<usize> {
    let n = vbases.len().min(vcaps.len());
    for i in 0..n {
        let lo = vbases[i];
        let hi = lo.saturating_add(u64::from(vcaps[i]));
        if vblock >= lo && vblock < hi {
            return Some(i);
        }
    }
    None
}

/// Plan for writing an overflow tuple across continuation `OVFDATA` pages.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1OverflowPlan {
    pub npg: u32,
    pub wide: bool,
}

/// Computes overflow page count and whether the row requires wide-row `TAIL` pages.
#[must_use]
pub const fn plan_overflow_write(
    tuple_len: u32,
    ovf_payload: u32,
    wbuf_vcap: u32,
) -> F1OverflowPlan {
    let npg = tuple_len.div_ceil(ovf_payload);
    F1OverflowPlan {
        npg,
        wide: npg >= wbuf_vcap,
    }
}

/// Plan for appending one row record (`SiftTblRec` header + optional inline tuple).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1AppendRecPlan {
    pub flags: u16,
    pub inline_len: u16,
    pub need: usize,
}

/// Computes `SiftTblRec` flags, inline length, and 8-byte aligned record size.
#[must_use]
pub const fn plan_append_rec(tuple_len: u32, token: u32) -> F1AppendRecPlan {
    let mut flags = 0u16;
    if token != 0 {
        flags |= SIFT_TBL_REC_SPEC;
    }
    let inline_len = if (tuple_len as usize) > SIFT_TBL_ROW_MAX_INLINE {
        flags |= SIFT_TBL_REC_OVF;
        0u16
    } else {
        tuple_len as u16
    };
    let need = align8(TBL_REC_HDR_SIZE + inline_len as usize);
    F1AppendRecPlan {
        flags,
        inline_len,
        need,
    }
}

// ============================================================================
// 4. Vacuum / auto-defrag / cluster-copy helpers (`src/table/f1/vac_pg.c`)
// ============================================================================

/// Computes remaining dead-run slots available within `budget` bytes.
#[must_use]
pub fn vac_runs_room(
    dead_n: u64,
    redir_n: u64,
    runs_n: i32,
    budget: u64,
    tid_size: u64,
    run_size: u64,
) -> i32 {
    let runs_u64 = runs_n.max(0) as u64;
    let used = dead_n
        .saturating_add(redir_n)
        .saturating_mul(tid_size)
        .saturating_add(runs_u64.saturating_mul(run_size));
    if used >= budget || run_size == 0 {
        return 0;
    }
    let room = (budget - used) / run_size;
    let cap = (i32::MAX - runs_n.max(0)) as u64;
    room.min(cap) as i32
}

/// Row classification during `VACUUM FULL` / `CLUSTER` (`copy_keep`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum F1CopyKeepAction {
    Keep = 0,
    Vacuumed = 1,
    RecentlyDead = 2,
}

/// Classifies a stored row version during `sift_tbl_relation_copy_for_cluster`.
#[must_use]
pub const fn classify_copy_row(
    rec_flags: u16,
    xmin_normal: bool,
    xmin_aborted: bool,
    del_state: i32,
    del_xid_precedes_oldest: bool,
) -> F1CopyKeepAction {
    if (rec_flags & SIFT_TBL_REC_DEAD) != 0 || (xmin_normal && xmin_aborted) {
        return F1CopyKeepAction::Vacuumed;
    }
    if del_state == SIFT_TBL_DEL_DELETED || del_state == SIFT_TBL_DEL_UPDATED {
        if del_xid_precedes_oldest {
            F1CopyKeepAction::Vacuumed
        } else {
            F1CopyKeepAction::RecentlyDead
        }
    } else if del_state == SIFT_TBL_DEL_SELF {
        F1CopyKeepAction::RecentlyDead
    } else {
        F1CopyKeepAction::Keep
    }
}

/// Watermarks persisted on `SiftTblRel` between auto-defrag checks.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1AutoDefragWatermark {
    pub defrag_tombs: u64,
    pub defrag_scans: u64,
    pub defrag_free: i64,
    pub defrag_vblock: u64,
}

/// Inputs for `eval_auto_defrag_space_and_dead` (after tomb sampling).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1AutoDefragTickInput {
    pub next_vblock: u64,
    pub entries: u64,
    pub tombs: u64,
    pub scans: u64,
    pub nblocks: u32,
    pub free_blocks: i64,
    pub free_pct: i32,
    pub tomb_pressure: bool,
    pub dead_over: bool,
    pub space_worth: bool,
}

/// Outcome of evaluating one `sift_tbl_auto_defrag_tick` sample.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1AutoDefragTickOutcome {
    pub watermark: F1AutoDefragWatermark,
    pub dead_wanted: bool,
    pub space_wanted: bool,
    pub request_maint: bool,
}

/// Evaluates whether `sift_tbl_auto_defrag_tick` should request background
/// maintenance and computes the updated watermark floors.
#[must_use]
pub fn eval_auto_defrag_tick(
    prev: F1AutoDefragWatermark,
    input: F1AutoDefragTickInput,
) -> F1AutoDefragTickOutcome {
    let writing = input.next_vblock != prev.defrag_vblock;
    let mut wm = prev;
    wm.defrag_vblock = input.next_vblock;
    wm.defrag_tombs = wm.defrag_tombs.min(input.tombs);
    wm.defrag_free = wm.defrag_free.min(input.free_blocks);

    let dead_wanted = input.tombs > wm.defrag_tombs && (input.tomb_pressure || input.dead_over);
    let nblocks_i64 = i64::from(input.nblocks);
    let space_wanted = !writing
        && input.free_blocks.saturating_mul(100)
            >= nblocks_i64.saturating_mul(i64::from(input.free_pct))
        && input.space_worth
        && input.free_blocks >= wm.defrag_free.saturating_add(nblocks_i64 / 32);

    F1AutoDefragTickOutcome {
        watermark: wm,
        dead_wanted,
        space_wanted,
        request_maint: dead_wanted || space_wanted,
    }
}

/// Idle-retry state machine for `maint_worker` in `src/table/f1/vac_pg.c`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1WorkerIdleState {
    pub pass_idx: i32,
    pub idle: i32,
    pub max_tries: i32,
    pub max_idle: i32,
}

impl F1WorkerIdleState {
    #[must_use]
    pub const fn new(is_space_pass: bool, first_found_work: bool) -> Self {
        let idle = if is_space_pass && !first_found_work {
            F1_DEFRAG_IDLE_TRIES
        } else {
            0
        };
        Self {
            pass_idx: 0,
            idle,
            max_tries: F1_DEFRAG_TRIES,
            max_idle: F1_DEFRAG_IDLE_TRIES,
        }
    }

    #[must_use]
    pub const fn should_continue(&self) -> bool {
        self.pass_idx < self.max_tries && self.idle < self.max_idle
    }

    pub fn record_pass(&mut self, found_work: bool) {
        self.pass_idx += 1;
        self.idle = if found_work { 0 } else { self.idle + 1 };
    }
}

/// Determines whether a maintenance pass made progress (`pass_found_work`).
#[must_use]
pub const fn pass_found_work(
    promoted: i32,
    merged: i32,
    merge_capped: bool,
    blocks_before: u32,
    blocks_after: u32,
    pass_cleared: bool,
) -> bool {
    promoted.saturating_add(merged) > 0
        || merge_capped
        || blocks_after < blocks_before
        || pass_cleared
}
